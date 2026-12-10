using System.Text.Json;
using KitX.ToolKit.Data;
using KitX.ToolKit.Instances;
using KitX.WorkflowV6.Backend;
using KitX.WorkflowV6.Backend.Runtime;
using Microsoft.Extensions.DependencyInjection;

namespace KitX.ToolKit.Builtin;

// ─────────────────────────────────────────────────────────────────────────────
// ToolKitExecutionGlobals — the host-side ExecutionGlobals subclass that carries
// the ToolKit first-class builtins (the Toolkit* data plane + FlowIn/FlowOut).
//
// This is the payload of the external ExecutionGlobals extension seam
// (IExecutionGlobalsFactory, registered by AddKitXWorkflowV6 with TryAdd and
// overridden here by AddKitXToolKit). The generated structured C# declares
// `public sealed class G : ToolKitExecutionGlobals`, so workflow calls to
// ToolkitSet / ToolkitAppend / FlowIn &c. resolve directly to these typed
// methods — the reserved-name plugin bridge (BuiltinDataStorePlugin routed by
// PluginHostAdapter) is retired.
//
// Each method inlines what the retired plugin's Invoke dispatch did, but with
// strong-typed signatures and direct service access (no PluginHost.Call).
//
// FlowIn/FlowOut are instance-scoped: <see cref="InstanceId"/> (from the run
// context) gates FlowOut to a no-op when the workflow runs outside a ToolKit
// instance, matching the historical safe-default convention. The Toolkit data
// plane is not scoped that way — it resolves the owning instance's key table and
// throws when there is none, because a workflow that writes keys without a
// declared table is a configuration error, not a no-op.
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// The ToolKit ExecutionGlobals subclass that carries the first-class
/// Toolkit* / Bench* builtins, backed directly by the ToolKit services
/// (DataStore, ToolkitInstanceManager). Generated workflow code derives its <c>G</c> from
/// this type, so the methods are reachable without the reserved-name plugin bridge.
/// </summary>
public class ToolKitExecutionGlobals : ExecutionGlobals
{
    private DataStore _dataStore;

    /// <summary>
    /// The flow-scheduling half of the data plane (ADR-0004 D1). Owned here rather than by the
    /// store, because "block this flow until a key appears" is a statement about the flow — the
    /// store has no flows, and keeping the two apart is what let its surface shrink to the five
    /// members the contract allows.
    /// </summary>
    /// <remarks>
    /// <para><b>Shared, not per-run.</b> The registry subscribes to the store's change events, so one
    /// per execution meant one permanent subscription per execution: the store's invocation list grew
    /// without bound and pinned every run's globals (and its assembly load context) forever. Ten
    /// thousand node executions left ten thousand live subscriptions on a singleton store. The
    /// composition root registers one registry per store, which is the one-to-one relationship the
    /// two types actually have.</para>
    /// <para><b><see cref="_ownsWaits"/> covers the fallback.</b> A caller that constructs globals
    /// without a container gets a registry of its own; that one is this instance's to dispose. The
    /// shared one belongs to the container and disposing it here would break every other run.</para>
    /// </remarks>
    private KeyWaitRegistry _waits;
    private bool _ownsWaits;
    private ToolkitInstanceManager _manager;
    private DataStoreOptions _options;

    /// <summary>
    /// Creates a globals instance wired to the ToolKit services. The factory (and the
    /// DI graph) guarantees the services are non-null.
    /// </summary>
    internal ToolKitExecutionGlobals(
        DataStore dataStore,
        ToolkitInstanceManager manager,
        DataStoreOptions? options = null,
        KeyWaitRegistry? waits = null)
    {
        _dataStore = dataStore ?? throw new ArgumentNullException(nameof(dataStore));
        _waits = waits ?? new KeyWaitRegistry(_dataStore);
        _ownsWaits = waits is null;
        _manager = manager ?? throw new ArgumentNullException(nameof(manager));
        _options = options ?? new DataStoreOptions();
    }

    /// <summary>
    /// Parameterless constructor for the generated G subclass: the backend's factory
    /// <c>Activator.CreateInstance</c>s the generated G (which derives from this type),
    /// so this type must be Activator-constructible. Services are null until
    /// <see cref="Inject"/> is called by the factory.
    /// <para>
    /// <b>Public, not internal.</b> Generated workflow code derives from this type and is
    /// constructed by reflection, so the constructor cannot be narrowed just because its
    /// dependency-taking sibling now is. This is a V6 codegen constraint, not a design statement
    /// about the surface area (ADR-0012's "implementation assembly exposes zero public types" is
    /// reached at S5, together with the rest of the surface, not here).
    /// </para>
    /// </summary>
    public ToolKitExecutionGlobals()
    {
        _dataStore = null!;
        _waits = null!;
        _manager = null!;
        _options = new DataStoreOptions();
    }

