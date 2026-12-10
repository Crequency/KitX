using System;
using System.Collections.Generic;
using System.Linq;
using System.Text.Json;
using Avalonia.Controls;
using KitX.ToolKit.Contract.Surface;
using KitX.ToolKit.Contract.View;
using Serilog;

namespace KitX.ToolKit.View.Avalonia;

/// <summary>
/// A 390×845 card that renders a surface, and keeps it current as values change.
/// </summary>
/// <remarks>
/// <para><b>This file is the card's message dispatch and its public surface, and not much else.</b>
/// Everything that could be read on its own has been moved to a type that says what it does:
/// <see cref="SurfaceGridBuilder"/> turns a document into rows and cells,
/// <see cref="SurfaceCellFactory"/> builds the control a cell occupies,
/// <see cref="SurfaceValueFormatter"/> turns a JSON value into the line a cell shows,
/// <see cref="SurfaceFormState"/> holds what no control can (a <c>Select</c>'s pick, and the
/// "this write came from the renderer" flag), and <see cref="SurfaceConfirmOverlay"/> is the question
/// a <c>danger</c> button asks. What is left here is the one thing all of them answer to: the wire.</para>
///
/// <para><b>Empty rows are one slot tall.</b> A surface whose rows are 1 and 5 stands four slots taller
/// than one whose rows are 1 and 2: <c>row</c> is an ordinal, and ordinals have distance. The rule is
/// stated once, in <see cref="SurfaceLayout.SlotHeightOf"/>, and this card asks it rather than
/// restating it — see <see cref="SurfaceGridBuilder"/> for why that is a reversal of an earlier
/// decision and what still makes the completion criterion worth having.</para>
///
/// <para><b>This is a <c>Grid</c>, so it carries no border and no corner radius.</b> A background, yes —
/// <c>Grid.kitx-card</c> sets one from the theme. A frame around the card is the host's, and the
/// boundary is deliberate: a different frame is the host's business, a different card is not. The
/// card's type also matters — fifty call sites read this control as a <c>Grid</c> of rows.</para>
///
/// <para><b>Horizontal padding inside the card is 0, and that is a ruling rather than a default.</b>
/// The Surface design (§10.7) took it out on purpose: at 390 wide a four-column row gives each column
/// 91.5, and 16px on both sides would make it 83.5 — an 8.7% cut in body width, paid for "looking like
/// a card inside a card". The token <c>KitXCardPadding (16,12,16,16)</c> was deleted in <c>2683b2a</c>
/// for this reason. A third pass at it needs new evidence, not a fresh opinion.</para>
///
/// <para><b>This class holds a control tree, so it is stateful.</b> Every change comes in through
/// <see cref="Apply"/>, which is the one place a message becomes an edit:</para>
///
/// <code>
/// welcome           -> SetDocument + SetValue per key
/// surface           -> SetDocument
/// delta, value      -> SetValue
/// delta, removed    -> RemoveValue
/// delta, appended   -> AppendValue
/// cleared           -> ClearAll
/// </code>
///
/// <para><b>The renderer's change surface is exactly the wire protocol's change surface.</b> That
/// correspondence is the rule to test any sixth change method against: if a method here has no message
/// behind it, either the protocol is missing something or the renderer is growing an opinion it was
/// not given.</para>
///
/// <para><b>What this class does not do: remember values.</b> <see cref="SetDocument"/> rebuilds the
/// cells and carries over nothing that came from a key. A caller that wants the card to keep showing
/// values after a document change sends them again. The alternative — an internal <c>_lastKnown</c>
/// map — would be a second source of truth beside the protocol's, and it would go stale the first time
/// a <c>delta</c> was missed, silently. The one exception is the four editing kinds, whose contents
/// exist nowhere else (Q88): their in-progress user input is carried, because no one else could resend
/// it.</para>
///
/// <para><b>What this class assumes about its input: that Q88 has already been applied.</b>
/// <c>SurfaceValidator.ValidateEditing</c> strips a declared key from an editing element and reports
/// <c>surface.element.key-ignored</c>; this renderer does not run that step. So registration is by
/// <c>Key</c>, not by kind, and on an unnormalised document a keyed <c>Switch</c> is registered and
/// <see cref="SetValue"/> writes into a control the person may be typing in. That path is pinned by
/// <c>A_switch_with_a_key_shows_that_keys_value_as_a_tick_box</c>: a wrong picture is reported, and an
/// absent one is not, so the visible reading is the one taken.</para>
/// </remarks>
public sealed class SurfaceCard : Grid, ISurfaceCellHost
{
    /// <summary>The cells this card has built, by declared key, for the parts that carry state.</summary>
    private readonly Dictionary<string, SurfaceCell> _cells = new(StringComparer.Ordinal);

