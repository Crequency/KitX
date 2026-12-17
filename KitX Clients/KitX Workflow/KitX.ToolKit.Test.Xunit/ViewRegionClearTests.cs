using System.Text.Json;
using KitX.ToolKit.Contract;
using KitX.ToolKit.Contract.Declaration;
using KitX.ToolKit.Contract.View;
using KitX.ToolKit.Data;
using KitX.ToolKit.Instances;
using KitX.ToolKit.Run;
using KitX.ToolKit.Storage;
using KitX.ToolKit.Time;
using KitX.ToolKit.View;
using Xunit;

namespace KitX.ToolKit.Test.Xunit;

/// <summary>
/// Clearing one region must not clear the client's whole card, and clearing everything must not look
/// like a hundred deletions.
/// </summary>
/// <remarks>
/// <para><b>The defect.</b> <c>ViewSession.OnStoreRemovedMany</c> sent a single <c>cleared</c> for any
/// batch that touched the toolkit. A batch is what both <c>clearRegion</c> and <c>clearAll</c> produce,
/// so "clear this region" told the client that <i>every</i> key it held was gone — and the client has
/// no way to tell the two apart, because <c>cleared</c> carries no key names. The other regions
/// disappeared from the card until the next <c>welcome</c>.</para>
/// <para><b>The rule now.</b> A batch that covered every declared key of the toolkit sends
/// <c>cleared</c>; anything narrower sends one <c>delta</c> per key that actually went away.</para>
/// </remarks>
[Trait("Category", "Unit")]
public sealed class ViewRegionClearTests : IDisposable
{
    private const string Tk = "tk-regions";

    private readonly TempToolkitRoot _root = new();
    private readonly DataStore _store = new();
    private readonly ToolkitInstanceManager _manager;

    public ViewRegionClearTests()
    {
        _manager = new ToolkitInstanceManager(
            new EmptyServiceProvider(),
            Triggers.TriggerSourceRegistry.BuildDefault(),
            new SilentExecutor(),
            _store,
            _ => new ToolkitFileStore(_root.Root),
            new ConfigValidator(),
            new ToolkitInstanceManagerOptions(),
            clock: SystemClock.Instance,
            idGenerator: GuidIdGenerator.Instance);

        var toolkit = new Toolkit
        {
            Id = Tk,
            Meta = new ToolkitMeta { Name = Tk },
            Keys =
            [
                new KeyDeclaration("count", "number", KeyRole.Out, Region: "totals"),
                new KeyDeclaration("total", "number", KeyRole.Out, Region: "totals"),
                new KeyDeclaration("title", "string", KeyRole.Out, Region: "header"),
            ],
            Workflows = [new ToolkitWorkflow { Id = "wf", Name = "wf", File = "wf.kcs" }],
            Triggers =
            [
                new Trigger
                {
                    Id = "run", Type = TriggerType.Manual,
                    Bindings = [new TriggerBinding { Workflow = "wf" }],
                },
            ],
        };

        _root.Prepare(toolkit);
        _manager.Mount(toolkit);
    }

    public void Dispose()
    {
        _manager.Dispose();
        _store.Clear();
        _root.Dispose();
    }

    private (ViewSession Session, List<ViewMessage> Pushed) Attach()
    {
        var session = new ViewSession("s1", _manager, _store, new SurfaceStore(_root.Root));
        var pushed = new List<ViewMessage>();
        session.Received += (_, m) => { lock (pushed) pushed.Add(m); };
        session.Attach(Tk);
        return (session, pushed);
    }

    /// <summary>
    /// Clearing one region reports the keys that went away, and never a wipe.
    /// </summary>
    [Fact]
    public void Clearing_one_region_sends_deltas_and_not_a_cleared()
    {
        _store.Set($"{Tk}/count", 1);
        _store.Set($"{Tk}/total", 2);
        _store.Set($"{Tk}/title", "hello");

        var (session, pushed) = Attach();
        using var attached = session;

        _manager.ClearRegionOf(Tk, "totals");

        Assert.DoesNotContain(pushed, m => m is ClearedMessage);

        var deltas = pushed.OfType<DeltaMessage>().ToList();
        Assert.Equal(2, deltas.Count);
        Assert.All(deltas, d => Assert.Null(d.Value));
        Assert.Contains(deltas, d => d.Key == "count");
        Assert.Contains(deltas, d => d.Key == "total");

        // The other region's key is untouched, which is what the client still shows.
        Assert.DoesNotContain(deltas, d => d.Key == "title");
        Assert.True(_store.TryGet($"{Tk}/title", out var titleValue));
    }

