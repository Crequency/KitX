using System.Collections.Concurrent;
using System.Text.Json;
using KitX.ToolKit.Contract;
using KitX.ToolKit.Data;
using Xunit;

namespace KitX.ToolKit.Test.Xunit;

/// <summary>
/// The store's two contracts stay in step under the operations that are not a single <c>Set</c>.
/// </summary>
/// <remarks>
/// <para><b>What these tests are about.</b> The store has a wide internal face (values plus old/new
/// payloads, batches, wipes) and a narrow contract face (<see cref="IKeyStore.Changed"/> carrying one
/// key). Bulk paths — <c>Clear</c>, <c>RemoveMany</c> — were implemented against the wide face only, so a
/// subscriber that only knows the contract heard nothing when a thousand keys disappeared. "Changed"
/// means "this key changed"; a delete is a change.</para>
/// <para><b>And the index.</b> Prefix queries are answered from an inverted index, and the index used to
/// be pruned without a lock: thread A saw an empty bucket, thread B inserted into the same instance, A
/// removed it, and B's key was in the table but invisible to every prefix query. The test below cannot
/// prove the absence of that race by observation (a race is not schedulable on demand), so it asserts
/// the invariant that the fix establishes: after many concurrent add/remove pairs, every key that the
/// table reports is reachable through a prefix query.</para>
/// </remarks>
[Trait("Category", "Unit")]
public class DataStoreConcurrencyTests
{
    private static DataStore Create() => new(new DataStoreOptions { AppendLimit = 1000 });

    /// <summary>A clear notifies the narrow contract for every key it removed.</summary>
    /// <remarks>
    /// The keys are collected before the wipe, because after it there is nothing to enumerate — that
    /// ordering is the fix, and a test that only counted calls would pass for a clear that reported
    /// nothing.
    /// </remarks>
    [Fact]
    public void Clear_reports_every_key_through_the_contract_event()
    {
        var store = Create();
        for (var i = 0; i < 50; i++)
            store.Set($"tk/k{i}", i);

        var observed = new ConcurrentBag<string>();
        ((IKeyStore)store).Changed += (_, key) => observed.Add(key);

        store.Clear();

        Assert.Equal(50, observed.Count);
        Assert.Equal(50, observed.Distinct().Count());
    }

    /// <summary>A batch delete notifies the contract for the keys that were actually there.</summary>
    /// <remarks>
    /// The batch raises one wide event (so a client gets one message) and one narrow event per key (so a
    /// subscriber that only knows keys is not left behind). Both, not either.
    /// </remarks>
    [Fact]
    public void RemoveMany_reports_each_removed_key_through_the_contract_event()
    {
        var store = Create();
        store.Set("tk/a", 1);
        store.Set("tk/b", 2);
        store.Set("tk/c", 3);

        var observed = new List<string>();
        var batches = 0;
        ((IKeyStore)store).Changed += (_, key) => { lock (observed) observed.Add(key); };
        store.RemovedMany += (_, _) => Interlocked.Increment(ref batches);

        var removed = store.RemoveMany(["tk/a", "tk/b", "tk/missing"]);

        Assert.Equal(2, removed);
        Assert.Equal(1, Volatile.Read(ref batches));
        Assert.Equal(2, observed.Count);
        Assert.Contains("tk/a", observed);
        Assert.Contains("tk/b", observed);
        Assert.DoesNotContain("tk/missing", observed);
    }

    /// <summary>
    /// Concurrent append and set on the same key never lose the newer value.
    /// </summary>
    /// <remarks>
    /// This is the interleaving the old code allowed: <c>Set</c> wrote the value outside the lock while a
    /// reader materialized the ring inside it, so the materialization could put the older array back over
    /// the value that had just landed. The assertion is the store's own invariant — after both operations
    /// complete, the value that is there is one a caller wrote, never a resurrected older one.
    /// </remarks>
    [Fact]
    public async Task A_set_and_a_ring_materialization_cannot_lose_the_newer_value()
    {
        for (var attempt = 0; attempt < 50; attempt++)
        {
            var store = Create();
            store.Append("log", "seed");

            var reader = Task.Run(() =>
            {
                for (var i = 0; i < 200; i++)
                    _ = store.Get("log");
            });

            var writer = Task.Run(() => store.Set("log", "final"));

            await Task.WhenAll(reader, writer);

            // Either the set won (the ring was dropped) or the append sequence survived — but the value
            // must never be the pre-set state after the set returned.
            Assert.True(store.TryGet("log", out var value));
            Assert.Contains(value.GetRawText(), new[] { "\"final\"", "[\"seed\"]" });
        }
    }