    /// <summary>Cells that declare a <c>name</c>: the ones that can contribute to an event.</summary>
    private readonly Dictionary<string, SurfaceCell> _names = new(StringComparer.Ordinal);

    /// <summary>Selects whose candidates come from a key, grouped by that key.</summary>
    /// <remarks>
    /// Grouped rather than one-per-key because one list can feed several cells, and a dictionary of
    /// single cells would silently update only the last one registered. A list with static
    /// <c>options</c> never appears here: two candidate sources for one control is the disagreement
    /// this map exists to make impossible.
    /// </remarks>
    private readonly Dictionary<string, List<SelectCell>> _optionSources = new(StringComparer.Ordinal);

    /// <summary>The picks and projection state no control of this card can hold.</summary>
    private readonly SurfaceFormState _form = new();

    /// <summary>The question a <c>danger</c> button asks before anything is sent.</summary>
    private readonly SurfaceConfirmOverlay _confirm;

    private readonly SurfaceGridBuilder _grid;

    // The class names this renderer puts on the controls it builds. Each one is half of a fact whose
    // other half is a selector in Themes/KitX.axaml; that file ships inside this assembly precisely so
    // the two halves cannot drift into different repositories. A test walks a full card's visual tree
    // and asserts every one of these has a selector, which is what turns "somebody renamed a string"
    // from silent into red.
    internal const string ThemedCard = "kitx-card";
    internal const string ThemedText = "kitx-text";

    /// <summary>A line of text drawn as a title: larger, bolder, primary colour.</summary>
    internal const string ThemedTitle = "kitx-title";

    /// <summary>A line of text drawn as a caption: smaller, secondary colour.</summary>
    internal const string ThemedCaption = "kitx-caption";
    internal const string ThemedField = "kitx-field";
    internal const string ThemedListGroup = "kitx-list-group";

    // The four below only appear while a danger confirmation is open. They are listed here with the
    // rest rather than beside the overlay because the rule that binds them is the same one: every
    // class this assembly puts on a control needs a selector in the shipped theme, and a test walks
    // both the resting card and the confirming card to check it.
    internal const string ThemedScrim = "kitx-scrim";
    internal const string ThemedDialog = "kitx-dialog";
    internal const string ThemedDialogTitle = "kitx-dialog-title";
    internal const string ThemedDialogBody = "kitx-dialog-body";

    public SurfaceCard()
    {
        Width = SurfaceMetrics.CardWidth;

        // A floor, not a size. The card is at least one screen tall — a short document still fills the
        // card, which is what the confirmation scrim spanning it depends on — and grows past that when
        // the document is taller.
        //
        // It used to be `Height = CardHeight`, which made the card claim 845 no matter what it drew.
        // Measured with twelve rows and a six-slot List: `DesiredSize` came out 390x845 while the
        // lowest child's bottom sat at 1088. A control whose DesiredSize disagrees with what it paints
        // misleads every layout that consults it; that is the defect, and scrolling inside a fixed
        // frame would have hidden it rather than fixed it.
        //
        // `Height` is therefore left unset, which means it is NaN: the card has no height of its own,
        // only a floor under whatever its content asks for. That is worth stating because NaN is what
        // a caller trips over — `card.Height` cannot be handed to Measure or Arrange (they throw
        // `Cannot call Measure using a size with NaN values`), and the answer such a caller wants is
        // `DesiredSize.Height` after a measure, or `MinHeight` when the question is really "one
        // screen".
        MinHeight = SurfaceMetrics.CardHeight;

        // Layout rounding OFF, and this is not a cosmetic preference.
        //
        // Avalonia rounds each grid row up to the next whole pixel by default. A row declared as 64
        // comes out at 65, and the error compounds per row rather than staying a constant: three rows
        // of 64 measure 195, not 192. The renderer's completion criterion compares Top differences
        // against SurfaceLayout's arithmetic, and that arithmetic multiplies slot counts by a whole
        // number of pixels — so with rounding on, the two sides diverge by one pixel per row above the
        // element. Turning it off is the honest choice rather than widening the test's tolerance.
        UseLayoutRounding = false;

        Classes.Add(ThemedCard);

        _confirm = new SurfaceConfirmOverlay(this);
        _grid = new SurfaceGridBuilder(new SurfaceCellFactory(this));
    }

