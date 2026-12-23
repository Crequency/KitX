using System.Globalization;
using System.Text;
using System.Text.RegularExpressions;
using KitX.Standard.Errors;

namespace KitX.Standard.Json;

/// <summary>
/// KCJ = RFC 8785 (JCS)：键按 UTF-16 码元升序、无空白、短转义、整数纯十进制。
/// 说明：KitX 的契约/摘要文档不应出现浮点（spec/03 §4），浮点在这里按 ECMAScript
/// Number::toString 的规则格式化（1e-7 ≤ |x| &lt; 1e21 用普通十进制），供困难输入兜底。
/// </summary>
public static class JsonCanonicalizer
{
    private static readonly Regex IntegerLexeme = new("^-?(0|[1-9][0-9]*)$", RegexOptions.CultureInvariant);

    public static string Canonicalize(JsonValue value)
    {
        ArgumentNullException.ThrowIfNull(value);
        var builder = new StringBuilder();
        WriteValue(builder, value);
        return builder.ToString();
    }

    public static string EscapeString(string value)
    {
        var builder = new StringBuilder(value.Length + 8);
        AppendString(builder, value);
        return builder.ToString();
    }

    public static void WriteValue(StringBuilder builder, JsonValue value)
    {
        ArgumentNullException.ThrowIfNull(builder);
        ArgumentNullException.ThrowIfNull(value);

        switch (value.Kind)
        {
            case JsonKind.Null:
                builder.Append("null");
                return;
            case JsonKind.Boolean:
                builder.Append(value.Boolean ? "true" : "false");
                return;
            case JsonKind.Number:
                builder.Append(FormatNumber(value.Text));
                return;
            case JsonKind.String:
                AppendString(builder, value.Text);
                return;
            case JsonKind.Array:
                builder.Append('[');
                for (var i = 0; i < value.Items.Count; i++)
                {
                    if (i > 0)
                    {
                        builder.Append(',');
                    }

                    WriteValue(builder, value.Items[i]);
                }

                builder.Append(']');
                return;
            case JsonKind.Object:
                builder.Append('{');
                var sorted = value.Properties.OrderBy(p => p.Name, StringComparer.Ordinal).ToArray();
                for (var i = 0; i < sorted.Length; i++)
                {
                    if (i > 0)
                    {
                        builder.Append(',');
                    }

                    AppendString(builder, sorted[i].Name);
                    builder.Append(':');
                    WriteValue(builder, sorted[i].Value);
                }

                builder.Append('}');
                return;
            default:
                throw new KitxException("internal", null, "unknown JSON kind");
        }
    }

    /// <summary>把 JSON 数字字面量写成 KCJ 形态。整数不得带指数；-0 归一为 0。</summary>
    public static string FormatNumber(string lexeme)
    {
        if (IntegerLexeme.IsMatch(lexeme))
        {
            return lexeme == "-0" ? "0" : lexeme;
        }

        if (!double.TryParse(lexeme, NumberStyles.Float, CultureInfo.InvariantCulture, out var value) ||
            double.IsNaN(value) || double.IsInfinity(value))
        {
            throw KitxException.OutOfRange($"number '{lexeme}' is not representable as a finite Float64");
        }

        return FormatDouble(value);
    }

    /// <summary>ECMAScript Number::toString 的子集：用于 JCS 的浮点格式。</summary>
    public static string FormatDouble(double value)
    {
        if (double.IsNaN(value) || double.IsInfinity(value))
        {
            throw KitxException.OutOfRange("NaN/Infinity cannot appear in canonical JSON");
        }

        if (value == 0)
        {
            return "0";
        }

        if (value < 0)
        {
            return "-" + FormatDouble(-value);
        }

        var text = value.ToString("R", CultureInfo.InvariantCulture);
        var exponentIndex = text.IndexOf('E');
        var mantissa = exponentIndex >= 0 ? text[..exponentIndex] : text;
        var exponent = exponentIndex >= 0 ? int.Parse(text[(exponentIndex + 1)..], CultureInfo.InvariantCulture) : 0;

        var dotIndex = mantissa.IndexOf('.');
        var digits = dotIndex >= 0 ? mantissa.Remove(dotIndex, 1) : mantissa;
        var scientificExponent = exponent + (dotIndex >= 0 ? dotIndex - 1 : mantissa.Length - 1);

        var leadingZeros = 0;
        while (leadingZeros < digits.Length - 1 && digits[leadingZeros] == '0')
        {
            leadingZeros++;
        }

        if (leadingZeros > 0)
        {
            digits = digits[leadingZeros..];
            scientificExponent -= leadingZeros;
        }

        digits = digits.TrimEnd('0');
        if (digits.Length == 0)
        {
            digits = "0";
        }

        if (scientificExponent >= -6 && scientificExponent < 21)
        {
            return ToPlainDecimal(digits, scientificExponent);
        }

        var builder = new StringBuilder();
        builder.Append(digits[0]);
        if (digits.Length > 1)
        {
            builder.Append('.');
            builder.Append(digits[1..]);
        }

        builder.Append('e');
        builder.Append(scientificExponent >= 0 ? '+' : '-');
        builder.Append(Math.Abs(scientificExponent).ToString(CultureInfo.InvariantCulture));
        return builder.ToString();
    }

    private static string ToPlainDecimal(string digits, int scientificExponent)
    {
        if (scientificExponent >= digits.Length - 1)
        {
            return digits + new string('0', scientificExponent - (digits.Length - 1));
        }

        if (scientificExponent >= 0)
        {
            return digits[..(scientificExponent + 1)] + "." + digits[(scientificExponent + 1)..];
        }

        return "0." + new string('0', -scientificExponent - 1) + digits;
    }

    private static void AppendString(StringBuilder builder, string value)
    {
        builder.Append('"');
        foreach (var c in value)
        {
            switch (c)
            {
                case '"':
                    builder.Append("\\\"");
                    break;
                case '\\':
                    builder.Append("\\\\");
                    break;
                case '\b':
                    builder.Append("\\b");
                    break;
                case '\f':
                    builder.Append("\\f");
                    break;
                case '\n':
                    builder.Append("\\n");
                    break;
                case '\r':
                    builder.Append("\\r");
                    break;
                case '\t':
                    builder.Append("\\t");
                    break;
                default:
                    if (c < 0x20)
                    {
                        builder.Append("\\u");
                        builder.Append(((int)c).ToString("x4", CultureInfo.InvariantCulture));
                    }
                    else
                    {
                        builder.Append(c);
                    }

                    break;
            }
        }

        builder.Append('"');
    }
}
