using System.Collections.Immutable;
using System.Globalization;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;

namespace KitX.WorkflowV6.Ir;

// ─────────────────────────────────────────────────────────────────────────────
// WorkflowOverrides — user constant/global overrides applied before execution.
//
// Extracted from the Dashboard VM (P4-α) so that the run-by-id path can reuse the
// exact same override semantics as the in-editor Run/DebugRun. Because v6 codegen inlines
// InitialValueExpression directly into the generated C# source (CodegenBase
// RenderIdentifier), an override must be a *valid C# literal expression* for the
// declared type — hence the type-aware RenderLiteral below.
//
// SECURITY (W-2): the rendered text is spliced verbatim into generated C# source
// (e.g. `public int counter = <text>;`). Non-string types are therefore validated
// with a strict lexical grammar before they are allowed through — a payload like
// `0; File.WriteAllText(...) //` must be rejected, never inlined. String values
// are safe because they are quoted + escaped by the shared codec. The validation
// lives here (the single chokepoint for run-by-id overrides); the same semantics
// apply to the in-editor path, which funnels through ApplyConstantOverrides.
// ─────────────────────────────────────────────────────────────────────────────

public static class WorkflowOverrides
{
    // ── Strict lexical grammars (W-2) ──
    //
    // These accept ONLY the character classes that can appear in the corresponding
    // C# numeric/bool literal. Anything else (;, (, ), /, *, =, hex 0x, ...) fails
    // the lexeme check and is rejected with a diagnostic. Parsing with the exact
    // CLR type then guards the RANGE (an overflow like "99999999999999999999"
    // would otherwise pass the lexeme check but fail to compile).

    /// <summary>Optional sign + decimal digits (int/long).</summary>
    private static readonly Regex IntegralLexeme = new(
        @"^[+-]?[0-9]+$", RegexOptions.CultureInvariant | RegexOptions.Compiled);

    /// <summary>Optional sign + digits + optional single fraction + optional exponent (double/float).</summary>
    private static readonly Regex FloatLexeme = new(
        @"^[+-]?[0-9]+(\.[0-9]+)?([eE][+-]?[0-9]+)?$", RegexOptions.CultureInvariant | RegexOptions.Compiled);

    /// <summary>
    /// Renders a user-entered value as a valid C# literal expression for the given
    /// KS type. Strings/chars are quoted+escaped via the shared
    /// <see cref="KsScalarLiteralCodec"/> (W-7); bool/int/long/double/float pass
    /// through ONLY after strict lexical validation (W-2) — invalid values throw
    /// <see cref="InvalidOperationException"/> with the offending value/type instead
    /// of producing injectable source.
    /// </summary>
    /// <remarks>
    /// There is no "pass the text through" arm. An earlier version ended in
    /// <c>_ => text</c> (and skipped validation entirely for an empty type), which meant
    /// a constant whose declared type was <c>object</c> — or any type this switch did
    /// not know — had the user's text spliced straight into generated C#:
    /// <c>0; File.Delete(...) //</c> compiled as a statement after the initialiser.
    /// Unknown/structured types now go through <see cref="EncodeScalarLiteral"/>, which
    /// can only produce a quoted string or a validated numeric/bool literal.
    /// </remarks>
    public static string RenderLiteral(string? text, string type)
    {
        if (text is null) return "default";
        return NormalizeType(type) switch
        {
            "string" => KsScalarLiteralCodec.EncodeStringLiteral(text),
            "char" => EncodeCharLiteral(text),
            "bool" => ParseBool(text),
            "int" => ParseNumeric(text, "int", IntegralLexeme, static s =>
                int.TryParse(s, NumberStyles.Integer, CultureInfo.InvariantCulture, out _)),
            "long" => ParseNumeric(text, "long", IntegralLexeme, static s =>
                long.TryParse(s, NumberStyles.Integer, CultureInfo.InvariantCulture, out _)),
            "double" => ParseNumeric(text, "double", FloatLexeme, static s =>
                double.TryParse(s, NumberStyles.Float, CultureInfo.InvariantCulture, out _)),
            // A float initialiser without the `f` suffix is CS0664 ("cannot implicitly
            // convert double to float"): the literal parser always types a decimal
            // literal as double.
            "float" => ParseNumeric(text, "float", FloatLexeme, static s =>
                float.TryParse(s, NumberStyles.Float, CultureInfo.InvariantCulture, out _)) + "f",
            // dict / JsonElement / object / dynamic / any other declared type: no raw
            // text ever reaches the source. A dict override carries JSON text, which is
            // a STRING literal as far as C# is concerned; the runtime override path
            // (ParseTypedOverride) parses it into a real dictionary instead.
            _ => EncodeScalarLiteral(text),
        };
    }

