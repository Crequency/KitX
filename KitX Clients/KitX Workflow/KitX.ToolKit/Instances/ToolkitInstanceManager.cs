using System.Collections.Concurrent;
using System.Text.Json;
using KitX.ToolKit.Compile;
using KitX.ToolKit.Run;
using KitX.WorkflowV6.Builtin;
using Microsoft.Extensions.DependencyInjection;
using KitX.ToolKit.Contract;
using KitX.ToolKit.Contract.Events;
using KitX.ToolKit.Data;
using KitX.ToolKit.Contract.Declaration;
using KitX.ToolKit.Hosting;
using KitX.ToolKit.Time;
using KitX.ToolKit.Storage;
using KitX.ToolKit.Triggers;
using Serilog;

namespace KitX.ToolKit.Instances;

/// <summary>
/// The instance-model orchestration entry point (ToolKit 实例模型定稿). Replaces the old
/// single-active trigger-manager semantics (the retired <c>the retired single-active manager</c>) with a
/// multi-instance model — each fired Spawn trigger creates an independent instance:
/// <list type="bullet">
///   <item><b>Mount</b> — subscribes a ToolKit's Spawn triggers (Manual/PluginEvent/Timer),
///   making it instantiable. Multiple ToolKits can be mounted at once (D1).</item>
///   <item><b>Spawn</b> — a fired Spawn trigger creates a new <see cref="ToolkitInstance"/>
///   (D1). Each instance is isolated (DataStore namespace, panel, cancellation) and carries
///   its <see cref="Initiator"/> (D5).</item>
///   <item><b>End</b> — cancels + destroys an instance; <b>Unmount</b> unsubscribes Spawn
///   triggers and ends all the ToolKit's instances (D8).</item>
/// </list>
/// </summary>
internal sealed class ToolkitInstanceManager : IDisposable
{
    private readonly IServiceProvider _services;
    private readonly TriggerSourceRegistry _registry;
    private readonly IWorkflowExecutor _executor;
    private readonly DataStore _dataStore;
    private readonly Func<Toolkit, ToolkitFileStore> _fileStoreFactory;
    private readonly ConfigValidator _validator;
    private readonly ToolkitInstanceManagerOptions _options;

    /// <summary>
    /// Where lifecycle state and declared key values survive a restart (design §4, Q12).
    /// Null means memory only — see the constructor's remark.
    /// </summary>
    private readonly IToolkitStateStore? _stateStore;

    private readonly ConcurrentDictionary<string, MountedToolkit> _mounted = new(StringComparer.Ordinal);
    private readonly ConcurrentDictionary<string, ToolkitInstance> _instances = new(StringComparer.Ordinal);

    /// <summary>
    /// Completion order of instances that have finished at least once, for the retention cap.
    /// </summary>
    /// <remarks>
    /// A queue rather than a timestamp sort: the cap is a "keep the newest N" rule, so the only
    /// order it needs is the order things finished, and appending on completion gives that for
    /// free. Entries are advisory — an id may have been ended, or the instance re-activated — and
    /// <see cref="EvictIfOverCompletedCap"/> re-checks before acting.
    /// </remarks>
    private readonly ConcurrentQueue<string> _completedInstances = new();

    // Serializes the "concurrency check → StartRun → _instances registration" sequence
    // so concurrent Spawn calls cannot all observe zero Running instances and jointly
    // exceed the cap (a TOCTOU window in the pre-existing code).
    private readonly object _spawnGate = new();

    /// <summary>
    /// Serializes lifecycle transitions (mount / unmount / disable / enable) on one manager.
    /// </summary>
    /// <remarks>
    /// <para><b>Why a second gate rather than reusing <see cref="_spawnGate"/>.</b> Compiling a
    /// toolkit reads files from disk; holding the gate that grants flow slots across that work would
    /// park every spawn in the process behind a mount of an unrelated toolkit. Worse, a source that
    /// fires synchronously from <c>Start</c> re-enters <see cref="Spawn"/>, which takes
    /// <see cref="_spawnGate"/> — so the lifecycle gate must be the outer one and something else must
    /// be the inner. The two are never taken in the opposite order, so there is no cycle.</para>
    /// <para><b>What it fixes.</b> <see cref="Mount"/> used to test <c>_mounted.ContainsKey</c> and
    /// only insert after a full validate/compile/restore. Two concurrent mounts of the same id both
    /// passed the test and the second overwrote the first's entry — the first toolkits' sources and
    /// scheduler leaked, still subscribed, still holding flows.</para>
    /// </remarks>
    private readonly object _lifecycleGate = new();

    /// <summary>
    /// How many flows this manager has started and that have not settled yet.
    /// </summary>
    /// <remarks>
    /// Kept with <see cref="Interlocked"/> so the admission check is one atomic read instead of a
    /// sum over every mounted toolkit (the old shape walked the mount table on every spawn and every
    /// event). It is maintained at exactly the two points every flow passes through — the
    /// <c>onRunCreated</c> callback and the run's <c>Completed</c> event — so it cannot drift: a run
    /// whose callback ran has exactly one completion (settling or disposal), and
    /// <see cref="WorkflowRun"/> raises that event exactly once.
    /// </remarks>
    private int _activeFlows;

    /// <summary>The injected clock (ADR-0006 D1) — no wall-clock reads anywhere in this file.</summary>
    private readonly IClock _clock;

    /// <summary>The injected id source (ADR-0006 D1) — no <c>Guid.NewGuid</c> at call sites.</summary>
    private readonly IIdGenerator _ids;

    private bool _disposed;

    internal ToolkitInstanceManager(
        IServiceProvider services,
        TriggerSourceRegistry registry,
        IWorkflowExecutor executor,
        DataStore dataStore,
        Func<Toolkit, ToolkitFileStore>? fileStoreFactory = null,
        ConfigValidator? validator = null,
        ToolkitInstanceManagerOptions? options = null,
        IClock? clock = null,
        IIdGenerator? idGenerator = null,
        IToolkitStateStore? stateStore = null)
    {
        _services = services ?? throw new ArgumentNullException(nameof(services));
        _registry = registry ?? throw new ArgumentNullException(nameof(registry));
        _executor = executor ?? throw new ArgumentNullException(nameof(executor));
        _dataStore = dataStore ?? throw new ArgumentNullException(nameof(dataStore));

        // Null means "memory only": the lifecycle is lost when the process ends. The composition
        // root always passes one, so the shipped behaviour persists; a test that does not care
        // about restart behaviour does not have to invent a directory to say so.
        _stateStore = stateStore;

        // No fallback here on purpose (ADR-0010 D2). A file store rooted at
        // AppContext.BaseDirectory would work in a test run and silently point somewhere else in
        // a deployed host; requiring the factory makes the composition root state its intent.
        _fileStoreFactory = fileStoreFactory
            ?? throw new ArgumentNullException(nameof(fileStoreFactory));

        _validator = validator ?? new ConfigValidator();
        _options = options ?? new ToolkitInstanceManagerOptions();
        _clock = clock ?? SystemClock.Instance;
        _ids = idGenerator ?? GuidIdGenerator.Instance;

        // The DataStore blackboard is the panel-projection primitive: project every
        // instance-scoped panel write into the Bench event channel so the host can render
        // live values, log entries and dialog requests (GUI RFC §5.7 / UX v2 C26-C27).
    }

