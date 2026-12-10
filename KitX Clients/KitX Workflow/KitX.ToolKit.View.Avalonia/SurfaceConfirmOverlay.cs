using System;
using System.Collections.Generic;
using System.Linq;
using Avalonia;
using Avalonia.Automation;
using Avalonia.Controls;
using Avalonia.Input;
using Avalonia.Interactivity;
using Avalonia.Layout;
using Avalonia.Media;

namespace KitX.ToolKit.View.Avalonia;

/// <summary>
/// The overlay a <c>danger</c> button asks its question through: a scrim over the whole card, a
/// dialog in the middle of it, and the keyboard rules that make it behave like a question.
/// </summary>
/// <remarks>
/// <para><b>The dialog is drawn inside the card, not in a window of its own.</b> A separate
/// <c>Window.ShowDialog()</c> returns a <c>Task</c>, which forces the click handler to be
/// <c>async void</c> — an exception there is swallowed by the framework rather than surfacing, and the
/// modal loop is the one construct headless UI tests handle worst. A non-modal window is no better:
/// its position and size are the operating system's to choose, so the renderer would stop deciding how
/// it looks. An overlay is a <c>Panel</c> inside the card, which means a test can find it in the
/// visual tree and click its buttons synchronously, like any other element.</para>
///
/// <para><b>The title is the button's own label, not a resource.</b> The question has to name the
/// action, and the only party that knows what this action is called is the document — through the
/// label of the button that was pressed. <c>KitXDangerTitle</c> survives as the fallback for a blank
/// label, so the dialog still cannot come out with no title at all.</para>
///
/// <para><b>Open means the card underneath is not interactive, in three separate senses.</b> The scrim
/// covers it, so the pointer cannot reach it; every row is taken out of the tab order, so Tab cannot
/// walk into it; and an <c>Escape</c> key anywhere in the card cancels the question. Without all
/// three, "confirm before this irreversible action" is a sentence about one input device: a keyboard
/// user would tab to the button behind the dialog and press Enter, and the dialog would still be
/// asking.</para>
///
/// <para><b>Calling <see cref="Show"/> while one is already open does nothing.</b> Two scrims stacked on
/// each other would let a person cancel one and believe they had cancelled the action, while the other
/// still asks. The second click is the same question, not a new one.</para>
/// </remarks>
internal sealed class SurfaceConfirmOverlay
{
    private readonly SurfaceCard _card;

    /// <summary>The rows frozen while this overlay is open, with the state to put back.</summary>
    private readonly List<(Grid Row, bool WasHitTestVisible, KeyboardNavigationMode WasTab)> _frozen = [];

    private IReadOnlyList<string>? _pending;
    private Control? _scrim;

    internal SurfaceConfirmOverlay(SurfaceCard card) => _card = card;

    /// <summary>Whether a question is currently covering the card.</summary>
    internal bool IsOpen => _pending is not null;

    /// <summary>The names a confirming dialog would raise if it is continued, or null.</summary>
    /// <remarks>
    /// It holds the event names rather than a prepared event: nothing has been decided until the person
    /// confirms, and an event object waiting to be sent is a decision the card made on their behalf.
    /// </remarks>
    internal IReadOnlyList<string>? Pending => _pending;

    /// <summary>Opens the question for <paramref name="eventNames"/>; the label becomes the title.</summary>
    internal void Show(IReadOnlyList<string> eventNames, string? label)
    {
        if (eventNames.Count == 0 || IsOpen)
            return;

        _pending = eventNames;

        var title = new TextBlock
        {
            Text = string.IsNullOrWhiteSpace(label) ? Message("KitXDangerTitle", "Are you sure?") : label,
            TextWrapping = TextWrapping.Wrap,
        };

        title.Classes.Add(SurfaceCard.ThemedDialogTitle);

        var body = new TextBlock
        {
            Text = Message("KitXDangerBody", "This cannot be undone."),
            TextWrapping = TextWrapping.Wrap,
        };

        body.Classes.Add(SurfaceCard.ThemedDialogBody);

        var cancel = new Button { Content = Message("KitXDangerCancel", "Cancel") };

        cancel.Classes.Add("kitx-button");
        AutomationProperties.SetName(cancel, cancel.Content?.ToString() ?? "Cancel");
        cancel.Click += (_, _) => Dismiss();

        var confirm = new Button { Content = Message("KitXDangerConfirm", "Continue") };

        confirm.Classes.Add("kitx-danger");
        AutomationProperties.SetName(confirm, confirm.Content?.ToString() ?? "Continue");
        confirm.Click += (_, _) =>
        {
            // The names are read out before dismissing: Dismiss clears _pending, and the button that
            // was asked about is identified by what it was going to say, not by anything the dialog
            // still holds afterwards.
            var approved = _pending;

            Dismiss();

            if (approved is not null)
                _card.RaiseEvents(approved);
        };

        var buttons = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            HorizontalAlignment = HorizontalAlignment.Right,
            Spacing = SurfaceMetrics.FieldGap,
            Children = { cancel, confirm },
        };

        var dialog = new Border
        {
            Child = new StackPanel { Spacing = SurfaceMetrics.FieldGap, Children = { title, body, buttons } },
            VerticalAlignment = VerticalAlignment.Center,
            HorizontalAlignment = HorizontalAlignment.Center,
            Padding = new Thickness(20, 18, 20, 16),
            Width = 288,
        };

