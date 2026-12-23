using System;
using System.Collections.Generic;
using System.Linq;
using System.Reactive.Linq;
using KitX.Dashboard.ViewModels;
using KitX.ToolKit.Contract;
using KitX.ToolKit.Contract.Declaration;
using KitX.ToolKit.Contract.Surface;
using Xunit;

namespace KitX.Dashboard.Test.Xunit;

/// <summary>
/// A <c>key</c> on an editing element is shown before it is lost, and can be removed on purpose.
/// </summary>
/// <remarks>
/// <para><b>What this file is guarding.</b> The canvas draws what the file holds; the validator drops
/// a <c>key</c> on four kinds (<c>Input</c>, <c>Number</c>, <c>Select</c>, <c>Switch</c>) and says so
/// on the <em>next</em> save. Between those two facts is a gap a person falls into: edit the row
/// number, save, and the key is gone — deleted by a screen that never showed the field. The panel now
/// shows it and offers one gesture, and this file is what keeps that from quietly regressing.</para>
///
/// <para><b>The four names are a copy, and the copy is the risk.</b> They could have been read from
/// <c>SurfaceValidator</c>, except that type is <c>internal</c> to an assembly this project does not
/// reference (ADR-0014 D5). So the copy exists, and
/// <see cref="Every_kind_the_contract_declares_is_answered_for_here"/> is what keeps it honest: it
/// enumerates the contract's element types by reflection and fails if this file has no answer for one
/// of them. A fifth editing kind therefore breaks a test instead of silently going unshown.</para>
/// </remarks>
public class SurfaceIgnoredKeyTests
{
    private const string Key = "lastGreeting";

    /// <summary>
    /// One sample of every element kind, and whether its <c>key</c> is read.
    /// </summary>
    /// <remarks>
    /// The second column is the claim under test, not a convenience: a kind that reads its key must
    /// <em>not</em> offer removal, because that key is already an ordinary field above and removing it
    /// would be removing the thing the cell exists for.
    /// </remarks>
    private static readonly (SurfaceElement Element, bool Loses)[] Kinds =
    [
        (new SurfaceTextElement { Key = Key, Row = 1 }, false),
        (new SurfaceListElement { Key = Key, Row = 2 }, false),
        (new SurfaceButtonElement { Label = "Send", Row = 3 }, false),
        (new SurfaceInputElement { Name = "a", Key = Key, Row = 4 }, true),
        (new SurfaceNumberElement { Name = "b", Key = Key, Row = 5 }, true),
        (new SurfaceSelectElement { Name = "c", Key = Key, Options = ["x"], Row = 6 }, true),
        (new SurfaceSwitchElement { Name = "d", Key = Key, Row = 7 }, true),
    ];

    [Fact]
    public void An_input_carrying_a_key_shows_it_and_can_lose_it()
    {
        var editor = Editor(new SurfaceInputElement { Name = "userInput", Key = Key, Row = 1 });
        editor.Select(editor.Elements[0]);

        Assert.True(editor.HasIgnoredKey);
        Assert.Equal(Key, editor.IgnoredKey);

        // Not offered as an ordinary field: a SurfaceFieldVM is either free text or one of a fixed
        // set, and a key that must not be edited here is neither.
        Assert.DoesNotContain("key", editor.Fields.Select(field => field.Label));

        // What the panel draws is decided by notification, not by reading the property: a binding
        // asks again only when it is told to. `HasIgnoredKey` is computed on read, so it answers
        // "false" the instant the element loses its key whether or not anybody was told — which
        // makes the two assertions below the only ones that can fail when the rebuild is skipped.
        var announced = new List<string?>();
        editor.PropertyChanged += (_, e) => announced.Add(e.PropertyName);

        editor.RemoveIgnoredKeyCommand.Execute().Subscribe();

        Assert.Contains(nameof(SurfaceEditorViewModel.IgnoredKey), announced);
        Assert.Contains(nameof(SurfaceEditorViewModel.HasIgnoredKey), announced);

        var element = Assert.IsType<SurfaceInputElement>(Assert.Single(editor.Elements).Element);
        Assert.Null(element.Key);
        Assert.Equal("userInput", element.Name);

        // Both of these are the row going away: the same cell is still selected, so nothing else
        // would rebuild the panel.
        Assert.False(editor.HasIgnoredKey);
        Assert.Null(editor.IgnoredKey);
        Assert.True(editor.IsDirty);
    }