    /// <summary>Raised for every Bench event (spawn/complete/cancel/run/data/ui).</summary>
    public event EventHandler<ToolkitEvent>? ToolkitEvent;

    /// <summary>The ids of currently mounted ToolKits.</summary>
    public IReadOnlyList<string> MountedToolkitIds => _mounted.Keys.ToList();

    /// <summary>True when the given ToolKit is mounted.</summary>
    public bool IsMounted(string toolkitId) => _mounted.ContainsKey(toolkitId);

    /// <summary>
    /// The mounted ToolKits, with the display metadata the View protocol needs, straight out of
    /// memory.
    /// </summary>
    /// <remarks>
    /// <para><b>Why not scan the storage root.</b> Listing ToolKits to a View used to enumerate
    /// directories and parse a <c>toolkit.json</c> per Toolkit, on every <c>list</c> message — to
    /// answer a question the mount table already holds. The compiled form carries the metadata
    /// verbatim (<see cref="CompiledToolkit.Meta"/>), and a View only shows mounted ToolKits
    /// anyway, so the disk read produced a filtered subset of what was already in memory.</para>
    /// <para>Ordered by id so two calls produce the same list; a client diffing responses would
    /// otherwise see churn from dictionary ordering.</para>
    /// </remarks>
    internal IReadOnlyList<MountedToolkitSummary> MountedSummaries()
    {
        var summaries = new List<MountedToolkitSummary>(_mounted.Count);
        foreach (var (id, mounted) in _mounted)
            summaries.Add(new MountedToolkitSummary(id, mounted.Compiled.Meta, mounted.State));

        summaries.Sort(static (a, b) => string.CompareOrdinal(a.Id, b.Id));
        return summaries;
    }

    /// <summary>How many flows each mounted ToolKit is running right now.</summary>
    /// <remarks>
    /// <para>The count comes from the same place the concurrency budget reads
    /// (<see cref="RunScheduler.ActiveInstanceCount"/>), so an observer and the admission check can
    /// never disagree about how busy the machine is. That shared source is the whole reason this is
    /// a query and not a client-side tally of flow events (ADR-0015 D5.1).</para>
    ///
    /// <para>ToolKits with nothing running are omitted rather than reported as zero: the
    /// dictionary is a picture of current work, not of the installed catalogue.</para>
    /// </remarks>
    public IReadOnlyDictionary<string, int> ActiveFlowCounts()
    {
        var counts = new Dictionary<string, int>(StringComparer.Ordinal);
        foreach (var (id, mounted) in _mounted)
        {
            var active = mounted.Scheduler.ActiveInstanceCount;
            if (active > 0)
                counts[id] = active;
        }

        return counts;
    }

    /// <summary>
    /// Mounts a ToolKit: validates its config, compiles it, builds its scheduler, and starts its
    /// Spawn trigger sources. Idempotent — re-mounting an already-mounted id is a no-op.
    /// </summary>
    /// <remarks>
    /// <para>
    /// Compiling here is what makes the compiled form the single source of truth for the graph,
    /// the trigger table and the resolved file paths. Before this, <see cref="RunScheduler"/>
    /// fell back to deriving the graph from the config itself, so the compiler was never
    /// exercised outside its own tests — two implementations of the same rules, only one of
    /// them running in production.
    /// </para>
    /// <para>
    /// A config that fails to compile throws, exactly like one that fails validation. Both are
    /// "this toolkit cannot be mounted, and here is why"; inventing a second reporting channel
    /// for the second half of the same check would split the answer across two places.
    /// </para>
    /// </remarks>
    public void Mount(Toolkit toolkit)
    {
        ArgumentNullException.ThrowIfNull(toolkit);
        ThrowIfDisposed();

        var id = toolkit.GetId();

        lock (_lifecycleGate)
        {
            // Re-checked inside the lock: the caller's check cannot be atomic with the insertion,
            // and a duplicate mount used to leak the first mount's sources and scheduler.
            if (_mounted.ContainsKey(id))
                return;

            var validation = _validator.Validate(toolkit);
            if (!validation.IsValid)
                throw new ToolkitServiceException(
                    ToolkitServiceException.ConfigInvalidCode,
                    "Invalid ToolKit config:\n  " + string.Join("\n  ", validation.Errors));

            var fileStore = _fileStoreFactory(toolkit);
            var compiled = Compile(toolkit, fileStore);

            var scheduler = new RunScheduler(compiled, _executor, fileStore.Root);
            var mounted = new MountedToolkit(compiled, scheduler);

            // Restore before anything can run (design §4: "进程重启 → 声明的键恢复"; Q12/Q66).
            // Restoring after the sources start would let a flow read a key that is about to be
            // overwritten by older data, which is a state nobody wrote on purpose.
            var restored = RestoreState(mounted);

            // Registered before any source starts (ADR-0005 D5, requirement R2.1). A source may
            // fire synchronously from Start, and Spawn resolves the toolkit through this dictionary
            // — registering afterwards dropped that first event silently: no error, no log, no
            // event. The built-in sources do not fire from Start today, but ITriggerSource is an
            // open interface, so the ordering is the only thing that makes the guarantee true.
            _mounted[id] = mounted;

            // A toolkit disabled before the restart comes back disabled: that is the whole point of
            // persisting the lifecycle. It is registered (so it stays addressable — design §4,
            // "保留期 = 可寻址期") but its sources do not start.
            if (mounted.State == LifecycleState.Disabled)
            {
                Log.Information(
                    "[ToolkitInstanceManager] Mounted ToolKit {Toolkit} in the disabled state it was left in; " +
                    "restored {Count} keys, triggers stay stopped",
                    id, restored);
                return;
            }

            try
            {
                StartSpawnSources(mounted);
            }
            catch (Exception ex)
            {
                // Partial rollback. Before this, a source that threw from Start left the toolkit
                // registered with a half-started source set: some triggers live, some not, and no
                // record of which. Un-registering and disposing makes the failed mount a failure
                // the caller can retry, instead of a toolkit in a state nothing can describe.
                Log.Error(ex,
                    "[ToolkitInstanceManager] Mounting ToolKit {Toolkit} failed while starting its triggers; " +
                    "rolling the mount back", id);

                _mounted.TryRemove(id, out _);
                mounted.Dispose();
                throw;
            }

            Log.Information("[ToolkitInstanceManager] Mounted ToolKit {Toolkit}; restored {Count} keys",
                id, restored);
        }
    }

