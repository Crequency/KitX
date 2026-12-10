namespace KitX.WorkflowV6.Backend.RoslynBackend;

using System.Collections.Concurrent;
using System.Diagnostics;
using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Backend.Runtime;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Hosting;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Lowering;
using Serilog;

// ─────────────────────────────────────────────────────────────────────────────
// StructuredRoslynBackend — the default IExecutionBackend for v6 (discussion notes
// §5.3, §十二-K).
//
// Pipeline: IR → (Structured/Debug codegen) → C# source → Roslyn CSharpCompilation
// → CollectibleAssemblyLoadContext → cached factory → G.RunAsync() → collect output.
//
// Per-execution work is a factory call, an ApplyOverrides call and an await — no
// reflection, and no recompilation when only the run's constant/global *values* change
// (they are applied to fields instead of being rewritten into the IR).
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// The default v6 execution backend: compiles the structured IR to structured C#
/// via Roslyn, loads the assembly into a collectible ALC, runs the generated
/// <c>G</c>, and returns the captured output lines.
/// </summary>
public sealed class StructuredRoslynBackend : IExecutionBackend, IDisposable
{
    private static readonly ConcurrentDictionary<Type, Func<ExecutionGlobals, object?>?> PublishedPayloadAccessors = new();
    private const string GeneratedTypeName = "KitX.WorkflowV6.Generated.G";

    private readonly BuiltinFunctionRegistry _registry;
    private readonly ScriptCompiler _compiler;
    private readonly IPluginHost? _pluginHost;
    private readonly IExecutionGlobalsFactory _factory;

    public StructuredRoslynBackend(
        BuiltinFunctionRegistry registry,
        IPluginHost? pluginHost = null,
        IExecutionGlobalsFactory? factory = null,
        WorkflowV6Options? options = null)
    {
        _registry = registry ?? throw new ArgumentNullException(nameof(registry));
        _factory = factory ?? new DefaultExecutionGlobalsFactory();
        // The ScriptCompiler cache capacity is configurable via WorkflowV6Options
        // (null = default 256, keeping direct `new` callers source-compatible).
        _compiler = new ScriptCompiler(_registry, _factory.BaseType,
            maxCacheEntries: options?.ScriptCompilerCacheCapacity ?? 256);
        _pluginHost = pluginHost;
    }

    /// <summary>Creates the backend with the default (auto-discovered) registry.</summary>
    public StructuredRoslynBackend()
        : this(BuiltinFunctionRegistry.Discover(typeof(BuiltinFunctionRegistry).Assembly), null) { }

    public string Name => "StructuredRoslyn";

    /// <summary>Unloads and drops all cached compiled assemblies.</summary>
    public void ClearCache() => _compiler.ClearCache();

    public Task<BlockScriptExecutionResult> ExecuteAsync(
        Workflow ir,
        LoweringResult? lowering,
        CancellationToken ct,
        HostRunContext? hostContext = null)
        => ExecuteAsync(ir, lowering, ct, debugger: null, hostContext);

