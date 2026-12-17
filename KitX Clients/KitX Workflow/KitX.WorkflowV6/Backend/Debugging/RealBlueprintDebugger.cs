namespace KitX.WorkflowV6.Backend.Debugging;

using System;
using System.Collections.Generic;
using System.Threading;
using System.Threading.Tasks;
using KitX.Core.Contract.Workflow;
using Serilog;

// ─────────────────────────────────────────────────────────────────────────────
// RealBlueprintDebugger — replaces the WorkflowStubs.cs BlueprintDebugger stub.
// Implements IBlueprintDebugController for the new IR library's RoslynExecutionBackend.
//
// The generated workflow code calls G.Debugger.CheckpointAsync(statementId, blockName, ct)
// between every statement. This controller:
//   • Fires NodeExecuting/NodeExecuted events for UI highlight
//   • Pauses (await) at the first checkpoint, after every Step, on breakpoints,
//     and on manual Pause
//   • Resumes on Continue() (free run until the next breakpoint) or StepNext()
//     (exactly one statement, then pause again)
//   • Forwards the execution cancellation token so Stop works even while paused
// (Dashboard-Frontend-Refactor-Handoff.md §F1.5)
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// A real IBlueprintDebugController that bridges the IR execution backend's
/// checkpoint calls to the Dashboard's debug UI (node highlight, step, breakpoints).
/// </summary>
public sealed class RealBlueprintDebugger : IBlueprintDebugController, IDisposable
{
    private readonly SemaphoreSlim _stepSignal = new(0, 1);

    /// <summary>
    /// Guards <see cref="_breakpoints"/> and the resume permit. The debugger is driven from
    /// two threads by design — the UI thread calls Step/Continue/Pause while the workflow
    /// thread sits in a checkpoint — so a plain HashSet was a data race.
    /// </summary>
    private readonly object _gate = new();

    private readonly HashSet<string> _breakpoints = new(StringComparer.Ordinal);

    /// <summary>1 when a resume permit is sitting in <see cref="_stepSignal"/>.</summary>
    private int _resumeArmed;

    /// <summary>
    /// Whether the NEXT checkpoint should pause. Armed on start (StepByStep speed) and
    /// after each Step; disarmed by Continue (free run). Breakpoint hits pause
    /// independently of this flag.
    /// </summary>
    private volatile bool _breakOnCheckpoint;

    /// <summary>UI-visible paused state. True while the checkpoint wait is active.</summary>
    private volatile bool _paused;

    private int _disposed;

    // ── Events (consumed by BlueprintEditorViewModel for UI updates) ──

    public event Action<string>? NodeExecuting;
    public event Action<string>? NodeExecuted;
    public event Action<string>? BlockEntered;
    public event Action<string, object?>? VariableChanged;
    public event Action? ExecutionPaused;
    public event Action? ExecutionResumed;

    // ── Properties ──

    public ExecutionSpeed Speed { get; private set; } = ExecutionSpeed.StepByStep;
    public bool IsPaused => _paused;
    public IReadOnlyDictionary<string, object?> CurrentVariableSnapshot { get; private set; }
        = new Dictionary<string, object?>();

    // ── Breakpoints ──

    public void SetBreakpoint(string nodeId)
    {
        lock (_gate) _breakpoints.Add(nodeId);
    }

    public void RemoveBreakpoint(string nodeId)
    {
        lock (_gate) _breakpoints.Remove(nodeId);
    }

    public void ClearBreakpoints()
    {
        lock (_gate) _breakpoints.Clear();
    }

    public bool HasBreakpoint(string nodeId)
    {
        lock (_gate) return _breakpoints.Contains(nodeId);
    }

    // ── Flow control ──

    public void Pause()
    {
        // Takes effect at the next checkpoint — execution can't be interrupted mid-statement.
        _paused = true;
        ExecutionPaused?.Invoke();
    }

    public void StepNext()
    {
        // Re-arm step-pausing (a Continue may have disarmed it — e.g. breakpoint-hit
        // pauses followed by Step must still pause at the NEXT checkpoint) and release
        // the waiting checkpoint: exactly one statement executes per step.
        _breakOnCheckpoint = true;
        ReleaseResume();
    }

    public void Continue()
    {
        // Disarm step-pausing, clear any pending manual pause, and release the waiting
        // checkpoint: free run until the next breakpoint or a manual Pause.
        _breakOnCheckpoint = false;
        _paused = false;
        ReleaseResume();
    }

    /// <summary>
    /// Grants one resume permit. Idempotent: the semaphore has a capacity of one, so a
    /// second Step/Continue before the workflow consumed the first threw
    /// <see cref="SemaphoreFullException"/> out of the UI event handler. A double-click is
    /// not an error — it is the same request twice.
    /// </summary>
    private void ReleaseResume()
    {
        lock (_gate)
        {
            if (_resumeArmed == 1) return;
            _resumeArmed = 1;
            _stepSignal.Release();
        }
    }

    public void SetSpeed(ExecutionSpeed speed)
    {
        Speed = speed;
        _breakOnCheckpoint = speed == ExecutionSpeed.StepByStep;
    }

    // ── Variable snapshot ──

    public void UpdateVariableSnapshot(Dictionary<string, object?> variables)
    {
        CurrentVariableSnapshot = variables;
        foreach (var (name, value) in variables)
            VariableChanged?.Invoke(name, value);
    }

    // ── Wire / PubVar value change notification ──
    //
    // Generated code calls this for every PubVar write (name = var name) and
    // every wire-value flow (name = "w:{nodeId}" or "w:{nodeId}:{pinName}").
    // Routed through the existing VariableChanged event so the frontend can
    // attach a single handler and dispatch by name prefix (w: → wire tooltip,
    // otherwise → variable panel update). See IBlueprintDebugController docs.

    public void NotifyValueChanged(string name, object? value)
        => VariableChanged?.Invoke(name, value);

    // ── Checkpoint (called by the generated workflow code between statements) ──

    public async Task CheckpointAsync(string statementId, string? blockName, CancellationToken cancellationToken)
    {
        // Fire NodeExecuting for UI highlight.
        NodeExecuting?.Invoke(statementId);

        if (blockName is { Length: > 0 })
            BlockEntered?.Invoke(blockName);

        // Pause when: step-through is armed (start / after each Step), a breakpoint is
        // hit, or a manual Pause was requested. The token is the backend's execution
        // token (wired through ExecutionGlobals.DebugToken) so Stop cancels the wait.
        bool shouldPause = _breakOnCheckpoint || HasBreakpoint(statementId) || _paused;

        if (shouldPause)
        {
            // Pause() already announced the pause; announcing it again here produced two
            // ExecutionPaused for one stop, and the UI's pause overlay toggled twice.
            var alreadyAnnounced = _paused;
            _paused = true;
            if (!alreadyAnnounced)
                ExecutionPaused?.Invoke();

            await _stepSignal.WaitAsync(cancellationToken).ConfigureAwait(false);
            lock (_gate) _resumeArmed = 0;

            _paused = false;
            ExecutionResumed?.Invoke();
        }

        // Fire NodeExecuted after the pause (or immediately if no pause).
        NodeExecuted?.Invoke(statementId);
    }

    /// <summary>Releases the resume semaphore. Host shutdown calls this.</summary>
    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0) return;
        _stepSignal.Dispose();
    }
}