    /// <summary>
    /// Applies the state file to a freshly constructed mount: the lifecycle state, then the
    /// values of the keys the toolkit still declares.
    /// </summary>
    /// <remarks>
    /// <para>A value is restored only when its declaration still exists. The declaration is the
    /// contract, so a value whose key was removed from <c>toolkit.json</c> is dropped rather
    /// than resurrected as an unaddressable orphan — the workflow would not be allowed to read
    /// it anyway, so keeping it would only make the file lie about what the toolkit has.</para>
    ///
    /// <para>Restoring writes through the same store the workflows use, so a value lands exactly
    /// where a workflow's read will look for it, with no second key format to keep in sync.</para>
    /// </remarks>
    /// <returns>How many declared keys were restored.</returns>
    private int RestoreState(MountedToolkit mounted)
    {
        if (_stateStore is null)
            return 0;

        var id = mounted.Compiled.ToolkitId;

        var state = _stateStore.Load(id);
        if (state is null)
            return 0;

        if (state.State is { } persisted)
            mounted.State = persisted;

        var restored = 0;
        foreach (var (local, value) in state.Values)
        {
            if (!mounted.Keys.IsDeclared(local))
            {
                Log.Warning(
                    "[ToolkitInstanceManager] Dropping the stored value of '{Key}' for {Toolkit}: " +
                    "the key is no longer declared",
                    local, id);
                continue;
            }

            _dataStore.Set(mounted.Keys.FullKey(local), value);
            restored++;
        }

        return restored;
    }

    /// <summary>
    /// Persists the lifecycle state and the current values of the toolkit's declared keys.
    /// </summary>
    /// <remarks>
    /// Called at every state transition rather than on a timer: the lifecycle change is the only
    /// moment the file has to be right, and a periodic write would also capture half-finished
    /// values that no workflow intended to commit.
    /// </remarks>
    private void PersistState(MountedToolkit mounted)
    {
        if (_stateStore is null)
            return;

        var id = mounted.Compiled.ToolkitId;
        var values = new Dictionary<string, System.Text.Json.JsonElement>(StringComparer.Ordinal);

        foreach (var local in mounted.Keys.Names)
        {
            if (_dataStore.TryGet(mounted.Keys.FullKey(local), out var value))
                values[local] = value;
        }

        _stateStore.Save(id, new ToolkitStateFile { State = mounted.State, Values = values });
    }

    /// <summary>
    /// Compiles a toolkit, turning its diagnostics into the exception a caller can act on.
    /// </summary>
    /// <remarks>
    /// <para>
    /// Every diagnostic is listed, not just the first: a config that misses three references
    /// should not need three mount attempts to discover that.
    /// </para>
    /// <para>
    /// The builtin catalogue comes from the container, so a workflow calling a function this host
    /// does not provide is caught here rather than at the first run. ADR-0011's whole point is
    /// that a name is resolved once, at compile time, against what is actually registered —
    /// compiling without the catalogue would leave that half of the compiler unused in
    /// production, the same shape of defect the file check had.
    /// </para>
    /// </remarks>
    /// <summary>
    /// Runs the compiler over <paramref name="toolkit"/> and returns its diagnostics instead of
    /// throwing. Empty means <see cref="Mount"/> would succeed.
    /// </summary>
    /// <remarks>
    /// Mount and this method call the same <see cref="ToolkitCompiler.Compile"/> with the same
    /// arguments. Keeping them in one place is what makes the check trustworthy: if the two ever
    /// diverge, the editor reports "fine" for configs that then refuse to mount.
    /// </remarks>
    internal IReadOnlyList<Diagnostic> Validate(Toolkit toolkit)
    {
        var fileStore = _fileStoreFactory(toolkit);
        var compiled = ToolkitCompiler.Compile(
            toolkit,
            out var diagnostics,
            storageRoot: fileStore.Root,
            builtins: BuildBuiltinResolver());

        _ = compiled;
        return diagnostics;
    }

    private CompiledToolkit Compile(Toolkit toolkit, ToolkitFileStore fileStore)
    {
        var compiled = ToolkitCompiler.Compile(
            toolkit,
            out var diagnostics,
            storageRoot: fileStore.Root,
            builtins: BuildBuiltinResolver());

        if (compiled is not null)
            return compiled;

        // A failed compile always has at least one error diagnostic, so this never falls back to
        // a generic message in practice; the guard is here so a future compiler change cannot
        // turn a failure into an exception that explains nothing.
        var errors = diagnostics.Count > 0
            ? string.Join("\n  ", diagnostics.Select(d => $"[{d.Code}] {d.Message}"))
            : "the compiler reported failure without a diagnostic";

        // ADR-0007 D1/D2: a mount-time failure carries a stable code. The type stays internal
        // (ADR-0012), and it derives from InvalidOperationException, so a host that already catches
        // that keeps working while an adapter that needs the code can read it.
        throw new ToolkitServiceException(
            ToolkitServiceException.CompileFailedCode,
            "ToolKit config failed to compile:\n  " + errors);
    }

    /// <summary>
    /// Builds the builtin catalogue the compiler checks names against, from what the container
    /// actually provides.
    /// </summary>
    /// <remarks>
    /// <para><b>Why the registry and not <c>GetServices&lt;IBuiltinFunction&gt;()</c>.</b> That call
    /// returns only the functions registered as services — in production, the twelve ToolKit ones.
    /// The thirty-eight v6 core builtins (<c>Print</c>, <c>Add</c>, <c>Compare</c>, <c>PluginCall</c>,
    /// <c>JsonGetField</c> …) live in the v6 <see cref="BuiltinFunctionRegistry"/> singleton, which
    /// discovers them by reflection and folds in whatever <c>IBuiltinFunction</c> services exist.
    /// Validating against the service list alone reported every core builtin as
    /// <c>workflow.builtin.unknown</c>, so a real ToolKit using one refused to mount while every test
    /// (which compiled without a catalogue) stayed green.</para>
    /// <para><b>Why the service list is still unioned in.</b> The registry is a v6 registration; a
    /// host that composes only this assembly's services (a test graph, an embedder) has no registry,
    /// and silently checking against an empty catalogue turns <c>HasCatalogue</c> false, which means
    /// "not checked" — the half of the compiler that this method exists to switch on. Unioning keeps
    /// the narrow graph honest instead of merely quiet. Duplicate names are harmless: the resolver
    /// keeps the first and both sources name the same instance in a full graph.</para>
    /// </remarks>
    private BuiltinResolver BuildBuiltinResolver()
    {
        var functions = new List<IBuiltinFunction>();

        if (_services.GetService(typeof(BuiltinFunctionRegistry)) is BuiltinFunctionRegistry registry)
            functions.AddRange(registry.All);

        // Resolved as the enumerable rather than through GetServices<T>(): that extension method
        // assumes a Microsoft container and throws for any other IServiceProvider, which turned a
        // host that composes its own provider into "cannot mount anything" rather than "no builtins
        // visible". The cast is the same list when the container is the real one.
        if (_services.GetService(typeof(IEnumerable<IBuiltinFunction>)) is IEnumerable<IBuiltinFunction> registered)
            functions.AddRange(registered);

        return new BuiltinResolver(functions);
    }

