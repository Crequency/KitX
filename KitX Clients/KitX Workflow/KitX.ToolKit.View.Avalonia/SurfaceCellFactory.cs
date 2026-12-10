using System;
using System.Collections.Generic;
using System.Linq;
using System.Text.Json;
using Avalonia;
using Avalonia.Automation;
using Avalonia.Controls;
using Avalonia.Controls.Primitives;
using Avalonia.Input;
using Avalonia.Layout;
using KitX.ToolKit.Contract.Surface;

namespace KitX.ToolKit.View.Avalonia;

/// <summary>
/// What a cell needs from the card it belongs to: the form values, and the three gestures that are
/// not the cell's own business.
/// </summary>
/// <remarks>
/// <b>Callbacks rather than a back-reference to <see cref="SurfaceCard"/>.</b> A cell that could reach
/// the card could reach the document, the rows and the confirmation overlay, and the next convenience
/// added there would be a second way to raise an event. These four members are the whole contract a
/// cell has with its owner, and every one of them is a gesture the card already had.
/// </remarks>
internal interface ISurfaceCellHost
{
    /// <summary>The picks made on <c>Select</c> cells, shared by every cell on one card.</summary>
    SurfaceFormState Form { get; }

    /// <summary>A <c>Select</c> cell's selection changed, with the value it now holds.</summary>
    void SelectionChanged(SelectCell cell, string? chosen);

    /// <summary>The person pressed Enter in an <c>Input</c> that declares events.</summary>
    void InputSubmitted(SurfaceInputElement element);

    /// <summary>A button was pressed, including the ones that have to ask first.</summary>
    void ButtonPressed(SurfaceButtonElement element);
}

/// <summary>
/// One cell of a card: the control it occupies, and the three operations the protocol can perform on
/// it — show a value, read what it shows, hand back what the person typed.
/// </summary>
/// <remarks>
/// <para><b>Strongly typed, and that is the point of the split.</b> Before this type the card found
/// its way back from a cell to the control inside it with <c>GetVisualDescendants()</c> — a list
/// container was a <c>Border</c> and the scroller inside it was looked up by walking the tree, once
/// per value and once per append. A tree walk answers "the first ScrollViewer under here", which is a
/// different question from "the one this cell was built with", and the difference is exactly a cell
/// that silently stopped updating. Each subclass below holds the control it built.</para>
///
/// <para><b>Every operation has a default, and the defaults are the honest answer for most kinds.</b>
/// A <c>Text</c> cell shows a value and has no local input; a <c>Switch</c> has input and cannot show
/// a stored one. The base class says "nothing" for both, and each kind overrides what it actually
/// does — so "this kind does not support that" is visible as an absent override rather than as a
/// <c>switch</c> arm that throws somewhere else.</para>
/// </remarks>
internal abstract class SurfaceCell
{
    protected SurfaceCell(Control view) => View = view;

    /// <summary>The control this cell occupies its grid column with.</summary>
    internal Control View { get; }

    /// <summary>The editing identity the value uploads under, or null.</summary>
    /// <remarks>
    /// Only the four editing kinds answer: their input has no other home, so a rebuild has to carry
    /// it forward by this name. A <c>Text</c> or a <c>List</c> is filled by whoever holds the values.
    /// </remarks>
    internal virtual string? InputName => null;

    /// <summary>Puts a value into the cell, or clears it when there is none.</summary>
    /// <remarks>
    /// The four editing kinds deliberately throw here. They show what the person entered, and a value
    /// from the session must never reach them; a document that gives one a <c>key</c> registers it in
    /// the card's table, and this is where that shows up as a defect rather than as a swallowed
    /// write.
    /// </remarks>
    internal abstract void Show(JsonElement? value);

    /// <summary>What the cell currently displays, or null when it displays nothing.</summary>
    internal virtual string? Read() => null;

    /// <summary>The person's in-progress input, for the kinds whose contents live only in the control.</summary>
    internal virtual object? LocalInput() => null;

