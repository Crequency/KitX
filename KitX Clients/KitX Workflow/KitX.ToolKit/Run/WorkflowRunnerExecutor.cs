using System.Text.Json;
using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Serialization;
using KitX.WorkflowV6.Services;
using Serilog;

namespace KitX.ToolKit.Run;

/// <summary>
/// The real <see cref="IWorkflowExecutor"/>: reads the resolved <c>.kcs</c>, deserializes
/// the v6 IR, applies constant overrides and executes through the shared
/// <see cref="WorkflowRunner"/>. Each Bench trigger path gets its own
/// <see cref="CancellationTokenSource"/>, enabling the multi-instance concurrency the Bench
/// requires (RFC §4.5) without modifying v6.
/// </summary>
internal sealed class WorkflowRunnerExecutor : IWorkflowExecutor
{
    private readonly WorkflowRunner _runner;

    public WorkflowRunnerExecutor(WorkflowRunner runner)
    {
        _runner = runner ?? throw new ArgumentNullException(nameof(runner));
    }

    /// <inheritdoc/>
    public async Task<WorkflowExecutionResult> ExecuteAsync(
        string workflowId,
        string filePath,
        IReadOnlyDictionary<string, string?>? overrides,
        CancellationToken ct)
    {
        ArgumentNullException.ThrowIfNull(workflowId);

        try
        {
            // One metadata call and a dictionary hit in the common case. Reading and deserializing
            // the .kcs per node execution was the hot path's largest avoidable cost — the file has
            // not changed since mount, and the compiler has already parsed it once.
            var ir = await WorkflowIrCache.GetAsync(filePath).ConfigureAwait(false);
            if (ir is null)
                return new WorkflowExecutionResult(
                    workflowId, false, $"Workflow '{workflowId}' not found", null,
                    "flow.workflow.not-found");

            var result = await _runner.ExecuteAsync(ir, null, overrides, ct);
            Log.Information("[WorkflowRunnerExecutor] Workflow {Id} finished: succeeded={Succeeded} error={Error}",
                workflowId, result.IsSuccess, result.ErrorMessage);
            return new WorkflowExecutionResult(
                workflowId,
                result.IsSuccess,
                result.ErrorMessage,
                AsPayload(result.ReturnValue),
                // A body that reports failure without throwing is still a body failure; only the
                // executor's own pre-body problems get the not-found / unreadable codes above.
                result.IsSuccess ? null : "flow.workflow.failed");
        }
        catch (OperationCanceledException)
        {
            // Rethrown, not turned into a failed result (ADR-0009 acceptance #2).
            //
            // This used to return `WorkflowExecutionResult(false, "Cancelled", null)`. With no
            // Cancelled member on that record, the scheduler read `IsSuccess == false` and settled
            // the node as *failed* — so a flow the user stopped ended as RunOutcome.Failed, and its
            // diagnostic said a workflow had failed when nothing had. The scheduler already has the
            // arm that reads cancellation from the exception; the only honest thing this layer can
            // do is let that arm run.
            Log.Information("[WorkflowRunnerExecutor] Workflow {Id} cancelled", workflowId);
            throw;
        }
        catch (Exception ex)
        {
            Log.Error(ex, "[WorkflowRunnerExecutor] Workflow {Id} failed", workflowId);
            return new WorkflowExecutionResult(
                workflowId, false, ex.Message, null, "flow.workflow.threw");
        }
    }

    /// <summary>
    /// Reads what the body published through <c>FlowOut</c> out of the execution result.
    /// </summary>
    /// <remarks>
    /// The value is whatever the host globals subclass handed back — a <see cref="JsonElement"/>
    /// for ToolKit. A host that publishes nothing returns null, and a packet with no published
    /// properties is the correct reading of that: the node simply forwards what it received.
    /// </remarks>
    private static JsonElement? AsPayload(object? returnValue) => returnValue switch
    {
        null => null,
        JsonElement element when element.ValueKind is JsonValueKind.Object => element,
        _ => null,
    };
}