    /// <summary>
    /// Wires the ToolKit services into an Activator-created instance. Called by
    /// <see cref="ToolKitExecutionGlobalsFactory.Create"/> after it instantiates the
    /// generated G, so the G's base (this type) has its services before RunAsync runs.
    /// </summary>
    internal void Inject(
        DataStore dataStore,
        ToolkitInstanceManager manager,
        DataStoreOptions? options = null,
        KeyWaitRegistry? waits = null)
    {
        _dataStore = dataStore ?? throw new ArgumentNullException(nameof(dataStore));
        _waits = waits ?? new KeyWaitRegistry(_dataStore);
        _ownsWaits = waits is null;
        _manager = manager ?? throw new ArgumentNullException(nameof(manager));
        _options = options ?? new DataStoreOptions();
    }

    /// <summary>
    /// Releases this instance's own wait registry, when it has one.
    /// </summary>
    /// <remarks>
    /// <para>
    /// The per-run globals object is the only thing that knows whether the registry it holds is
    /// shared (container-owned, must outlive the run) or private (created by the fallback path,
    /// leaks a subscription per run if nobody disposes it). Nothing in the current pipeline disposes
    /// globals — the backend drops them after each body — so the shared path is what keeps the
    /// subscription count at one; this exists so the fallback path has a correct owner rather than a
    /// silent leak.
    /// </para>
    /// <para>
    /// <b>Override, not a second IDisposable.</b> The base <see cref="ExecutionGlobals"/> is
    /// already <see cref="IDisposable"/> and owns the public <c>Dispose()</c>/<c>SuppressFinalize</c>
    /// sequence, and the backend disposes through its <see cref="ExecutionGlobals"/> reference — so a
    /// same-named method here would be dead code that also hides the one the caller actually
    /// resolves (CS0108). Only the per-run teardown hook belongs to this type.
    /// </para>
    /// </remarks>
    protected override void Dispose(bool disposing)
    {
        if (disposing && _ownsWaits)
        {
            _waits?.Dispose();
            _ownsWaits = false;
        }

        // The base implementation owns whatever the engine itself acquired; skipping it would
        // silently change what a subclass inherits when the engine starts holding resources.
        base.Dispose(disposing);
    }

    // ── ToolKit-scoped run context (from HostRunContext) ──

    /// <summary>
    /// The id of the ToolKit this run belongs to, read per-run from the backend-injected
    /// <see cref="ExecutionGlobals.RunContext"/> (a <see cref="HostRunContext"/>). Null
    /// when the workflow runs outside a ToolKit; only the data-plane builtins need it, and
    /// they throw rather than no-op (see RequireKeyTable).
    /// </summary>
    public string? ToolkitId => (RunContext as HostRunContext)?.ToolkitId;

    /// <summary>
    /// The raw run-time constant overrides (resolved trigger binding params included),
    /// read from <see cref="ExecutionGlobals.RunContext"/>. Null outside a ToolKit
    /// instance; <see cref="FlowIn"/> returns its default then.
    /// </summary>
    public IReadOnlyDictionary<string, string?>? RawOverrides => (RunContext as HostRunContext)?.RawOverrides;

    // ── Toolkit data plane — the workflow's keys, scoped to this toolkit. ──
    //
    // Every method here takes a LOCAL key name ("workdir"), never a full key. The toolkit
    // prefix is applied by KeyTable, which is the only place that knows it — so "read another
    // toolkit's data" has nowhere to put the prefix (ADR-0004 D2). A write to an UNDECLARED key
    // throws rather than silently landing (ADR-0004 D3): after Q71 that is the only rejection
    // left, because "the user writes this, not the workflow" is no longer a role the service can
    // observe.

    /// <summary>ToolkitSet(key, value) → writes a declared key the workflow owns.</summary>
    public object? ToolkitSet(string key, object? value)
    {
        var table = RequireKeyTable();
        _dataStore.Set(table.ResolveForWorkflowWrite(key), value);
        return true;
    }