    /// <summary>
    /// Applies one message from the view protocol, which is the only way this card changes.
    /// </summary>
    /// <param name="message">A server-to-client message.</param>
    /// <exception cref="NotSupportedException">
    /// The message travels the other way. A client-to-server message reaching a renderer means the
    /// wiring is wrong, and throwing says so at the point of the mistake — a <c>default: break</c>
    /// would turn that same mistake into "the interface does nothing".
    /// </exception>
    /// <remarks>
    /// <para><b>This method caches nothing.</b> It translates one message into one of the five changes
    /// and returns. Any state kept here would make the card a second <c>ToolkitView</c> — and the
    /// assertion that a document change leaves key-bound cells empty is what keeps it from happening
    /// by accident.</para>
    ///
    /// <para><b>An applied <c>surface</c> message empties every key-bound cell.</b> That is not a
    /// defect in this method: the message carries a document and no values, so after rebuilding there
    /// is nothing to show until the caller sends values again. The gap is the protocol's, and this is
    /// where it becomes assertable rather than merely written down.</para>
    /// </remarks>
    public void Apply(ViewMessage message)
    {
        ArgumentNullException.ThrowIfNull(message);

        switch (message)
        {
            case WelcomeMessage welcome:
                SetDocument(welcome.Surface);

                foreach (var (key, value) in welcome.Values)
                    SetValue(key, value);

                break;

            case SurfaceMessage surface:
                SetDocument(surface.Surface);
                break;

            case DeltaMessage { Value: null } removal:
                RemoveValue(removal.Key);
                break;

            case DeltaMessage { Appended: true } append:
                AppendValue(append.Key, append.Value!.Value);
                break;

            case DeltaMessage delta:
                SetValue(delta.Key, delta.Value);
                break;

            case ClearedMessage:
                ClearAll();
                break;

            // The other four travel client to server, or are replies to something this side sent.
            case ConnectMessage:
            case CommandMessage:
            case AckedReply:
            case RejectedReply:
            case ListMessage:
            case ToolkitsMessage:
            default:
                throw new NotSupportedException(
                    $"a renderer does not consume {message.GetType().Name}; it travels the other way, "
                    + "or it is a reply to a request this side did not make");
        }
    }