    /// <summary>
    /// Parses a user override into the CLR value for its declared type, using exactly the
    /// validation <see cref="RenderLiteral"/> applies. This is the runtime-override
    /// counterpart: the generated <c>G.ApplyOverrides</c> assigns these values to fields
    /// instead of the override being baked into the compiled source.
    /// </summary>
    /// <exception cref="InvalidOperationException">
    /// The text is not a valid literal for <paramref name="type"/> (same rejection as
    /// <see cref="RenderLiteral"/>: bad number, bad bool, multi-character char, bad JSON).
    /// </exception>
    public static object? ParseTypedOverride(string? text, string type)
    {
        if (text is null) return null;
        return NormalizeType(type) switch
        {
            "string" => text,
            "char" => text.Length == 1
                ? text[0]
                : throw InvalidValue(text, "char"),
            "bool" => bool.TryParse(text, out var b) ? b : throw InvalidValue(text, "bool"),
            "int" => int.TryParse(text, NumberStyles.Integer, CultureInfo.InvariantCulture, out var i)
                ? i
                : throw InvalidValue(text, "int"),
            "long" => long.TryParse(text, NumberStyles.Integer, CultureInfo.InvariantCulture, out var l)
                ? l
                : throw InvalidValue(text, "long"),
            "double" => double.TryParse(text, NumberStyles.Float, CultureInfo.InvariantCulture, out var d)
                ? d
                : throw InvalidValue(text, "double"),
            "float" => float.TryParse(text, NumberStyles.Float, CultureInfo.InvariantCulture, out var f)
                ? f
                : throw InvalidValue(text, "float"),
            // dict keeps its JSON text: the generated ApplyOverrides feeds it through
            // JsonToDict, which needs the text rather than a pre-built element.
            "dict" => text,
            "jsonelement" or "json" => ParseJsonElement(text),
            _ => InferScalar(text),
        };
    }

    /// <summary>
    /// Canonicalises a declared KS type: trimmed, lower-cased, nullable suffix removed.
    /// Codegen writes the type verbatim into generated C#, so <c>int?</c> and <c>Int </c>
    /// both have to land on the same override semantics.
    /// </summary>
    private static string NormalizeType(string? type)
        => (type ?? string.Empty).Trim().TrimEnd('?').ToLowerInvariant();

    /// <summary>
    /// Encodes text as a C# literal without trusting its content: a recognised bool,
    /// integer or decimal becomes that literal, everything else becomes a quoted string.
    /// Used for types whose C# shape this class cannot know (object/dynamic/dict/...).
    /// </summary>
    private static string EncodeScalarLiteral(string text)
    {
        if (bool.TryParse(text, out var b)) return b ? "true" : "false";
        if (IntegralLexeme.IsMatch(text)
            && long.TryParse(text, NumberStyles.Integer, CultureInfo.InvariantCulture, out var l))
            return l.ToString(CultureInfo.InvariantCulture);
        if (FloatLexeme.IsMatch(text)
            && double.TryParse(text, NumberStyles.Float, CultureInfo.InvariantCulture, out var d))
            return DoubleLiteral(d);
        return KsScalarLiteralCodec.EncodeStringLiteral(text);
    }

    /// <summary>Infers the runtime CLR value of an untyped override, same order as
    /// <see cref="EncodeScalarLiteral"/>: bool, then integer, then decimal, then text.</summary>
    private static object InferScalar(string text)
    {
        if (bool.TryParse(text, out var b)) return b;
        if (IntegralLexeme.IsMatch(text)
            && long.TryParse(text, NumberStyles.Integer, CultureInfo.InvariantCulture, out var l))
            return l;
        if (FloatLexeme.IsMatch(text)
            && double.TryParse(text, NumberStyles.Float, CultureInfo.InvariantCulture, out var d))
            return d;
        return text;
    }

    private static JsonElement ParseJsonElement(string text)
    {
        try
        {
            return JsonSerializer.Deserialize<JsonElement>(text);
        }
        catch (JsonException ex)
        {
            throw new InvalidOperationException(
                $"Override value '{text}' is not valid JSON: {ex.Message}", ex);
        }
    }