    /// <summary>The JSON this cell contributes to an event's payload, or null when it contributes none.</summary>
    /// <remarks>
    /// Strings keep their text, switches keep their bool, numbers keep their decimal as a JSON number,
    /// and a <c>Select</c> keeps its recorded value — which is not always what the control shows, since
    /// a value absent from the candidates appears as a placeholder. Uploading what the control displays
    /// would silently drop such a value.
    /// </remarks>
    internal virtual JsonElement? UploadValue() => null;

    /// <summary>Puts a carried local input back into a freshly built cell.</summary>
    internal virtual void RestoreLocal(object? local)
    {
    }

    /// <summary>Adds one entry to the end of the cell, for the one kind that has entries.</summary>
    internal virtual void Append(JsonElement item)
    {
    }

    /// <summary>Replaces what a <c>Select</c> offers, keeping whatever it already holds.</summary>
    internal virtual void ReplaceCandidates(IReadOnlyList<string> candidates)
    {
    }

    /// <summary>Adds one candidate to a <c>Select</c>, for a key that arrives as a stream.</summary>
    internal virtual void AppendCandidate(string candidate)
    {
    }
}

/// <summary>A cell that only displays what it is told: one slot tall, no template of its own.</summary>
/// <remarks>
/// <para><b>It starts empty rather than showing its key.</b> An earlier version put the key in the
/// label as visible placeholder text, which meant a card with no values showed a column of key names
/// and looked populated. That is worse than looking empty: it says the toolkit has data when the only
/// thing it has is a declaration.</para>
///
/// <para><b><c>Text</c> is the only kind that measures outside a window</b>, because it has no
/// template. That is worth remembering when a failure looks like "this element is zero tall".</para>
/// </remarks>
internal sealed class TextCell : SurfaceCell
{
    private readonly TextBlock _label;
    private readonly SurfaceTextElement _element;

    internal TextCell(SurfaceTextElement element) : base(Label(element.Role))
    {
        _element = element;
        _label = (TextBlock)View;
    }

    internal override void Show(JsonElement? value) =>
        _label.Text = SurfaceValueFormatter.Format(value, _element.Format);

    internal override string? Read() => _label.Text;

    /// <summary>A line of text: one slot tall, inset to the control's own top edge.</summary>
    /// <remarks>
    /// <b>Vertical placement is <c>Top</c> plus a margin, not <c>Center</c>.</b> Q100's criterion is
    /// <c>Top − cellTop == (SlotHeight − FieldHeight) / 2</c>, which on a K-slot cell is not the
    /// centre of the cell — a line centred in a six-slot list row would sit 176 pixels down, in the
    /// middle of the list beside it.
    /// </remarks>
    private static TextBlock Label(string? role)
    {
        var block = new TextBlock
        {
            Text = string.Empty,
            VerticalAlignment = VerticalAlignment.Top,
            Height = SurfaceMetrics.FieldHeight,
            Margin = new Thickness(0, SurfaceMetrics.FieldInset, 0, 0),
        };

        block.Classes.Add(ClassForRole(role));

        return block;
    }

    /// <summary>
    /// The class a line of text carries for its <c>role</c>.
    /// </summary>
    /// <remarks>
    /// <b>Only the class changes.</b> Height, margin and slot are the same for all three, so a line
    /// promoted to a title keeps its bounds — the same rule <c>emphasis</c> follows for buttons: if
    /// appearance could move an element, <c>row</c> would stop being the only thing that decides
    /// position. An unrecognised word draws as body text, which is also the default.
    /// </remarks>
    private static string ClassForRole(string? role) => role?.ToLowerInvariant() switch
    {
        "title" => SurfaceCard.ThemedTitle,
        "caption" => SurfaceCard.ThemedCaption,
        _ => SurfaceCard.ThemedText,
    };
}