    /// <summary>ToolkitGet(key) → reads a declared key (any role: a read cannot corrupt).</summary>
    public object? ToolkitGet(string key)
    {
        var table = RequireKeyTable();
        return _dataStore.Get(table.ResolveForWorkflowRead(key));
    }

    /// <summary>
    /// ToolkitWait(keys...) → waits until all named keys are present (AND), honouring the run's
    /// cancellation token.
    ///
    /// <para><b>Why this is still a workflow-facing function.</b> ADR-0004 D1 removed waiting from
    /// the <i>storage</i> API, not from the language: a flow that awaits a value another flow
    /// produces needs a way to say so. It lives on <see cref="KeyWaitRegistry"/> now, which owns
    /// the waiter bookkeeping the store used to.</para>
    ///
    /// <para><b>Why it returns a Task.</b> A parked flow must not hold a thread (ADR-0008 D1).
    /// The generator sees the task-returning signature by reflection and emits <c>await</c> at the
    /// call site, so the workflow's own body is async and the thread goes back to the pool while
    /// this wait is outstanding.</para>
    /// </summary>
    public Task<JsonElement> ToolkitWait(params string[] keys)
    {
        if (keys.Length == 0)
            return Task.FromResult(EmptyObject());
        var table = RequireKeyTable();
        var full = keys.Select(table.ResolveForWorkflowRead).ToArray();
        return _waits.WaitAsync(full, _options.DefaultWaitTimeout, RunToken);
    }

    /// <summary>ToolkitWaitAny(keys...) → waits until any named key is present (OR).</summary>
    public Task<JsonElement> ToolkitWaitAny(params string[] keys)
    {
        if (keys.Length == 0)
            return Task.FromResult(EmptyObject());
        var table = RequireKeyTable();
        var full = keys.Select(table.ResolveForWorkflowRead).ToArray();
        return _waits.WaitAnyAsync(full, _options.DefaultWaitTimeout, RunToken);
    }

    /// <summary>ToolkitRemove(key) → removes a declared key the workflow owns.</summary>
    public object? ToolkitRemove(string key)
    {
        var table = RequireKeyTable();
        return _dataStore.Remove(table.ResolveForWorkflowWrite(key));
    }

    /// <summary>ToolkitKeys() → the local names of every declared key (a JSON array).</summary>
    public object? ToolkitKeys()
    {
        var table = RequireKeyTable();
        return JsonSerializer.SerializeToElement(table.Names.ToArray());
    }

    /// <summary>ToolkitContains(key) → whether the declared key currently holds a value.</summary>
    public object? ToolkitContains(string key)
    {
        var table = RequireKeyTable();
        return table.IsDeclared(key) && _dataStore.Contains(table.FullKey(key));
    }

    /// <summary>
    /// ToolkitAppend(key, entry) → appends to a declared key whose role is
    /// <see cref="Contract.Declaration.KeyRole.Stream"/>.
    ///
    /// <para>Appending is an operation on a key, so ADR-0004 D1's "a stream is a key role, not a
    /// separate storage method" is enforced here: a non-stream key refuses the append rather than
    /// quietly turning into an array.</para>
    /// </summary>
    public object? ToolkitAppend(string key, object? entry)
    {
        var table = RequireKeyTable();
        if (!table.TryResolve(key, out var declaration))
            throw new KeyAccessException(key, "key.undeclared");
        if (declaration.Role != Contract.Declaration.KeyRole.Stream)
            throw new KeyAccessException(key, "key.role-not-stream");
        _dataStore.Append(table.FullKey(key), entry);
        return true;
    }

    /// <summary>
    /// ToolkitClearRegion(region) → removes every key declared in <paramref name="region"/>
    /// (design Q65 §5.5.2).
    /// </summary>
    /// <remarks>
    /// <para><b>Why this exists.</b> "Scan one book, then drop this transaction but keep the running
    /// totals" had no expression: <c>ToolkitRemove</c> takes one key, <c>ToolkitClear</c> takes the
    /// whole table. A region is the only grouping the declaration already provides.</para>
    ///
    /// <para><b>What it does not do:</b> it removes <i>values</i>, never declarations. That is what
    /// makes it legal while a flow is running (Q68 tier ①) — the set of keys is unchanged, so no
    /// running flow can find itself writing a name that stopped existing.</para>
    /// </remarks>
    /// <returns>How many keys were actually removed.</returns>
    public object? ToolkitClearRegion(string region)
    {
        var table = RequireKeyTable();
        if (string.IsNullOrWhiteSpace(region))
            return 0;