    [Fact]
    public void An_input_with_no_key_offers_nothing()
    {
        var editor = Editor(new SurfaceInputElement { Name = "userInput", Row = 1 });
        editor.Select(editor.Elements[0]);

        Assert.False(editor.HasIgnoredKey);
        Assert.Null(editor.IgnoredKey);
    }

    [Fact]
    public void A_key_the_kind_does_read_is_not_offered_for_removal()
    {
        // Text displays a stored value, so its key is the ordinary `key` field — already in the
        // panel above. Offering it here as well would offer to delete the thing the cell is for.
        var editor = Editor(new SurfaceTextElement { Key = Key, Row = 1 });
        editor.Select(editor.Elements[0]);

        Assert.False(editor.HasIgnoredKey);
        Assert.Equal(Key, Field(editor, "key").Value);
    }

    [Fact]
    public void Selecting_another_cell_asks_the_question_again()
    {
        var editor = Editor(
            new SurfaceInputElement { Name = "a", Key = Key, Row = 1 },
            new SurfaceInputElement { Name = "b", Row = 2 });

        editor.Select(editor.Elements[0]);
        Assert.True(editor.HasIgnoredKey);

        editor.Select(editor.Elements[1]);
        Assert.False(editor.HasIgnoredKey);

        editor.Select(null);
        Assert.False(editor.HasIgnoredKey);
    }

    /// <summary>
    /// Every element kind the contract declares is answered for: the question is asked once per kind
    /// with the same key, and the answer matches the table.
    /// </summary>
    /// <remarks>
    /// Two assertions per row, and both are load-bearing. The first is the panel's answer; the second
    /// pins that the sample really carries a key, because a factory that forgot to set one would make
    /// the "does not offer removal" rows pass for the wrong reason.
    /// </remarks>
    [Fact]
    public void Every_kind_the_contract_declares_is_answered_for_here()
    {
        var declared = typeof(SurfaceElement).Assembly
            .GetTypes()
            .Where(type => type is { IsClass: true, IsAbstract: false } && typeof(SurfaceElement).IsAssignableFrom(type))
            .Select(type => type.Name)
            .OrderBy(name => name, StringComparer.Ordinal)
            .ToArray();

        var covered = Kinds.Select(kind => kind.Element.GetType().Name)
            .OrderBy(name => name, StringComparer.Ordinal)
            .ToArray();

        // Named, so the failure says which kind has no answer rather than how many there are.
        Assert.Equal(declared, covered);

        foreach (var (element, loses) in Kinds)
        {
            if (element is not SurfaceButtonElement)
                Assert.Equal(Key, element.Key);

            var editor = Editor(element);
            editor.Select(editor.Elements[0]);

            Assert.Equal(loses, editor.HasIgnoredKey);
        }
    }

    private static SurfaceFieldVM Field(SurfaceEditorViewModel editor, string label) =>
        Assert.Single(editor.Fields, field => field.Label == label);

    private static SurfaceEditorViewModel Editor(params SurfaceElement[] elements) =>
        Editor((IReadOnlyList<SurfaceElement>)elements);

    private static SurfaceEditorViewModel Editor(IReadOnlyList<SurfaceElement> elements)
    {
        var editor = new SurfaceEditorViewModel(new FixedStore(elements), _ => []);

        editor.Load("ignored-key-test");
        return editor;
    }

    /// <summary>A store that hands back one fixed document and writes nowhere.</summary>
    private sealed class FixedStore(IReadOnlyList<SurfaceElement> elements) : ISurfaceStore
    {
        public SurfaceLoadResult Load(string toolkitId) => new(
            new SurfaceDocument { Elements = [.. elements] },
            [],
            []);

        public void Save(string toolkitId, SurfaceDocument document)
        {
        }

        public IReadOnlyList<Diagnostic> Diagnose(
            SurfaceDocument document, IEnumerable<KeyDeclaration> keys) => [];

        public void Delete(string toolkitId)
        {
        }

        public event EventHandler<SurfaceChangedEventArgs>? Changed
        {
            add { }
            remove { }
        }
    }
}