    /// <summary>
    /// Unmounts a ToolKit: stops its Spawn sources, disposes its scheduler, and ends every
    /// running instance of it (D8). Idempotent.
    /// </summary>
    /// <remarks>
    /// Unmount is <b>not</b> uninstall: it forgets the toolkit's in-memory scheduler but leaves the
    /// data alone, because the caller may mount it again. Clearing data is
    /// <see cref="Uninstall"/>'s job and only <see cref="Uninstall"/>'s job (ADR-0005 D2).
    /// </remarks>
    public void Unmount(string toolkitId)
    {
        lock (_lifecycleGate)
        {
            if (!_mounted.TryRemove(toolkitId, out var mounted))
                return;

            // ADR-0017 D1: the snapshot is written at lifecycle transitions, not on every key
            // write. Unmount is the last moment the in-memory values exist, so it is also the last
            // moment they can be written — skipping it lost everything a flow produced since the
            // last mount/disable.
            PersistState(mounted);

            EndInstancesOf(toolkitId, InstanceEndReason.Unmount);

            // Flows started by RaiseEvent carry no instance, so ending instances does not reach
            // them. Their runs stay in the scheduler's table until cancelled.
            mounted.Scheduler.CancelAll();
            mounted.Dispose();
            Log.Information("[ToolkitInstanceManager] Unmounted ToolKit {Toolkit}", toolkitId);
        }
    }

    /// <summary>
    /// Stops a mounted ToolKit without forgetting it: spawn sources stop, running flows are
    /// cancelled, <b>declared keys survive</b> (ADR-0005 D2).
    /// </summary>
    /// <remarks>
    /// <para>The toolkit stays in <c>_mounted</c> so its key table still resolves, its panel keys
    /// stay readable and its instances remain enumerable — a disabled toolkit is still
    /// <i>addressable</i>, it just cannot be triggered. Anything else would make "disable" and
    /// "uninstall" the same operation with different log lines.</para>
    /// <para>Re-enabling is <see cref="Enable"/>. Calling this twice is a no-op.</para>
    /// </remarks>
    public void Disable(string toolkitId)
    {
        ThrowIfDisposed();

        lock (_lifecycleGate)
        {
            if (!_mounted.TryGetValue(toolkitId, out var mounted))
                return;
            if (mounted.State == LifecycleState.Disabled)
                return;

            // The state flips first, inside the lock, so a source that fires during the stop below
            // is refused by Spawn/RaiseEvent instead of slipping one more flow in through the
            // window between "stop the sources" and "record that we are disabled".
            mounted.State = LifecycleState.Disabled;

            mounted.StopSources();
            EndInstancesOf(toolkitId, InstanceEndReason.Disabled);

            // Ending instances cancels their runs; a flow started by RaiseEvent has no instance and
            // would otherwise keep running against a disabled toolkit.
            mounted.Scheduler.CancelAll();

            // Persisted immediately: "restart brings it back disabled" is the whole difference
            // between a lifecycle state and a runtime flag (design §4, Q12).
            PersistState(mounted);

            Log.Information("[ToolkitInstanceManager] Disabled ToolKit {Toolkit}; data retained", toolkitId);
        }
    }

    /// <summary>Re-activates a disabled ToolKit: spawn sources start again and triggering resumes.</summary>
    /// <remarks>Idempotent. Re-enabling a toolkit that was never disabled is a no-op. This does not
    /// restart the flows that were cancelled by <see cref="Disable"/> — they are gone, and pretending
    /// otherwise would mean the toolkit holds state it cannot describe.</remarks>
    public void Enable(string toolkitId)
    {
        ThrowIfDisposed();

        lock (_lifecycleGate)
        {
            if (!_mounted.TryGetValue(toolkitId, out var mounted))
                return;
            if (mounted.State != LifecycleState.Disabled)
                return;

            mounted.State = LifecycleState.Enabled;
            PersistState(mounted);
            StartSpawnSources(mounted);
            Log.Information("[ToolkitInstanceManager] Enabled ToolKit {Toolkit}", toolkitId);
        }
    }

    /// <summary>
    /// Removes a ToolKit entirely: stops it, ends its instances and <b>deletes every key it
    /// declared</b> (ADR-0005 D2). Idempotent.
    /// </summary>
    /// <remarks>
    /// <para>This is the operation that actually erases data, which is why it is not just
    /// "unmount with a flag". The key set is the toolkit's own declaration — the manager is the
    /// only object that both knows which toolkit is going away and owns the store (Q66).</para>
    /// <para>Deletion is scoped to full keys, not to a raw prefix: a toolkit whose id is a prefix of
    /// another's would otherwise take its neighbour's data with it.</para>
    /// </remarks>
    public int Uninstall(string toolkitId)
    {
        ThrowIfDisposed();

        var hadMounted = _mounted.TryRemove(toolkitId, out var mounted);

        EndInstancesOf(toolkitId, InstanceEndReason.Uninstall);
        mounted?.Dispose();

        // Every declared key plus the whole panel namespace. Declared keys cover the `Out`/`In`/
        // `Stream` roles; the panel prefix covers what the old panel host wrote there, which is not
        // in the declaration but is still this toolkit's data.
        var removed = 0;
        var keys = mounted?.Keys.Names.ToList() ?? [];
        foreach (var local in keys)
            removed += _dataStore.Remove($"{toolkitId}/{local}") ? 1 : 0;

        removed += _dataStore.RemoveByPrefix($"{toolkitId}/");

        // The state file is part of the toolkit (design Q66: persistence is the ToolKit's
        // property, not the store's). Leaving it behind would re-restore the values this call
        // just deleted on the next mount — the deletion would look like it did not work.
        _stateStore?.Delete(toolkitId);

        Log.Information(
            "[ToolkitInstanceManager] Uninstalled ToolKit {Toolkit} (was mounted: {Mounted}); removed {Count} keys",
            toolkitId, hadMounted, removed);
        return removed;
    }

    /// <summary>The lifecycle state of a toolkit, or null when it is not mounted at all.</summary>
    public LifecycleState? GetLifecycleState(string toolkitId)
        => _mounted.TryGetValue(toolkitId, out var mounted) ? mounted.State : null;

    /// <summary>Ends every instance belonging to one toolkit, for the given reason.</summary>
    private void EndInstancesOf(string toolkitId, InstanceEndReason reason)
    {
        foreach (var kv in _instances.Where(kv => kv.Value.ToolkitId == toolkitId).ToList())
            EndInstance(kv.Key, reason);
    }