        var removed = 0;
        foreach (var name in table.Names)
        {
            if (!table.TryResolve(name, out var declaration))
                continue;

            if (!string.Equals(declaration.Region, region, StringComparison.Ordinal))
                continue;

            if (_dataStore.Remove(table.FullKey(name)))
                removed++;
        }

        return removed;
    }

    /// <summary>
    /// ToolkitClear() → removes every key this toolkit declares (design Q37 §5.5.2).
    /// </summary>
    /// <remarks>
    /// The whole-table tier. It walks the declared names rather than clearing a storage prefix on
    /// purpose: the store is a plain string→JSON map shared by every mounted toolkit, so a prefix
    /// clear would be the one operation that could reach outside this toolkit's declarations.
    /// </remarks>
    /// <returns>How many keys were actually removed.</returns>
    public object? ToolkitClear()
    {
        var table = RequireKeyTable();

        var removed = 0;
        foreach (var name in table.Names)
        {
            if (_dataStore.Remove(table.FullKey(name)))
                removed++;
        }

        return removed;
    }

    /// <summary>
    /// The toolkit's key table, or a throw when this run is not inside a mounted ToolKit.
    ///
    /// <para>Failing loudly is deliberate: the previous generation of these builtins wrote into
    /// whatever string arrived, so a workflow that ran unscoped silently wrote process-global
    /// keys. There is no correct unscoped behaviour to fall back to.</para>
    /// </summary>
    /// <remarks>
    /// <para>
    /// <b>Why the scope is the ToolKit and not the flow.</b> A key table scoped to the flow would
    /// cut the same application's two chains off from each other — one chain could no longer read
    /// what the other wrote, and that collaboration is exactly what Q33/Q71 asked for: a ToolKit is
    /// one application with one set of fields, and a flow is an execution of it, not a copy.
    /// </para>
    /// <para>
    /// The lookup asks the mount table directly. It used to ask the instance table first — the run
    /// carried its own id, that id was resolved to a ToolKit, and only then could the key table be
    /// found. When an instance had been evicted but its ToolKit was still mounted, that middle hop
    /// returned null and the error below blamed the mount. One fact is enough: whether the ToolKit
    /// is mounted.
    /// </para>
    /// </remarks>
    private KeyTable RequireKeyTable()
    {
        if (ToolkitId is null)
            throw new InvalidOperationException(
                "Toolkit* builtins require a ToolKit; this workflow is running unscoped.");
        return _manager.GetKeyTableFor(ToolkitId)
            ?? throw new InvalidOperationException(
                $"No key table for toolKit '{ToolkitId}'; the toolkit is not mounted.");
    }

    // ── Bench I/O pair ──

    /// <summary>
    /// FlowIn(name, default) → reads a trigger binding param resolved for this run
    /// (from <see cref="RawOverrides"/>). Returns <paramref name="defaultValue"/> when
    /// the name is absent or the workflow runs outside a ToolKit instance.
    /// </summary>
    public string FlowIn(string name, string? defaultValue = null)
    {
        if (RawOverrides is not null && RawOverrides.TryGetValue(name, out var value) && value is not null)
            return value;
        return defaultValue ?? "";
    }

    /// <summary>
    /// FlowOut(key, value) → publishes a value onto this node's completion-edge output packet.
    /// </summary>
    /// <remarks>
    /// <para><b>Where the value goes</b> (design Q48 / §5.6.9.3). It is held on this instance and
    /// handed back with the execution result, then merged into the packet by the scheduler. It is
    /// <i>not</i> written into the process-wide store any more: that version made a node's output
    /// outlive the run that produced it, and let any later reader address it by prefix.</para>
    ///
    /// <para>A body that publishes nothing still produces a packet — the input packet passes
    /// through unchanged. So the absence of a namespace is no longer a reason to drop the value;
    /// outside a ToolKit instance there is simply nobody to hand it to.</para>
    /// </remarks>
    public void FlowOut(string key, object? value)
    {
        if (string.IsNullOrEmpty(key))
            return;

        _published[key] = AsJsonElement(value);
    }

    /// <summary>
    /// The values this body published through <see cref="FlowOut"/>, as a JSON object.
    /// </summary>
    /// <remarks>
    /// Read once by the executor when the body finishes. Kept on the instance rather than in a
    /// result-shaped field because the generated body calls <c>FlowOut</c> and returns
    /// <see langword="void"/> — the instance is the only thing that survives from the call to the
    /// return.
    /// </remarks>
    public JsonElement PublishedPayload()
        => JsonSerializer.SerializeToElement(_published);