/// <summary>A button: something the person presses, labelled and one slot tall.</summary>
/// <remarks>
/// <para><b>A label is not a button.</b> The two differ in more than appearance: a button is focusable,
/// it is in the tab order, it raises a click, and assistive technology announces it as something to
/// activate. Drawing one as a <c>TextBlock</c> produces a card where the only interactive element is
/// unreachable by keyboard — and every layout test would still pass.</para>
///
/// <para><b>The default label is kept, because a value can replace it.</b> A button only reaches this
/// path when a document gives it a <c>key</c>, which the validator does not produce but a renderer
/// must survive. Showing a value writes the value into <c>Content</c>; clearing it has to put the
/// document's own label back, and "remember whatever was there" would leak the value into the next
/// card with no way to tell that it had.</para>
/// </remarks>
internal sealed class ButtonCell : SurfaceCell
{
    private readonly Button _button;
    private readonly SurfaceButtonElement _element;
    private readonly ISurfaceCellHost _host;

    internal ButtonCell(SurfaceButtonElement element, ISurfaceCellHost host) : base(Pressed(element, host))
    {
        _element = element;
        _host = host;
        _button = (Button)View;
    }

    /// <summary>The label the document declared, which clearing a value restores.</summary>
    internal string DefaultLabel => _element.Label;

    internal override void Show(JsonElement? value) =>
        _button.Content = value is { } present ? SurfaceValueFormatter.Scalars(present) : DefaultLabel;

    internal override string? Read() => _button.Content?.ToString() ?? string.Empty;

    private static Button Pressed(SurfaceButtonElement element, ISurfaceCellHost host)
    {
        var button = new Button
        {
            Content = element.Label,
            HorizontalAlignment = HorizontalAlignment.Stretch,
            HorizontalContentAlignment = HorizontalAlignment.Center,
        };

        // The click is wired here rather than by whoever hosts the card: the card knows which names
        // this button declares, and asking a host to read the document back to find out would mean
        // two parties deciding what a click means.
        //
        // A danger button is the one case where the click does not raise straight away. That is a
        // routing decision, not a filter: Raise is not told about emphasis at all, and it is still
        // called on the confirming path — by the dialog's Continue handler instead of by the button.
        button.Click += (_, _) => host.ButtonPressed(element);

        // Emphasis is a class, not a size. Setting a font weight or a margin here would make the
        // three values differ in Bounds, and then `row` would stop being the only thing that decides
        // where a card's contents sit. Nothing below touches geometry.
        button.Classes.Add(element.Emphasis switch
        {
            "primary" => "kitx-primary",
            "danger" => "kitx-danger",
            _ => "kitx-button",
        });

        AutomationProperties.SetName(button, element.Label);

        return (Button)Pin(button);
    }

    /// <summary>Q100's geometry: 32 tall, <c>FieldInset</c> below the cell top.</summary>
    internal static Control Pin(Control control)
    {
        control.Height = SurfaceMetrics.FieldHeight;
        control.VerticalAlignment = VerticalAlignment.Top;
        control.Margin = new Thickness(0, SurfaceMetrics.FieldInset, 0, 0);

        return control;
    }
}

/// <summary>Free-text entry for one key, with Enter as an optional submit gesture.</summary>
/// <remarks>
/// <para><b><c>Key.Enter</c> and nothing else.</b> An input that only feeds a button's event does not
/// need this; it exists for the submit-on-Enter case the contract calls out, where the control itself
/// is what fires. The event names come from the element, never from a word this renderer chose — a
/// renderer that invented <c>"Submit"</c> would be declaring a trigger the document never did.</para>
///
/// <para><b>The key is marked handled.</b> A single-line <c>TextBox</c> would not insert a newline for
/// Enter anyway, but leaving the event unhandled would let a host or a parent panel act on the same
/// press — the card would submit, and so would whatever surrounds it.</para>
/// </remarks>
internal sealed class InputCell : SurfaceCell
{
    private readonly TextBox _box;