        dialog.Classes.Add(SurfaceCard.ThemedDialog);
        AutomationProperties.SetName(dialog, title.Text ?? string.Empty);

        // No Background here, and that is the fix rather than an omission.
        //
        // The theme styles `Panel.kitx-scrim` with `Background = {DynamicResource KitXScrim}`. A local
        // value — even one that is null, as a TryFindResource that misses produces — outranks a style
        // setter, so assigning it here did not "provide a default the theme could override": it
        // permanently suppressed the theme, and the overlay drew fully transparent while the dialog on
        // top of it looked fine.
        var scrim = new Panel
        {
            Children = { dialog },
        };

        scrim.Classes.Add(SurfaceCard.ThemedScrim);
        AutomationProperties.SetName(scrim, title.Text ?? string.Empty);

        // The card is itself a Grid whose rows are added one per layout row, so a child lands in row 0
        // unless it says otherwise. Without this the scrim would cover only the first row — one 64px
        // slot — and the dialog inside it would be clipped to that slot.
        Grid.SetRowSpan(scrim, Math.Max(1, _card.RowDefinitions.Count));
        Grid.SetRow(scrim, 0);

        // Column 0, full width: the layout's own columns belong to the row grids inside, not to the
        // card's top level, so an unspanned child would be sized by a column count this level never
        // sets.
        Grid.SetColumn(scrim, 0);
        Grid.SetColumnSpan(scrim, 1);

        // Last in the tree so it paints above every row grid. Z-order in Avalonia follows child
        // order, and a scrim that a row grid draws over is not a scrim.
        _card.Children.Add(scrim);

        _scrim = scrim;

        FreezeRows();

        // Escape cancels from anywhere inside the card, not only from a focused control: the question
        // is modal, so "I do not want this" has to work before the person has found the Cancel button
        // with the keyboard.
        _card.AddHandler(InputElement.KeyDownEvent, OnKeyDown, RoutingStrategies.Tunnel);

        // Focus starts on the safe answer. A dialog that focused Continue would turn a stray Enter —
        // the key still in the air from opening it — into the irreversible action.
        if (!cancel.Focus())
            global::Avalonia.Threading.Dispatcher.UIThread.Post(() => cancel.Focus());
    }

    /// <summary>Closes the confirmation if one is open. Does nothing otherwise.</summary>
    internal void Dismiss()
    {
        if (!IsOpen)
            return;

        _pending = null;

        _card.RemoveHandler(InputElement.KeyDownEvent, OnKeyDown);

        RestoreRows();

        // Removed by identity rather than by position: the card's children are rows as well, and
        // "the last one" would be a guess about ordering that Show is not entitled to make.
        if (_scrim is not null)
            _card.Children.Remove(_scrim);

        _scrim = null;
    }

    /// <summary>Cancels on Escape. Reached through the card's tunnel handler.</summary>
    private void OnKeyDown(object? sender, KeyEventArgs e)
    {
        if (e.Key != Key.Escape)
            return;

        Dismiss();

        // Handled, so the card and the host do not also act on a key that has already been answered.
        e.Handled = true;
    }

    /// <summary>Takes every row out of the pointer and the tab order while the question is open.</summary>
    /// <remarks>
    /// <para><b>Disabled would be wrong.</b> <c>IsEnabled = false</c> greys the card out and stops
    /// clicks, but it also dims the very content the person is being asked about — and the dialog
    /// already dims it. What is needed is "unreachable", not "looks off".</para>
    ///
    /// <para><b><c>KeyboardNavigationMode.None</c> is the half a pointer-only fix misses.</b> A scrim
    /// that only blocks the mouse leaves the card's buttons in the tab order, so Tab reaches the
    /// dangerous button behind the dialog and Space presses it: the confirmation would ask about a
    /// click it never saw, and the one it was asking about would already have been sent.</para>
    /// </remarks>
    private void FreezeRows()
    {
        _frozen.Clear();

        foreach (var row in _card.Children.OfType<Grid>())
        {
            _frozen.Add((row, row.IsHitTestVisible, KeyboardNavigation.GetTabNavigation(row)));

            row.IsHitTestVisible = false;
            KeyboardNavigation.SetTabNavigation(row, KeyboardNavigationMode.None);
        }
    }

    /// <summary>Puts the rows back the way the document drew them.</summary>
    private void RestoreRows()
    {
        foreach (var (row, wasHitTestVisible, wasTab) in _frozen)
        {
            row.IsHitTestVisible = wasHitTestVisible;
            KeyboardNavigation.SetTabNavigation(row, wasTab);
        }

        _frozen.Clear();
    }

    /// <summary>Looks a string up in the renderer's own resources, falling back to the given text.</summary>
    /// <remarks>
    /// <para>The theme ships inside this assembly and carries English text for the confirmation dialog,
    /// so a host that does nothing still gets a working dialog. A host that wants another language
    /// puts a resource with the same key in a scope the card can see; <c>TryFindResource</c> walks
    /// outward from this control, so the host's value wins without the card knowing where it came
    /// from.</para>
    ///
    /// <para><b>Three of them, not four.</b> Body, confirm and cancel are words the host can own
    /// because they never name the action. The title does, so it comes from the clicked button's
    /// label; <c>KitXDangerTitle</c> remains here as the fallback for a blank label.</para>
    /// </remarks>
    private string Message(string resourceKey, string fallback) =>
        _card.TryFindResource(resourceKey, out var value) && value is string text ? text : fallback;
}