    /// <summary>
    /// Hands <see cref="PublishedPayload"/> to the backend through the virtual the execution
    /// contract already declares on <see cref="ExecutionGlobals"/>.
    /// </summary>
    /// <remarks>
    /// <para>
    /// <b>Why this override exists.</b> <c>StructuredRoslynBackend</c> reads a run's published value
    /// with <c>g.CollectReturnValue()</c> and only falls back to a name-based lookup of a host's
    /// <c>PublishedPayload()</c> for hosts that have not migrated. Without this override the ToolKit
    /// took the fallback: a <c>GetMethod("PublishedPayload")</c> plus one compiled expression
    /// tree per globals type, cached in a static dictionary, on a path that runs once per node
    /// execution. Overriding it turns that into a direct virtual dispatch.
    /// </para>
    /// <para>
    /// <b>PublishedPayload stays.</b> It is the name the existing tests and the FlowIn/FlowOut
    /// documentation use, and the two must not drift: this override forwards to it rather than
    /// re-serialising <see cref="_published"/>, so there is exactly one definition of the payload.
    /// </para>
    /// <para>
    /// The base returns <see langword="null"/> and the backend treats null as "nothing published",
    /// so the empty case still yields an empty JSON object here (never null) — which is the
    /// historical pass-through packet semantics.
    /// </para>
    /// </remarks>
    public override object? CollectReturnValue() => PublishedPayload();

    private readonly Dictionary<string, JsonElement> _published = new(StringComparer.Ordinal);

    private static JsonElement AsJsonElement(object? value) => value switch
    {
        null => JsonSerializer.SerializeToElement<object?>(null),
        JsonElement element => element.Clone(),
        System.Text.Json.Nodes.JsonNode node => JsonSerializer.SerializeToElement(node),
        _ => JsonSerializer.SerializeToElement(value),
    };

    private static JsonElement EmptyObject()
        => JsonSerializer.SerializeToElement(new System.Text.Json.Nodes.JsonObject());
}

/// <summary>
/// The ToolKit <see cref="IExecutionGlobalsFactory"/>: generated G classes derive from
/// <see cref="ToolKitExecutionGlobals"/>, and each run gets a fresh instance wired to the
/// ToolKit services. Registered by <c>AddKitXToolKit</c> (AddSingleton, overriding the V6
/// default factory's TryAdd registration).
///
/// <para><b>Deliberately lazy:</b> the ToolKit services are resolved from the service
/// provider inside <see cref="Create"/>, never in this constructor. The eager alternative
/// is a DI cycle — ToolKitExecutionGlobalsFactory → ToolkitInstanceManager →
/// IWorkflowExecutor → WorkflowRunner → StructuredRoslynBackend → IExecutionGlobalsFactory
/// → (this factory) — which throws at first resolution (e.g. opening the Bench page).
/// By Create() time the whole container is built, so the lazy path is always safe.</para>
/// </summary>
internal sealed class ToolKitExecutionGlobalsFactory : IExecutionGlobalsFactory
{
    private readonly IServiceProvider _services;

    /// <summary>Captures the service provider; ToolKit services are resolved lazily per run.</summary>
    public ToolKitExecutionGlobalsFactory(IServiceProvider services)
    {
        _services = services ?? throw new ArgumentNullException(nameof(services));
    }

    /// <inheritdoc/>
    public Type BaseType => typeof(ToolKitExecutionGlobals);

    /// <inheritdoc/>
    public ExecutionGlobals Create(Type gType)
    {
        // The generated G derives from ToolKitExecutionGlobals; Activator.CreateInstance
        // calls the parameterless base constructor, then we wire the ToolKit services so
        // the G's Toolkit*/Bench* builtins have their backing services at run time.
        var g = (ToolKitExecutionGlobals)Activator.CreateInstance(gType)!;

        // The wait registry is a singleton, not a per-run object: it owns store subscriptions, and
        // one per run leaked one per run. It is resolved through GetService rather than
        // GetRequiredService so a host that composes only the implementation's services still gets a
        // working (private) registry instead of a constructor failure.
        g.Inject(
            _services.GetRequiredService<DataStore>(),
            _services.GetRequiredService<ToolkitInstanceManager>(),
            _services.GetRequiredService<DataStoreOptions>(),
            _services.GetService(typeof(KeyWaitRegistry)) as KeyWaitRegistry);
        return g;
    }
}
