namespace KitX.WorkflowV6.Serialization;

using System.Text.Json;
using System.Text.Json.Serialization;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Ast;
using KitX.WorkflowV6.Ir.Statements;

// ─────────────────────────────────────────────────────────────────────────────
// WorkflowSerializer — bidirectional Workflow ↔ JSON.
//
// Ported concept from archived v5.1 KitX.WorkflowIR.Serialization.IrSerializer: serialise the
// structured IR to JSON via a DTO layer (so the wire format is explicit and decoupled
// from the immutable model) and deserialise back. Used by the on-disk workflow file
// format (KitX.FileFormats) and by the Dashboard's storage service.
//
// JSON conventions match v5: PascalCase, WriteIndented for human-readable files.
// Fingerprint is unwrapped to its Value string; Annotation payloads are flattened.
//
// Phase 7 uses System.Text.Json polymorphic serialization via [JsonPolymorphic] +
// [JsonDerivedType] attributes on KsNode and Statement — the discriminant is the
// "$kind" property emitted by System.Text.Json's polymorphic mode. Each statement
// carries its StatementKind as well, for wire-stable dispatch.
//
// A version field ("v6.0") is written at the top of every serialised document so
// future migration logic can detect the IR version.
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>Serialises and deserialises <see cref="Workflow"/> to/from JSON.</summary>
public static class WorkflowSerializer
{
    private const string Version = "v6.0";

    /// <summary>Major version prefix accepted by <see cref="Deserialize"/> (the wire format
    /// is documented as "v6.0"; the bare "v6" form is accepted for legacy tool output).</summary>
    private const string VersionPrefix = "v6";

    private static readonly JsonSerializerOptions Options = new()
    {
        WriteIndented = true,
        // No PropertyNamingPolicy: PascalCase is the C# default (properties keep their names).
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
        Converters = { new FingerprintJsonConverter(), new KsLiteralValueConverter() },
    };

    /// <summary>Serialises a <see cref="Workflow"/> to an indented JSON string.</summary>
    public static string Serialize(Workflow ir)
    {
        ArgumentNullException.ThrowIfNull(ir);
        var doc = new WorkflowDocument
        {
            Version = Version,
            Body = [.. ir.Body],
            // Ordinal name ordering: the dictionaries are unordered by contract, so the
            // serialised text must impose a stable order or two equal workflows would
            // produce different bytes (breaking file-level diffing/caching).
            Constants = ir.Constants.Values.OrderBy(c => c.Name, StringComparer.Ordinal),
            GlobalVars = ir.GlobalVars.Values.OrderBy(g => g.Name, StringComparer.Ordinal),
            HelperFunctions = [.. ir.HelperFunctions],
            Annotations = [.. ir.Annotations],
            DetachedGraphs = [.. ir.DetachedGraphs],
            ConstantsDocComment = ir.ConstantsDocComment,
            GlobalVarsDocComment = ir.GlobalVarsDocComment,
            TrailingDocComment = ir.TrailingDocComment,
        };
        return JsonSerializer.Serialize(doc, Options);
    }

    /// <summary>True when <paramref name="version"/> is a v6 wire format this build reads.</summary>
    private static bool IsSupportedVersion(string? version)
        => !string.IsNullOrEmpty(version)
           && version.StartsWith(VersionPrefix, StringComparison.OrdinalIgnoreCase);

    /// <summary>Deserialises a JSON string into a <see cref="Workflow"/>.</summary>
    public static Workflow Deserialize(string json)
    {
        ArgumentNullException.ThrowIfNull(json);
        var doc = JsonSerializer.Deserialize<WorkflowDocument>(json, Options)
            ?? throw new JsonException("Failed to deserialize Workflow document.");
        if (!IsSupportedVersion(doc.Version))
            throw new JsonException(
                $"Unsupported workflow document version '{doc.Version}'; this build reads '{Version}'.");
        // Duplicate names are malformed input, not a crash: first occurrence wins (the
        // same rule the BP reverse translator uses for duplicate definition nodes).
        var constants = ImmutableDictionary.CreateBuilder<string, Constant>(StringComparer.Ordinal);
        foreach (var c in doc.Constants ?? [])
            if (!string.IsNullOrEmpty(c.Name) && !constants.ContainsKey(c.Name))
                constants.Add(c.Name, c);
        var globalVars = ImmutableDictionary.CreateBuilder<string, GlobalVar>(StringComparer.Ordinal);
        foreach (var g in doc.GlobalVars ?? [])
            if (!string.IsNullOrEmpty(g.Name) && !globalVars.ContainsKey(g.Name))
                globalVars.Add(g.Name, g);
        return new Workflow
        {
            Body = [.. (doc.Body ?? [])],
            Constants = constants.ToImmutable(),
            GlobalVars = globalVars.ToImmutable(),
            HelperFunctions = [.. (doc.HelperFunctions ?? [])],
            Annotations = [.. (doc.Annotations ?? [])],
            DetachedGraphs = [.. (doc.DetachedGraphs ?? [])],
            // Optional doc comments: an absent field deserialises as null (the
            // renderer distinguishes "no comment" from an empty string).
            ConstantsDocComment = doc.ConstantsDocComment,
            GlobalVarsDocComment = doc.GlobalVarsDocComment,
            TrailingDocComment = doc.TrailingDocComment,
        };
    }
}

