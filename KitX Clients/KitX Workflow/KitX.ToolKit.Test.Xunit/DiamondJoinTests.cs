using System.Text.Json;
using KitX.ToolKit.Contract;
using KitX.ToolKit.Contract.Declaration;
using KitX.ToolKit.Data;
using KitX.ToolKit.Run;
using KitX.ToolKit.Time;
using Xunit;

namespace KitX.ToolKit.Test.Xunit;

/// <summary>
/// A diamond — two branches fed by the same upstream packet, joining again — must merge when the two
/// branches agree, and fail loudly when they do not.
/// </summary>
/// <remarks>
/// <para><b>What the rule used to be.</b> Any repeated property name at a join was
/// <c>flow.join.conflict</c>. The ordinary diamond always repeats names, because both branches forward
/// the packet they received, so the rule made the shape unusable — and the failure named a property
/// whose two values were identical, which reads as a bug in the engine rather than in the graph.</para>
/// <para><b>What it is now.</b> Same name and <i>equal</i> values merge; same name and different values
/// is still a conflict, because there the node's input would depend on which branch finished first.
/// The conflict also has to truncate the graph: a failed node can never deliver, so its successors are
/// skipped, and the run still settles instead of holding a slot forever.</para>
/// </remarks>
[Trait("Category", "Unit")]
public class DiamondJoinTests
{
    // A diamond: root → left, root → right, both → join.
    private static readonly string[] NodeIds = ["root", "left", "right", "join"];

    private static WorkflowRun CreateRun() => new(
        toolkitId: "tk",
        runId: "run-1",
        namespaceId: "run-1",
        triggerId: "manual",
        initiator: Initiator.Unknown,
        joinCounts: new Dictionary<string, int>(StringComparer.Ordinal)
        {
            ["root"] = 0,
            ["left"] = 1,
            ["right"] = 1,
            ["join"] = 2,
        },
        successors: new Dictionary<string, IReadOnlyList<string>>(StringComparer.Ordinal)
        {
            ["root"] = ["left", "right"],
            ["left"] = ["join"],
            ["right"] = ["join"],
            ["join"] = [],
        });

    private static JsonElement Json(string json) => JsonDocument.Parse(json).RootElement.Clone();

    /// <summary>
    /// Runs the root node: it has no predecessors, so the run has to be seeded with a packet for it
    /// to become claimable — the same way the scheduler delivers the trigger payload.
    /// </summary>
    private static void StartRoot(WorkflowRun run)
    {
        Assert.True(run.TryDeliver("root", Json("{}"), out _, out _));
        Assert.True(run.BeginNode("root"));
        run.SettleNode("root", succeeded: true, error: null);
    }

    /// <summary>
    /// Both branches carry the identical <c>tag</c>: the join activates and the packet survives.
    /// </summary>
    [Fact]
    public void Identical_values_merge_instead_of_conflicting()
    {
        using var run = CreateRun();
        run.MarkStartComplete();

        StartRoot(run);

        // Both branches forward the same upstream packet, which is what a forwarding node does.
        var packet = Json("""{"tag":"shared","from_root":1}""");

        // The first delivery only satisfies half the AND-join, so it claims nothing yet — but it
        // must not raise a conflict either, which is the part that used to fail.
        Assert.False(run.TryDeliver("join", packet, out _, out var firstConflict));
        Assert.Null(firstConflict);

        Assert.True(run.TryDeliver("join", packet, out var activation, out var secondConflict));
        Assert.Null(secondConflict);

        Assert.Equal("shared", activation.GetProperty("tag").GetString());
        Assert.Equal(1, activation.GetProperty("from_root").GetInt32());
    }

