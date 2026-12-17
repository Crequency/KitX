namespace KitX.WorkflowV6.Services;

using System.Collections.Generic;
using System.Threading;
using System.Threading.Tasks;
using KitX.WorkflowV6.Backend;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Lowering;

// ─────────────────────────────────────────────────────────────────────────────
// WorkflowRunner — the single shared workflow execution path.
//
// The in-editor Run/DebugRun (WorkflowEditorViewModelV6) previously applied
// constant overrides and then executed the IR through the backend itself. This
// class owns that shared sequence — ApplyConstantOverrides +
// IExecutionBackend.ExecuteAsync — so the execution semantics are defined exactly
// once. (The run-by-id path that also used it, WorkflowSessionManager, was retired
// in the B5+B6+B7 cleanup.)
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// Executes workflow IRs with constant overrides applied, through the default
/// execution backend.
/// </summary>
public sealed class WorkflowRunner : IWorkflowRunner
{
    private readonly IExecutionBackend _backend;

    public WorkflowRunner(IExecutionBackend backend)
    {
        _backend = backend ?? throw new System.ArgumentNullException(nameof(backend));
    }

    /// <summary>
    /// Executes an IR with constant overrides applied, through the default backend.
    /// </summary>
    /// <param name="ir">The workflow IR to execute (not modified in place).</param>
    /// <param name="lowering">Optional lowering-time artefacts for the backend.</param>
    /// <param name="constantOverrides">User constant/global overrides (varName → text).</param>
    /// <param name="ct">Cancellation token for the execution.</param>
    /// <param name="debugger">Optional debug controller attached to the execution.</param>
    public Task<BlockScriptExecutionResult> ExecuteAsync(
        Workflow ir,
        LoweringResult? lowering,
        IReadOnlyDictionary<string, string?>? constantOverrides,
        CancellationToken ct,
        IBlueprintDebugController? debugger = null)
    {
        ArgumentNullException.ThrowIfNull(ir);

        // Overrides are NOT rewritten into the IR any more. Rewriting InitialValueExpression
        // changed the compile hash, so every distinct payload (a trigger's $payload, a
        // per-run constant) forced a fresh Roslyn compile of the whole workflow — 50–300 ms
        // for work that is a field assignment at run time. The values now travel with the
        // run context and the backend applies them to the generated instance after the
        // cached compilation is instantiated.
        //
        // WorkflowOverrides.ApplyConstantOverrides stays public and unchanged for callers
        // that genuinely want a different IR (e.g. the Dashboard editor previewing the
        // overridden constants, or a test asserting the rewritten value).

        // The ToolKit execution context (if any) is carried in the constant overrides;
        // extract it and hand it to the backend so it can inject the ExecutionGlobals
        // properties for the host-side ToolKit builtins.
        // All fields are null when running outside a mounted ToolKit.
        string? toolkitId = null;
        if (constantOverrides is not null)
        {
            if (constantOverrides.TryGetValue(ToolKitConstants.ToolkitId, out var id))
                toolkitId = id;
        }
        var toolkit = new Backend.HostRunContext(toolkitId, constantOverrides);

        return _backend.ExecuteAsync(ir, lowering, ct, debugger, toolkit);
    }
}