    /// <summary>
    /// Rebuilds the cells for a surface document: which cells exist and where they sit.
    /// </summary>
    /// <param name="document">The surface to lay out.</param>
    /// <remarks>
    /// <para><b>Cells, not contents.</b> This method decides how many rows there are, how tall each one
    /// is, and which element stands in which cell. It does not decide what each cell shows: a
    /// <c>Text</c>, a <c>List</c>, or a <c>Button</c>'s contents from the document aside, starts empty
    /// and waits for <see cref="SetValue"/>.</para>
    ///
    /// <para><b>Why nothing is carried over, except the four editing kinds.</b> A caller that keeps
    /// values across a document change sends them again — it is the party that has them, and the
    /// protocol says so. Carrying them here would mean this class held a copy of state the server
    /// owns, and a copy that is only ever refreshed by a message the card does not see is a copy that
    /// goes wrong quietly. Q88's four kinds are the exception because nobody else can resend what the
    /// person has typed.</para>
    /// </remarks>
    public void SetDocument(SurfaceDocument document)
    {
        ArgumentNullException.ThrowIfNull(document);

        // A confirmation describes a button that may not survive this rebuild. Dismissing first is the
        // lesser evil: confirming an action that no longer exists is worse than dropping the click,
        // because the person believes they approved something and nothing was sent.
        _confirm.Dismiss();

        // Captured before the tree goes away. Only the editing kinds contribute: they are the ones
        // whose contents have no other home. They are read through their own InputName rather than
        // through any dictionary, because that is the identity their value uploads under.
        var carriedInput = new Dictionary<string, object?>(StringComparer.Ordinal);

        foreach (var cell in _names.Values)
            if (cell.InputName is { } name && cell.LocalInput() is { } local)
                carriedInput[name] = local;

        Children.Clear();
        RowDefinitions.Clear();
        ColumnDefinitions.Clear();
        _cells.Clear();
        _names.Clear();
        _form.Clear();

        // Every map keyed by an element of the document is emptied here, and this one is no exception.
        // It holds ComboBox instances the lines above have just detached: leaving them behind means the
        // key still "feeds a Select", so SetValue and RemoveValue both reach a control nobody can see
        // and the cells this rebuild just built never receive the value. What the reader gets is a
        // blank cell with the value sitting in the projection.
        _optionSources.Clear();

        var built = _grid.Build(this, document.Elements, carriedInput);

        // Two elements claiming one key: only the last one registered reaches `_cells`, so a value
        // under that key is shown on one cell and silently missing from the other. The card still
        // draws both — this is a statement about where values land, not a reason to refuse a
        // document — but it is said out loud, once per document, because nothing else in this process
        // sees the document as it actually arrived (the server normalises before sending).
        ReportRepeatedKeys([.. built.Select(entry => entry.Element)]);

        foreach (var (element, cell) in built)
        {
            // Only cells that declare a key are registered for values. An editing element has no key
            // at all: it is not showing a value, it is where a value comes from, and registering one
            // would let SetValue and ClearAll write into what the person is typing.
            if (!string.IsNullOrEmpty(element.Key))
                _cells[element.Key] = cell;

            // Name is a separate field from Key and is not defaulted from it: a cell may show one
            // stored value and upload its input under another word, and a cell that declares neither
            // contributes nothing.
            if (!string.IsNullOrEmpty(element.Name))
                _names[element.Name] = cell;

            // Static wins: a picker that declares its own options is never fed by a key, so the
            // validator and the renderer cannot end up describing different lists.
            if (cell is SelectCell select
                && element is SurfaceSelectElement picker
                && picker.Options.Count == 0
                && !string.IsNullOrEmpty(picker.OptionsKey))
            {
                if (!_optionSources.TryGetValue(picker.OptionsKey, out var feeding))
                    _optionSources[picker.OptionsKey] = feeding = [];

                feeding.Add(select);
            }
        }

        // The card is at least one screen tall; a short document fills fewer slots than that, and the
        // rest of the card is simply empty. That empty part still needs a row, because the confirmation
        // scrim spans rows and would otherwise stop at the last laid-out row — leaving the bottom of the
        // card uncovered while the dialog claims to be modal over the card.
        //
        // Star rather than a computed pixel height: this row is "whatever is left", and writing the
        // remainder out by hand would make it a second, silently-drifting statement of CardHeight.
        RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
    }

    /// <summary>
    /// Shows one value in the cells bound to <paramref name="key"/>, or clears them.
    /// </summary>
    /// <param name="key">The declared key.</param>
    /// <param name="value">
    /// The value, or <see langword="null"/> when the key has none. Null is a normal state, not an
    /// error: <c>welcome.values</c> carries only keys that have values, and
    /// <c>delta{removed:true}</c> produces exactly this.
    /// </param>
    /// <remarks>
    /// <para><b>The parameter is nullable for a reason worth stating.</b> A non-null
    /// <c>JsonElement</c> has no way to say "no value" — <c>default(JsonElement)</c> is
    /// <see cref="JsonValueKind.Undefined"/>, which is neither JSON null nor absent, and reaching
    /// <c>GetRawText()</c> on it throws. The protocol already models this correctly:
    /// <c>DeltaMessage.Value</c> is <c>JsonElement?</c>.</para>
    ///
    /// <para><b>One key can feed a picker and be shown by a cell, and both are updated.</b> The
    /// candidate update used to <c>return</c> as soon as the key fed any list, on the reading that a
    /// key is one thing. A document may declare <c>Select(optionsKey: "sessions")</c> and
    /// <c>Text(key: "sessions")</c> at once, and the early return left the text cell empty while the
    /// value sat in the projection — the same silent shape as the stale-map defect, one branch
    /// over.</para>
    ///
    /// <para><b>SetValue replaces; it does not merge.</b> For a <c>List</c> that means the array is
    /// swapped whole and its scroll position goes to the top. Appending is a different message and
    /// takes a different path, <see cref="AppendValue"/>.</para>
    /// </remarks>
    public void SetValue(string key, JsonElement? value)
    {
        ArgumentNullException.ThrowIfNull(key);

        FeedCandidates(key, value);

        if (_cells.TryGetValue(key, out var cell))
            cell.Show(value);
    }