/// <summary>The top-level serialisation envelope. Carries the version + the IR content.</summary>
internal sealed class WorkflowDocument
{
    public string Version { get; set; } = "v6.0";
    public List<Statement> Body { get; set; } = [];
    public IEnumerable<Constant>? Constants { get; set; }
    public IEnumerable<GlobalVar>? GlobalVars { get; set; }
    public List<HelperFunction> HelperFunctions { get; set; } = [];
    public List<Annotation> Annotations { get; set; } = [];
    public List<DetachedGraph> DetachedGraphs { get; set; } = [];
    public string? ConstantsDocComment { get; set; }
    public string? GlobalVarsDocComment { get; set; }
    public string? TrailingDocComment { get; set; }
}

// ── JSON converters for value types that don't serialize natively ──

/// <summary>Serialises Fingerprint as a bare string (its Value), not a nested object.</summary>
internal sealed class FingerprintJsonConverter : JsonConverter<Fingerprint>
{
    public override Fingerprint Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options)
        => new(reader.GetString() ?? string.Empty);

    public override void Write(Utf8JsonWriter writer, Fingerprint value, JsonSerializerOptions options)
        => writer.WriteStringValue(value.Value);
}

/// <summary>
/// Serialises the object-typed Value of a KsLiteral. System.Text.Json would otherwise
/// round-trip it as a JsonElement (breaking equality with the original boxed value).
///
/// Type fidelity is the reason this converter exists, so ambiguous CLR types are written
/// as a tagged object <c>{"$ksType":"char","$ksValue":"x"}</c>:
/// <list type="bullet">
/// <item><b>char</b> — otherwise indistinguishable from a one-character string.</item>
/// <item><b>double</b> — an integral double (<c>5.0</c>) would read back as <c>int</c>, and
/// NaN/±Infinity cannot be represented by a JSON number at all.</item>
/// <item><b>long</b> — a small long would read back as <c>int</c>.</item>
/// </list>
/// Plain strings / ints / bools / null keep their previous un-tagged form, so documents
/// written before tagging stay readable (the reader accepts both forms).
/// Public so the [JsonConverter] attribute on KsLiteral.Value can reference it.
/// </summary>
public sealed class KsLiteralValueConverter : JsonConverter<object?>
{
    private const string TagProperty = "$ksType";
    private const string ValueProperty = "$ksValue";

    public override object? Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options)
    {
        if (reader.TokenType == JsonTokenType.StartObject)
        {
            using var doc = JsonDocument.ParseValue(ref reader);
            var root = doc.RootElement;
            if (root.TryGetProperty(TagProperty, out var tag))
            {
                var raw = root.TryGetProperty(ValueProperty, out var v) ? v : default;
                return tag.GetString() switch
                {
                    "char" when raw.ValueKind == JsonValueKind.String && raw.GetString() is { Length: > 0 } cs
                        => cs[0],
                    "double" when raw.ValueKind == JsonValueKind.String
                        => ParseDoubleText(raw.GetString()!),
                    "long" when raw.ValueKind == JsonValueKind.String
                        => long.Parse(raw.GetString()!, System.Globalization.CultureInfo.InvariantCulture),
                    "int" when raw.ValueKind == JsonValueKind.Number => raw.GetInt32(),
                    "bool" => raw.ValueKind == JsonValueKind.True,
                    "string" => raw.ValueKind == JsonValueKind.String ? raw.GetString() : null,
                    _ => root.Clone(),
                };
            }
            // Unknown object shape (not produced by this converter) — preserve it.
            return root.Clone();
        }

        return reader.TokenType switch
        {
            JsonTokenType.String => reader.GetString(),
            JsonTokenType.Number => reader.TryGetInt32(out var i) ? (object)i
                                 : reader.TryGetInt64(out var l) ? (object)l
                                 : reader.GetDouble(),
            JsonTokenType.True => true,
            JsonTokenType.False => false,
            JsonTokenType.Null => null,
            _ => JsonDocument.ParseValue(ref reader).RootElement.Clone(),
        };
    }

    public override void Write(Utf8JsonWriter writer, object? value, JsonSerializerOptions options)
    {
        switch (value)
        {
            case null: writer.WriteNullValue(); break;
            case string s: writer.WriteStringValue(s); break;
            case int i: writer.WriteNumberValue(i); break;
            case bool b: writer.WriteBooleanValue(b); break;
            case char c: WriteTagged(writer, "char", c.ToString()); break;
            case double d: WriteTagged(writer, "double", d.ToString("R", System.Globalization.CultureInfo.InvariantCulture)); break;
            case long l: WriteTagged(writer, "long", l.ToString(System.Globalization.CultureInfo.InvariantCulture)); break;
            default: JsonSerializer.Serialize(writer, value, value.GetType(), options); break;
        }
    }

    private static void WriteTagged(Utf8JsonWriter writer, string type, string text)
    {
        writer.WriteStartObject();
        writer.WriteString(TagProperty, type);
        writer.WriteString(ValueProperty, text);
        writer.WriteEndObject();
    }

    private static double ParseDoubleText(string text) => text switch
    {
        "NaN" => double.NaN,
        "Infinity" => double.PositiveInfinity,
        "-Infinity" => double.NegativeInfinity,
        _ => double.Parse(text, System.Globalization.CultureInfo.InvariantCulture),
    };
}