    public async Task<BlockScriptExecutionResult> ExecuteAsync(
        Workflow ir,
        LoweringResult? lowering,
        CancellationToken ct,
        IBlueprintDebugController? debugger,
        HostRunContext? hostContext = null)
    {
        ArgumentNullException.ThrowIfNull(ir);
        ct.ThrowIfCancellationRequested();

        var hasDebugger = debugger is not null;

        // Cached compilation (in-memory LRU, keyed by the generated source). The returned
        // entry is leased: eviction cannot unload an assembly that is still executing.
        var (entry, compileErrors) = _compiler.Acquire(ir, lowering, hasDebugger);
        if (entry is null)
        {
            Log.Error("StructuredRoslynBackend: compilation failed. Errors: {Errors}",
                string.Join("\n", compileErrors));
            return new BlockScriptExecutionResult
            {
                IsSuccess = false,
                ErrorMessage = $"Compilation failed:\n{string.Join("\n", compileErrors)}",
            };
        }

        using var lease = entry.AcquireLease();
        ExecutionGlobals? g = null;
        var sw = new Stopwatch();

        try
        {
            // Instantiate the generated G. The default factory path uses the pre-compiled
            // constructor delegate; a host factory still receives the generated type so it
            // can wire its services onto the derived instance.
            g = _factory is DefaultExecutionGlobalsFactory
                ? entry.Factory()
                : _factory.Create(entry.Assembly.GetType(GeneratedTypeName)
                    ?? throw new InvalidOperationException("Generated G type not found."));

            g.Debugger = debugger;
            g.DebugToken = ct;
            g.PluginHost = _pluginHost;
            // The host-injected run context is carried opaquely; a host globals subclass
            // casts it back to HostRunContext to read the instance id / namespace.
            g.RunContext = hostContext;

            // Per-run constant/global values are applied to the instance's fields. This is
            // the whole point of not rewriting the IR: the cache key (the generated source)
            // stays identical across different input payloads, so a dynamic input costs a
            // field assignment instead of a 50–300 ms Roslyn rebuild.
            if (hostContext?.RawOverrides is { Count: > 0 } overrides)
                g.ApplyOverrides(overrides);

            // Measure only the workflow body; compile/load time is not part of it.
            sw.Start();
            await g.RunAsync().ConfigureAwait(false);
            sw.Stop();

            return new BlockScriptExecutionResult
            {
                IsSuccess = true,
                Output = g.OutputLines,
                ExecutionTimeMs = sw.ElapsedMilliseconds,
                // The run's published value: CollectReturnValue() on a host globals
                // subclass, or — for hosts that have not migrated yet — their
                // PublishedPayload() method, resolved once per type instead of per run.
                ReturnValue = g.CollectReturnValue() ?? ReadLegacyPublishedPayload(g),
            };
        }
        catch (OperationCanceledException) when (ct.IsCancellationRequested)
        {
            // Cancellation is a control signal, not a failure: surface it so callers can
            // present "cancelled" instead of a generic error.
            throw;
        }
        catch (Exception ex)
        {
            Log.Error(ex, "StructuredRoslynBackend: execution failed");
            sw.Stop();
            // Keep the full exception chain (reflection wraps runtime exceptions in
            // TargetInvocationException, whose InnerException is the real failure);
            // flattened so callers see the deepest cause without losing the wrapper.
            var errorMessage = ex.InnerException is not null
                ? $"{ex.Message} -> {ex.InnerException.Message}"
                : ex.Message;
            return new BlockScriptExecutionResult
            {
                IsSuccess = false,
                ErrorMessage = errorMessage,
                // A failed run is still a run that produced output and took time; dropping
                // both made a partially-executed workflow look like it never started.
                Output = g?.OutputLines ?? new List<string>(),
                ExecutionTimeMs = sw.ElapsedMilliseconds,
            };
        }
        finally
        {
            g?.Dispose();
        }
    }

    /// <summary>
    /// Reads a host's legacy <c>PublishedPayload()</c> method through a delegate compiled
    /// once per globals type. Discovery is by name, not by a base type: WorkflowV6 must not
    /// know that ToolKit exists.
    /// </summary>
    private static object? ReadLegacyPublishedPayload(ExecutionGlobals g)
    {
        var accessor = PublishedPayloadAccessors.GetOrAdd(g.GetType(), static type =>
        {
            var method = type.GetMethod("PublishedPayload", Type.EmptyTypes);
            if (method is null || method.ReturnType == typeof(void)) return null;
            var instance = System.Linq.Expressions.Expression.Parameter(typeof(ExecutionGlobals), "g");
            var call = System.Linq.Expressions.Expression.Call(
                System.Linq.Expressions.Expression.Convert(instance, type), method);
            var boxed = System.Linq.Expressions.Expression.Convert(call, typeof(object));
            return System.Linq.Expressions.Expression
                .Lambda<Func<ExecutionGlobals, object?>>(boxed, instance)
                .Compile();
        });
        return accessor?.Invoke(g);
    }

    /// <summary>Unloads every cached compiled assembly (host shutdown).</summary>
    public void Dispose() => _compiler.Dispose();
}