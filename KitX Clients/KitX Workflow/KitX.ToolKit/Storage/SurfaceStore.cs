using System.Globalization;
using System.Text.Json;
using System.Text.Json.Serialization;
using KitX.ToolKit.Contract;
using KitX.ToolKit.Contract.Declaration;
using KitX.ToolKit.Contract.Surface;
using KitX.ToolKit.Data;
using KitX.ToolKit.Surface;
using KitX.WorkflowV6.Serialization;
using Serilog;

namespace KitX.ToolKit.Storage;

/// <summary>
/// Reads and writes <c>surface.json</c> under a ToolKit's directory.
/// </summary>
/// <remarks>
/// <para><b>Same base root as <see cref="ToolkitStore"/>.</b> One storage root, one place that
/// knows how a ToolKit's directory is laid out — a second root would eventually disagree about
/// where a ToolKit lives, and then a layout would be read from the wrong one.</para>
///
/// <para><b>Three failures, three outcomes.</b> A file-level defect (unparsable JSON, an unknown
/// <c>schemaVersion</c>, a <c>columns</c> other than 4) refuses the whole document. An element-level
/// defect drops that element and keeps the rest. The line between them is "can a renderer still
/// draw something", not severity: half a card is better than a white screen, but a document whose
/// own rules cannot be established must not be half-interpreted.</para>
///
/// <para><b>Elements are parsed one at a time on purpose.</b> The model uses
/// <see cref="System.Text.Json.Serialization.JsonPolymorphicAttribute"/>, and that attribute turns
/// an unrecognised <c>type</c> into an exception for the <i>whole</i> deserialization call — which
/// would promote a single bad element into a file-level refusal, exactly the outcome the paragraph
/// above forbids. So the array is walked as raw JSON and each element is deserialized alone; one
/// throwing does not take the others with it.</para>
///
/// <para><b>Nothing throws.</b> A missing file is the normal state of a ToolKit nobody has laid out
/// yet; a corrupt one is the state after a bad hand-edit. Both are reported through
/// <see cref="SurfaceLoadResult"/>, and both are recoverable by saving from the editor.</para>
/// </remarks>
internal sealed class SurfaceStore : ISurfaceStore
{
    /// <summary>The layout file's name inside a ToolKit directory.</summary>
    public const string FileName = "surface.json";

    private static readonly JsonSerializerOptions SerializerOptions = new()
    {
        WriteIndented = true,
        PropertyNamingPolicy = JsonNamingPolicy.CamelCase,
        PropertyNameCaseInsensitive = true,
        Converters = { new System.Text.Json.Serialization.JsonStringEnumConverter() },
    };

    private readonly string _root;

    public SurfaceStore(string root)
    {
        _root = root ?? throw new ArgumentNullException(nameof(root));
    }

    /// <inheritdoc/>
    public event EventHandler<SurfaceChangedEventArgs>? Changed;

    /// <inheritdoc/>
    public SurfaceLoadResult Load(string toolkitId)
    {
        if (string.IsNullOrWhiteSpace(toolkitId))
            return SurfaceLoadResult.Empty;

        string path;
        try
        {
            path = PathFor(toolkitId);
        }
        catch (ArgumentException ex)
        {
            // An id that is not a legal path segment is a refusal of this document, not a crash of
            // the caller: `Load` is documented to report, never to throw.
            return SurfaceLoadResult.Refused(FileError(
                toolkitId, "surface.file.bad-toolkit-id",
                $"'{FileName}' cannot be located: {ex.Message}",
                ("file", FileName), ("reason", ex.Message)));
        }

        // Size-capped and exception-free: a layout is read and parsed whole, so an oversized or
        // locked file has to be a refusal rather than an out-of-memory or a throw.
        if (!LimitedFile.TryReadAllText(path, out var json, out var reason))
        {
            if (reason is "missing")
            {
                // Not a defect. ADR-0016 D4: a ToolKit with no card is a ToolKit with no card.
                return SurfaceLoadResult.Empty;
            }

            return SurfaceLoadResult.Refused(FileError(
                toolkitId, "surface.file.unreadable",
                $"Could not read '{FileName}': {reason}",
                ("file", FileName), ("reason", reason ?? "unknown")));
        }

        JsonDocument parsed;
        try
        {
            parsed = JsonDocument.Parse(json);
        }
        catch (JsonException ex)
        {
            return SurfaceLoadResult.Refused(FileError(
                toolkitId, "surface.file.invalid-json",
                $"'{FileName}' is not valid JSON: {ex.Message}",
                ("file", FileName), ("reason", ex.Message)));
        }

        using (parsed)
        {
            return ReadDocument(parsed.RootElement, toolkitId);
        }
    }

