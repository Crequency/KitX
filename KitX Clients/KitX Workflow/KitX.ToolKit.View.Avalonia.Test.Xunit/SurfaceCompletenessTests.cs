using System;
using System.Collections.Generic;
using System.Linq;
using System.Text.Json;
using Avalonia;
using Avalonia.Controls;
using Avalonia.Headless.XUnit;
using Avalonia.Input;
using Avalonia.Interactivity;
using Avalonia.VisualTree;
using KitX.ToolKit.Contract.Surface;
using KitX.ToolKit.Contract.View;
using KitX.ToolKit.View;
using Xunit;

namespace KitX.ToolKit.View.Avalonia.Test.Xunit;

/// <summary>
/// The four element fields the contract declares and the renderer used to ignore, plus the three card
/// behaviours that only appear when two of them meet.
/// </summary>
/// <remarks>
/// <para><b>Why this file is one file and not five.</b> Each case below is a promise the contract made
/// before the renderer kept it: <c>Input.events</c>, <c>Number.{min,max,step,decimals}</c>,
/// <c>Text.format</c>, <c>List.{itemTitle,itemSubtitle}</c> — declared, serialised, round-tripped by
/// every wire test, and read by nothing. A field nothing reads is not "unimplemented": it is a document
/// an author can write that draws something else, silently. Keeping the five together is what makes
/// "this contract field is now read" one reviewable claim.</para>
///
/// <para><b>The other three are the card's own state, which is where the silent defects live.</b> One
/// key feeding a <c>Select</c> and a <c>Text</c>, a <c>cleared</c> that has to put a button's label
/// back, and the question a <c>danger</c> button asks — each was a branch that returned early, and each
/// early return is invisible: no exception, no log line, just a cell that stays blank or a dialog that
/// keeps asking after the person said no.</para>
/// </remarks>
public sealed class SurfaceCompletenessTests
{
    private static JsonElement Json(string literal) => JsonDocument.Parse(literal).RootElement.Clone();

    private static SurfaceDocument Doc(params SurfaceElement[] elements) => new()
    {
        Elements = elements,
    };

    /// <summary>Builds the card, lays it out inside the shared window, and returns it.</summary>
    /// <remarks>
    /// One window for the class, shown once: a templated control has no template until the visual tree
    /// reaches a root, and the editing kinds, the list and the dialog are all templated. Swapping the
    /// card is cheaper than a window per case and avoids the "nine windows stacked" problem the layout
    /// tests write down.
    /// </remarks>
    private static SurfaceCard Card(SurfaceDocument document)
    {
        var card = new SurfaceCard();

        card.SetDocument(document);

        var window = Host;

        window.Content = card;

        return Relayout(card);
    }

    private static SurfaceCard Relayout(SurfaceCard card)
    {
        var window = Host;

        window.Measure(new Size(SurfaceMetrics.CardWidth, SurfaceMetrics.CardHeight));
        window.Arrange(new Rect(0, 0, SurfaceMetrics.CardWidth, SurfaceMetrics.CardHeight));
        window.UpdateLayout();

        return card;
    }

    private static Window Host
    {
        get
        {
            if (_host is not null)
                return _host;

            _host = new Window { Width = SurfaceMetrics.CardWidth, Height = SurfaceMetrics.CardHeight };
            _host.Show();

            return _host;
        }
    }

    private static Window? _host;

    private static T CellOfType<T>(SurfaceCard card) where T : Control =>
        card.GetVisualDescendants().OfType<T>().Single();