    /// <summary>Swaps the candidate list of every <c>Select</c> that takes its options from a key.</summary>
    /// <remarks>
    /// <para><b>The value does not change.</b> A session list refreshing is not a statement about which
    /// session the person picked; it only changes what the drop-down can offer. Clearing the selection
    /// here would make the renderer decide that the pick is no longer valid, which is the server's
    /// call, not the renderer's.</para>
    ///
    /// <para><b>A key that is not an array offers nothing, rather than failing.</b> The candidates of a
    /// <c>Select</c> are an array by definition; a scalar under that key means the value is not usable
    /// as a list, and an empty drop-down says exactly that.</para>
    /// </remarks>
    private void FeedCandidates(string key, JsonElement? value)
    {
        if (!_optionSources.TryGetValue(key, out var lists))
            return;

        var candidates = value is { ValueKind: JsonValueKind.Array } array
            ? array.EnumerateArray().Select(SurfaceValueFormatter.Scalars).ToArray()
            : [];

        foreach (var select in lists)
            select.ReplaceCandidates(candidates);
    }

    /// <summary>What a <c>Select</c> currently offers, in order. Used by tests and diagnostics.</summary>
    internal IReadOnlyList<string> CandidatesOf(string key) =>
        _optionSources.TryGetValue(key, out var lists) && lists.Count > 0
            ? lists[0].Candidates
            : [];

    /// <summary>
    /// Adds one entry to the end of every cell bound to <paramref name="key"/>.
    /// </summary>
    /// <remarks>
    /// <para><b>A different path from <see cref="SetValue"/>, and the difference is the point.</b>
    /// Appending never replaces the scrolling content, so the reader's position survives because
    /// nothing was swapped underneath it. Folding append into replace would make every client re-read
    /// the whole value per appended line — O(n²) for exactly the log-shaped keys streams exist for —
    /// and, worse here, would jump the reader back to the top on every new line.</para>
    ///
    /// <para><b>A key can stream candidates as well as entries.</b> An array can be delivered item by
    /// item, and a <c>Select</c> whose <c>optionsKey</c> is that key has to grow with it — otherwise a
    /// session picker is fed only by full replacements and an appending producer leaves it empty.</para>
    ///
    /// <para>There is deliberately no "replace but keep the scroll offset" behaviour. That is a third
    /// semantic, and a renderer that picks it silently would be answering a question the protocol
    /// never asked.</para>
    /// </remarks>
    public void AppendValue(string key, JsonElement item)
    {
        ArgumentNullException.ThrowIfNull(key);

        if (_optionSources.TryGetValue(key, out var lists))
            foreach (var select in lists)
                select.AppendCandidate(SurfaceValueFormatter.Scalars(item));

        if (_cells.TryGetValue(key, out var cell))
            cell.Append(item);
    }

    /// <summary>Removes the value shown in every cell bound to <paramref name="key"/>.</summary>
    /// <remarks>
    /// <para>The cell stays. Removing a value removes what the cell shows, not the cell — the same rule
    /// that makes an empty <c>Text</c> occupy its slot.</para>
    ///
    /// <para><b>The two branches both run.</b> A key that feeds a picker is cleared <em>and</em> any
    /// cell showing the same key is cleared; the early return this used to have was the same defect as
    /// <see cref="SetValue"/>'s, one line further down. The picker's own clearing goes through
    /// <see cref="SelectCell.ReplaceCandidates"/> so the projection guard covers the
    /// <c>SelectionChanged</c> echo — an unguarded clear records "nothing was picked" over a pick the
    /// card is entitled to keep.</para>
    /// </remarks>
    public void RemoveValue(string key)
    {
        ArgumentNullException.ThrowIfNull(key);

        if (_optionSources.TryGetValue(key, out var lists))
            foreach (var select in lists)
                select.ReplaceCandidates([]);

        if (_cells.TryGetValue(key, out var cell))
            cell.Show(null);
    }

