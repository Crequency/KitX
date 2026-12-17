using System;
using System.Collections.Generic;
using System.Linq;
using Avalonia.Controls;
using KitX.ToolKit.Contract.Surface;
using KitX.ToolKit.View;

namespace KitX.ToolKit.View.Avalonia;

/// <summary>One built cell, with the element it was built from.</summary>
/// <remarks>
/// The element travels with the cell because registration needs both: the key and the name are on the
/// element, the control operations are on the cell. Passing two parallel lists would make "these two
/// were built together" a fact nobody can check.
/// </remarks>
internal readonly record struct SurfaceBuiltCell(SurfaceElement Element, SurfaceCell Cell);

/// <summary>
/// Turns a list of elements into rows, column definitions and cells.
/// </summary>
/// <remarks>
/// <para><b>It calls <see cref="SurfaceLayout"/>, which is a reversal worth explaining.</b> This class
/// used to map an element kind to a slot count on its own, and the class remark on
/// <see cref="SurfaceCard"/> argued for that: the completion criterion compares the visual tree's Top
/// differences against <see cref="SurfaceLayout.PixelTopOf"/>, and a card that computed its heights
/// through the same functions would make both sides of the comparison one implementation. The cost of
/// that safety was a second copy of the rule — "a List is K slots, a row is its tallest element, an
/// empty row is one slot" — stated once here and once there, with nothing but the geometric test to
/// keep them equal. They did drift, twice.
///
/// <para><b>What still makes the criterion worth having.</b> The comparison is no longer "does the
/// card's arithmetic agree with the library's arithmetic". It is "does Avalonia's arranged result
/// agree with the library's arithmetic", which is the question the pixels actually ask: row
/// definitions, spacings, insets, layout rounding and the card's own floor all enter between the
/// numbers this file hands the Grid and the Top values a test reads back. The rule itself is pinned
/// by <c>SurfaceLayout</c>'s own tests, in the project that owns it — including the empty-row and
/// List cases this file used to restate.</para>
///
/// <para><b>Rows are ordinals, and blank bands are rows.</b> <c>row: 5</c> puts an element four rows
/// down and rows 2–4 are blank bands whether or not anyone wrote in them (§10.2.1.2). An empty row
/// gets exactly one slot — <see cref="SurfaceLayout.SlotHeightOf"/> answers that, and the loop below
/// simply asks it about every row number in range.</para>
///
/// <para><b>Each row is its own Grid, and that is load-bearing rather than tidy.</b> A card-wide Grid
/// has one set of ColumnDefinitions shared by every row, so dividing a row by its own weights would
/// mean picking a column count that works for all of them at once — the least common multiple of the
/// weights used anywhere in the file. That says the "one part" of a 1:2 row and the "one part" of a
/// 1:1 row are the same quantity, which is exactly what per-row normalisation denies. A row-local
/// Grid divides the width it is given by the weights it is given.</para>
/// </remarks>
internal sealed class SurfaceGridBuilder
{
    private readonly SurfaceCellFactory _factory;

    internal SurfaceGridBuilder(SurfaceCellFactory factory) => _factory = factory;