    internal InputCell(SurfaceInputElement element, ISurfaceCellHost host)
        : base(Box(element, host))
    {
        _box = (TextBox)View;
    }

    internal override string? InputName =>
        string.IsNullOrEmpty(_box.Name) ? null : _box.Name;

    internal override void Show(JsonElement? value) => throw CannotShow(_box);

    internal override object? LocalInput() => _box.Text;

    internal override JsonElement? UploadValue() =>
        JsonSerializer.SerializeToElement(_box.Text ?? string.Empty);

    internal override void RestoreLocal(object? local)
    {
        if (local is string text)
            _box.Text = text;
    }

    private static TextBox Box(SurfaceInputElement element, ISurfaceCellHost host)
    {
        var box = new TextBox();

        box.Classes.Add(SurfaceCard.ThemedField);

        if (!string.IsNullOrEmpty(element.Name))
            AutomationProperties.SetName(box, element.Name);

        // Enter is wired on the events, not on the name. A field can submit without contributing a
        // value — an input whose text is only there to trigger something — and folding the two together
        // would make the gesture depend on a field that has nothing to do with it.
        if (element.Events.Count > 0)
            box.KeyDown += (_, e) =>
            {
                if (e.Key != Key.Enter)
                    return;

                e.Handled = true;

                host.InputSubmitted(element);
            };

        return (TextBox)ButtonCell.Pin(box);
    }

    /// <summary>The refusal every editing kind shares, with the control's name in it.</summary>
    internal static NotSupportedException CannotShow(Control cell) =>
        new("no way to show a value in " + cell.GetType().Name
            + " — an editing control is never registered for values");
}

/// <summary>
/// Numeric entry, with the four bounds the document can declare.
/// </summary>
/// <remarks>
/// <para><b>The four hints map onto the four properties the control already has.</b> <c>min</c> and
/// <c>max</c> are the spinner's bounds, <c>step</c> its increment, and <c>decimals</c> the precision it
/// displays. None of them changes the cell's geometry: a bounded spinner is the same 32 pixels as an
/// unbounded one, so this is the one editing kind whose declared fields can be applied without
/// touching the layout rule.</para>
///
/// <para><b>An inverted range is ignored rather than thrown.</b> A document that says
/// <c>min: 10, max: 0</c> is a mistake the author should see, but refusing the whole card over one
/// field is worse than drawing a spinner without bounds — and the control itself would throw on the
/// assignment, which would surface as a blank card with no cell at all. Applying neither is the
/// reading that keeps the element on screen.</para>
/// </remarks>
internal sealed class NumberCell : SurfaceCell
{
    private readonly NumericUpDown _spinner;

    internal NumberCell(SurfaceNumberElement element) : base(Spinner(element))
    {
        _spinner = (NumericUpDown)View;
    }

    internal override string? InputName =>
        string.IsNullOrEmpty(_spinner.Name) ? null : _spinner.Name;

    internal override void Show(JsonElement? value) => throw InputCell.CannotShow(_spinner);

    internal override object? LocalInput() => _spinner.Value;

    internal override JsonElement? UploadValue() =>
        JsonSerializer.SerializeToElement(_spinner.Value);

    internal override void RestoreLocal(object? local)
    {
        if (local is decimal number)
            _spinner.Value = number;
    }

    private static NumericUpDown Spinner(SurfaceNumberElement element)
    {
        var spinner = new NumericUpDown();

        spinner.Classes.Add(SurfaceCard.ThemedField);

        if (!string.IsNullOrEmpty(element.Name))
            AutomationProperties.SetName(spinner, element.Name);

        if (Bounded(element))
        {
            spinner.Minimum = (decimal)element.Min!.Value;
            spinner.Maximum = (decimal)element.Max!.Value;
        }
        else
        {
            if (Finite(element.Min))
                spinner.Minimum = (decimal)element.Min!.Value;

            if (Finite(element.Max))
                spinner.Maximum = (decimal)element.Max!.Value;
        }

        if (Finite(element.Step) && element.Step!.Value > 0)
            spinner.Increment = (decimal)element.Step.Value;

        if (element.Decimals is { } decimals)
            spinner.FormatString = "F" + Math.Clamp(decimals, 0, 10);

        return (NumericUpDown)ButtonCell.Pin(spinner);
    }

