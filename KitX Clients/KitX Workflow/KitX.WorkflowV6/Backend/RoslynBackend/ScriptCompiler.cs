namespace KitX.WorkflowV6.Backend.RoslynBackend;

using System.Collections.Concurrent;
using System.Collections.Immutable;
using System.Reflection;
using System.Runtime.Loader;
using System.Security.Cryptography;
using System.Text;
using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Backend.Debugging;
using KitX.WorkflowV6.Backend.Runtime;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Lowering;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Serilog;

// ─────────────────────────────────────────────────────────────────────────────
// ScriptCompiler — coordinates compilation of Workflow IR into a loaded
// Assembly, with an in-memory LRU cache.
//
// Pipeline: IR → TypeInferer → (Debug/Structured)Codegen → C# source → cache key
// (hash of the generated source) → Roslyn compile → collectible ALC → CompiledScriptEntry.
//
// Design notes:
//   • The cache key is the generated source, not a hand-written IR traversal. The source
//     already folds in every fact that decides what the assembly contains — dict literals,
//     helper signatures and bodies, the inferred field types, constants — and comments are
//     stripped before hashing, so editing a comment no longer discards a warm assembly.
//   • Metadata references are cached per (base-type) assembly. Building them walked twelve
//     File.Exists + MetadataReference.CreateFromFile calls (each reading an assembly header
//     from disk) on EVERY compile.
//   • Compilation is single-flight per hash: two concurrent first-runs of the same workflow
//     used to compile twice, and the loser's load context was leaked.
//   • Cache entries are leased. An entry evicted while a run still holds the assembly is
//     retired instead of unloaded, and unloads when the last lease is returned; the LRU
//     list is a LinkedList so a hit is O(1) rather than O(n) (LinkedList.Find).
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// Compiles a <see cref="Workflow"/> into a loaded <see cref="Assembly"/> via Roslyn,
/// with an in-memory LRU cache. Results are cached by a deterministic hash of the
/// generated source.
/// </summary>
internal sealed class ScriptCompiler : IDisposable
{
    /// <summary>Metadata references per compilation-target assembly, built once.</summary>
    /// <remarks>
    /// Static on purpose: every <see cref="ScriptCompiler"/> instance (one per backend, and
    /// the backend is a singleton) compiles against the same references, and the reference
    /// set only depends on which assembly carries the globals base type.
    /// </remarks>
    private static readonly ConcurrentDictionary<Assembly, ImmutableArray<MetadataReference>> ReferenceCache = new();

    /// <summary>Maximum number of compiled assemblies kept in memory.</summary>
    private readonly int _maxCacheEntries;

    private readonly Dictionary<string, LinkedListNode<CacheSlot>> _cache = new(StringComparer.Ordinal);
    private readonly LinkedList<CacheSlot> _lruOrder = new();

    /// <summary>
    /// Guards <see cref="_cache"/> and <see cref="_lruOrder"/>. Held across
    /// <see cref="CompiledScriptEntry.Retire"/> on purpose: retiring only marks the load
    /// context for collection and does not call back into this type.
    /// </summary>
    private readonly object _cacheGate = new();

    /// <summary>One gate per hash being compiled, so a second caller waits instead of recompiling.</summary>
    private readonly ConcurrentDictionary<string, SemaphoreSlim> _compileGates = new(StringComparer.Ordinal);

    private readonly BuiltinFunctionRegistry _registry;

    /// <summary>
    /// The runtime base type the generated G derives from (see
    /// <see cref="Runtime.IExecutionGlobalsFactory"/>). Defaults to
    /// <see cref="Runtime.ExecutionGlobals"/>; a host subclass (e.g. KitX.ToolKit's
    /// ToolKitExecutionGlobals) is referenced by adding its assembly to the compilation.
    /// </summary>
    private readonly Type _baseType;

    private bool _disposed;

    public ScriptCompiler(BuiltinFunctionRegistry registry, Type? baseType = null, int maxCacheEntries = 256)
    {
        _registry = registry;
        _baseType = baseType ?? typeof(Runtime.ExecutionGlobals);
        // Defensive lower bound — a non-positive capacity is unusable, clamp to 1.
        _maxCacheEntries = maxCacheEntries < 1 ? 1 : maxCacheEntries;
    }

    /// <summary>Unloads and drops all cached compiled assemblies.</summary>
    public void ClearCache()
    {
        lock (_cacheGate)
        {
            foreach (var slot in _lruOrder) slot.Entry.Retire();
            _cache.Clear();
            _lruOrder.Clear();
        }
    }