    /// <summary>
    /// Builds the rows and cells for a document into <paramref name="card"/>.
    /// </summary>
    /// <param name="card">The Grid the rows are added to.</param>
    /// <param name="elements">The document's elements, in file order.</param>
    /// <param name="carriedInput">
    /// In-progress input from the cells a rebuild just replaced, by element name. Only the editing
    /// kinds contribute: their contents exist nowhere else (Q88), so a rebuild is the one thing that
    /// could lose them.
    /// </param>
    /// <returns>Every cell built, in reading order.</returns>
    /// <remarks>
    /// <para><b><c>row</c> and <c>weight</c> are clamped, not trusted.</b> A document is user-edited
    /// and arrives over a wire, so a <c>row: 0</c> is a number someone can type and a
    /// <c>weight: -1</c> is one a broken editor can write. Both would reach Avalonia's Grid as an
    /// index or a star value it is entitled to reject — and it rejects them with
    /// <see cref="ArgumentException"/>, which refuses the whole card over one cell. Clamping to one
    /// draws the element where the first row is and says nothing; refusing draws nothing at all.</para>
    ///
    /// <para><b>An empty document builds no rows.</b> Not "one empty row": a card with no elements has
    /// no layout to speak of, and its height comes from <see cref="SurfaceCard.MinHeight"/>. The star
    /// filler row that keeps the confirmation scrim covering the card is added by the card, because
    /// it belongs to the frame rather than to the document.</para>
    /// </remarks>
    internal IReadOnlyList<SurfaceBuiltCell> Build(
        Grid card,
        IReadOnlyList<SurfaceElement> elements,
        IReadOnlyDictionary<string, object?> carriedInput)
    {
        ArgumentNullException.ThrowIfNull(card);
        ArgumentNullException.ThrowIfNull(elements);

        if (elements.Count == 0)
            return [];

        // One row of the card, and the elements that stand in it in the order the file lists them.
        // The order used to be carried by each element's `column`; since Q101 there is no column, and
        // the array order is the only thing that says "left to right".
        //
        // The clamped copy is what every later step reads, including the slot arithmetic: an element
        // moved to row 1 by the clamp has to be *counted* on row 1, or a six-slot List written at
        // row 0 would get a one-slot row to stand in and would be clipped to it.
        var normalised = new List<SurfaceElement>(elements.Count);
        var rows = new SortedDictionary<int, List<SurfaceElement>>();

        foreach (var element in elements)
        {
            var row = Math.Max(1, SurfaceLayout.SlotIndex(element));
            var weight = Math.Max(1, element.Weight);

            var placed = row == element.Row && weight == element.Weight
                ? element
                : element with { Row = row, Weight = weight };

            normalised.Add(placed);

            if (!rows.TryGetValue(row, out var occupants))
                rows[row] = occupants = [];

            occupants.Add(placed);
        }

        var highest = rows.Keys.Max();

        for (var row = 1; row <= highest; row++)
        {
            // The tallest element in a row decides that row's height, so two elements sharing a row
            // do not stack their heights. A row with no elements is one slot — a blank band with
            // nothing drawn in it, which is a row the author can drop something onto. Both answers
            // are SurfaceLayout's, which is also what the criterion compares against.
            var height = SurfaceLayout.SlotHeightOf(normalised, row, SurfaceMetrics.ListSlotCount);

            card.RowDefinitions.Add(new RowDefinition
            {
                Height = new GridLength(height * SurfaceMetrics.SlotHeight),
            });
        }

        var built = new List<SurfaceBuiltCell>(elements.Count);

        foreach (var (slot, occupants) in rows)
            card.Children.Add(BuildRow(occupants, slot - 1, carriedInput, built));

        return built;
    }

    /// <summary>Builds one row: a Grid whose columns are the weights of the elements it holds.</summary>
    private Grid BuildRow(
        IReadOnlyList<SurfaceElement> elements,
        int rowIndex,
        IReadOnlyDictionary<string, object?> carriedInput,
        List<SurfaceBuiltCell> built)
    {
        var row = new Grid
        {
            ColumnSpacing = SurfaceMetrics.FieldGap,
        };

        // A weight of `w` becomes `w` star shares, and Avalonia divides the space left after
        // ColumnSpacing among them — which is the order the design requires: take the gaps out first,
        // then divide what remains. Summing the weights here would be arithmetic the Grid already
        // does, and a second copy of it is a second thing that can disagree.
        foreach (var element in elements)
            row.ColumnDefinitions.Add(new ColumnDefinition(Math.Max(1, element.Weight), GridUnitType.Star));

        Grid.SetRow(row, rowIndex);

        var column = 0;

        foreach (var element in elements)
        {
            var cell = _factory.Create(element);

            Grid.SetColumn(cell.View, column++);

            // A rebuild carries the editing kinds' current input forward, keyed by name — the same
            // identity their value uploads under. They cannot be re-sent, so this is the only way
            // their content survives SetDocument.
            if (cell.InputName is { } name && carriedInput.TryGetValue(name, out var local))
                cell.RestoreLocal(local);

            row.Children.Add(cell.View);
            built.Add(new SurfaceBuiltCell(element, cell));
        }

        return row;
    }
}