    /// <summary>Empties every cell this card holds.</summary>
    /// <remarks>
    /// <para><b>The cells stay.</b> <c>cleared</c> means the toolkit's keys are gone, not that the card
    /// has no layout — a rebuild here would also lose whatever the user had typed into an editing
    /// control, which is the one thing that cannot be re-sent.</para>
    ///
    /// <para><b>The <c>Select</c> candidates are emptied with them.</b> <c>cleared</c> says every key
    /// lost its value, so a drop-down fed by one of those keys is offering rows the server no longer
    /// has. The map that says which key feeds which picker survives, because that is a fact about the
    /// document rather than about the data: a workflow that writes a new array afterwards is a
    /// <c>delta</c>, and it has to reach the picker that is still on screen.</para>
    /// </remarks>
    public void ClearAll()
    {
        foreach (var lists in _optionSources.Values)
            foreach (var select in lists)
                select.ReplaceCandidates([]);

        foreach (var cell in _cells.Values)
            cell.Show(null);
    }

    /// <summary>The current text of a cell, for tests and for carrying input across a rebuild.</summary>
    /// <remarks>
    /// Not part of the change surface — it reads, it does not mutate. It exists so a test can ask "what
    /// is on screen" without reaching into control types it would otherwise have to know.
    /// </remarks>
    public string? ShownTextOf(string key) =>
        _cells.TryGetValue(key, out var cell) ? cell.Read() : null;

    /// <summary>
    /// Writes one log line per key that more than one element claims, naming the row that wins.
    /// </summary>
    /// <remarks>
    /// <para><b>Once per document, not per frame.</b> <see cref="SetDocument"/> runs again every time a
    /// surface arrives or the card is rebuilt; each of those is a separate statement that <em>this</em>
    /// document has a repeated key, so repeating the line within one call would be the noise version of
    /// the same fact.</para>
    ///
    /// <para><b>Why the renderer and not the validator.</b> They answer different questions about
    /// different documents. <c>SurfaceValidator</c> sees the file and reports to the editor; this sees
    /// what came over the wire, which is not the same thing — <c>ViewSession</c> normalises before
    /// sending, dropping keys the validator rejected, so a repeated key that survives to here is one
    /// the server let through.</para>
    ///
    /// <para><b>Why the last row wins, said plainly.</b> It is not a rule anybody chose: <c>_cells</c>
    /// is a dictionary, so the second write to a key replaces the first. Naming the winning row is what
    /// makes that behaviour something a reader can check rather than something they have to know.</para>
    /// </remarks>
    private static void ReportRepeatedKeys(IReadOnlyList<SurfaceElement> elements)
    {
        var repeated = elements
            .Where(element => !string.IsNullOrEmpty(element.Key))
            .GroupBy(element => element.Key!, StringComparer.Ordinal)
            .Where(group => group.Count() > 1);

        foreach (var group in repeated)
        {
            // The last element in cell-building order is the one `_cells` ended up with: the second
            // write to a key replaces the first. That order is rows ascending, then the order the file
            // lists a row's elements -- which is the order this method is handed.
            var winner = group.Last();

            Log.Warning(
                "[SurfaceCard] key {Key} is claimed by {Count} elements; only the one on row {Row} "
                + "receives its value, the rest stay on the card showing nothing",
                group.Key, group.Count(), winner.Row);
        }
    }

    /// <summary>Raised when the person at the card does something the card declares.</summary>
    /// <remarks>
    /// One event per declared name, all carrying the same snapshot. See <see cref="SurfaceEvent"/> for
    /// why they are not bundled.
    /// </remarks>
    public event EventHandler<SurfaceEvent>? SomethingHappened;

    /// <summary>Raises one event per declared name, each carrying the card's current values.</summary>
    internal void RaiseEvents(IReadOnlyList<string> eventNames)
    {
        if (eventNames.Count == 0)
            return;

        var values = CollectNamedValues();

        foreach (var name in eventNames)
            SomethingHappened?.Invoke(this, new SurfaceEvent(SurfaceEvent.KindOf(name), values));
    }

    /// <summary>
    /// Every named value on the card right now, ready to travel with an event.
    /// </summary>
    /// <remarks>
    /// <para><b>Keyed by <c>name</c>, and only elements that declare one contribute.</b> A display
    /// element with no name is not part of an upload, and a button has nothing of its own to send.
    /// Reading the control rather than the store is deliberate: what the person typed is in the control
    /// and has never been stored.</para>
    ///
    /// <para><b>What each kind contributes is the cell's own answer.</b>
    /// <see cref="SurfaceCell.UploadValue"/> keeps the JSON shape beside the control that produced it,
    /// instead of this method switching on control types a second time.</para>
    /// </remarks>
    private IReadOnlyDictionary<string, JsonElement> CollectNamedValues()
    {
        var values = new Dictionary<string, JsonElement>(StringComparer.Ordinal);

        foreach (var (name, cell) in _names)
            if (cell.UploadValue() is { } present)
                values[name] = present;

        return values;
    }

