using System.Reflection;
using KitX.ToolKit.Builtin;
using KitX.ToolKit.Contract;
using KitX.ToolKit.Contract.Declaration;
using KitX.ToolKit.Data;
using KitX.ToolKit.Hosting;
using KitX.ToolKit.Instances;
using KitX.WorkflowV6.Hosting;
using Microsoft.Extensions.DependencyInjection;
using Xunit;

namespace KitX.ToolKit.Test.Xunit;

/// <summary>
/// Executing a node must not add a subscription to the process-wide data store.
/// </summary>
/// <remarks>
/// <para><b>The leak these tests pin.</b> <c>ToolKitExecutionGlobals</c> built its own
/// <c>KeyWaitRegistry</c> on every construction — which is every run, i.e.
/// <see cref="IExecutionGlobalsFactory.Create"/> per execution. The registry subscribes to
/// <c>DataStore.Changed</c> and <c>Cleared</c> and nothing ever unsubscribed, so each execution left two
/// permanent handlers on a singleton store, and through the handler a reference to that run's globals
/// and its collectible assembly load context. Ten thousand node executions meant ten thousand live
/// subscriptions: the store's own change event got slower as the process ran, and nothing was ever
/// collectable.</para>
/// <para><b>How it is observed.</b> The event's invocation list is the only honest observable — a
/// counter on the store would be production code that exists for the test. Reflection reads the
/// backing field, which is fine here: this is a test about a subscription's lifetime, and the
/// subscription is the thing that has to be countable.</para>
/// </remarks>
[Trait("Category", "Unit")]
public sealed class ExecutionGlobalsLifecycleTests : IDisposable
{
    private readonly TempToolkitRoot _root = new();
    private readonly ServiceProvider _provider;

    public ExecutionGlobalsLifecycleTests()
    {
        _provider = new ServiceCollection()
            .AddKitXWorkflowV6()
            .AddKitXToolKit(_root.Root)
            .BuildServiceProvider();
    }

    public void Dispose()
    {
        _provider.Dispose();
        _root.Dispose();
    }

    private DataStore Store => _provider.GetRequiredService<DataStore>();

    /// <summary>
    /// Ten thousand globals constructions leave the store's subscriber count unchanged.
    /// </summary>
    /// <remarks>
    /// The count is asserted to be <i>equal</i>, not merely "small": the composition registers one
    /// wait registry for the store, so a correct run has exactly the handlers that registry installed
    /// and a broken one has those plus two per construction.
    /// </remarks>
    [Fact]
    public void Ten_thousand_globals_constructions_do_not_grow_the_store_subscriptions()
    {
        var factory = _provider.GetRequiredService<KitX.WorkflowV6.Backend.Runtime.IExecutionGlobalsFactory>();
        var store = Store;

        // One call first: the factory's own lazy resolutions (registry, manager, options) are warm-up,
        // not drift.
        _ = factory.Create(typeof(ToolKitExecutionGlobals));

        var before = SubscriptionCount(store);

        for (var i = 0; i < 10_000; i++)
            _ = factory.Create(typeof(ToolKitExecutionGlobals));

        Assert.Equal(before, SubscriptionCount(store));
    }

    /// <summary>
    /// The registry the executor uses is the container's singleton, and it is the one the store's
    /// handlers belong to.
    /// </summary>
    /// <remarks>
    /// Two registries would mean the factory silently fell back to creating its own per run — the leak
    /// restored without any test above noticing, because the fallback instances would be collected
    /// once nothing referenced them… except the store still would.
    /// </remarks>
    [Fact]
    public void The_container_registers_exactly_one_wait_registry()
    {
        var store = Store;
        var registry = _provider.GetRequiredService<KeyWaitRegistry>();

        Assert.Same(registry, _provider.GetRequiredService<KeyWaitRegistry>());

        // Disposing it removes its handlers; a second disposal must be harmless (idempotent), which is
        // what a container shutting down will do to it.
        var before = SubscriptionCount(store);
        registry.Dispose();
        var after = SubscriptionCount(store);

        Assert.True(after < before, "disposing the registry must detach it from the store");
        registry.Dispose();
        Assert.Equal(after, SubscriptionCount(store));
    }

    /// <summary>
    /// A satisfied wait releases the waiter immediately and stops watching the key.
    /// </summary>
    /// <remarks>
    /// The old implementation raced a <c>Task.Delay(timeout, ct)</c> against the waiter and never
    /// cancelled the delay, so every satisfied wait left a live timer for the rest of its timeout —
    /// thousands of them with a 30-second default. This asserts the observable half: a wait that is
    /// satisfied returns without the store still tracking it.
    /// </remarks>
    [Fact]
    public async Task A_satisfied_wait_returns_and_leaves_nothing_registered()
    {
        var store = new DataStore();
        using var registry = new KeyWaitRegistry(store);

        var wait = registry.WaitAsync(["k"], TimeSpan.FromSeconds(30), CancellationToken.None);
        store.Set("k", "v");

        var result = await wait.WaitAsync(TimeSpan.FromSeconds(5));
        Assert.Equal("v", result.GetProperty("k").GetString());

        // The key is gone and nothing re-fires: a leaked waiter would be released by this write and
        // could set the completion source twice (which throws inside the store's event dispatch).
        store.Remove("k");
        store.Set("k", "v2");
    }

    /// <summary>
    /// A wait after disposal answers at once instead of blocking for its timeout.
    /// </summary>
    [Fact]
    public async Task A_wait_on_a_disposed_registry_completes_immediately()
    {
        var store = new DataStore();
        var registry = new KeyWaitRegistry(store);
        registry.Dispose();

        var wait = registry.WaitAsync(["never"], TimeSpan.FromSeconds(30), CancellationToken.None);
        var finished = await Task.WhenAny(wait, Task.Delay(TimeSpan.FromSeconds(2)));

        Assert.Same(wait, finished);
        Assert.Equal(System.Text.Json.JsonValueKind.Object, (await wait).ValueKind);
    }

    /// <summary>
    /// How many handlers the store's change and clear events currently hold.
    /// </summary>
    private static int SubscriptionCount(DataStore store)
    {
        var changed = Field(store, "Changed");
        var cleared = Field(store, "Cleared");
        var removedMany = Field(store, "RemovedMany");

        return InvocationCount(changed) + InvocationCount(cleared) + InvocationCount(removedMany);
    }

    private static Delegate? Field(object target, string name)
        => typeof(DataStore)
            .GetField(name, BindingFlags.Instance | BindingFlags.NonPublic)?
            .GetValue(target) as Delegate;

    private static int InvocationCount(Delegate? handler)
        => handler?.GetInvocationList().Length ?? 0;
}