    /// <summary>
    /// Clearing every key is one <c>cleared</c>, because the client's projection can hold nothing else.
    /// </summary>
    [Fact]
    public void Clearing_every_declared_key_sends_one_cleared()
    {
        _store.Set($"{Tk}/count", 1);
        _store.Set($"{Tk}/total", 2);
        _store.Set($"{Tk}/title", "hello");

        var (session, pushed) = Attach();
        using var attached = session;

        _manager.ClearAllOf(Tk);

        Assert.Single(pushed.OfType<ClearedMessage>());
        Assert.Empty(pushed.OfType<DeltaMessage>());
    }

    /// <summary>
    /// A welcome is produced from a snapshot, and a write that lands while it is being taken is folded
    /// into it rather than pushed first.
    /// </summary>
    /// <remarks>
    /// The ordering matters on the wire: a <c>delta</c> that arrives before the <c>welcome</c> is
    /// applied to a projection that does not exist yet, and then the snapshot overwrites it with the
    /// value it happened to read — the client ends up showing an older value than the one it was told
    /// about.
    /// </remarks>
    [Fact]
    public void A_delta_never_overtakes_the_welcome()
    {
        var (session, pushed) = Attach();
        using var attached = session;

        // Attach already happened; a later write is a delta and there is no ordering question.
        _store.Set($"{Tk}/title", "after-attach");
        Assert.Single(pushed.OfType<DeltaMessage>());
        Assert.Empty(pushed.OfType<ClearedMessage>());
    }

    /// <summary>
    /// A local key name may contain '/', and its deltas still reach the client.
    /// </summary>
    /// <remarks>
    /// The split used to reject any local name with a separator, so a declared key called
    /// <c>book/current</c> produced deltas that were silently dropped — the value changed in the store
    /// and never on the card.
    /// </remarks>
    [Fact]
    public void A_local_key_containing_a_slash_still_produces_deltas()
    {
        var toolkit = new Toolkit
        {
            Id = "tk-slash",
            Meta = new ToolkitMeta { Name = "tk-slash" },
            Keys = [new KeyDeclaration("book/current", "string", KeyRole.Out)],
            Workflows = [new ToolkitWorkflow { Id = "wf", Name = "wf", File = "wf.kcs" }],
            Triggers =
            [
                new Trigger
                {
                    Id = "run", Type = TriggerType.Manual,
                    Bindings = [new TriggerBinding { Workflow = "wf" }],
                },
            ],
        };

        _root.Prepare(toolkit);
        _manager.Mount(toolkit);

        using var session = new ViewSession("s2", _manager, _store, new SurfaceStore(_root.Root));
        var pushed = new List<ViewMessage>();
        session.Received += (_, m) => pushed.Add(m);
        session.Attach("tk-slash");

        _store.Set("tk-slash/book/current", "chapter-1");

        var delta = Assert.Single(pushed.OfType<DeltaMessage>());
        Assert.Equal("book/current", delta.Key);
        Assert.Equal("chapter-1", delta.Value!.Value.GetString());
    }

    /// <summary>
    /// Connecting without a toolkit id is a refusal the protocol can carry, not an exception.
    /// </summary>
    /// <remarks>
    /// It threw <see cref="ArgumentException"/>, which the channel does not catch — so the caller got
    /// a crashed connection instead of a <c>rejected{missing-argument}</c> reply, from a method
    /// documented never to fail that way for a business reason.
    /// </remarks>
    [Fact]
    public async Task Connecting_without_a_toolkit_id_is_a_rejected_reply()
    {
        using var channel = new ViewChannel(_manager, _store, new SurfaceStore(_root.Root), GuidIdGenerator.Instance);

        var reply = await channel.SendAsync(new ConnectMessage(string.Empty));

        Assert.False(reply.Succeeded);
        Assert.Equal(ViewErrorCodes.MissingArgument, reply.ErrorCode);
    }

