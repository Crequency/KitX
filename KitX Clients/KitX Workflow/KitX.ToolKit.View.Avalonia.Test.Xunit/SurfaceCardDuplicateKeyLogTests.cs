using System;
using System.Collections.Generic;
using System.Linq;
using Avalonia.Headless.XUnit;
using KitX.ToolKit.Contract.Surface;
using KitX.ToolKit.Contract.View;
using Serilog;
using Serilog.Core;
using Serilog.Events;
using Xunit;

namespace KitX.ToolKit.View.Avalonia.Test.Xunit;

/// <summary>
/// A card whose document gives one <c>key</c> to two elements says so, once, naming the row that wins.
/// </summary>
/// <remarks>
/// <para><b>Why the renderer has anything to say about this.</b> <c>_cells</c> is a dictionary, so the
/// second element to claim a key replaces the first: the first keeps its place on the card and never
/// receives a value. That is invisible — a cell with no value looks exactly like a cell whose value
/// has not arrived yet. Only the renderer holds both facts at once (the document as it arrived, and
/// the registration that will overwrite), and it is also the only place that ever sees what the server
/// actually sent: <c>ViewSession</c> normalises before writing to the wire.</para>
///
/// <para><b>Why this test collects events instead of counting them.</b> The claim is that a specific
/// sentence is written, so the observation has to be the logger. A version that asserted nothing and
/// passed would pass for a build with the call deleted — which is why the commit records the mutation
/// that removes it and the failure it produces:
/// <c>Assert.Single() Failure: The collection did not contain any matching items</c>.</para>
///
/// <para><b>The global logger is replaced, so this class runs alone.</b> <c>Log.Logger</c> is
/// process-wide and xunit parallelises test classes; pointing it at a collecting sink while another
/// class logs would swallow that class's output. The collection is declared
/// <c>DisableParallelization</c>, and the previous logger is restored in a <c>finally</c>.</para>
/// </remarks>
[Collection(nameof(CardLogCollection))]
public class SurfaceCardDuplicateKeyLogTests
{
    private const string Key = "greeting";

    [AvaloniaFact]
    public void Two_elements_on_one_key_produce_one_line_naming_the_winning_row()
    {
        var sink = new Collector();
        var previous = Log.Logger;
        Log.Logger = new LoggerConfiguration().MinimumLevel.Information().WriteTo.Sink(sink).CreateLogger();

        try
        {
            var card = new SurfaceCard();

            card.SetDocument(Document(
                new SurfaceTextElement { Key = Key, Row = 1 },
                new SurfaceTextElement { Key = Key, Row = 2 }));

            var line = Assert.Single(sink.Lines, text => text.Contains(Key, StringComparison.Ordinal));

            // The row that wins, the count, and the fact that the losers are still drawn. All three
            // are what a reader would otherwise have to reconstruct from the dictionary's behaviour.
            Assert.Contains("row 2", line, StringComparison.Ordinal);
            Assert.Contains("2 element", line, StringComparison.Ordinal);
        }
        finally
        {
            Log.Logger = previous;
        }
    }

    /// <summary>
    /// Distinct keys say nothing. Without this, a card that logged on every rebuild would pass the
    /// test above while making the line worthless.
    /// </summary>
    [AvaloniaFact]
    public void Distinct_keys_produce_no_line()
    {
        var sink = new Collector();
        var previous = Log.Logger;
        Log.Logger = new LoggerConfiguration().MinimumLevel.Information().WriteTo.Sink(sink).CreateLogger();

        try
        {
            var card = new SurfaceCard();

            card.SetDocument(Document(
                new SurfaceTextElement { Key = "a", Row = 1 },
                new SurfaceTextElement { Key = "b", Row = 2 }));

            Assert.DoesNotContain(sink.Lines, text => text.Contains("is claimed by", StringComparison.Ordinal));
        }
        finally
        {
            Log.Logger = previous;
        }
    }

    /// <summary>
    /// One line for one document, however many times it is drawn.
    /// </summary>
    /// <remarks>
    /// <see cref="SurfaceCard.Apply"/> rebuilds the cells, and the card rebuilds them again on a
    /// resize. Each rebuild is a fresh statement about the same document, so the count here is "one
    /// per application", not "one per key per lifetime". The assertion is exact rather than
    /// "at least one" because a version that logged per row would also satisfy "at least one".
    /// </remarks>
    [AvaloniaFact]
    public void Applying_the_same_document_twice_says_it_twice_and_no_more()
    {
        var sink = new Collector();
        var previous = Log.Logger;
        Log.Logger = new LoggerConfiguration().MinimumLevel.Information().WriteTo.Sink(sink).CreateLogger();

        try
        {
            var card = new SurfaceCard();
            var document = Document(
                new SurfaceTextElement { Key = Key, Row = 1 },
                new SurfaceTextElement { Key = Key, Row = 2 });

            // Through Apply rather than SetDocument, because this test is about how many times a
            // message that arrives is reported. SetDocument is what Apply forwards to; driving the
            // lower door would answer "the counter works" while leaving "one message, one line"
            // untested — and the two would differ the day Apply starts calling SetDocument twice.
            card.Apply(new SurfaceMessage(document));
            card.Apply(new SurfaceMessage(document));

            Assert.Equal(2, sink.Lines.Count(text => text.Contains(Key, StringComparison.Ordinal)));
        }
        finally
        {
            Log.Logger = previous;
        }
    }

    private static SurfaceDocument Document(params SurfaceElement[] elements) =>
        new() { Elements = [.. elements] };

    /// <summary>Collects rendered log lines so a test can read what was actually written.</summary>
    private sealed class Collector : ILogEventSink
    {
        private readonly List<string> _lines = [];

        public IReadOnlyList<string> Lines
        {
            get
            {
                lock (_lines)
                    return [.. _lines];
            }
        }

        public void Emit(LogEvent logEvent)
        {
            var text = logEvent.RenderMessage();

            lock (_lines)
                _lines.Add(text);
        }
    }
}

/// <summary>
/// Keeps the card's log-capturing tests from running beside anything else.
/// </summary>
/// <remarks>
/// They replace <c>Log.Logger</c>, which is process-wide. xunit runs test classes in parallel by
/// default, and a class that swaps a global logger has to be the only one running while it does.
/// </remarks>
[CollectionDefinition(nameof(CardLogCollection), DisableParallelization = true)]
public sealed class CardLogCollection;