    /// <summary>Creates and starts one Spawn source per Spawn trigger on the mounted toolkit.</summary>
    private void StartSpawnSources(MountedToolkit mounted)
    {
        var id = mounted.Compiled.ToolkitId;

        // Start only Spawn sources. UIEvent/WorkflowCompletion are intra-instance: UIEvent is
        // wired per-instance in the GUI iteration; WorkflowCompletion is a scheduler edge.
        foreach (var trigger in mounted.Compiled.Triggers)
        {
            if (!trigger.Spawns)
                continue;

            var source = _registry.Create(trigger.Declaration, _services);
            source.Fired += (_, e) => Spawn(id, e.TriggerId, e.Payload, null);
            mounted.Sources.Add(source);
            source.Start(_services);
            Log.Information("[ToolkitInstanceManager] Mounted Spawn source {Id} ({Type}) for {Toolkit}",
                trigger.Id, trigger.Type, id);
        }
    }

    /// <summary>
    /// Spawns a new instance of a mounted ToolKit from a Spawn trigger. Returns the new
    /// instance id, or null when the trigger is unknown / not a Spawn type / the ToolKit is
    /// not mounted / the concurrency cap is exceeded.
    /// </summary>
    public string? Spawn(string toolkitId, string triggerId, object? payload = null, Initiator? initiator = null)
    {
        ThrowIfDisposed();
        if (!_mounted.TryGetValue(toolkitId, out var mounted))
            return null;

        // A disabled toolkit is still mounted and still readable — only triggering is refused
        // (ADR-0005 D2, error code `toolkit.not-enabled`). Refusing here rather than at each
        // trigger source means one check covers every path into a flow, including a stale source
        // that somehow survived a Disable.
        if (mounted.State == LifecycleState.Disabled)
        {
            Log.Debug("[ToolkitInstanceManager] Spawn of {Toolkit} refused: toolkit.not-enabled", toolkitId);
            Raise(new TriggerRejectedEvent(NewId(), toolkitId, Now(), triggerId,
                "toolkit.not-enabled"));
            return null;
        }

        var trigger = mounted.TriggerById.TryGetValue(triggerId, out var t) ? t : null;
        if (trigger is null || !trigger.Type.IsSpawn())
            return null;

        // The cap check and the instance registration must be atomic. StartRun schedules
        // node bodies on background threads and returns before any completes, so no
        // synchronous callback re-enters this lock.
        lock (_spawnGate)
        {
            if (!HasFlowBudget(toolkitId, triggerId))
                return null;

            var run = mounted.Scheduler.StartRun(triggerId, payload, initiator ?? Initiator.Unknown, null, AttachRunEvents);
            if (run is null)
                return null;

            var instance = new ToolkitInstance(
                toolkitId, triggerId, run, initiator ?? Initiator.Unknown, _clock);
            instance.Completed += (_, _) =>
            {
                Log.Information("[ToolkitInstanceManager] Instance {Instance} completed (toolkit {Toolkit})",
                    instance.InstanceId, toolkitId);
                _completedInstances.Enqueue(instance.InstanceId);
                EvictIfOverCompletedCap();
            };

            _instances[instance.InstanceId] = instance;
            return instance.InstanceId;
        }
    }

    /// <summary>
    /// Subscribes to a flow's lifecycle before its root workflows are scheduled (StartRun invokes
    /// this callback pre-scheduling) and projects the outcome onto the contract.
    /// </summary>
    /// <remarks>
    /// <para><b>Flow-granular on purpose.</b> This used to also project <c>run.NodeStarted</c> and
    /// <c>run.NodeCompleted</c> onto <c>RunStartedEvent</c> / <c>RunCompletedEvent</c>. Those two
    /// events therefore fired once per <em>node</em> while being named like flow events, and
    /// carried a <c>bool Succeeded</c> describing a single node's fate. ADR-0015 D2.1 removed
    /// them: node-level timelines are a debugging feature that exists only in <c>_archived/</c>,
    /// and maintaining two contract types for an unimplemented panel is worse than not having
    /// them.</para>
    ///
    /// <para><c>WorkflowRun.Completed</c> fires exactly once per flow, which is what
    /// <see cref="FlowCompletedEvent"/> needs. The failure diagnostic is passed through rather
    /// than flattened to a message so the stable code survives.</para>
    /// </remarks>
    private void AttachRunEvents(WorkflowRun run)
    {
        // Every flow this manager starts is counted here and released on completion — the two ends
        // are one subscription apart, which is what makes the admission counter trustworthy. It is
        // incremented before StartRun returns (this callback runs pre-scheduling), so a run that
        // settles immediately is still counted exactly once at each end.
        Interlocked.Increment(ref _activeFlows);

        run.Completed += (_, e) =>
        {
            Interlocked.Decrement(ref _activeFlows);
            Raise(new FlowCompletedEvent(NewId(), run.ToolkitId, Now(), e.FlowId, e.Outcome, e.Failure));
        };
    }
    /// <summary>Ends an instance (cancels all its runs + destroys it). Idempotent.</summary>
    /// <param name="instanceId">The instance to end. Unknown ids are a no-op.</param>
    /// <param name="reason">
    /// Why it is being ended. Never inferred: each caller knows its own motivation, and a
    /// shutdown that looks like a failure (or the reverse) is worse than no log line.
    /// </param>
    internal void EndInstance(string instanceId, InstanceEndReason reason)
    {
        if (!_instances.TryRemove(instanceId, out var instance))
            return;
        instance.Cancel();
        instance.NotifyCancelled();
        instance.Dispose();

        // No key cleanup here. Q48 removed the per-run data channel, so an instance no longer
        // owns a namespace to clear: workflow values live under the toolkit's declared keys
        // ({toolkitId}/{localName}), and those outlive the instance by design. This method used
        // to sweep "{toolkitId}/{instanceId}/wf/" — a prefix nothing writes any more.
        Log.Information("[ToolkitInstanceManager] Ended instance {Instance} ({Reason})", instanceId, reason);
    }

    /// <summary>
    /// Enforces <see cref="ToolkitInstanceManagerOptions.CompletedInstanceCap"/>: when the
    /// number of Completed instances exceeds the cap, the oldest (by <c>CompletedAt</c>) are
    /// ended until the count is back at the cap. Runs on the completion thread of the
    /// instance that just transitioned; a cap &lt;= 0 means unlimited (no eviction).
    /// </summary>
    private void EvictIfOverCompletedCap()
    {
        var cap = _options.CompletedInstanceCap;
        if (cap <= 0)
            return;

        // O(1) per completion: instances are queued when they finish, so eviction is a dequeue loop
        // rather than an O(n log n) sort of the whole instance table on every completion. The queue
        // may hold stale ids (an instance re-activated by a UIEvent chain, or one already ended);
        // those are skipped rather than trusted, and a still-running instance re-queues itself the
        // next time it completes.
        while (_completedInstances.Count > cap && _completedInstances.TryDequeue(out var id))
        {
            if (!_instances.TryGetValue(id, out var instance))
                continue;

            if (instance.IsRunning)
                continue;

            Log.Information("[ToolkitInstanceManager] Instance {Instance} evicted by CompletedInstanceCap (cap={Cap})",
                instance.InstanceId, cap);
            EndInstance(id, InstanceEndReason.Evicted);
        }
    }
    /// <summary>The toolkit id an instance belongs to, or null when unknown.</summary>
    public string? GetToolkitId(string instanceId)
        => _instances.TryGetValue(instanceId, out var i) ? i.ToolkitId : null;