    /// <summary>
    /// Compiles the IR into a loaded assembly, with caching. Returns the assembly
    /// (from cache or freshly compiled) or null on failure.
    /// </summary>
    /// <remarks>
    /// Compatibility entry point: callers that get an <see cref="Assembly"/> without a
    /// lease are not protected from eviction. The execution backend uses
    /// <see cref="Acquire"/> instead.
    /// </remarks>
    public (Assembly? Assembly, CollectibleAssemblyLoadContext? LoadContext, IReadOnlyList<string> Errors) Compile(
        Workflow ir,
        LoweringResult? lowering,
        bool isDebug)
    {
        var (entry, errors) = Acquire(ir, lowering, isDebug);
        return (entry?.Assembly, null, errors);
    }

    /// <summary>
    /// Acquires a compiled entry for the IR, taking a lease on it: the entry will not be
    /// unloaded until the returned lease is disposed, even if it is evicted meanwhile.
    /// </summary>
    public (CompiledScriptEntry? Entry, IReadOnlyList<string> Errors) Acquire(
        Workflow ir,
        LoweringResult? lowering,
        bool isDebug)
    {
        string source;
        string hash;
        try
        {
            source = GenerateSource(ir, lowering, isDebug);
            hash = (isDebug ? "debug_" : "release_") + HashSource(source);
        }
        catch (Exception ex)
        {
            Log.Warning(ex, "[ScriptCompiler] Compilation threw an exception");
            return (null, new[] { $"Compilation threw an exception: {Flatten(ex)}" });
        }

        if (TryGetCached(hash, out var cached))
        {
            Log.Debug("[ScriptCompiler] Memory cache hit for hash '{Hash}'", hash);
            return (cached, Array.Empty<string>());
        }

        // Single flight: the second caller for the same hash waits for the first
        // compilation instead of running its own (and leaking the extra load context).
        var gate = _compileGates.GetOrAdd(hash, static _ => new SemaphoreSlim(1, 1));
        gate.Wait();
        try
        {
            if (TryGetCached(hash, out cached)) return (cached, Array.Empty<string>());

            var (entry, errors) = CompileSource(source, hash);
            if (entry is null)
            {
                Log.Error("[ScriptCompiler] Compilation failed. Generated source:\n{Source}", source);
                return (null, errors);
            }

            AddToCache(hash, entry);
            Log.Debug("[ScriptCompiler] Compiled and cached hash '{Hash}'", hash);
            return (entry, Array.Empty<string>());
        }
        finally
        {
            gate.Release();
            _compileGates.TryRemove(hash, out _);
        }
    }

    /// <summary>Type-infer + codegen, i.e. everything that decides the emitted assembly.</summary>
    private string GenerateSource(Workflow ir, LoweringResult? lowering, bool isDebug)
    {
        var effectiveLowering = lowering ?? new LoweringResult
        {
            PubVarTypes = ir.GlobalVars.ToDictionary(g => g.Key, g => g.Value.Type)
                .Concat(ir.Constants.ToDictionary(c => c.Key, c => c.Value.Type))
                // A constant and a global var with the same name used to throw
                // ArgumentException out of ToDictionary — a name collision is an IR the
                // generator can handle (the constant wins), not a crash.
                .GroupBy(pair => pair.Key, StringComparer.Ordinal)
                .ToDictionary(group => group.Key, group => group.First().Value, StringComparer.Ordinal),
        };

        // Run TypeInferer for complete type inference (Source + Demand passes). The
        // runtime-type resolver feeds the ACTUAL ExecutionGlobals signatures in so
        // vars produced by object?-returning builtins (PluginCall & friends) are not
        // mis-typed from their Json descriptor pins.
        var pubVarTypes = TypeInferer.Infer(
            ir, effectiveLowering, name => _registry.Contains(name), ir.HelperFunctions,
            name => _registry.FirstDataOutputPinType(name),
            name => BuiltinRuntimeTypes.Resolve(_baseType, name));
        var refinedLowering = effectiveLowering with { PubVarTypes = pubVarTypes };

        // One generator, two modes: the debug facade is only meaningful when the run has
        // a debugger, so the release path no longer constructs an (unused) debug wrapper.
        CodegenBase codegen = isDebug
            ? new DebugCodegen(_registry, _baseType)
            : new StructuredCodegen(_registry, _baseType);
        return codegen.Generate(ir, refinedLowering, isDebug);
    }