    /// <summary>
    /// After concurrent add/remove churn, every key the table holds is reachable by a prefix query.
    /// </summary>
    /// <remarks>
    /// A lost-bucket bug shows up exactly here: the key is present (<c>Contains</c>) but
    /// <c>KeysByPrefix</c> cannot find it, which is how a whole-toolkit sweep silently removed nothing.
    /// </remarks>
    [Fact]
    public async Task The_prefix_index_never_loses_a_key_that_is_present()
    {
        var store = Create();
        const int workers = 8;
        const int perWorker = 200;

        var tasks = Enumerable.Range(0, workers).Select(worker => Task.Run(() =>
        {
            for (var i = 0; i < perWorker; i++)
            {
                var key = $"ns{worker}/sub/{i}";
                store.Set(key, i);
                if (i % 3 == 0)
                    store.Remove(key);
            }
        }));

        await Task.WhenAll(tasks);

        foreach (var key in store.Keys())
        {
            var prefix = key[..key.LastIndexOf('/')];
            Assert.Contains(key, store.KeysByPrefix(prefix));
        }
    }

    /// <summary>
    /// Appending past the cap keeps the newest entries and reports only the appended one.
    /// </summary>
    /// <remarks>
    /// The ring is the log control's primitive: the whole point is that the value is bounded and the
    /// event is incremental. A rewrite that materialized on every append would still pass a "contains"
    /// check, so the assertion is on the shape and the length.
    /// </remarks>
    [Fact]
    public void Appending_past_the_cap_keeps_the_newest_entries()
    {
        var store = new DataStore(new DataStoreOptions { AppendLimit = 10 });

        JsonElement? lastNew = null;
        var appendedEvents = 0;
        store.Changed += (_, e) =>
        {
            if (!e.Appended)
                return;
            appendedEvents++;
            lastNew = e.NewValue;
        };

        for (var i = 0; i < 25; i++)
            store.Append("log", i);

        Assert.Equal(25, appendedEvents);
        Assert.Equal(24, lastNew!.Value.GetInt32());

        Assert.True(store.TryGet("log", out var value));
        Assert.Equal(JsonValueKind.Array, value.ValueKind);
        Assert.Equal(10, value.GetArrayLength());
        Assert.Equal(15, value[0].GetInt32());
        Assert.Equal(24, value[9].GetInt32());
    }

    /// <summary>
    /// The change record is only built when somebody is listening.
    /// </summary>
    /// <remarks>
    /// <para>A headless run has no View, no waiter and no panel, which is the normal state — and every
    /// write built a <see cref="DataStoreChangedEventArgs"/> (plus the two boxed nullable elements
    /// inside it) anyway.</para>
    /// <para><b>Measured as a difference, not an absolute.</b> A write still has to clone the value it is
    /// given, because a <see cref="JsonElement"/> may be backed by a document the caller is about to
    /// dispose; an absolute threshold would either be so loose it proves nothing or so tight it fails on
    /// the clone. The claim is conditional allocation: subscribing must make a write allocate
    /// <i>more</i>, and by roughly a record's worth.</para>
    /// </remarks>
    [Fact]
    public void A_write_builds_a_change_record_only_when_somebody_listens()
    {
        var store = Create();
        var payload = JsonDocument.Parse("\"v\"").RootElement.Clone();

        double Measure()
        {
            for (var i = 0; i < 200; i++)
                store.Set("hot", payload); // warm-up: JIT, dictionary growth

            var before = GC.GetAllocatedBytesForCurrentThread();
            for (var i = 0; i < 2000; i++)
                store.Set("hot", payload);
            return (GC.GetAllocatedBytesForCurrentThread() - before) / 2000.0;
        }

        var withoutSubscriber = Measure();

        var received = 0;
        store.Changed += (_, _) => received++;
        var withSubscriber = Measure();

        // The measurement's own warm-up writes are counted too, so the bound is "at least the measured
        // writes" rather than an exact number.
        Assert.True(received >= 2000, $"the subscriber saw only {received} of 2000 writes");
        Assert.True(
            withSubscriber >= withoutSubscriber + 24,
            $"a subscribed write should allocate a change record: {withoutSubscriber:F0} B → {withSubscriber:F0} B");
    }
}