    /// <summary>
    /// The same name with two different values is still a refusal, and the target is marked failed.
    /// </summary>
    [Fact]
    public void Different_values_on_the_same_name_still_conflict()
    {
        using var run = CreateRun();
        run.MarkStartComplete();

        StartRoot(run);

        Assert.False(run.TryDeliver("join", Json("""{"tag":"left-value"}"""), out _, out _));

        Assert.False(run.TryDeliver("join", Json("""{"tag":"right-value"}"""), out _, out var conflict));
        Assert.Equal("tag", conflict);

        Assert.Equal(RunNodeState.Failed, run.NodeStates["join"]);
        Assert.Equal(1, run.FailedRuns);

        var failure = run.Failure;
        Assert.NotNull(failure);
        Assert.Equal("flow.join.conflict", failure!.Code);
    }

    /// <summary>
    /// A conflict truncates the graph and settles the run.
    /// </summary>
    /// <remarks>
    /// This is the half that made the old behaviour a leak rather than a report: the node was marked
    /// failed but its successors were never skipped, and nothing settled the run, so it stayed in the
    /// scheduler's table (and in the concurrency budget) for the life of the process.
    /// </remarks>
    [Fact]
    public void A_conflict_skips_the_downstream_and_settles_the_run()
    {
        using var run = new WorkflowRun(
            "tk", "run-2", "run-2", "manual", Initiator.Unknown,
            new Dictionary<string, int>(StringComparer.Ordinal)
            {
                ["root"] = 0, ["left"] = 1, ["right"] = 1, ["join"] = 2, ["after"] = 1,
            },
            new Dictionary<string, IReadOnlyList<string>>(StringComparer.Ordinal)
            {
                ["root"] = ["left", "right"],
                ["left"] = ["join"],
                ["right"] = ["join"],
                ["join"] = ["after"],
                ["after"] = [],
            });

        var skipped = new List<string>();
        var settled = new TaskCompletionSource<RunCompletedEventArgs>();
        run.NodesSkipped += (_, e) => skipped.AddRange(e.NodeIds);
        run.Completed += (_, e) => settled.TrySetResult(e);

        // The order matters and is the scheduler's: seed claims first, then mark the start complete,
        // and keep something in flight while the join is delivered — a run with nothing running
        // settles immediately, and a settled run cannot change its verdict afterwards.
        StartRoot(run);
        Assert.True(run.TryDeliver("left", Json("""{"from_left":1}"""), out _, out _));
        Assert.True(run.BeginNode("left"));
        run.MarkStartComplete();

        Assert.False(run.TryDeliver("join", Json("""{"n":1}"""), out _, out _));
        Assert.False(run.TryDeliver("join", Json("""{"n":2}"""), out _, out var conflict));
        Assert.Equal("n", conflict);

        Assert.Contains("after", skipped);
        Assert.Equal(RunNodeState.Skipped, run.NodeStates["after"]);

        // Only now does the run have nothing in flight, which is when it settles — and the verdict it
        // settles with has to be the failure the conflict recorded.
        run.SettleNode("left", succeeded: true, error: null);

        Assert.True(settled.Task.Wait(TimeSpan.FromSeconds(5)), "the run never settled after a join conflict");
        Assert.Equal(RunOutcome.Failed, settled.Task.Result.Outcome);
    }

    /// <summary>
    /// Two nodes that never run are not part of this run's outcome: the claim/abandon path settles.
    /// </summary>
    /// <remarks>
    /// Guards the interaction with <see cref="WorkflowRun.BeginNode"/> returning false: a node whose
    /// claim was released by cancellation must not be started, and the run must still settle.
    /// </remarks>
    [Fact]
    public void A_node_whose_claim_was_released_does_not_start()
    {
        using var run = CreateRun();
        run.MarkStartComplete();

        Assert.True(run.TryDeliver("left", Json("""{"a":1}"""), out _, out _));

        run.Cancel();

        Assert.False(run.BeginNode("left"), "a cancelled claim must not be started");
        Assert.Equal(RunNodeState.Cancelled, run.NodeStates["left"]);
        Assert.Equal(RunOutcome.Cancelled, run.Outcome);
    }
}