    /// <summary>
    /// Renders a char-typed override. A single character goes through the shared codec
    /// (which knows the char escape set); a longer value is a user error, but it is still
    /// escaped rather than pasted raw — <c>\r</c>/<c>\n</c> in particular must become
    /// escape sequences, not line breaks inside a char literal.
    /// </summary>
    private static string EncodeCharLiteral(string text)
    {
        if (text.Length == 1) return KsScalarLiteralCodec.EncodeCharLiteral(text[0]);
        var sb = new StringBuilder(text.Length + 2);
        sb.Append('\'');
        foreach (var ch in text) AppendCharEscape(sb, ch);
        sb.Append('\'');
        return sb.ToString();
    }

    private static void AppendCharEscape(StringBuilder sb, char ch)
    {
        switch (ch)
        {
            case '\\': sb.Append("\\\\"); break;
            case '\'': sb.Append("\\'"); break;
            case '\0': sb.Append("\\0"); break;
            case '\a': sb.Append("\\a"); break;
            case '\b': sb.Append("\\b"); break;
            case '\f': sb.Append("\\f"); break;
            case '\n': sb.Append("\\n"); break;
            case '\r': sb.Append("\\r"); break;
            case '\t': sb.Append("\\t"); break;
            case '\v': sb.Append("\\v"); break;
            default:
                if (char.IsControl(ch)) sb.Append("\\u").Append(((int)ch).ToString("x4", CultureInfo.InvariantCulture));
                else sb.Append(ch);
                break;
        }
    }

    /// <summary>Round-trippable double literal: <c>R</c> never emits a bare exponent that
    /// C# would read differently, and the <c>d</c> suffix keeps it a double.</summary>
    private static string DoubleLiteral(double value)
        => value.ToString("R", CultureInfo.InvariantCulture) + "d";

    /// <summary>Validates a bool override; returns the canonical lowercase C# literal.</summary>
    private static string ParseBool(string text)
    {
        if (!bool.TryParse(text, out var value))
            throw InvalidValue(text, "bool");
        return value ? "true" : "false";
    }

    /// <summary>
    /// Validates a numeric override: lexical grammar first (rejects injection), then
    /// range via the exact CLR parse. The original lexeme is returned verbatim when
    /// valid — it is already canonical C#.
    /// </summary>
    private static string ParseNumeric(
        string text, string type, Regex lexeme, Func<string, bool> rangeCheck)
    {
        if (!lexeme.IsMatch(text) || !rangeCheck(text))
            throw InvalidValue(text, type);
        return text;
    }

    private static InvalidOperationException InvalidValue(string text, string type)
        => new($"Override value '{text}' is not a valid {type} literal (injected code is rejected; "
             + "expected: true/false, a signed integer, or a signed decimal/exponent number)");

    /// <summary>
    /// Applies name → value overrides to the IR's <see cref="Workflow.Constants"/> and
    /// <see cref="Workflow.GlobalVars"/> via with-expressions, rewriting
    /// <c>InitialValueExpression</c> (compile-time text inlining). Returns the input
    /// unchanged when there are no overrides or no matching names. Throws
    /// <see cref="InvalidOperationException"/> (with the offending name attached) when
    /// an override value fails <see cref="RenderLiteral"/>'s strict validation.
    /// </summary>
    public static Workflow ApplyConstantOverrides(
        Workflow ir, IReadOnlyDictionary<string, string?>? overrides)
    {
        if (overrides is null || overrides.Count == 0) return ir;

        var cBuilder = ir.Constants.ToBuilder();
        var gBuilder = ir.GlobalVars.ToBuilder();
        var changed = false;

        foreach (var (name, userText) in overrides)
        {
            try
            {
                if (cBuilder.TryGetValue(name, out var c))
                {
                    cBuilder[name] = c with { InitialValueExpression = RenderLiteral(userText, c.Type) };
                    changed = true;
                }
                else if (gBuilder.TryGetValue(name, out var g))
                {
                    gBuilder[name] = g with { InitialValueExpression = RenderLiteral(userText, g.Type) };
                    changed = true;
                }
            }
            catch (InvalidOperationException ex)
            {
                throw new InvalidOperationException($"Constant override '{name}' is invalid: {ex.Message}", ex);
            }
        }

        return changed
            ? ir with { Constants = cBuilder.ToImmutable(), GlobalVars = gBuilder.ToImmutable() }
            : ir;
    }
}
