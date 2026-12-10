namespace KitX.WorkflowV6.Backend;

using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Lowering;

// ─────────────────────────────────────────────────────────────────────────────
// IExecutionBackend — pluggable execution backend (v6).
//
// Ported contract from archived v5.1 KitX.WorkflowIR.Backend.IExecutionBackend: execution
// is hidden behind a pluggable interface so a future interpreter, WASM backend, or
// remote runner can slot in without touching the IR / Lens layers.
//
// The v6 default backend (StructuredRoslynBackend) compiles the structured IR to
// *structured* C# (if/foreach/while/break), as opposed to v5's while-switch
// trampoline (see discussion notes §5.3). Without the trampoline there is no
// global G.NextBlock cursor; resumability is rebuilt around checkpoint hooks
// (discussion notes §5.5).
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// A pluggable workflow execution backend. The default implementation is
/// <see cref="RoslynBackend.StructuredRoslynBackend"/>, which compiles the
/// structured IR to structured C# via Roslyn.
/// </summary>
public interface IExecutionBackend
{
    /// <summary>Backend identifier (e.g. "StructuredRoslyn").</summary>
    string Name { get; }

    /// <summary>
    /// Executes the structured IR. The optional <paramref name="lowering"/> carries
    /// lowering-time allocations / type inference that the backend reuses. The optional
    /// <paramref name="hostContext"/> carries the host-injected run context (instance id,
    /// DataStore output namespace, raw trigger-binding overrides), which is stored on
    /// <c>ExecutionGlobals.RunContext</c> for host globals subclasses to read; null when the
    /// workflow runs outside a host that supplies one.
    /// </summary>
    Task<BlockScriptExecutionResult> ExecuteAsync(
        Workflow ir,
        LoweringResult? lowering,
        CancellationToken ct,
        HostRunContext? hostContext = null);

    /// <summary>
    /// Executes the structured IR with a debug controller attached. When
    /// <paramref name="debugger"/> is null, behaves identically to the 3-arg overload.
    /// Mirrors v5 IBlueprintDebugController integration (discussion notes §5.5).
    /// </summary>
    Task<BlockScriptExecutionResult> ExecuteAsync(
        Workflow ir,
        LoweringResult? lowering,
        CancellationToken ct,
        IBlueprintDebugController? debugger,
        HostRunContext? hostContext = null);

    /// <summary>
    /// Executes the structured IR with per-run constant/global overrides.
    /// </summary>
    /// <remarks>
    /// Convenience overload for callers that hold the overrides themselves rather than a
    /// <see cref="HostRunContext"/>: the overrides are carried to the backend as the run
    /// context's <see cref="HostRunContext.RawOverrides"/> and applied to the generated
    /// instance's fields. A default implementation keeps host backends that only implement
    /// the two original overloads source-compatible.
    /// </remarks>
    Task<BlockScriptExecutionResult> ExecuteAsync(
        Workflow ir,
        LoweringResult? lowering,
        IReadOnlyDictionary<string, string?>? constantOverrides,
        CancellationToken ct,
        IBlueprintDebugController? debugger = null)
        => ExecuteAsync(ir, lowering, ct, debugger, new HostRunContext(null, constantOverrides));
}