    /// <summary>Whether both bounds are declared and they describe a range the control can hold.</summary>
    private static bool Bounded(SurfaceNumberElement element) =>
        Finite(element.Min) && Finite(element.Max) && element.Min!.Value <= element.Max!.Value;

    private static bool Finite(double? value) => value is { } number && double.IsFinite(number);
}

/// <summary>
/// A drop-down whose candidates come either from the document or from a declared key.
/// </summary>
/// <remarks>
/// <para><b>The authoritative value lives in <see cref="SurfaceFormState"/>, not in the control.</b>
/// Measured in Avalonia 11.3.13: swapping <c>ItemsSource</c> drops a selection the new list does not
/// contain, and assigning <c>SelectedItem</c> to an absent value leaves it null. The selection is
/// therefore a <em>projection</em> of the value, and when the list cannot express it the projection is
/// the placeholder — the value still travels, which is the behaviour that matters.</para>
///
/// <para><b>One place decides "is this value in the list".</b> <see cref="Project"/> is that place:
/// the person picking a row does not need it (they picked something by construction in the list), but
/// a rebuild and a candidate swap both do, and writing the judgement twice is how one of them ends up
/// out of date.</para>
/// </remarks>
internal sealed class SelectCell : SurfaceCell
{
    private readonly ComboBox _combo;
    private readonly SurfaceFormState _form;

    internal SelectCell(SurfaceSelectElement element, ISurfaceCellHost host)
        : base(Chooser(element, host, out var combo, out var form))
    {
        _combo = combo;
        _form = form;

        // Wired after the fields exist, so the handler can name the cell it belongs to. The card
        // records the pick under the element's name; the cell is what knows which control raised it.
        _combo.SelectionChanged += (_, _) =>
            host.SelectionChanged(this, _combo.SelectedItem?.ToString());
    }

    internal override string? InputName =>
        string.IsNullOrEmpty(_combo.Name) ? null : _combo.Name;

    internal override void Show(JsonElement? value) => throw InputCell.CannotShow(_combo);

    internal override object? LocalInput() => _form.SelectionOf(InputName);

    internal override JsonElement? UploadValue() =>
        _form.SelectionOf(InputName) is { } chosen
            ? JsonSerializer.SerializeToElement(chosen)
            : null;

    /// <summary>What this picker currently offers, in order.</summary>
    internal IReadOnlyList<string> Candidates =>
        _combo.ItemsSource is { } source
            ? source.Cast<object?>().Select(item => item?.ToString() ?? string.Empty).ToArray()
            : [];

    internal override void RestoreLocal(object? local)
    {
        var carried = local as string;

        _form.Restore(InputName, carried);

        Project(carried);
    }

    /// <summary>Swaps the candidates, keeping whatever the cell already holds.</summary>
    /// <remarks>
    /// <b>The swap itself raises <c>SelectionChanged</c></b> — the control clears a selection the new
    /// list does not contain — so the guard has to cover the swap, not just the projection that
    /// follows. Wrapping only the projection left the echo of the swap reaching the record and
    /// writing the empty string over the pick.
    /// </remarks>
    internal override void ReplaceCandidates(IReadOnlyList<string> candidates)
    {
        using (_form.Silence())
            _combo.ItemsSource = candidates;

        // Re-apply what the cell holds so a value that is still offered becomes a selection again,
        // and one that is not becomes a placeholder. Without this the control would be showing
        // whatever survived the swap.
        Project(_form.SelectionOf(InputName));
    }

