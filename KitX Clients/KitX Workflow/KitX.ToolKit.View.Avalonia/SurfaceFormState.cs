using System;
using System.Collections.Generic;

namespace KitX.ToolKit.View.Avalonia;

/// <summary>
/// The values a <see cref="SurfaceCard"/> holds that no control of its own can: the picks made on a
/// <c>Select</c>, and the flag that says "this write came from the renderer, not from the person".
/// </summary>
/// <remarks>
/// <para><b>Why a <c>Select</c> needs somewhere else to live.</b> A <c>ComboBox</c> fuses "the value"
/// with "a row of the list": measured in Avalonia 11.3.13, assigning <c>"a"</c> while the list
/// contains it works; swapping <c>ItemsSource</c> to a list that does not contain it sets
/// <c>SelectedItem</c> to null; and assigning <c>"a"</c> again while it is still absent leaves it
/// null. The value therefore outlives the list, and this is where it waits while the control shows a
/// placeholder.</para>
///
/// <para><b>The projection flag is nested, not boolean-simple.</b> A candidate swap raises
/// <c>SelectionChanged</c> from inside a projection that was itself raised by a value arriving, so an
/// inner scope must not clear the flag on its way out and let the outer write's echo through as
/// input. <see cref="Silence"/> is a scope for exactly that reason: the pairing of "set" and
/// "restore the previous value" cannot be forgotten the way a bare try/finally can when a method
/// grows a second return.</para>
///
/// <para><b>Written from two places</b> — the person picking a row, and a rebuild carrying that pick
/// forward — and both go through the same map, so "is this value still expressible in the list" has
/// one answer (<c>SelectCell.Project</c>) rather than two that disagree when the list changes
/// underneath somebody.</para>
/// </remarks>
internal sealed class SurfaceFormState
{
    private readonly Dictionary<string, string> _selection = new(StringComparer.Ordinal);

    /// <summary>
    /// True while the renderer is writing a value into a control, so the control's echo of that write
    /// is not taken for the person speaking.
    /// </summary>
    internal bool Projecting { get; private set; }

    /// <summary>The pick remembered for a <c>Select</c>, or null when it has none.</summary>
    /// <remarks>
    /// Keyed by the element's <c>name</c>, not its <c>key</c>: an editing element carries no key at
    /// all — it is not showing a stored value, it is where a value comes from. The name is the only
    /// stable identity such an element has, and it is the same word the value uploads under.
    /// </remarks>
    internal string? SelectionOf(string? name) =>
        name is not null && _selection.TryGetValue(name, out var chosen) ? chosen : null;

    /// <summary>Records the row the person just picked — or their clearing of it.</summary>
    /// <remarks>
    /// <para><b>Clearing is recorded too.</b> <c>SelectedItem</c> going back to null is a person saying
    /// "nothing", and leaving the old value in the map would upload a pick the card is no longer
    /// showing.</para>
    ///
    /// <para><b>A projection writes here only through <see cref="Restore"/>.</b> This method refuses
    /// while one is in progress, because the control's echo of a write is not a gesture. The rebuild
    /// path needs the opposite — it is re-establishing a pick it already holds — and uses
    /// <see cref="Restore"/> so the distinction stays visible at both call sites instead of being a
    /// parameter nobody reads.</para>
    /// </remarks>
    internal void Remember(string? name, string? value)
    {
        if (Projecting || string.IsNullOrEmpty(name))
            return;

        _selection[name] = value ?? string.Empty;
    }

    /// <summary>Puts a pick back after a rebuild, without asking whether a projection is running.</summary>
    internal void Restore(string? name, string? value)
    {
        if (string.IsNullOrEmpty(name))
            return;

        if (value is null)
            _selection.Remove(name);
        else
            _selection[name] = value;
    }

    /// <summary>Forgets every pick. Called when the document they belong to is replaced.</summary>
    internal void Clear() => _selection.Clear();

    /// <summary>Suppresses <see cref="Remember"/> until the returned scope is disposed.</summary>
    /// <remarks>
    /// <c>using var _ = form.Silence();</c> at the top of a projection, and the flag is restored even
    /// when the projection throws through the middle of a candidate swap.
    /// </remarks>
    internal SilenceScope Silence() => new(this);

    /// <summary>The "a projection is running" flag, scoped.</summary>
    internal readonly struct SilenceScope : IDisposable
    {
        private readonly SurfaceFormState _state;
        private readonly bool _wasSilent;

        internal SilenceScope(SurfaceFormState state)
        {
            _state = state;
            _wasSilent = state.Projecting;
            state.Projecting = true;
        }

        public void Dispose() => _state.Projecting = _wasSilent;
    }
}