    /// <summary>
    /// The declared key table of the toolkit an instance belongs to, or null when the instance is
    /// unknown.
    /// </summary>
    /// <remarks>
    /// Runs no longer carry an instance id, so nothing calls this. It is kept until the instance
    /// table itself is gone — at which point this and <see cref="GetKeyTableFor"/> collapse into
    /// one, because "which instance owns this run" would no longer be a question.
    /// </remarks>
    internal KeyTable? GetKeyTable(string instanceId)
    {
        if (!_instances.TryGetValue(instanceId, out var instance))
            return null;
        return _mounted.TryGetValue(instance.ToolkitId, out var mounted) ? mounted.Keys : null;
    }

    /// <summary>
    /// The declared key table of a mounted ToolKit, or null when it is not mounted.
    /// </summary>
    /// <remarks>
    /// The View protocol needs this to enumerate "which keys does this ToolKit have" — a question
    /// the declared table answers and the store cannot, because the store holds values and knows
    /// nothing about declarations. Not a second path to the data plane: it exposes the table, and
    /// every read still goes through <c>_dataStore</c>.
    /// </remarks>
    internal KeyTable? GetKeyTableFor(string toolkitId)
        => _mounted.TryGetValue(toolkitId, out var mounted) ? mounted.Keys : null;

    /// <summary>
    /// Every declared key that currently holds a value, keyed by local name.
    /// </summary>
    /// <remarks>
    /// <para><b>Enumerates declarations, not the store.</b> The store is process-wide and holds
    /// every mounted ToolKit's keys; walking it would leak other ToolKits' values into a
    /// <c>welcome</c> message. Going through the declared table means the scope is the ToolKit's
    /// own, and an undeclared-but-present value is invisible here by construction rather than by
    /// filtering.</para>
    ///
    /// <para>Values that were never written are omitted rather than reported as JSON null — the
    /// difference between "no value yet" and "a null value" is one the client has to be able to
    /// see, and it can only see it if the two shapes differ.</para>
    /// </remarks>
    internal IReadOnlyDictionary<string, System.Text.Json.JsonElement> LocalValues(string toolkitId)
    {
        if (!_mounted.TryGetValue(toolkitId, out var mounted))
            return new Dictionary<string, System.Text.Json.JsonElement>(StringComparer.Ordinal);

        var values = new Dictionary<string, System.Text.Json.JsonElement>(StringComparer.Ordinal);
        foreach (var local in mounted.Keys.Names)
        {
            if (_dataStore.TryGet(mounted.Keys.FullKey(local), out var value))
                values[local] = value;
        }

        return values;
    }

    /// <summary>
    /// Removes one declared key's value. Returns whether anything was removed.
    /// </summary>
    /// <remarks>
    /// Refuses names the ToolKit does not declare: the View sends local names, and a name it made
    /// up must not be able to delete a key another ToolKit owns through a crafted prefix.
    /// </remarks>
    internal bool RemoveLocal(string toolkitId, string localName)
    {
        if (!_mounted.TryGetValue(toolkitId, out var mounted))
            return false;

        return mounted.Keys.IsDeclared(localName) && _dataStore.Remove(mounted.Keys.FullKey(localName));
    }

    /// <summary>
    /// Removes every declared value of one region. Returns how many were removed.
    /// </summary>
    /// <remarks>
    /// Walks the declared names rather than clearing a storage prefix — same reason as
    /// <c>ToolkitClearRegion</c>: the store is shared, and a prefix sweep is the one write that can
    /// reach past this ToolKit's declarations.
    /// </remarks>
    internal int ClearRegionOf(string toolkitId, string region)
    {
        if (!_mounted.TryGetValue(toolkitId, out var mounted) || string.IsNullOrWhiteSpace(region))
            return 0;

        var full = new List<string>();
        foreach (var local in mounted.Keys.Names)
        {
            if (!mounted.Keys.TryResolve(local, out var declaration))
                continue;
            if (!string.Equals(declaration.Region, region, StringComparison.Ordinal))
                continue;
            full.Add(mounted.Keys.FullKey(local));
        }

        // One notification for the whole region, not one per key: clearing a region is a single
        // action a person took, and a client that watched per-key deltas would see the region half
        // gone in the middle of it.
        return _dataStore.RemoveMany(full);
    }

    /// <summary>
    /// Removes every declared value of a ToolKit. Returns how many were removed.
    /// </summary>
    internal int ClearAllOf(string toolkitId)
    {
        if (!_mounted.TryGetValue(toolkitId, out var mounted))
            return 0;

        var full = new List<string>(mounted.Keys.Names.Count);
        foreach (var local in mounted.Keys.Names)
            full.Add(mounted.Keys.FullKey(local));

        // Deliberately not `DataStore.Clear()`: that empties the process-wide store, taking every
        // other mounted ToolKit's keys with it. This ToolKit's declarations are the whole of what
        // "clear this card" means, and `RemoveMany` says that as one notification.
        return _dataStore.RemoveMany(full);
    }

    /// <summary>
    /// The trigger ids a View may fire, i.e. those that start a flow.
    /// </summary>
    /// <remarks>
    /// Scheduler-driven completion triggers are excluded: they fire because another workflow
    /// finished, so a client asking for one would be asking to start a flow with no predecessor.
    /// Spawn already refuses them; this keeps the refusal from being something the client has to
    /// discover by trying.
    /// </remarks>
    internal IReadOnlyList<string> SpawnableTriggerIds(string toolkitId)
        => _mounted.TryGetValue(toolkitId, out var mounted)
            ? mounted.Compiled.Triggers.Where(t => t.Spawns).Select(t => t.Id).OrderBy(t => t, StringComparer.Ordinal).ToList()
            : [];