    /// <summary>Adds one candidate to the end, for a key that arrives as a stream.</summary>
    /// <remarks>
    /// A list of candidates is an array, and an array can also be delivered item by item — the same
    /// message shape a log key uses. Appending is not the same operation as replacing: the existing
    /// candidates stay, the pick stays, and the cap is the renderer's one limit for a list.
    /// </remarks>
    internal override void AppendCandidate(string candidate)
    {
        var existing = _combo.ItemsSource?.Cast<object?>().Select(item => item?.ToString() ?? string.Empty).ToList()
                       ?? [];

        existing.Add(candidate);

        if (existing.Count > SurfaceMetrics.ListEntryLimit)
            existing.RemoveRange(0, existing.Count - SurfaceMetrics.ListEntryLimit);

        ReplaceCandidates(existing);
    }

    /// <summary>
    /// Makes the control display a value, as a selection when the list contains it and as a
    /// placeholder otherwise.
    /// </summary>
    /// <remarks>
    /// <para><b>The projection is made silent first, and that is not a detail.</b> Every assignment
    /// below can raise <c>SelectionChanged</c> — swapping a list drops the selection, and clearing one
    /// does too — so an unguarded projection writes the empty string over the value it is in the
    /// middle of projecting. The person's pick was "two"; the list no longer offers it; the
    /// projection says so with a placeholder; and the echo would have said "nothing was picked".</para>
    ///
    /// <para><b>Clearing first matters.</b> The control refuses a foreign selection but keeps an old
    /// one if it is still a member of the new list.</para>
    /// </remarks>
    internal void Project(string? text)
    {
        using var _ = _form.Silence();

        var candidates = _combo.ItemsSource;

        if (text is not null && candidates is not null)
            foreach (var candidate in candidates)
                if (candidate is not null && string.Equals(candidate.ToString(), text, StringComparison.Ordinal))
                {
                    _combo.SelectedItem = candidate;
                    _combo.PlaceholderText = string.Empty;

                    return;
                }

        _combo.SelectedItem = null;
        _combo.PlaceholderText = text ?? string.Empty;
    }

    private static ComboBox Chooser(
        SurfaceSelectElement element, ISurfaceCellHost host, out ComboBox combo, out SurfaceFormState form)
    {
        combo = new ComboBox
        {
            ItemsSource = element.Options,
            PlaceholderText = string.Empty,
        };

        combo.Classes.Add(SurfaceCard.ThemedField);

        form = host.Form;

        if (!string.IsNullOrEmpty(element.Name))
            AutomationProperties.SetName(combo, element.Name);

        return (ComboBox)ButtonCell.Pin(combo);
    }
}

/// <summary>A boolean toggle. Contributes its value under <c>name</c>; reads no key.</summary>
/// <remarks>
/// <c>CheckBox</c> derives from <c>Button</c>, so an arm ordering that put <c>Button</c> first would
/// treat every tick box as a label — measured: <c>SetValue("armed", true)</c> left
/// <c>IsChecked</c> at false and set <c>Content</c> to "true". That is why this kind has a cell of its
/// own rather than sharing the button's.
/// </remarks>
internal sealed class SwitchCell : SurfaceCell
{
    private readonly CheckBox _tick;

    internal SwitchCell(SurfaceSwitchElement element) : base(Tick(element))
    {
        _tick = (CheckBox)View;
    }

    internal override string? InputName =>
        string.IsNullOrEmpty(_tick.Name) ? null : _tick.Name;

    internal override void Show(JsonElement? value) =>
        _tick.IsChecked = value is { } present && present.ValueKind switch
        {
            JsonValueKind.True => true,
            JsonValueKind.False => false,

            // Not a bool at all: the control cannot express it, and pretending it can would show a
            // tick for a value that is not true.
            _ => false,
        };

    internal override object? LocalInput() => _tick.IsChecked;

    internal override JsonElement? UploadValue() =>
        JsonSerializer.SerializeToElement(_tick.IsChecked ?? false);