    /// <inheritdoc/>
    public void Save(string toolkitId, SurfaceDocument document)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(toolkitId);
        ArgumentNullException.ThrowIfNull(document);

        var path = PathFor(toolkitId);
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);

        try
        {
            KcsFileIo.AtomicWrite(path, JsonSerializer.Serialize(document, SerializerOptions));
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            // Re-thrown with the real path: AtomicWrite reports `surface.json.tmp` when the swap
            // fails, and that is a file the author never made and cannot go and look at.
            throw new SurfaceWriteException(toolkitId, path, ex);
        }

        Changed?.Invoke(this, new SurfaceChangedEventArgs(toolkitId));
    }

    /// <inheritdoc/>
    public IReadOnlyList<Diagnostic> Diagnose(
        SurfaceDocument document, IEnumerable<KeyDeclaration> keys)
    {
        ArgumentNullException.ThrowIfNull(document);
        ArgumentNullException.ThrowIfNull(keys);

        // The table stamps its id onto every path it reports, and this question has no ToolKit in it:
        // the caller is editing one and knows which. An empty id is the honest answer; the alternative
        // would be guessing from this store's root, which every ToolKit shares.
        var table = KeyTable.From(string.Empty, keys);

        // The effective document is deliberately discarded. This method answers "what would be
        // different", and returning the pruned document as well would invite a caller to save it —
        // which is the one thing a diagnostic must never cause.
        return SurfaceValidator.Validate(document, table).Warnings;
    }

    /// <inheritdoc/>
    public void Delete(string toolkitId)
    {
        if (string.IsNullOrWhiteSpace(toolkitId))
            return;

        var path = PathFor(toolkitId);
        if (!File.Exists(path))
            return;

        File.Delete(path);
        Changed?.Invoke(this, new SurfaceChangedEventArgs(toolkitId));
    }

    /// <summary>
    /// Walks a parsed document, applying the file-level checks first and then the element-level
    /// ones. Caller owns <paramref name="root"/>.
    /// </summary>
    private static SurfaceLoadResult ReadDocument(JsonElement root, string toolkitId)
    {
        if (root.ValueKind != JsonValueKind.Object)
        {
            return SurfaceLoadResult.Refused(FileError(
                toolkitId, "surface.file.root-not-object",
                $"'{FileName}' must contain a JSON object.",
                ("file", FileName)));
        }

        // File layer: the two numbers that say how to read everything else. Both are probed with
        // TryReadInt rather than ReadInt, because "the field is absent" and "the field says the
        // current value" have to be different answers. A file with no layoutVersion has not said
        // which layout model it was written in; filling in the current one is exactly the guess
        // this field exists to prevent.
        if (!TryReadInt(root, "schemaVersion", out var schemaVersion))
        {
            return SurfaceLoadResult.Refused(FileError(
                toolkitId, SurfaceDiagnosticCodes.FileMissingVersion,
                $"'{FileName}' does not declare 'schemaVersion'. A file that does not say which " +
                "schema it is written in cannot be read as if it said the current one.",
                ("file", FileName), ("field", "schemaVersion")));
        }

        if (schemaVersion != SurfaceDocument.CurrentSchemaVersion)
        {
            return SurfaceLoadResult.Refused(FileError(
                toolkitId, "surface.file.unsupported-schema",
                $"'{FileName}' declares schemaVersion {schemaVersion}; this build understands " +
                $"{SurfaceDocument.CurrentSchemaVersion}. Refusing rather than guessing.",
                ("file", FileName),
                ("version", Invariant(schemaVersion)),
                ("expected", Invariant(SurfaceDocument.CurrentSchemaVersion))));
        }

        if (!TryReadInt(root, "layoutVersion", out var layoutVersion))
        {
            return SurfaceLoadResult.Refused(FileError(
                toolkitId, SurfaceDiagnosticCodes.FileMissingVersion,
                $"'{FileName}' does not declare 'layoutVersion'. This file was written before the " +
                "layout model had a version, or it predates the model entirely; either way laying " +
                "it out under the current rules would be a guess.",
                ("file", FileName), ("field", "layoutVersion")));
        }

        if (layoutVersion != SurfaceDocument.CurrentLayoutVersion)
        {
            // A probe, not a preference: a future build that writes layout model 2 must be refused
            // here rather than laid out as if it were model 1.
            return SurfaceLoadResult.Refused(FileError(
                toolkitId, "surface.file.unsupported-layout-version",
                $"'{FileName}' declares layoutVersion {layoutVersion}; this build lays out " +
                $"{SurfaceDocument.CurrentLayoutVersion}. Refusing rather than reflowing.",
                ("file", FileName),
                ("version", Invariant(layoutVersion)),
                ("expected", Invariant(SurfaceDocument.CurrentLayoutVersion))));
        }

        if (!root.TryGetProperty("elements", out var elements) || elements.ValueKind != JsonValueKind.Array)
        {
            return SurfaceLoadResult.Refused(FileError(
                toolkitId, "surface.file.elements-missing",
                $"'{FileName}' has no 'elements' array.",
                ("file", FileName)));
        }

        var kept = new List<SurfaceElement>(elements.GetArrayLength());
        List<Diagnostic>? warnings = null;

        // The document layer gets the same unknown-field check the element layer has had since the
        // `col`/`column` incident. Without it, `columns: 4` on an old file was read by nothing and
        // reported by nothing — the field was simply gone. A warning rather than a refusal: the
        // document may still lay out perfectly, and the author is the one who can act on it.
        foreach (var unknown in UnknownDocumentMembers(root))
        {
            (warnings ??= []).Add(ElementError(
                toolkitId, SurfaceDiagnosticCodes.FileUnknownField,
                $"'{FileName}' has an unrecognised top-level field '{unknown}'; it was ignored. " +
                "Layout files written for an older layout model often carry one.",
                ("file", FileName), ("field", unknown)));
        }

        // The position in the array, counted from 1, is the only location a person can act on: the
        // deserialiser's own message quotes a byte offset into a file nobody counts by bytes. The
        // row is read out of the raw JSON rather than off the element, because the element is
        // exactly what failed to parse.
        var position = 0;

        foreach (var element in elements.EnumerateArray())
        {
            position++;

            SurfaceElement? parsed;
            try
            {
                parsed = JsonSerializer.Deserialize<SurfaceElement>(element.GetRawText(), SerializerOptions);
            }
            catch (JsonException ex)
            {
                // One unknown type must not take the card down with it.
                (warnings ??= []).Add(ElementError(
                    toolkitId, "surface.element.unsupported-type",
                    $"Dropped element {position} ({TypeAt(element)}): {ex.Message}",
                    ("row", TryReadRow(element)), ("type", TypeAt(element)), ("reason", ex.Message)));
                continue;
            }

            if (parsed is null)
            {
                // No `row` and no `type` here, and that is not an omission: the thing in the array
                // is `null`, so it never claimed either. Its position in the file is the only place
                // it can be found, and it gets its own placeholder name so a sentence cannot print
                // an array index where it says "row".
                (warnings ??= []).Add(ElementError(
                    toolkitId, "surface.element.empty",
                    $"Dropped element {position} of 'elements': it deserialised to null.",
                    ("index", Invariant(position))));
                continue;
            }

            // A misspelled field is not an error to the serialiser: it lands in no property and
            // the element keeps its defaults. That is how a file written with `col` rendered every
            // element in column 1 while reporting no problems at all. The element is kept — it may
            // still be perfectly drawable — but the author is told the field went nowhere.
            foreach (var unknown in UnknownMembers(element, parsed))
            {
                // `events` is not a misspelling — it is the one member this build deliberately does
                // not put on the kinds that cannot speak. Reporting it as an unrecognised field would
                // send the author looking for a spelling that does not exist.
                if (string.Equals(unknown, EventsMember, StringComparison.OrdinalIgnoreCase))
                {
                    // `kindName` is the file word here, not a localised name: this assembly has no
                    // dictionary, so it can only record what it knows. The client replaces the value
                    // with the reader's own word before showing the sentence, and falls back to this
                    // one when it has none — see SurfaceDiagnosticText.Describe.
                    var eventsKind = SurfaceElementKind.Of(parsed);

                    (warnings ??= []).Add(ElementError(
                        toolkitId, SurfaceDiagnosticCodes.EventsNotAllowed,
                        $"Element of type '{eventsKind}' cannot declare 'events'; only a " +
                        "Button or an Input speaks on its own, and the others' values travel under " +
                        "whichever element does. The field was ignored.",
                        ("kind", eventsKind), ("kindName", eventsKind)));
                    continue;
                }

                var fieldKind = SurfaceElementKind.Of(parsed);

                (warnings ??= []).Add(ElementError(
                    toolkitId, SurfaceDiagnosticCodes.ElementUnknownField,
                    $"Element of type '{fieldKind}' has an unrecognised field " +
                    $"'{unknown}'; it was ignored and the default applied.",
                    ("kind", fieldKind), ("kindName", fieldKind), ("field", unknown)));
            }

            kept.Add(parsed);
        }

        return new SurfaceLoadResult(
            new SurfaceDocument { SchemaVersion = schemaVersion, LayoutVersion = layoutVersion, Elements = kept },
            [],
            warnings ?? []);
    }

    /// <summary>Reads an integer, or reports that it was not there or was not one.</summary>
    /// <remarks>
    /// The difference from <see cref="ReadInt"/> is the whole reason this overload exists: a missing
    /// field must not be readable as a value. Callers that genuinely want a default (nothing in this
    /// file does, since both version probes are mandatory) should say so by name.
    /// </remarks>
    private static bool TryReadInt(JsonElement root, string name, out int value)
    {
        if (root.TryGetProperty(name, out var property)
            && property.ValueKind == JsonValueKind.Number
            && property.TryGetInt32(out value))
        {
            return true;
        }

        value = 0;
        return false;
    }

    private static int ReadInt(JsonElement root, string name, int fallback)
        => TryReadInt(root, name, out var value) ? value : fallback;

    /// <summary>The field names on the document itself that no property of <see cref="SurfaceDocument"/> claims.</summary>
    /// <remarks>
    /// The same comparison <see cref="UnknownMembers"/> makes for one element, made one level up.
    /// It exists because the element layer had it and the document layer did not: a file could carry
    /// <c>columns: 4</c> — a field this build no longer reads — and be silently laid out with no one
    /// told the value went nowhere. See the `col`/`column` incident for what that looks like when it
    /// happens to a field that <i>was</i> being read.
    /// </remarks>
    private static IEnumerable<string> UnknownDocumentMembers(JsonElement root)
    {
        if (root.ValueKind != JsonValueKind.Object)
            yield break;

        var known = KnownMembers(typeof(SurfaceDocument), includeDiscriminator: false);
        foreach (var property in root.EnumerateObject())
        {
            if (!known.Contains(property.Name))
                yield return property.Name;
        }
    }

    /// <summary>
    /// The field names on one element that no property of its type claims.
    /// </summary>
    /// <remarks>
    /// <para>Read straight off the JSON rather than configured, because the point is to compare the
    /// file against the type as it is compiled today. A hand-maintained list would drift from the
    /// type, and the drift would be silent in exactly the way this check exists to catch.</para>
    ///
    /// <para><c>System.Text.Json</c> can be told to reject unknown members
    /// (<c>JsonUnmappedMemberHandling.Disallow</c>), but it throws — one misspelled field would
    /// take the whole card down instead of the one element. The element here is kept and the
    /// warning names the field, which is the granularity §3.3.4 asks for.</para>
    /// </remarks>
    private static IEnumerable<string> UnknownMembers(JsonElement element, SurfaceElement parsed)
    {
        if (element.ValueKind != JsonValueKind.Object)
            yield break;

        var known = KnownMembers(parsed.GetType());
        foreach (var property in element.EnumerateObject())
        {
            if (!known.Contains(property.Name))
                yield return property.Name;
        }
    }

    /// <summary>
    /// The JSON names a type accepts: every <see cref="JsonPropertyNameAttribute"/> on it and its
    /// base, plus the polymorphic discriminator when <paramref name="includeDiscriminator"/> is set.
    /// </summary>
    /// <remarks>
    /// <para>The discriminator is an element-only field: it says which concrete record an array entry
    /// is. A document has no such thing, so asking for it there would quietly excuse a stray
    /// <c>type</c> on the root — a field nothing reads, reported by nothing, which is the exact shape
    /// this whole check exists to catch.</para>
    ///
    /// <para><b>Cached per type.</b> The result depends only on the compiled type, and this method is
    /// called once per element of every layout that is loaded — a card of forty elements ran the same
    /// reflection walk forty times per read. The table is built on first use and never invalidated:
    /// types do not change while the process runs.</para>
    /// </remarks>
    private static HashSet<string> KnownMembers(Type type, bool includeDiscriminator = true)
    {
        var key = (type, includeDiscriminator);
        if (MemberNameCache.TryGetValue(key, out var cached))
            return cached;

        var names = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        if (includeDiscriminator)
            names.Add(DiscriminatorName);

        for (var current = type; current is not null && current != typeof(object); current = current.BaseType)
        {
            foreach (var property in current.GetProperties(
                         System.Reflection.BindingFlags.Public
                         | System.Reflection.BindingFlags.Instance
                         | System.Reflection.BindingFlags.DeclaredOnly))
            {
                var explicitName = property
                    .GetCustomAttributes(typeof(JsonPropertyNameAttribute), inherit: true)
                    .Cast<JsonPropertyNameAttribute>()
                    .FirstOrDefault();

                names.Add(explicitName?.Name ?? SerializerOptions.PropertyNamingPolicy?.ConvertName(property.Name) ?? property.Name);
            }
        }

        MemberNameCache[key] = names;
        return names;
    }

    /// <summary>The per-type member-name tables, built once each.</summary>
    private static readonly System.Collections.Concurrent.ConcurrentDictionary<(Type, bool), HashSet<string>> MemberNameCache = new();

    /// <summary>The discriminator property every element carries. It names a type, not a field.</summary>
    private const string DiscriminatorName = "type";

    /// <summary>
    /// The member only the two speaking kinds carry. Named once because it is compared here and
    /// declared in the contract — a literal on both sides is how a rename goes half-done.
    /// </summary>
    private const string EventsMember = "events";

    private static Diagnostic FileError(
        string toolkitId, string code, string message, params (string Name, string Value)[] data)
        => Diagnostic.Error(code, message, new DiagnosticPath(ToolkitId: toolkitId), Values(data));

    private static Diagnostic ElementError(
        string toolkitId, string code, string message, params (string Name, string Value)[] data)
        => Diagnostic.Warning(code, message, new DiagnosticPath(ToolkitId: toolkitId), Values(data));

    /// <summary>
    /// The named values a diagnostic's sentence was built from, as <see cref="Diagnostic.Data"/>
    /// carries them.
    /// </summary>
    /// <remarks>
    /// <para>One entry per <c>{name}</c> placeholder, written on the same call as the message it
    /// belongs to — that adjacency is the only thing that keeps the two from drifting apart, since
    /// nothing can check an interpolated string against a dictionary.</para>
    ///
    /// <para><see langword="null"/> rather than an empty dictionary when a sentence names no values:
    /// the client reads "there is nothing to substitute" from one meaning, not two.</para>
    /// </remarks>
    private static IReadOnlyDictionary<string, string>? Values(params (string Name, string Value)[] pairs)
    {
        if (pairs.Length == 0)
            return null;

        var values = new Dictionary<string, string>(pairs.Length, StringComparer.Ordinal);
        foreach (var (name, value) in pairs)
            values[name] = value;

        return values;
    }

    /// <summary>A number the way the English sentence spells it: invariant, never localised digits.</summary>
    /// <remarks>
    /// The message already interpolates these numbers through the current culture. Formatting the
    /// dictionary the same way keeps the translation and the fallback showing the same figure on the
    /// same machine.
    /// </remarks>
    private static string Invariant(int value) => value.ToString(CultureInfo.InvariantCulture);

    /// <summary>The <c>row</c> an unparseable element asked for, or <c>?</c> when it did not say.</summary>
    /// <remarks>
    /// Read off the raw JSON, not off a <see cref="SurfaceElement"/>, because in both places this is
    /// called the element is exactly what could not be built. A file whose element failed to parse
    /// may still say <c>"row": 3</c>, and that row number is what the author needs to go edit — the
    /// array position is only a fallback for an element that could not even name a row.
    ///
    /// <para>Returns the question mark rather than throwing: the sentence has to survive a file
    /// whose row is a string, a float or absent, because it exists to describe such a file.</para>
    /// </remarks>
    private static string TryReadRow(JsonElement element)
        => element.ValueKind == JsonValueKind.Object
            && element.TryGetProperty("row", out var row)
            && row.ValueKind == JsonValueKind.Number
            && row.TryGetInt32(out var number)
                ? Invariant(number)
                : "?";

    /// <summary>The <c>type</c> an unparseable element claimed, or <c>?</c> when it did not say.</summary>
    /// <remarks>
    /// A dropped element still has a type name worth showing: it is the word the author typed and
    /// the word this build did not recognise, which is the whole reason the element went missing.
    /// Blanked only when the property is absent or is not a string.
    /// </remarks>
    private static string TypeAt(JsonElement element)
        => element.ValueKind == JsonValueKind.Object
            && element.TryGetProperty("type", out var type)
            && type.ValueKind == JsonValueKind.String
            && type.GetString() is { Length: > 0 } name
                ? name
                : "?";

    /// <summary>
    /// The layout file's path for a ToolKit.
    /// </summary>
    /// <remarks>
    /// <b>The guard runs here, not only at compile time.</b> This used to be a bare
    /// <c>Path.Combine</c> justified by "the compiler already rejected bad ids" — a claim about a
    /// different code path. The layout store is reachable from the editor and from
    /// <c>ISurfaceStore</c> with whatever id the caller has, and on a platform where
    /// <c>Path.Combine(root, "../x")</c> simply resolves, that is a write outside the ToolKit.
    /// </remarks>
    /// <exception cref="ArgumentException">The id is not a usable path segment.</exception>
    private string PathFor(string toolkitId)
        => Path.Combine(Contract.ToolkitIdGuard.Combine(_root, toolkitId), FileName);
}