    /// <summary>The form values, as the cell host sees them.</summary>
    SurfaceFormState ISurfaceCellHost.Form => _form;

    /// <summary>A picker's selection changed; record it, unless this is the renderer's own write.</summary>
    void ISurfaceCellHost.SelectionChanged(SelectCell cell, string? chosen) =>
        _form.Remember(cell.InputName, chosen);

    /// <summary>Enter in an <c>Input</c> that declares events.</summary>
    void ISurfaceCellHost.InputSubmitted(SurfaceInputElement element) => RaiseEvents(element.Events);

    /// <summary>A button was pressed: ask first when it is dangerous, otherwise raise at once.</summary>
    /// <remarks>
    /// <b>This is a routing decision, not a filter.</b> <see cref="RaiseEvents"/> is not told about
    /// emphasis at all, and it is still called on the confirming path — by the dialog's Continue handler
    /// instead of by the button. Keeping the decision outside the raise is what lets it stay "send what
    /// has already been decided", with no second reason to change.
    /// </remarks>
    void ISurfaceCellHost.ButtonPressed(SurfaceButtonElement element)
    {
        if (element.Emphasis == "danger")
        {
            _confirm.Show(element.Events, element.Label);

            return;
        }

        RaiseEvents(element.Events);
    }

    /// <summary>
    /// How many slots this element's row has to be tall enough for.
    /// </summary>
    /// <remarks>
    /// <para><b>One rule, stated once.</b> This used to be a second copy of
    /// <c>SurfaceLayout.SlotCountOf</c>, kept separate on purpose so the completion criterion could not
    /// be correct by construction. The copy drifted with the rule it mirrored; the rule now lives in
    /// <see cref="SurfaceLayout"/>, where its own tests pin it, and this is a call rather than a
    /// restatement. <see cref="SurfaceGridBuilder"/>'s remarks explain what still makes the geometric
    /// criterion worth having.</para>
    ///
    /// <para><b><c>internal</c> rather than <c>private</c>, for the coverage test.</b> That test has to
    /// ask this renderer, for every element kind the contract declares, both "how many slots" and "can
    /// you draw it" — and it can only ask if it can see them. <c>internal</c> plus an
    /// <c>InternalsVisibleTo</c> keeps them out of the published surface.</para>
    /// </remarks>
    internal static int SlotsFor(SurfaceElement element) =>
        SurfaceLayout.SlotCountOf(element, SurfaceMetrics.ListSlotCount);

    /// <summary>Builds the control for one element, or throws when this renderer has no view for it.</summary>
    /// <remarks>
    /// <para><b>Throwing rather than returning null, and the difference is the whole point.</b> A null
    /// return makes "not implemented" look like "implemented but empty" — the card draws a gap and
    /// nobody is told. A renderer that does not recognise a document should refuse it, not silently
    /// drop a cell out of it.</para>
    ///
    /// <para><b>Every control is exactly one slot tall, whatever it holds.</b> The empty state of a text
    /// field and the filled state of one are the same height, because the field owns a slot the way any
    /// other element does — a value decides what the cell shows, not whether the cell is there
    /// (§10.2.1.1).</para>
    ///
    /// <para><b>A cell is built empty and filled later.</b> Everything this method returns starts with
    /// nothing in it: a <c>List</c> gets an empty scroll panel, a <c>Text</c> an empty label, a
    /// <c>Select</c> no selection. The values arrive through the five change methods, which is where the
    /// protocol puts them.</para>
    ///
    /// <para><b><c>internal</c> so the coverage and control-metrics tests can call it.</b> They need the
    /// real thing rather than a copy of its list of controls: a duplicated list is a second answer to
    /// "what does a Switch look like", and the two drift without either going red.</para>
    /// </remarks>
    internal Control CreateView(SurfaceElement element) =>
        new SurfaceCellFactory(this).Create(element).View;
}