    internal override void RestoreLocal(object? local)
    {
        if (local is bool isChecked)
            _tick.IsChecked = isChecked;
    }

    private static CheckBox Tick(SurfaceSwitchElement element)
    {
        var tick = new CheckBox();

        tick.Classes.Add(SurfaceCard.ThemedField);

        if (!string.IsNullOrEmpty(element.Name))
            AutomationProperties.SetName(tick, element.Name);

        return (CheckBox)ButtonCell.Pin(tick);
    }
}

/// <summary>
/// A <c>List</c>: a group container filling the K slots its row was given, with a scroller inside it.
/// </summary>
/// <remarks>
/// <para><b>The container fills the row; the scroller fills the container.</b> Q99 made the cell a
/// <c>Border</c> rather than the scroller so the container could take the whole K-slot area. The
/// scroller then has to fill that area too — it used to be pinned to one slot (64px) at the
/// container's top, which left a 384px box drawing its entries into the top 64 pixels and a
/// scrollbar nobody could reach below it. A six-slot list that visually shows one slot's worth of
/// content is not a shorter list, it is a broken one.</para>
///
/// <para><b>The rows are built directly rather than handed to an <c>ItemsControl</c>.</b> An
/// <c>ItemsControl</c> with a bare <c>string[]</c> source produces no item containers without a data
/// template, so its measured extent stays zero and the scroll region has nothing to scroll — which
/// reads as "this list does not overflow" rather than as a missing template.</para>
///
/// <para><b>There is no title.</b> <c>SurfaceListElement</c> carries only <c>itemTitle</c> and
/// <c>itemSubtitle</c>. A heading like "扫描记录（3）" counts the entries, and counting is the one
/// thing a renderer must not do on the author's behalf; an author who wants that heading puts a
/// <c>Text</c> element above the list.</para>
/// </remarks>
internal sealed class ListCell : SurfaceCell
{
    private readonly Border _group;
    private readonly ScrollViewer _scroller;
    private readonly StackPanel _rows;
    private readonly SurfaceListElement _element;

    internal ListCell(SurfaceListElement element) : base(Group(out var group, out var scroller, out var rows))
    {
        _element = element;
        _group = group;
        _scroller = scroller;
        _rows = rows;
    }

    internal override void Show(JsonElement? value)
    {
        _rows.Children.Clear();

        if (value is { ValueKind: JsonValueKind.Array } array)
        {
            var items = array.EnumerateArray().ToArray();

            // The value is the server's whole array; the cap is a renderer safety bound for a value
            // that arrived outside the ring's knowledge. Keeping the newest entries matches the ring.
            foreach (var item in items.Skip(Math.Max(0, items.Length - SurfaceMetrics.ListEntryLimit)))
                _rows.Children.Add(Line(item));
        }

        // Replacing content puts the reader back at the top, on purpose: the list is not the same
        // list any more. Append is the path that keeps the position, because it never swaps the
        // content in the first place.
        _scroller.Offset = default;
    }

    internal override string? Read() => string.Join(
        "\n", _rows.Children.OfType<TextBlock>().Select(text => text.Text));

    /// <summary>Adds one entry without swapping the content, so the reader's position survives.</summary>
    /// <remarks>
    /// <b>A different path from <see cref="Show"/>, and the difference is the point.</b> Folding append
    /// into replace would make every client re-read the whole value per appended line — O(n²) for
    /// exactly the log-shaped keys streams exist for — and, worse here, would jump the reader back to
    /// the top on every new line.
    ///
    /// <para>The cap trims the <em>oldest</em> entry, because the projection does the same: the store
    /// keeps the newest 1000, so a renderer that kept the first 1000 would draw a list the server has
    /// already forgotten the beginning of, and would stop showing new lines once full.</para>
    /// </remarks>
    internal override void Append(JsonElement item)
    {
        while (_rows.Children.Count >= SurfaceMetrics.ListEntryLimit)
            _rows.Children.RemoveAt(0);

        _rows.Children.Add(Line(item));
    }