    /// <summary>
    /// Routes an external event to the owning instance's <see cref="TriggerType.UIEvent"/> chain
    /// (intra — never spawns a new instance).
    /// </summary>
    /// <summary>Routes an external event to the UIEvent triggers of the named ToolKit.</summary>
    /// <param name="toolkitId">The ToolKit whose triggers should be matched.</param>
    /// <param name="eventName">The event name to match against <see cref="TriggerConfig.Event"/>.</param>
    /// <param name="value">The event payload, surfaced to bindings as <c>$payload.value</c>.</param>
    /// <returns>The ids of the flows started, in trigger order. Empty when nothing matched.</returns>
    /// <remarks>
    /// <para>This used to be <c>RaiseControlEvent</c> and took a <c>controlId</c>, because the only
    /// thing that could raise it was a panel control. A panel is no longer a ToolKit concept
    /// (Q64 / ADR-0013 D4), but the <b>capability</b> it used — "an outside event wakes a flow" —
    /// belongs to the trigger model, not to the panel.</para>
    ///
    /// <para><b>Addressed by ToolKit, not by instance.</b> The old signature took an instance id and
    /// used it as the run's namespace and initiator. Q83 made "one Toolkit, one instance" true, so
    /// the instance id added nothing; the namespace is gone entirely (Q48: a flow no longer has a
    /// data namespace), and a View-sourced event has no device identity to attribute (Q26 removed
    /// authentication), so the initiator is <see cref="Initiator.Unknown"/>. Passing an identity
    /// borrowed from some instance would record a fact the caller never asserted.</para>
    ///
    /// <para><b>Returns the started flow ids</b> instead of nothing. Silence was ambiguous: a
    /// caller could not tell "no trigger matched" from "the event never arrived". An empty list is
    /// a valid answer — the command succeeded and had no effect.</para>
    /// </remarks>
    public IReadOnlyList<string> RaiseEvent(
        string toolkitId,
        string eventName,
        object? value = null,
        Initiator? initiator = null)
    {
        ThrowIfDisposed();

        if (!_mounted.TryGetValue(toolkitId, out var mounted))
            return [];

        // A disabled toolkit refuses events for the same reason it refuses spawns (ADR-0005 D2):
        // "disabled" has to mean the toolkit cannot be made to run work, and an outside event is one
        // of the two ways that happens. Without this the View could still drive a disabled card.
        if (mounted.State == LifecycleState.Disabled)
        {
            Log.Debug("[ToolkitInstanceManager] Event '{Event}' of {Toolkit} refused: toolkit.not-enabled",
                eventName, toolkitId);
            return [];
        }

        // The event's name does NOT go into the packet (design Q89: flow-level facts travel as
        // reserved constants, node-level facts travel in the packet). Putting it there meant a
        // client could collide with a workflow's `const event` through the packet flattening.
        //
        // The value's shape is deliberately flattened toward what D2 will project: an object is
        // spread as the packet itself, a scalar is wrapped under `value`, and no value gives an
        // empty packet.
        //
        // "is an object" is decided on the VALUE, not on its static type. Testing only for
        // JsonElement would mean a caller passing an anonymous object — which serializes to a JSON
        // object just the same — silently got the scalar wrapping instead. The distinction that
        // matters is what the packet will look like, so the check runs after normalization.
        var payload = value switch
        {
            null => JsonSerializer.SerializeToElement(new { }),
            JsonElement element => FlattenOrWrap(element),
            _ => FlattenOrWrap(TriggerSourceBase.NormalizePayload(value)),
        };

        var matching = mounted.UiTriggersFor(eventName);
        if (matching.Count == 0)
            return [];

        var started = new List<string>(matching.Count);
        foreach (var trigger in matching)
        {
            // The budget check and the start are one atomic step. They used to be two: the check
            // ran under the gate and the StartRun ran after it had been released, so two concurrent
            // events could both pass a check that only allowed one more flow.
            //
            // The payload is projected per trigger, not shared: two triggers matched by the same
            // event name may declare different fields, and each workflow may only see its own.
            lock (_spawnGate)
            {
                if (!HasFlowBudget(toolkitId, trigger.Id))
                    break;

                var run = mounted.Scheduler.StartRun(
                    trigger.Id, Project(payload, trigger.FieldNames), initiator ?? Initiator.Unknown,
                    null, AttachRunEvents);
                if (run is not null)
                    started.Add(run.RunId);
            }
        }

        return started;
    }

    /// <summary>
    /// Keeps only the packet properties the trigger declared, and drops the rest.
    /// </summary>
    /// <remarks>
    /// <para>
    /// This is design Q91/Q92's projection, and it is what makes an event's payload safe. Before
    /// it, the trigger path flattened every top-level scalar into a workflow constant — so a client
    /// that sent a property named <c>barcode</c> could overwrite a workflow's own
    /// <c>const barcode</c>. The completion-edge path already had this protection (Q70); the
    /// trigger path was the hole it came back through.
    /// </para>
    /// <para>
    /// An undeclared property is <b>dropped silently, not reported</b>. A client sending an extra
    /// field is not making a mistake — a card may serve several triggers with different field sets,
    /// and the same form is uploaded to whichever one fired. Only the declaration says what the
    /// workflow will see.
    /// </para>
    /// <para>
    /// A declared field the client did not send is also not an error: the workflow's own logic
    /// decides whether an absent value is acceptable, and <c>FlowIn</c> already gives it a default.
    /// </para>
    /// </remarks>
    private static JsonElement Project(JsonElement payload, IReadOnlySet<string> declared)
    {
        if (payload.ValueKind != JsonValueKind.Object)
            return payload;

        // No declaration means nothing is projected. This is the deliberate reading of "a trigger
        // that says nothing about its fields receives nothing", not an accident of the loop: an
        // empty set and an absent list both mean the author declared no interface.
        if (declared.Count == 0)
            return JsonSerializer.SerializeToElement(new { });

        var projected = new System.Text.Json.Nodes.JsonObject();

        foreach (var property in payload.EnumerateObject())
            if (declared.Contains(property.Name))
                projected[property.Name] = System.Text.Json.Nodes.JsonNode.Parse(property.Value.GetRawText());

        return JsonSerializer.SerializeToElement(projected);
    }

    /// <summary>
    /// Turns an event value into the packet its handlers will see: an object is spread, anything
    /// else is wrapped under <c>value</c>.
    /// </summary>
    /// <remarks>
    /// A packet has to be a JSON object — a bare scalar is not one, so it cannot be the packet
    /// itself. That is why the scalar case wraps rather than replacing. The check is on the
    /// normalized shape, so a caller handing over an anonymous object gets the same treatment as
    /// one handing over an equivalent <see cref="JsonElement"/>.
    /// </remarks>
    private static JsonElement FlattenOrWrap(JsonElement normalized)
        => normalized.ValueKind == JsonValueKind.Object
            ? normalized
            : JsonSerializer.SerializeToElement(new { value = normalized });

