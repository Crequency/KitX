namespace KitX.WorkflowV6.Backend.RoslynBackend;

using System.Reflection;
using KitX.WorkflowV6.Backend.Runtime;
using Serilog;

// ─────────────────────────────────────────────────────────────────────────────
// CompiledScriptEntry — wraps a compiled assembly with its collectible
// AssemblyLoadContext, the pre-compiled instance factory, and a lease count.
//
// Two things this class exists to get right:
//   • Instance creation must not cost reflection per run. The factory delegate is built
//     once (ScriptCompiler.CompileFactory) so each execution is a direct `new G()`.
//   • Eviction must not unload an assembly that a run is still executing. Entries are
//     leased for the duration of a run; Retire() marks the entry dead and the unload
//     happens when the last lease is returned (or immediately, if there is none).
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// Wraps a compiled assembly with its collectible ALC for cache management and unloading.
/// </summary>
internal sealed class CompiledScriptEntry
{
    private readonly object _gate = new();
    private readonly CollectibleAssemblyLoadContext _alc;
    private int _leases;
    private bool _retired;
    private bool _unloaded;

    public Assembly Assembly { get; }

    /// <summary>Creates a fresh instance of the generated G (no reflection per run).</summary>
    public Func<ExecutionGlobals> Factory { get; }

    public CompiledScriptEntry(Assembly assembly, CollectibleAssemblyLoadContext alc, Func<ExecutionGlobals> factory)
    {
        Assembly = assembly;
        _alc = alc;
        Factory = factory;
    }

    /// <summary>
    /// Takes a lease on the entry. While at least one lease is outstanding the load
    /// context is not unloaded, even if the cache evicts the entry.
    /// </summary>
    public IDisposable AcquireLease()
    {
        lock (_gate)
        {
            _leases++;
        }
        return new Lease(this);
    }

    /// <summary>
    /// Marks the entry as evicted. Unloads now when nothing is running, otherwise the last
    /// lease return unloads it.
    /// </summary>
    public void Retire()
    {
        lock (_gate)
        {
            _retired = true;
            TryUnloadLocked();
        }
    }

    /// <summary>Retires and drops the lease count — used by ClearCache/shutdown.</summary>
    public void Unload() => Retire();

    private void Release()
    {
        lock (_gate)
        {
            if (_leases > 0) _leases--;
            TryUnloadLocked();
        }
    }

    private void TryUnloadLocked()
    {
        if (!_retired || _unloaded || _leases > 0) return;
        _unloaded = true;
        try
        {
            _alc.Unload();
        }
        catch (Exception ex)
        {
            Log.Debug(ex, "[CompiledScriptEntry] Error unloading assembly context");
        }
    }

    private sealed class Lease(CompiledScriptEntry entry) : IDisposable
    {
        private int _disposed;

        public void Dispose()
        {
            if (Interlocked.Exchange(ref _disposed, 1) != 0) return;
            entry.Release();
        }
    }
}