    /// <summary>One entry, as <c>itemTitle</c> / <c>itemSubtitle</c> describe it.</summary>
    /// <remarks>
    /// The class is the same one the list has always used — a plain <c>TextBlock</c> — because the
    /// entry's appearance is the group's business (it is a themed container), not the line's. Giving
    /// each entry a class would put a selector in the theme for a control whose appearance nobody has
    /// asked to change.
    /// </remarks>
    private TextBlock Line(JsonElement item) => new()
    {
        Text = SurfaceValueFormatter.ListLine(item, _element.ItemTitle, _element.ItemSubtitle),
    };

    private static Border Group(
        out Border group, out ScrollViewer scroller, out StackPanel rows)
    {
        rows = new StackPanel();

        scroller = new ScrollViewer
        {
            VerticalAlignment = VerticalAlignment.Stretch,
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            Content = rows,
        };

        // No height here: the container is placed in the Grid cell, whose RowDefinition already
        // carries K slots, and both the container and the scroller stretch to it. Asking for a height
        // was the defect this shape fixes — 64 pixels inside a 384-pixel box.
        //
        // Nor is there padding here. It is a Setter on Border.kitx-list-group reading
        // KitXListPadding, so a host can replace it the way it replaces KitXFieldPadding. That had to
        // go through the theme rather than a TryFindResource call in this method: it runs while the
        // card is being built, before it has a visual root, so a lookup from here reaches the theme's
        // own dictionary and never a host window's resource.
        group = new Border
        {
            VerticalAlignment = VerticalAlignment.Stretch,
            HorizontalAlignment = HorizontalAlignment.Stretch,
            Child = scroller,
        };

        group.Classes.Add(SurfaceCard.ThemedListGroup);

        return group;
    }
}

/// <summary>
/// Builds the control for one element, and nothing else.
/// </summary>
/// <remarks>
/// <para><b>One place per kind, and the switch is exhaustive on purpose.</b> <see cref="Create"/>
/// throws for a kind this renderer does not know rather than returning null: a null return makes "not
/// implemented" look like "implemented but empty" — the card draws a gap and nobody is told. The
/// coverage test asserts every kind the contract declares gets a view, which is only meaningful if
/// "no view" is an observable failure.</para>
///
/// <para><b>The control's <c>Name</c> is the element's own name, and nothing else.</b>
/// <c>Control.Name</c> is Avalonia's element address — what <c>x:Name</c> becomes at runtime, what
/// automation and styling resolve — so assigning one says "this element can be pointed at". Q80
/// deleted the element id from the model; letting <c>Control.Name</c> carry the key would have kept
/// an address alive by borrowing another field's value. A surface element without a name therefore
/// has no address and is left unassigned — null, not the empty string, which is still an address.</para>
/// </remarks>
internal sealed class SurfaceCellFactory
{
    private readonly ISurfaceCellHost _host;

    internal SurfaceCellFactory(ISurfaceCellHost host) => _host = host;

    /// <summary>Builds the cell for one element.</summary>
    /// <exception cref="NotSupportedException">The element kind has no view in this renderer.</exception>
    internal SurfaceCell Create(SurfaceElement element)
    {
        var cell = element switch
        {
            SurfaceTextElement text => (SurfaceCell)new TextCell(text),
            SurfaceButtonElement button => new ButtonCell(button, _host),
            SurfaceInputElement input => new InputCell(input, _host),
            SurfaceNumberElement number => new NumberCell(number),
            SurfaceSelectElement select => new SelectCell(select, _host),
            SurfaceSwitchElement toggle => new SwitchCell(toggle),
            SurfaceListElement list => new ListCell(list),
            _ => throw new NotSupportedException("no view for " + element.GetType().Name),
        };

        if (!string.IsNullOrEmpty(element.Name))
            cell.View.Name = element.Name;

        return cell;
    }
}
