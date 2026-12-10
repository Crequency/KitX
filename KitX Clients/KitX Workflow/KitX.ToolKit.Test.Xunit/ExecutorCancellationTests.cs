using KitX.ToolKit.Run;
using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Backend;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Lowering;
using KitX.WorkflowV6.Services;
using Xunit;

namespace KitX.ToolKit.Test.Xunit;

/// <summary>
/// Cancellation must leave the executor as an exception, not as a failed result.
/// </summary>
/// <remarks>
/// <para><b>The defect.</b> <c>WorkflowRunnerExecutor</c> caught <see cref="OperationCanceledException"/>
/// and returned <c>WorkflowExecutionResult(false, "Cancelled", null)</c>. The result record has no
/// "cancelled" member, so the scheduler read <c>IsSuccess == false</c> and settled the node as
/// <i>failed</i> — a flow the user stopped ended as <c>RunOutcome.Failed</c>, with a diagnostic saying a
/// workflow had failed when nothing had.</para>
/// <para><b>Why the test drives the executor directly.</b> The scheduler's own arm
/// (<c>catch (OperationCanceledException)</c> → cancelled) is covered elsewhere; what was wrong here is
/// that the executor never let that arm run. So the observable is the exception escaping
/// <c>ExecuteAsync</c>, and the cheapest honest way to produce it is a backend that throws it.</para>
/// </remarks>
[Trait("Category", "Unit")]
public class ExecutorCancellationTests
{
    /// <summary>
    /// A backend that cancels the way a real one does — by throwing <see cref="OperationCanceledException"/>.
    /// </summary>
    /// <remarks>
    /// The two overloads exist because the interface has them; both throw, and the unused one is
    /// forwarded rather than duplicated with a different behaviour.
    /// </remarks>
    private sealed class CancellingBackend : IExecutionBackend
    {
        public string Name => "cancelling";

        public Task<BlockScriptExecutionResult> ExecuteAsync(
            Workflow ir, LoweringResult? lowering, CancellationToken ct, HostRunContext? hostContext = null)
            => throw new OperationCanceledException(ct);

        public Task<BlockScriptExecutionResult> ExecuteAsync(
            Workflow ir, LoweringResult? lowering, CancellationToken ct,
            IBlueprintDebugController? debugger, HostRunContext? hostContext = null)
            => throw new OperationCanceledException(ct);
    }

    private static string WriteKcs(TempToolkitRoot root)
    {
        const string toolkitId = "tk-cancel";
        var toolkit = new Contract.Declaration.Toolkit
        {
            Id = toolkitId,
            Meta = new Contract.Declaration.ToolkitMeta { Name = toolkitId },
            Workflows = [new Contract.Declaration.ToolkitWorkflow { Id = "wf", Name = "wf", File = "wf.kcs" }],
        };

        root.Prepare(toolkit);
        return Path.Combine(root.Root, toolkitId, "wf.kcs");
    }

    [Fact]
    public async Task A_cancelled_body_throws_instead_of_reporting_a_failure()
    {
        using var root = new TempToolkitRoot();
        var path = WriteKcs(root);

        var executor = new WorkflowRunnerExecutor(new WorkflowRunner(new CancellingBackend()));

        using var cts = new CancellationTokenSource();
        cts.Cancel();

        // The exception type is the contract: the scheduler has an arm for exactly this and no other
        // way to learn that the run was stopped rather than broken.
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() =>
            executor.ExecuteAsync("wf", path, overrides: null, cts.Token));
    }

    /// <summary>
    /// A missing file is still a failure result, not a cancellation: the two must stay distinguishable.
    /// </summary>
    /// <remarks>
    /// Without this, "return a cancelled result" could be replaced by "return nothing" and the test above
    /// would still pass while every real failure became silent.
    /// </remarks>
    [Fact]
    public async Task A_missing_file_is_a_failure_with_its_own_code()
    {
        var executor = new WorkflowRunnerExecutor(new WorkflowRunner(new CancellingBackend()));

        var result = await executor.ExecuteAsync("wf", Path.Combine(Path.GetTempPath(), "nope.kcs"),
            overrides: null, CancellationToken.None);

        Assert.False(result.IsSuccess);
        Assert.Equal("flow.workflow.not-found", result.FailureCode);
    }
}