    /// <summary>
    /// Whether starting one more flow fits under the machine-wide concurrency cap. Callers
    /// must hold <see cref="_spawnGate"/>: the count and the follow-up <c>StartRun</c> have to
    /// be atomic, or two threads can both read "one slot left" and both take it.
    /// </summary>
    /// <remarks>
    /// <para><b>Why the count is <c>ActiveInstanceCount</c> and not a local tally.</b> That
    /// property is <c>RunScheduler._runs.Count</c>, and the scheduler adds on start and removes
    /// on completion — so it is the flow count by construction. Summing
    /// <c>ToolkitInstance.ActiveRuns</c> would work too but would leave <c>RaiseEvent</c>
    /// uncapped, because it starts runs without creating an instance.</para>
    ///
    /// <para><b>Why both entry points call this.</b> Before Q83 the cap was checked only in
    /// <c>Spawn</c>; an external event starting UIEvent chains walked straight past it, so
    /// "one spawn + N event chains" could exceed the cap without bound. One check, two callers,
    /// no path around it.</para>
    /// </remarks>
    private bool HasFlowBudget(string toolkitId, string triggerId)
    {
        var max = _options.MaxConcurrentFlows;
        if (max <= 0)
            return true;

        // One atomic read instead of a sum over the mount table. Both this and RunScheduler's own
        // count answer "how busy is the machine"; this one is the admission view and is maintained
        // by the manager's own start/completion pair.
        var active = Volatile.Read(ref _activeFlows);
        if (active < max)
            return true;

        Log.Warning(
            "[ToolkitInstanceManager] Trigger {Trigger} of {Toolkit} rejected: concurrency-limit ({Active}/{Max})",
            triggerId, toolkitId, active, max);
        Raise(new TriggerRejectedEvent(NewId(), toolkitId, Now(), triggerId,
            "concurrency-limit"));
        return false;
    }

    private void Raise(ToolkitEvent e) => ToolkitEvent?.Invoke(this, e);

    private string NewId() => _ids.NewFlowId();

    private DateTimeOffset Now() => _clock.UtcNow;

    private void ThrowIfDisposed()
    {
        if (_disposed)
            throw new ObjectDisposedException(nameof(ToolkitInstanceManager));
    }

    /// <inheritdoc/>
    public void Dispose()
    {
        if (_disposed)
            return;
        _disposed = true;
        foreach (var id in _mounted.Keys.ToList())
            Unmount(id);

        // Unmount already ended each Toolkit's flows, so this only catches instances whose
        // Toolkit never mounted. Inlined rather than a public EndAll(): ADR-0015 D5.2 removed that
        // member because nothing outside Dispose used it, and "stop everything" belongs to the
        // lifecycle (Disable / Unmount), not to a separate switch.
        foreach (var id in _instances.Keys.ToList())
            EndInstance(id, InstanceEndReason.Shutdown);
    }

    /// <summary>
    /// A mounted ToolKit: its compiler output, scheduler, and started Spawn sources.
    /// </summary>
    /// <remarks>
    /// <b>No <c>Toolkit</c> here.</b> ADR-0002 D1 says the runtime takes a
    /// <see cref="CompiledToolkit"/> and never the config again. This type used to keep the
    /// config alongside the compiled output, which made the ADR true of <c>RunScheduler</c> and
    /// false of everything around it — the manager went on reading the config for triggers,
    /// and the key declarations straight from the document it was told not to touch.
    /// </remarks>
    private sealed class MountedToolkit : IDisposable
    {
        public MountedToolkit(CompiledToolkit compiled, RunScheduler scheduler)
        {
            Compiled = compiled;
            Scheduler = scheduler;

            // F7: index triggers by id so per-instance surface resolution and Spawn lookup are
            // O(1) instead of an O(T) linear scan per snapshot. The compiler guarantees trigger
            // Ids are unique (it reports duplicates as diagnostics), so the dictionary is
            // well-defined without a fallback.
            TriggerById = new Dictionary<string, CompiledTrigger>(StringComparer.Ordinal);
            foreach (var trigger in compiled.Triggers)
                TriggerById[trigger.Id] = trigger;

            // Events are matched far more often than triggers are looked up by id: every View
            // `command{event}` walks this index. Built once here, keyed case-insensitively — the
            // match rule was always OrdinalIgnoreCase ("Submit" from a client, "submit" declared),
            // so the comparison happens at build time instead of once per received event.
            _uiByEvent = new Dictionary<string, List<CompiledUiEventTrigger>>(StringComparer.OrdinalIgnoreCase);
            foreach (var trigger in compiled.Triggers.OfType<CompiledUiEventTrigger>())
            {
                if (trigger.Event is null)
                    continue;
                if (!_uiByEvent.TryGetValue(trigger.Event, out var list))
                    _uiByEvent[trigger.Event] = list = [];
                list.Add(trigger);
            }
        }

        private readonly Dictionary<string, List<CompiledUiEventTrigger>> _uiByEvent;

        /// <summary>
        /// The UIEvent triggers an event name matches, in declaration order.
        /// </summary>
        /// <remarks>
        /// An empty list (never null) for an unmatched name: "the event arrived and nothing wanted
        /// it" is a valid, successful outcome and must not be distinguishable from an error.
        /// </remarks>
        public IReadOnlyList<CompiledUiEventTrigger> UiTriggersFor(string eventName)
            => !string.IsNullOrEmpty(eventName) && _uiByEvent.TryGetValue(eventName, out var list)
                ? list
                : [];

        public CompiledToolkit Compiled { get; }
        public RunScheduler Scheduler { get; }

        /// <summary>
        /// Whether this toolkit's triggers are live. Starts <see cref="LifecycleState.Enabled"/>
        /// because mounting is what enables it today; <see cref="ToolkitInstanceManager.Disable"/>
        /// flips it without forgetting the toolkit, which is what keeps data retention possible.
        /// </summary>
        public LifecycleState State { get; set; } = LifecycleState.Enabled;

        /// <summary>Stops every Spawn source and forgets them, so they cannot fire again.</summary>
        /// <remarks>
        /// Disposing the sources rather than merely stopping them matters: a source that is stopped
        /// but still subscribed to an external event can be resurrected by the next
        /// <see cref="ToolkitInstanceManager.Enable"/>, and then the same trigger fires twice.
        /// </remarks>
        public void StopSources()
        {
            foreach (var source in Sources)
                source.Stop();
            Sources.Clear();
        }

        /// <summary>
        /// The toolkit's declared key table, resolved against its id (ADR-0004 D2/D3). Workflows
        /// write local names; this is what turns them into full keys, and what rejects a write to a
        /// key the user owns.
        /// </summary>
        /// <remarks>Comes from the compiler, not rebuilt here — see <see cref="CompiledToolkit.Keys"/>.</remarks>
        public KeyTable Keys => Compiled.Keys;

        public Dictionary<string, CompiledTrigger> TriggerById { get; }
        public List<ITriggerSource> Sources { get; } = [];

        public void Dispose()
        {
            StopSources();
            Scheduler.Dispose();
        }
    }
}

/// <summary>
/// One mounted ToolKit as an observer sees it: identity, display metadata, lifecycle.
/// </summary>
/// <remarks>
/// A projection rather than the live mount entry: a caller (the View protocol) gets the three facts
/// it can show, and cannot reach the scheduler or the key table through this shape. Declared beside
/// the manager rather than nested inside it so a consumer can name it without writing
/// <c>ToolkitInstanceManager.MountedToolkitSummary</c> at every call site.
/// </remarks>
internal readonly record struct MountedToolkitSummary(string Id, ToolkitMeta Meta, LifecycleState State);