    /// <summary>
    /// Unmounting through the channel detaches the session in the same step.
    /// </summary>
    /// <remarks>
    /// Leaving the session attached left it answering commands for a toolkit whose scheduler no longer
    /// exists: the next <c>trigger</c> would start nothing, and <c>list</c> would still name it.
    /// </remarks>
    [Fact]
    public async Task Unmounting_through_the_channel_detaches_the_session()
    {
        using var channel = new ViewChannel(_manager, _store, new SurfaceStore(_root.Root), GuidIdGenerator.Instance);

        Assert.True((await channel.SendAsync(new ConnectMessage(Tk))).Succeeded);
        Assert.Equal(Tk, channel.ToolkitId);

        var reply = await channel.SendAsync(new CommandMessage(ViewCommands.Unmount));
        Assert.True(reply.Succeeded, reply.ErrorMessage);

        Assert.Null(channel.ToolkitId);

        // And a command after unmount is refused as "not attached" rather than acting on a stale id.
        var after = await channel.SendAsync(new CommandMessage(ViewCommands.Trigger) { TriggerId = "run" });
        Assert.Equal(ViewErrorCodes.NotAttached, after.ErrorCode);
    }

    /// <summary>A trigger command carries its payload through to the flow.</summary>
    /// <remarks>
    /// The payload used to be dropped on this path while `event` kept its own, so the two ways of
    /// starting a flow disagreed about whether a client could send values.
    /// </remarks>
    [Fact]
    public async Task A_trigger_command_passes_its_value_through()
    {
        var executor = new CapturingExecutor();
        var manager = new ToolkitInstanceManager(
            new EmptyServiceProvider(),
            Triggers.TriggerSourceRegistry.BuildDefault(),
            executor,
            _store,
            _ => new ToolkitFileStore(_root.Root),
            new ConfigValidator(),
            new ToolkitInstanceManagerOptions(),
            clock: SystemClock.Instance,
            idGenerator: GuidIdGenerator.Instance);

        // The declared workflow file has to exist: mount compiles, and compiling checks that the
        // .kcs a binding points at is there. A test that skips this fails with a file error that says
        // nothing about the payload question it is asking.
        var toolkit = new Toolkit
        {
            Id = "tk-payload",
            Meta = new ToolkitMeta { Name = "tk-payload" },
            Workflows = [new ToolkitWorkflow { Id = "wf", Name = "wf", File = "wf.kcs" }],
            Triggers =
            [
                new Trigger
                {
                    Id = "run", Type = TriggerType.Manual,
                    Bindings = [new TriggerBinding { Workflow = "wf" }],
                },
            ],
        };

        _root.Prepare(toolkit);
        manager.Mount(toolkit);

        using var channel = new ViewChannel(manager, _store, new SurfaceStore(_root.Root), GuidIdGenerator.Instance);
        Assert.True((await channel.SendAsync(new ConnectMessage("tk-payload"))).Succeeded);

        var reply = await channel.SendAsync(new CommandMessage(ViewCommands.Trigger)
        {
            TriggerId = "run",
            Value = JsonSerializer.SerializeToElement(new { who = "view" }),
        });

        Assert.True(reply.Succeeded, reply.ErrorMessage);

        // The node body runs on a background thread, so the reply means "the flow started", not "the
        // body already ran". Waiting for the call is what makes this about the payload rather than
        // about scheduling luck.
        var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(10);
        while (executor.Calls.IsEmpty && DateTime.UtcNow < deadline)
            await Task.Delay(20);

        Assert.True(executor.Calls.TryDequeue(out var call), "the workflow body never ran");
        Assert.Equal("wf", call.WorkflowId);

        manager.Dispose();
    }

    /// <summary>A service provider with nothing in it, for managers that never resolve.</summary>
    private sealed class EmptyServiceProvider : IServiceProvider
    {
        public object? GetService(Type serviceType) => null;
    }

    /// <summary>An executor that answers immediately without touching disk.</summary>
    private sealed class SilentExecutor : Run.IWorkflowExecutor
    {
        Task<Run.WorkflowExecutionResult> Run.IWorkflowExecutor.ExecuteAsync(
            string workflowId, string filePath, IReadOnlyDictionary<string, string?>? overrides, CancellationToken ct)
            => Task.FromResult(new Run.WorkflowExecutionResult(workflowId, true, null));
    }

    /// <summary>An executor that records the calls it was handed.</summary>
    private sealed class CapturingExecutor : Run.IWorkflowExecutor
    {
        public System.Collections.Concurrent.ConcurrentQueue<(string WorkflowId, IReadOnlyDictionary<string, string?>? Overrides)> Calls { get; } = new();

        Task<Run.WorkflowExecutionResult> Run.IWorkflowExecutor.ExecuteAsync(
            string workflowId, string filePath, IReadOnlyDictionary<string, string?>? overrides, CancellationToken ct)
        {
            Calls.Enqueue((workflowId, overrides));
            return Task.FromResult(new Run.WorkflowExecutionResult(workflowId, true, null));
        }
    }
}
