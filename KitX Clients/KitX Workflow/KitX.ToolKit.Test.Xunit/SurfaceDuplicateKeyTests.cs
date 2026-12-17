using System.Collections.Generic;
using System.Linq;
using KitX.ToolKit.Contract.Declaration;
using KitX.ToolKit.Data;
using KitX.ToolKit.Contract.Surface;
using KitX.ToolKit.Surface;
using Xunit;

namespace KitX.ToolKit.Test.Xunit;

/// <summary>
/// Two elements reading one stored value: both stay on the card, and one finding says so.
/// </summary>
/// <remarks>
/// <para><b>What was silent.</b> <c>SurfaceCard</c> registers cells in a dictionary keyed by
/// <c>key</c>, so a second element claiming the same key replaces the first. The first cell then keeps
/// drawing, keeps sitting where the author put it, and never receives a value — and nothing anywhere
/// said so. The card looked finished.</para>
///
/// <para><b>Warn, never drop.</b> Both cells are the author's work, and a repeated key is the shape a
/// card has while somebody is splitting one value across two rows. Dropping either would delete work
/// to report a defect the author can still fix.</para>
/// </remarks>
public class SurfaceDuplicateKeyTests
{
    private const string Key = "greeting";

    [Fact]
    public void Two_elements_on_one_key_are_both_kept_and_reported_once()
    {
        var result = Validate(
            new SurfaceTextElement { Key = Key, Row = 1 },
            new SurfaceTextElement { Key = Key, Row = 2 });

        Assert.Equal(2, result.Effective.Elements.Count);

        var finding = Assert.Single(result.Warnings, d => d.Code == SurfaceDiagnosticCodes.DuplicateKey);

        // The two values a reader needs to find the cells: which key, and how many claims it has.
        Assert.Equal(Key, finding.Data!["key"]);
        Assert.Equal("2", finding.Data["count"]);

        // Both rows are named, so the message does not require the reader to search the file.
        Assert.Contains("1", finding.Message);
        Assert.Contains("2", finding.Message);
    }

    [Fact]
    public void Three_elements_on_one_key_report_three_not_two()
    {
        // Three Text elements, not a List: a List whose key is declared as a string is dropped by the
        // validator (surface.element.list.key-not-array), so its claim would never reach the question
        // being asked here — the test would report two and look like an off-by-one in the counter.
        var result = Validate(
            new SurfaceTextElement { Key = Key, Row = 1 },
            new SurfaceTextElement { Key = Key, Row = 2 },
            new SurfaceTextElement { Key = Key, Row = 3 });

        var finding = Assert.Single(result.Warnings, d => d.Code == SurfaceDiagnosticCodes.DuplicateKey);

        Assert.Equal("3", finding.Data!["count"]);
    }

    /// <summary>
    /// Distinct keys produce nothing, which is the half that keeps the previous test honest: a
    /// validator that reported every keyed element would pass the test above.
    /// </summary>
    [Fact]
    public void Distinct_keys_are_not_reported_at_all()
    {
        var result = Validate(
            new SurfaceTextElement { Key = "a", Row = 1 },
            new SurfaceTextElement { Key = "b", Row = 2 },
            new SurfaceListElement { Key = "c", Row = 3 });

        Assert.DoesNotContain(result.Warnings, d => d.Code == SurfaceDiagnosticCodes.DuplicateKey);
    }

    /// <summary>
    /// A key that only one element keeps after the editing path has run is not a duplicate.
    /// </summary>
    /// <remarks>
    /// <c>Input</c> and <c>Text</c> can both write <c>"key": "greeting"</c> in a file, but the Input's
    /// key is dropped before this question is asked. Counting it would report a collision that cannot
    /// happen and send the author looking for a second element that is not there.
    /// </remarks>
    [Fact]
    public void A_key_dropped_from_an_editing_element_does_not_count_as_a_second_claim()
    {
        var result = Validate(
            new SurfaceTextElement { Key = Key, Row = 1 },
            new SurfaceInputElement { Name = "userInput", Key = Key, Row = 2 });

        var text = Assert.IsType<SurfaceTextElement>(result.Effective.Elements[0]);

        Assert.Equal(Key, text.Key);
        Assert.DoesNotContain(result.Warnings, d => d.Code == SurfaceDiagnosticCodes.DuplicateKey);
    }

    private static SurfaceValidationResult Validate(params SurfaceElement[] elements)
    {
        var keys = new[]
        {
            new KeyDeclaration("a", "string", KeyRole.Out),
            new KeyDeclaration("b", "string", KeyRole.Out),
            new KeyDeclaration("c", "array", KeyRole.Out),
            new KeyDeclaration(Key, "string", KeyRole.Out),
        };

        return SurfaceValidator.Validate(new SurfaceDocument { Elements = [.. elements] }, KeyTable.From("t", keys));
    }
}
