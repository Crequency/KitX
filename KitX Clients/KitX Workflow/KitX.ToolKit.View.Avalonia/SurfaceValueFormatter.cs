using System.Globalization;
using System.Text.Json;
using KitX.ToolKit.Contract.Surface;

namespace KitX.ToolKit.View.Avalonia;

/// <summary>
/// Turns a JSON value into the one line of text a cell shows.
/// </summary>
/// <remarks>
/// <para><b>Everything a cell displays goes through here, and that is why it is a type of its own.</b>
/// Before this file the conversion was one private method (<c>Scalars</c>) on the card, so the three
/// hints the contract declares — <see cref="SurfaceTextElement.Format"/> — had nowhere to be
/// implemented that was not also the place rows were built. A formatter can be read and tested on its
/// own, and a card file that is 1600 lines long is one where nobody finds the conversion at all.</para>
///
/// <para><b>The three formats render in the invariant culture, not the reader's.</b> The contract
/// explains why the hint is a word rather than a format string: the value arrives as JSON and the
/// renderer knows its locale, so the author is not asked to guess one. Taking that one step further
/// is a decision of this renderer's: <em>which</em> rendering is picked must not depend on the process
/// culture either, because a card is compared across machines — two runs of the same document that
/// draw "10-12-2026" and "12/10/2026" make a pixel diff meaningless. So <c>date</c> is ISO, and
/// <c>percent</c> uses a dot for the decimal separator. A host that wants its own date order supplies
/// a value that already carries it.</para>
///
/// <para><b>Nothing here throws on a value the hint does not fit.</b> A <c>date</c> hint on the string
/// <c>"soon"</c> shows <c>soon</c>; a <c>percent</c> hint on a string shows the string. A renderer
/// that turned a bad hint into an exception would refuse the whole card over one cell, and the
/// document is user-edited by definition.</para>
/// </remarks>
internal static class SurfaceValueFormatter
{
    /// <summary>The four words <see cref="SurfaceTextElement.Format"/> may carry.</summary>
    /// <remarks>
    /// <c>text</c> is also what an unrecognised word means, for the same reason an unrecognised
    /// <c>role</c> draws as body text: a file written by a newer build should produce a cell a person
    /// can read, not a failure.
    /// </remarks>
    internal const string Text = "text";
    internal const string Date = "date";
    internal const string DateTime = "datetime";
    internal const string Percent = "percent";

    /// <summary>How a <c>date</c> hint renders.</summary>
    /// <remarks>
    /// Date only, with no time: a value read as a day means the day. <c>RoundtripKind</c> keeps an
    /// offset from being silently shifted into local time, so the same instant written in two zones
    /// does not draw two different days depending on where the card is opened.
    /// </remarks>
    internal const string DatePattern = "yyyy-MM-dd";

    /// <summary>How a <c>datetime</c> hint renders — the same day, plus minutes.</summary>
    /// <remarks>
    /// Minutes rather than seconds: a card is 32 pixels tall per line, and the seconds column is the
    /// part a reader never acts on.
    /// </remarks>
    internal const string DateTimePattern = "yyyy-MM-dd HH:mm";

    /// <summary>Shows a value the way <paramref name="format"/> asks, falling back to plain text.</summary>
    /// <param name="value">The value, or null when the key has none.</param>
    /// <param name="format">The declared hint, or null.</param>
    internal static string Format(JsonElement? value, string? format)
    {
        if (value is not { } present)
            return string.Empty;

        return format?.ToLowerInvariant() switch
        {
            Date => FormattedDate(present, DatePattern),
            DateTime => FormattedDate(present, DateTimePattern),
            Percent => FormattedPercent(present),
            _ => Scalars(present),
        };
    }

    /// <summary>The text a JSON scalar shows as, with objects and arrays rendered as their JSON.</summary>
    /// <remarks>
    /// A cell shows text, so something has to be chosen for a value that is not text. Writing its
    /// JSON is the choice that loses nothing: a reader sees what is there rather than a type name or
    /// an empty box.
    /// </remarks>
    internal static string Scalars(JsonElement value) =>
        value.ValueKind switch
        {
            JsonValueKind.String => value.GetString() ?? string.Empty,
            JsonValueKind.Null or JsonValueKind.Undefined => string.Empty,
            _ => value.GetRawText(),
        };