    // ── LRU cache ──

    private bool TryGetCached(string hash, out CompiledScriptEntry entry)
    {
        lock (_cacheGate)
        {
            if (!_cache.TryGetValue(hash, out var node))
            {
                entry = null!;
                return false;
            }

            // O(1) touch: the node is already in hand, so no LinkedList.Find scan.
            if (node != _lruOrder.Last)
            {
                _lruOrder.Remove(node);
                _lruOrder.AddLast(node);
            }
            entry = node.Value.Entry;
            return true;
        }
    }

    private void AddToCache(string hash, CompiledScriptEntry entry)
    {
        lock (_cacheGate)
        {
            if (_cache.TryGetValue(hash, out var existing))
            {
                existing.Value.Entry.Retire();
                existing.Value = new CacheSlot(hash, entry);
                return;
            }

            var node = _lruOrder.AddLast(new CacheSlot(hash, entry));
            _cache[hash] = node;

            // Evict least-recently-used entries beyond the capacity limit. Retirement is
            // deferred while a run holds a lease, so an in-flight execution never has its
            // assembly unloaded underneath it.
            while (_lruOrder.Count > _maxCacheEntries)
            {
                var oldest = _lruOrder.First!;
                _lruOrder.RemoveFirst();
                _cache.Remove(oldest.Value.Hash);
                oldest.Value.Entry.Retire();
            }
        }
    }

    private sealed class CacheSlot(string hash, CompiledScriptEntry entry)
    {
        public string Hash { get; } = hash;
        public CompiledScriptEntry Entry { get; set; } = entry;
    }

    // ── Compilation ──

    private (CompiledScriptEntry?, IReadOnlyList<string>) CompileSource(string source, string hash)
    {
        var compilation = BuildCompilation(source, hash, isDebug: hash.StartsWith("debug_", StringComparison.Ordinal));
        var errors = compilation.GetDiagnostics()
            .Where(d => d.Severity == DiagnosticSeverity.Error)
            .Select(d => d.ToString())
            .ToList();
        if (errors.Count > 0) return (null, errors);

        var alc = new CollectibleAssemblyLoadContext(hash);
        using var peStream = new MemoryStream();
        var emitResult = compilation.Emit(peStream);

        if (!emitResult.Success)
        {
            var emitErrors = emitResult.Diagnostics
                .Where(d => d.Severity == DiagnosticSeverity.Error)
                .Select(d => d.ToString())
                .ToList();
            // A failed load context must be released here: nothing owns it, and returning
            // it to a caller that ignores it (the compatibility Compile overload does)
            // pinned a live ALC per failed compile.
            alc.Unload();
            return (null, emitErrors);
        }

        peStream.Seek(0, SeekOrigin.Begin);
        var assembly = alc.LoadFromStream(peStream);

        var gType = assembly.GetType("KitX.WorkflowV6.Generated.G")
            ?? throw new InvalidOperationException("Generated G type not found.");
        return (new CompiledScriptEntry(assembly, alc, CompileFactory(gType)), Array.Empty<string>());
    }

    /// <summary>
    /// Builds the per-execution factory once, at compile time: <c>Expression.New(gType)</c>
    /// compiled to a delegate. Execution then creates an instance with a direct call
    /// instead of <c>Activator.CreateInstance</c> (reflection, per run).
    /// </summary>
    private static Func<ExecutionGlobals> CompileFactory(Type gType)
    {
        var ctor = gType.GetConstructor(Type.EmptyTypes)
            ?? throw new InvalidOperationException($"{gType.FullName} has no parameterless constructor.");
        var body = System.Linq.Expressions.Expression.New(ctor);
        return System.Linq.Expressions.Expression
            .Lambda<Func<ExecutionGlobals>>(body)
            .Compile();
    }

    private CSharpCompilation BuildCompilation(string source, string hash, bool isDebug)
    {
        var tree = CSharpSyntaxTree.ParseText(source);
        return CSharpCompilation.Create(
            $"KitXWorkflowV6_Generated_{hash}",
            [tree],
            references: ReferencesForBaseType(),
            options: new CSharpCompilationOptions(
                OutputKind.DynamicallyLinkedLibrary,
                // Release codegen emits no checkpoints and no wire publication, so the
                // generated body is what the JIT should see optimise: Debug-level IL here
                // only kept local slots alive and blocked inlining.
                optimizationLevel: isDebug ? OptimizationLevel.Debug : OptimizationLevel.Release,
                assemblyIdentityComparer: DesktopAssemblyIdentityComparer.Default));
    }