    private static void Press(Button button) =>
        button.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));

    // ── Input.events: Enter submits ─────────────────────────────────────────────────────

    /// <summary>
    /// Enter in an <c>Input</c> that declares events raises them, and no other key does.
    /// </summary>
    /// <remarks>
    /// <para><b>The contract says why this exists.</b> <c>SurfaceInputElement.Events</c> is "for the
    /// submit-on-Enter case, where the control itself is what fires" — the same shape a button has,
    /// because the question ("what can this thing send?") is the same. An input that only feeds a
    /// button's event does not declare one, and must stay silent: a field that submitted on every
    /// keystroke would spawn a flow per character.</para>
    ///
    /// <para><b>The names come from the element, never from this renderer.</b> A renderer that
    /// invented <c>"Submit"</c> would be declaring a trigger the document never did, and the mismatch
    /// would only show up as a flow that never runs.</para>
    /// </remarks>
    [AvaloniaFact]
    public void Enter_in_an_input_that_declares_events_raises_them_and_other_keys_do_not()
    {
        var card = Card(Doc(new SurfaceInputElement
        {
            Row = 1,
            Name = "barcode",
            Events = ["scan"],
        }));

        var box = CellOfType<TextBox>(card);

        var sent = new List<SurfaceEvent>();

        card.SomethingHappened += (_, raised) => sent.Add(raised);

        box.Text = "978-7-111";

        // A key that is not Enter is not a gesture. Typed into the box, it must produce nothing.
        box.RaiseEvent(new KeyEventArgs { RoutedEvent = InputElement.KeyDownEvent, Key = Key.A });

        Assert.Empty(sent);

        box.RaiseEvent(new KeyEventArgs { RoutedEvent = InputElement.KeyDownEvent, Key = Key.Enter });

        var raisedEvent = Assert.Single(sent);

        Assert.Equal("event:scan", raisedEvent.Kind);

        // The payload carries what the person typed, which is the half that makes the event useful.
        Assert.Equal("978-7-111", raisedEvent.Values["barcode"].GetString());
    }

    /// <summary>An <c>Input</c> with no declared events stays silent when Enter is pressed.</summary>
    /// <remarks>
    /// The negative half. Wiring Enter unconditionally would be the easy implementation and would make
    /// every input in every document a submit button — a change nobody asked for and no test would
    /// otherwise catch, because the positive case passes either way.
    /// </remarks>
    [AvaloniaFact]
    public void Enter_in_an_input_that_declares_nothing_raises_nothing()
    {
        var card = Card(Doc(new SurfaceInputElement { Row = 1, Name = "barcode" }));

        var box = CellOfType<TextBox>(card);

        var sent = new List<SurfaceEvent>();

        card.SomethingHappened += (_, raised) => sent.Add(raised);

        box.RaiseEvent(new KeyEventArgs { RoutedEvent = InputElement.KeyDownEvent, Key = Key.Enter });

        Assert.Empty(sent);
    }

    // ── Number.{min,max,step,decimals} ─────────────────────────────────────────────────

    /// <summary>
    /// The four numeric hints land on the four properties the spinner already has.
    /// </summary>
    /// <remarks>
    /// <para><b>Asserted as properties rather than as text, deliberately.</b> What the <c>TextBox</c>
    /// inside a <c>NumericUpDown</c> displays is the control's formatting, not this renderer's; a test
    /// that read the text would be asserting the platform. What the renderer owes the document is that
    /// <c>min</c> became <c>Minimum</c>, and that is what is read here.</para>
    ///
    /// <para><b><c>decimals</c> becomes <c>FormatString</c>, not a rounding of the value.</b> The
    /// document states how many digits to show; rounding the value the person may keep typing would
    /// lose information the server has, which is the one thing a renderer must not do.</para>
    /// </remarks>
    [AvaloniaFact]
    public void The_four_number_hints_reach_the_spinner()
    {
        var card = Card(Doc(new SurfaceNumberElement
        {
            Row = 1,
            Name = "quantity",
            Min = 1,
            Max = 10,
            Step = 0.5,
            Decimals = 2,
        }));

        var spinner = CellOfType<NumericUpDown>(card);

        Assert.Equal(1m, spinner.Minimum);
        Assert.Equal(10m, spinner.Maximum);
        Assert.Equal(0.5m, spinner.Increment);
        Assert.Equal("F2", spinner.FormatString);
    }

    /// <summary>Hints the document leaves out leave the control's own defaults alone.</summary>
    /// <remarks>
    /// <b>Absent is not zero.</b> Writing <c>0</c> into <c>Minimum</c> for an undeclared bound would
    /// silently forbid every negative number — a document that said nothing about a range would acquire
    /// one, and the author would have no way to see where it came from.
    /// </remarks>
    [AvaloniaFact]
    public void A_number_with_no_hints_keeps_the_controls_own_bounds()
    {
        var card = Card(Doc(new SurfaceNumberElement { Row = 1, Name = "quantity" }));

        var spinner = CellOfType<NumericUpDown>(card);

        Assert.Equal(decimal.MinValue, spinner.Minimum);
        Assert.Equal(decimal.MaxValue, spinner.Maximum);
        Assert.Equal(1m, spinner.Increment);
        Assert.True(string.IsNullOrEmpty(spinner.FormatString));
    }

    // ── Text.format ────────────────────────────────────────────────────────────────────

    /// <summary>
    /// The three hints render the value, and a value the hint does not fit still reaches the screen.
    /// </summary>
    /// <remarks>
    /// <para><b>Invariant, not the reader's culture, and that is the renderer's decision.</b> The
    /// contract explains why the hint is a word rather than a format string: the value arrives as JSON
    /// and the renderer knows its locale, so the author is not asked to guess one. Which rendering this
    /// renderer picks must not depend on the process culture either, because a card is compared across
    /// machines — two runs that draw "10-12-2026" and "12/10/2026" make a pixel diff meaningless. So
    /// dates are ISO and the percentage separator is a dot.</para>
    ///
    /// <para><b>The three degradations are in the same test as the three renderings.</b> A formatter
    /// that threw on a bad hint would refuse the whole card over one user-edited cell; a formatter that
    /// silently blanked it would be worse, because it looks like a value that was never set.</para>
    /// </remarks>
    [AvaloniaFact]
    public void A_texts_format_renders_percent_date_and_datetime_and_degrades_gracefully()
    {
        var card = Card(Doc(
            new SurfaceTextElement { Row = 1, Key = "ratio", Format = "percent" },
            new SurfaceTextElement { Row = 2, Key = "day", Format = "date" },
            new SurfaceTextElement { Row = 3, Key = "at", Format = "datetime" },
            new SurfaceTextElement { Row = 4, Key = "plain" },
            new SurfaceTextElement { Row = 5, Key = "notADay", Format = "date" },
            new SurfaceTextElement { Row = 6, Key = "notANumber", Format = "percent" }));

        card.SetValue("ratio", Json("0.425"));
        card.SetValue("day", Json("\"2026-12-10T09:12:00Z\""));
        card.SetValue("at", Json("\"2026-12-10T09:12:00Z\""));
        card.SetValue("plain", Json("\"as written\""));
        card.SetValue("notADay", Json("\"soon\""));
        card.SetValue("notANumber", Json("\"not a number\""));

        Assert.Equal("42.5%", card.ShownTextOf("ratio"));
        Assert.Equal("2026-12-10", card.ShownTextOf("day"));
        Assert.Equal("2026-12-10 09:12", card.ShownTextOf("at"));
        Assert.Equal("as written", card.ShownTextOf("plain"));

        // Degradation, not failure: the value is shown as the text it is.
        Assert.Equal("soon", card.ShownTextOf("notADay"));
        Assert.Equal("not a number", card.ShownTextOf("notANumber"));
    }

    // ── List.{itemTitle,itemSubtitle} ──────────────────────────────────────────────────

    /// <summary>
    /// An object array renders the declared properties, and a scalar array still renders.
    /// </summary>
    /// <remarks>
    /// <para><b>Both lines on one row, joined with an em dash.</b> Two <c>TextBlock</c>s per entry would
    /// halve the number of entries a six-slot list shows and would make "what does this list display"
    /// a question with two answers per row. One line keeps <c>ShownTextOf</c> meaning one entry.</para>
    ///
    /// <para><b>A scalar array with an <c>itemTitle</c> that names nothing is the second case, and it
    /// is not a corner.</b> It is what the demo's session list is: <c>["09:12 · 41 秒", …]</c> with
    /// <c>itemTitle: "startedAt"</c> left over from an earlier shape. Dropping the entries because the
    /// property does not exist would draw an empty list for a document that holds three rows.</para>
    /// </remarks>
    [AvaloniaFact]
    public void A_list_renders_the_declared_item_title_and_subtitle()
    {
        var card = Card(Doc(new SurfaceListElement
        {
            Row = 1,
            Key = "sessions",
            ItemTitle = "startedAt",
            ItemSubtitle = "duration",
        }));

        card.SetValue("sessions", Json("""
            [
              {"startedAt":"09:12","duration":"41 s"},
              {"startedAt":"09:14","duration":"38 s"}
            ]
            """));

        Assert.Equal("09:12 — 41 s\n09:14 — 38 s", card.ShownTextOf("sessions"));
    }

    [AvaloniaFact]
    public void A_scalar_list_with_an_item_title_that_names_nothing_still_renders_its_entries()
    {
        var card = Card(Doc(new SurfaceListElement
        {
            Row = 1,
            Key = "sessions",
            ItemTitle = "startedAt",
            ItemSubtitle = "duration",
        }));

        card.SetValue("sessions", Json("[\"09:12 · 41 秒\",\"09:14 · 38 秒\"]"));

        Assert.Equal("09:12 · 41 秒\n09:14 · 38 秒", card.ShownTextOf("sessions"));
    }

    /// <summary>
    /// A list keeps the newest thousand entries and no more, on both the replace and the append path.
    /// </summary>
    /// <remarks>
    /// <para><b>The limit is the server's ring, and the equality is asserted rather than assumed.</b>
    /// <c>ToolkitView.AppendLimit</c> and the data store's ring both keep 1000; a renderer that kept
    /// every appended item would draw a list the server has already forgotten the start of, and the
    /// divergence would only appear as a scrollbar with more to scroll than the data plane
    /// acknowledges. Two constants in two assemblies cannot be kept equal by a comment, so this test
    /// is what keeps them equal.</para>
    ///
    /// <para><b>Trimming drops the oldest, not the newest.</b> That is what the ring does. Draining the
    /// other end would freeze the list at whatever it held when it filled up — the one behaviour a log
    /// must not have — and the assertion below reads the first and last line so the direction is
    /// pinned, not just the count.</para>
    /// </remarks>
    [AvaloniaFact]
    public void A_list_keeps_the_newest_thousand_entries()
    {
        Assert.Equal(ToolkitView.AppendLimit, SurfaceMetrics.ListEntryLimit);

        var card = Card(Doc(new SurfaceListElement { Row = 1, Key = "log" }));

        var tooMany = string.Join(",", Enumerable.Range(1, 1200).Select(i => $"\"row {i}\""));

        card.SetValue("log", Json($"[{tooMany}]"));
        Relayout(card);

        var replaced = Lines(card.ShownTextOf("log"));

        Assert.Equal(SurfaceMetrics.ListEntryLimit, replaced.Length);

        // The newest thousand of a 1..1200 array is 201..1200.
        Assert.Equal("row 201", replaced[0]);
        Assert.Equal("row 1200", replaced[^1]);

        // Appending to a full list drops the oldest and keeps the new one.
        card.AppendValue("log", Json("\"row 1201\""));
        Relayout(card);

        var appended = Lines(card.ShownTextOf("log"));

        Assert.Equal(SurfaceMetrics.ListEntryLimit, appended.Length);
        Assert.Equal("row 202", appended[0]);
        Assert.Equal("row 1201", appended[^1]);
    }

    private static string[] Lines(string? shown) =>
        string.IsNullOrEmpty(shown) ? [] : shown.Split('\n');

    // ── One key feeding two kinds ──────────────────────────────────────────────────────

    /// <summary>
    /// A key that feeds a <c>Select</c> and is also shown by a <c>Text</c> reaches both, and removing it
    /// clears both without losing the pick.
    /// </summary>
    /// <remarks>
    /// <para><b>The early return this pins was invisible.</b> <c>SetValue</c> asked "does this key feed
    /// any Select" first and returned when the answer was yes, on the reading that a key is one thing.
    /// A document may declare <c>Select(optionsKey: "sessions")</c> and <c>Text(key: "sessions")</c> at
    /// once, and the text cell then stayed blank with the value sitting in the projection.</para>
    ///
    /// <para><b>The removal half is the same branch, one line further down, plus a second failure.</b>
    /// Clearing a key that feeds a picker has to empty the candidates <em>and</em> keep the pick: the
    /// list changing under a person is not a statement that their choice stopped being valid. The
    /// projection guard is what stops the control's <c>SelectionChanged</c> echo from recording
    /// "nothing was picked" over the value, so the check below presses a button and reads the payload
    /// rather than reading the control — the control shows a placeholder by design.</para>
    /// </remarks>
    [AvaloniaFact]
    public void A_key_that_feeds_a_select_and_a_text_updates_both_and_a_removal_keeps_the_pick()
    {
        var card = Card(Doc(
            new SurfaceSelectElement { Row = 1, Name = "mode", OptionsKey = "choices" },
            new SurfaceTextElement { Row = 2, Key = "choices" },
            new SurfaceButtonElement { Row = 3, Label = "Submit", Events = ["Submit"] }));

        card.SetValue("choices", Json("[\"fast\",\"safe\"]"));
        Relayout(card);

        // Both, from one message.
        Assert.Equal(["fast", "safe"], card.CandidatesOf("choices"));
        Assert.Equal("[\"fast\",\"safe\"]", card.ShownTextOf("choices"));

        var picker = CellOfType<ComboBox>(card);

        picker.SelectedItem = "safe";
        Relayout(card);

        card.RemoveValue("choices");
        Relayout(card);

        // The candidates are gone and so is the text: the removal reached both cells.
        Assert.Empty(card.CandidatesOf("choices"));
        Assert.Equal(string.Empty, card.ShownTextOf("choices"));

        // But the pick survives, and still uploads.
        SurfaceEvent? sent = null;

        card.SomethingHappened += (_, raised) => sent = raised;

        Press(CellOfType<Button>(card));

        Assert.Equal("safe", sent?.Values["mode"].GetString());
    }

    // ── cleared ───────────────────────────────────────────────────────────────────────

    /// <summary>
    /// <c>cleared</c> empties the drop-down candidates and puts a button's own label back.
    /// </summary>
    /// <remarks>
    /// <para><b>A button's label is the document's, and a value that replaced it is not.</b> A keyed
    /// button is not a shape the validator produces, but a renderer handed one must still be able to
    /// clear it, and "remember whatever <c>Content</c> held" would put the last value back — a card that
    /// looks repopulated after a clear, with nothing saying where the text came from.</para>
    ///
    /// <para><b>The candidates have to be emptied with the values.</b> <c>cleared</c> says every key
    /// lost its value, so a drop-down offering rows derived from one of those keys is offering
    /// something the server no longer has. The map that says which key feeds which picker survives,
    /// because that is a fact about the document: a workflow that writes a new array afterwards sends
    /// a <c>delta</c>, and it has to reach the picker still on screen.</para>
    /// </remarks>
    [AvaloniaFact]
    public void Clearing_every_key_empties_the_candidates_and_restores_a_buttons_label()
    {
        var card = Card(Doc(
            new SurfaceButtonElement { Row = 1, Key = "banner", Label = "Scan", Events = ["scan"] },
            new SurfaceSelectElement { Row = 2, Name = "mode", OptionsKey = "choices" }));

        card.SetValue("banner", Json("\"stopped\""));
        card.SetValue("choices", Json("[\"fast\"]"));
        Relayout(card);

        Assert.Equal("stopped", card.ShownTextOf("banner"));
        Assert.Equal(["fast"], card.CandidatesOf("choices"));

        card.ClearAll();
        Relayout(card);

        // The document's label, not the value that had replaced it.
        Assert.Equal("Scan", card.ShownTextOf("banner"));
        Assert.Empty(card.CandidatesOf("choices"));

        // The registration survives, so a later value still feeds the picker that is on screen.
        card.SetValue("choices", Json("[\"slow\"]"));
        Relayout(card);

        Assert.Equal(["slow"], card.CandidatesOf("choices"));
    }

    // ── A document that cannot be laid out as written ─────────────────────────────────

    /// <summary>
    /// A row of zero, a negative row and a zero weight are drawn rather than refused.
    /// </summary>
    /// <remarks>
    /// <para><b>The document is user-edited and arrives over a wire, so these are numbers someone can
    /// type.</b> A <c>row: 0</c> reaches Avalonia's Grid as an index it is entitled to reject, and it
    /// rejects with <see cref="ArgumentException"/> — which refuses the whole card over one cell. The
    /// same is true of a negative weight, which becomes a star value the layout system cannot divide.
    /// </para>
    ///
    /// <para><b>Clamping is the reading that keeps the element on screen.</b> A row of zero means "the
    /// first row" (there is no zeroth), and a weight of zero means "one part of the row" (a column with
    /// no width is not a column). The alternative — dropping the element — would draw a card with a
    /// hole in it and nothing saying why.</para>
    ///
    /// <para><b>The List is the case that matters.</b> It is clamped to row 1 as well, so its six slots
    /// have to be counted on row 1; a clamp applied to placement but not to the slot arithmetic would
    /// give it a one-slot row and clip it to 64 pixels.</para>
    /// </remarks>
    [AvaloniaFact]
    public void A_document_with_row_zero_and_weight_zero_is_drawn_rather_than_refused()
    {
        var card = Card(Doc(
            new SurfaceTextElement { Row = 0, Weight = 0, Key = "first" },
            new SurfaceListElement { Row = -3, Weight = -1, Key = "rows" },
            new SurfaceTextElement { Row = 1, Key = "second" }));

        // All three landed in row 1, which is as tall as its tallest element.
        Assert.Equal(SurfaceMetrics.ListSlotCount * SurfaceMetrics.SlotHeight, card.RowDefinitions[0].ActualHeight, 0.5);
        Assert.Equal(3, CardProbe.Elements(card).Count);

        card.SetValue("rows", Json("[\"one\",\"two\"]"));
        Relayout(card);

        Assert.Equal("one\ntwo", card.ShownTextOf("rows"));
    }

    // ── The confirmation overlay ──────────────────────────────────────────────────────

    /// <summary>
    /// Escape cancels the confirmation, and the rows behind it are out of the tab order until it closes.
    /// </summary>
    /// <remarks>
    /// <para><b>A scrim that only blocks the pointer is half a modal.</b> The card's buttons stay in
    /// the tab order, so Tab reaches the dangerous button behind the dialog and Space presses it: the
    /// confirmation asks about a click it never saw, and the one it was asking about has already been
    /// sent. Taking the rows out of tab navigation while the question is open is the other half, and
    /// Escape is what makes "no" reachable before the person has found the Cancel button.</para>
    ///
    /// <para><b>Both directions are asserted.</b> The rows are back in the tab order after the dialog
    /// closes: a fix that froze them and forgot to unfreeze would pass the first half and leave a card
    /// nobody can Tab through for the rest of the session.</para>
    /// </remarks>
    [AvaloniaFact]
    public void Escape_cancels_the_confirmation_and_the_rows_are_only_frozen_while_it_is_open()
    {
        var card = Card(Doc(
            new SurfaceTextElement { Row = 1, Key = "title" },
            new SurfaceButtonElement
            {
                Row = 2, Label = "End the batch", Events = ["End"], Emphasis = "danger",
            }));

        var sent = new List<SurfaceEvent>();

        card.SomethingHappened += (_, raised) => sent.Add(raised);

        var row = CardProbe.Rows(card)[1];

        Assert.Equal(KeyboardNavigationMode.Continue, KeyboardNavigation.GetTabNavigation(row));

        Press(CellOfType<Button>(card));

        var scrim = card.Children.OfType<Panel>().Single(p => p.Classes.Contains(SurfaceCard.ThemedScrim));

        Assert.Equal(KeyboardNavigationMode.None, KeyboardNavigation.GetTabNavigation(row));
        Assert.False(row.IsHitTestVisible);

        // Raised on the dialog's Cancel button, which is what a focused control inside the scrim would
        // receive — the card's tunnel handler is what turns it into a cancellation.
        var cancel = scrim.GetVisualDescendants().OfType<Button>()
            .Single(b => (string?)b.Content == "Cancel");

        cancel.RaiseEvent(new KeyEventArgs { RoutedEvent = InputElement.KeyDownEvent, Key = Key.Escape });

        Assert.Null(card.Children.OfType<Panel>().SingleOrDefault(p => p.Classes.Contains(SurfaceCard.ThemedScrim)));
        Assert.Empty(sent);

        // Unfrozen, back to whatever the document drew with.
        Assert.Equal(KeyboardNavigationMode.Continue, KeyboardNavigation.GetTabNavigation(row));
        Assert.True(row.IsHitTestVisible);
    }

    /// <summary>The Cancel button holds the focus as soon as the question opens.</summary>
    /// <remarks>
    /// <b>Focus starts on the safe answer.</b> A dialog that focused Continue would turn the Enter key
    /// still in the air from opening it into the irreversible action — the one gesture a confirmation
    /// must not accept as consent.
    /// </remarks>
    [AvaloniaFact]
    public void The_confirmation_focuses_its_cancel_button_when_it_opens()
    {
        var card = Card(Doc(new SurfaceButtonElement
        {
            Row = 1, Label = "End the batch", Events = ["End"], Emphasis = "danger",
        }));

        Press(CellOfType<Button>(card));

        var scrim = card.Children.OfType<Panel>().Single(p => p.Classes.Contains(SurfaceCard.ThemedScrim));

        var cancel = scrim.GetVisualDescendants().OfType<Button>()
            .Single(b => (string?)b.Content == "Cancel");

        Assert.True(cancel.IsFocused, "the Cancel button should hold the focus while the question is open");
    }
}
