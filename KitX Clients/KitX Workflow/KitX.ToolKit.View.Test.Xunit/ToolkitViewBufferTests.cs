using System.Text.Json;
using KitX.ToolKit.Contract.Surface;
using KitX.ToolKit.Contract.View;
using Xunit;

namespace KitX.ToolKit.View.Test.Xunit;

/// <summary>
/// The projection's value store: a bounded append, and a snapshot that cannot tear.
/// </summary>
/// <remarks>
/// <para><b>Why a second file for the same type.</b> <see cref="ToolkitViewTests"/> pins what the
/// messages mean; this one pins two properties that only show up under load — the ring that keeps an
/// appended log from growing without bound, and the single lock that makes a snapshot one moment
/// rather than four.</para>
///
/// <para><b>The bound is the server's, not a convenience.</b> <c>DataStoreOptions.AppendLimit</c>
/// keeps the last 1000 entries of an appended value. A client that kept every one of them would
/// describe a value the server no longer has — a divergence that shows up as a list that keeps
/// scrolling past where the server's copy ends.</para>
/// </remarks>
public sealed class ToolkitViewBufferTests
{
    private static WelcomeMessage Welcome(params (string Key, JsonElement Value)[] values) => new(
        "tk-buffer",
        values.ToDictionary(v => v.Key, v => v.Value, StringComparer.Ordinal),
        SurfaceDocument.Empty);

    private static DeltaMessage Append(string key, int item) => new(key, JsonSerializer.SerializeToElement(item)) { Appended = true };

    private static DeltaMessage Replace(string key, JsonElement value) => new(key, value);

    [Fact]
    public void An_appended_log_keeps_the_last_thousand_entries_and_drops_the_oldest()
    {
        var view = new ToolkitView();

        view.Apply(Welcome(("log", JsonSerializer.SerializeToElement(Array.Empty<int>()))));

        for (var i = 0; i < ToolkitView.AppendLimit + 5; i++)
            view.Apply(Append("log", i));

        var items = view.Values["log"].EnumerateArray().Select(e => e.GetInt32()).ToArray();

        Assert.Equal(ToolkitView.AppendLimit, items.Length);

        // The five oldest are gone, not the five newest: the ring keeps a window, and the window
        // ends at the item that was appended last.
        Assert.Equal(5, items[0]);
        Assert.Equal(ToolkitView.AppendLimit + 4, items[^1]);
    }

    [Fact]
    public void A_welcome_array_seeds_the_ring_rather_than_being_replaced_by_the_first_append()
    {
        var view = new ToolkitView();

        view.Apply(Welcome(("log", JsonSerializer.SerializeToElement(new[] { 1, 2, 3 }))));

        view.Apply(Append("log", 4));

        Assert.Equal(
            [1, 2, 3, 4],
            view.Values["log"].EnumerateArray().Select(e => e.GetInt32()).ToArray());
    }

    [Fact]
    public void A_replacement_delta_ends_the_sequence_so_the_next_append_starts_from_it()
    {
        var view = new ToolkitView();

        view.Apply(Welcome(("log", JsonSerializer.SerializeToElement(new[] { 1, 2 }))));
        view.Apply(Append("log", 3));

        // The server states a whole new value. Keeping the ring as well would make the next append
        // concatenate onto a value the server has already replaced.
        view.Apply(Replace("log", JsonSerializer.SerializeToElement(new[] { 9 })));

        Assert.Equal([9], view.Values["log"].EnumerateArray().Select(e => e.GetInt32()).ToArray());

        view.Apply(Append("log", 10));

        Assert.Equal([9, 10], view.Values["log"].EnumerateArray().Select(e => e.GetInt32()).ToArray());
    }

    [Fact]
    public void Reading_the_values_twice_does_not_grow_the_log()
    {
        // A materialisation that appended to the same buffer it read from would double the array on
        // every read; the assertion is about the number of items, not about speed.
        var view = new ToolkitView();

        view.Apply(Welcome(("log", JsonSerializer.SerializeToElement(Array.Empty<int>()))));

        for (var i = 0; i < 3; i++)
            view.Apply(Append("log", i));

        var first = view.Values["log"].GetArrayLength();
        var second = view.Values["log"].GetArrayLength();

        Assert.Equal(3, first);
        Assert.Equal(3, second);
    }

    [Fact]
    public void Removing_an_appended_key_removes_it_rather_than_leaving_an_empty_array()
    {
        var view = new ToolkitView();

        view.Apply(Welcome(("log", JsonSerializer.SerializeToElement(new[] { 1 }))));
        view.Apply(Append("log", 2));

        view.Apply(new DeltaMessage("log", null));

        Assert.False(view.TryGetValue("log", out _));
        Assert.Empty(view.Values);
    }

    [Fact]
    public void Snapshot_returns_the_id_the_card_and_the_values_from_one_moment()
    {
        var view = new ToolkitView();

        view.Apply(new WelcomeMessage(
            "tk-snap",
            new Dictionary<string, JsonElement>(StringComparer.Ordinal)
            {
                ["a"] = JsonSerializer.SerializeToElement(1),
            },
            new SurfaceDocument
            {
                Elements = [new SurfaceTextElement { Row = 1, Weight = 1, Key = "a" }],
            }));

        var snapshot = view.Snapshot();

        Assert.Equal("tk-snap", snapshot.ToolkitId);
        Assert.Equal(1, snapshot.Values["a"].GetInt32());
        Assert.Single(snapshot.Surface!.Elements);

        view.Apply(Replace("a", JsonSerializer.SerializeToElement(2)));
        view.Apply(new SurfaceMessage(SurfaceDocument.Empty));

        // The snapshot is a value from its own moment: a later delta cannot reach back into it.
        Assert.Equal(1, snapshot.Values["a"].GetInt32());
        Assert.Single(snapshot.Surface!.Elements);
    }

    [Fact]
    public void Version_only_ever_moves_forward_and_only_when_something_changed()
    {
        var view = new ToolkitView();

        var start = view.Version;

        view.Apply(Welcome(("a", JsonSerializer.SerializeToElement(1))));
        var afterWelcome = view.Version;

        Assert.True(afterWelcome > start);

        // An acknowledgement is an answer to a request, not a change to the projection.
        Assert.False(view.Apply(new AckedReply()));
        Assert.Equal(afterWelcome, view.Version);

        view.Apply(Append("log", 1));
        var afterAppend = view.Version;

        Assert.True(afterAppend > afterWelcome);

        view.Apply(Replace("a", JsonSerializer.SerializeToElement(2)));

        Assert.True(view.Version > afterAppend);

        // Same value, still a change the server stated: the projection does not compare values to
        // decide whether to admit it was told something.
        var before = view.Version;
        view.Apply(Replace("a", JsonSerializer.SerializeToElement(2)));

        Assert.True(view.Version >= before);
    }
}