    private ImmutableArray<MetadataReference> ReferencesForBaseType()
        => ReferenceCache.GetOrAdd(_baseType.Assembly, static baseAssembly => BuildReferences(baseAssembly));

    private static ImmutableArray<MetadataReference> BuildReferences(Assembly baseAssembly)
    {
        var builder = ImmutableArray.CreateBuilder<MetadataReference>();

        void Add(string? path)
        {
            if (string.IsNullOrEmpty(path) || !File.Exists(path)) return;
            builder.Add(MetadataReference.CreateFromFile(path));
        }

        var coreDir = Path.GetDirectoryName(typeof(object).Assembly.Location)!;
        foreach (var name in new[]
        {
            "System.Runtime.dll",
            "System.Console.dll",
            "System.Collections.dll",
            "System.Linq.dll",
            "System.Private.CoreLib.dll",
            "System.Runtime.Extensions.dll",
            "System.Runtime.InteropServices.dll",
            "System.Text.Json.dll",
            // Fields emitted for `dynamic`-declared PubVars need the dynamic binder.
            "Microsoft.CSharp.dll",
        })
        {
            Add(Path.Combine(coreDir, name));
        }

        // Microsoft.CSharp can be absent from the plain runtime dir (ref packs); load it
        // by name so `dynamic`-typed PubVar fields compile (CS1980 without it).
        if (!File.Exists(Path.Combine(coreDir, "Microsoft.CSharp.dll")))
        {
            try
            {
                var csharp = Assembly.Load(new AssemblyName("Microsoft.CSharp"));
                Add(csharp.Location);
            }
            catch (Exception ex)
            {
                Log.Warning(ex, "[ScriptCompiler] Microsoft.CSharp reference unavailable; dynamic fields will not compile");
            }
        }

        Add(typeof(ExecutionGlobals).Assembly.Location);
        Add(typeof(IBlueprintDebugController).Assembly.Location);
        // A host-supplied base type (e.g. KitX.ToolKit's ToolKitExecutionGlobals) lives in
        // a different assembly — the generated G derives from it, so that assembly must be
        // referenced or the emitted `: <BaseTypeName>` fails with CS0246.
        if (baseAssembly != typeof(ExecutionGlobals).Assembly)
            Add(baseAssembly.Location);

        return builder.ToImmutable();
    }

    // ── Cache key ──

    /// <summary>
    /// Hashes the generated source with comments removed, so the key tracks exactly what
    /// the compilation contains.
    /// </summary>
    /// <remarks>
    /// <para>The previous key was <c>ComputeIrHash</c>: a hand-written traversal of the IR
    /// that had to be kept in step with the model (it missed dict literal entries and helper
    /// signatures) and that could not ignore comments. Hashing the generated source removes
    /// both problems — the source is the thing being compiled.</para>
    /// <para>Only <c>/* ... */</c> comments are stripped: the generator emits those (bare
    /// expressions, empty statements), and they carry no semantics. String literals cannot
    /// contain an unescaped <c>/*</c> in the forms this generator emits, so a coarse strip is
    /// safe here.</para>
    /// </remarks>
    internal static string HashSource(string source)
    {
        var normalised = StripBlockComments(source);
        var bytes = SHA256.HashData(Encoding.UTF8.GetBytes(normalised));
        return Convert.ToHexString(bytes, 0, 8); // 16 hex chars
    }

    private static string StripBlockComments(string source)
    {
        var sb = new StringBuilder(source.Length);
        var inComment = false;
        for (var i = 0; i < source.Length; i++)
        {
            if (!inComment && source[i] == '/' && i + 1 < source.Length && source[i + 1] == '*')
            {
                inComment = true;
                i++;
                continue;
            }
            if (inComment && source[i] == '*' && i + 1 < source.Length && source[i + 1] == '/')
            {
                inComment = false;
                i++;
                continue;
            }
            if (!inComment) sb.Append(source[i]);
        }
        return sb.ToString();
    }

    private static string Flatten(Exception ex)
    {
        var sb = new StringBuilder();
        for (var e = ex; e is not null; e = e.InnerException)
        {
            if (sb.Length > 0) sb.Append(" -> ");
            sb.Append(e.Message);
        }
        return sb.ToString();
    }

    /// <summary>Unloads every cached assembly and drops the per-hash gates.</summary>
    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        ClearCache();
        foreach (var gate in _compileGates.Values) gate.Dispose();
        _compileGates.Clear();
    }
}