    /// <summary>
    /// One entry of a <c>List</c>, with <c>itemTitle</c> / <c>itemSubtitle</c> applied when the item
    /// is an object.
    /// </summary>
    /// <param name="item">One element of the array a List key holds.</param>
    /// <param name="itemTitle">The declared property for the primary line, or null.</param>
    /// <param name="itemSubtitle">The declared property for the secondary line, or null.</param>
    /// <remarks>
    /// <para><b>A scalar array has no properties, so the entry is the value.</b> That is the case the
    /// contract calls out explicitly: <c>["one","two"]</c> with an <c>itemTitle</c> that names
    /// nothing must still render. A renderer that insisted on the property would draw two blank rows
    /// and would be wrong about the document, not about the hint.</para>
    ///
    /// <para><b>A declared property that is absent is not guessed at.</b> When <c>itemTitle</c> names
    /// a property the object does not have, the entry falls back to the object's JSON rather than to
    /// "the first property that happened to be there" — the author named one property, and showing a
    /// different one silently is how a list comes to display the wrong column convincingly.</para>
    ///
    /// <para><b>Both lines on one row, joined with an em dash.</b> Two TextBlocks per entry would make
    /// a 6-slot list show half as many entries as it holds, and would make "what does this list show"
    /// a question with two answers per row. One line keeps <c>ShownTextOf</c> meaning what it says:
    /// one entry, one line.</para>
    /// </remarks>
    internal static string ListLine(JsonElement item, string? itemTitle, string? itemSubtitle)
    {
        if (item.ValueKind != JsonValueKind.Object)
            return Scalars(item);

        var title = Property(item, itemTitle, fallbackToFirst: true);
        var subtitle = Property(item, itemSubtitle, fallbackToFirst: false);

        return (title, subtitle) switch
        {
            ({ } primary, { } secondary) => primary + " — " + secondary,
            ({ } primary, null) => primary,
            (null, { } secondary) => secondary,

            // Neither declared line produced anything: an object with no such property, or an empty
            // object. Its JSON is the honest answer — it loses nothing and it is not blank.
            _ => Scalars(item),
        };
    }

    /// <summary>One declared property of an object item, or null when it has no such property.</summary>
    /// <remarks>
    /// <b>The first-string-property fallback exists for <c>itemTitle</c> only.</b> The contract says an
    /// object array with no declared <c>itemTitle</c> falls back to "the object's first string
    /// property rather than dropping the element". A subtitle has no such fallback: a second line
    /// nobody asked for would be inventing a column.
    /// </remarks>
    private static string? Property(JsonElement item, string? declared, bool fallbackToFirst)
    {
        if (!string.IsNullOrEmpty(declared))
            return item.TryGetProperty(declared, out var named) && named.ValueKind is not (JsonValueKind.Null or JsonValueKind.Undefined)
                ? Scalars(named)
                : null;

        if (!fallbackToFirst)
            return null;

        foreach (var property in item.EnumerateObject())
            if (property.Value.ValueKind == JsonValueKind.String)
                return property.Value.GetString();

        var first = item.EnumerateObject();

        return first.MoveNext() ? Scalars(first.Current.Value) : null;
    }

    /// <summary>A value rendered with a date pattern, or its text when it is not a date.</summary>
    private static string FormattedDate(JsonElement value, string pattern) =>
        value.ValueKind == JsonValueKind.String
        && DateTimeOffset.TryParse(
            value.GetString(),
            CultureInfo.InvariantCulture,
            DateTimeStyles.RoundtripKind,
            out var moment)
            ? moment.ToString(pattern, CultureInfo.InvariantCulture)
            : Scalars(value);

    /// <summary>A fraction rendered as a percentage, or its text when it is not a number.</summary>
    /// <remarks>
    /// <b>A fraction, not a percentage.</b> The JSON number is the value the workflow stored —
    /// <c>0.42</c> for "42%" — and multiplying is the whole content of the hint. Treating
    /// <c>0.42</c> as already-percent would make the hint a no-op on every value that needs it and
    /// would only look right for numbers above 1.
    /// </remarks>
    private static string FormattedPercent(JsonElement value) =>
        value.ValueKind == JsonValueKind.Number && value.TryGetDouble(out var number) && double.IsFinite(number)
            ? (number * 100).ToString("0.#", CultureInfo.InvariantCulture) + "%"
            : Scalars(value);
}
