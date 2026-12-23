using System.Globalization;
using System.Numerics;
using KitX.Standard.Json;
using System.Text.RegularExpressions;
using KitX.Standard.Errors;

namespace KitX.Standard.Types;

/// <summary>spec/02 §3 的定点十进制：字符串形态、无指数、无前导零、无 -0。</summary>
public sealed class DecimalValue
{
    private static readonly Regex Pattern = new("^-?(0|[1-9][0-9]*)(\\.[0-9]+)?$", RegexOptions.CultureInvariant);

    private DecimalValue(bool negative, string integerDigits, string fractionDigits)
    {
        Negative = negative;
        IntegerDigits = integerDigits;
        FractionDigits = fractionDigits;
    }

    public bool Negative { get; }

    public string IntegerDigits { get; }

    public string FractionDigits { get; }

    public int Scale => FractionDigits.Length;

    public bool IsZero => Unscaled.IsZero;

    public BigInteger Unscaled
    {
        get
        {
            var digits = (IntegerDigits + FractionDigits).TrimStart('0');
            if (digits.Length == 0)
            {
                digits = "0";
            }

            var magnitude = BigInteger.Parse(digits, CultureInfo.InvariantCulture);
            return Negative ? -magnitude : magnitude;
        }
    }

    public int SignificantDigits
    {
        get
        {
            var digits = (IntegerDigits + FractionDigits).TrimStart('0');
            return digits.Length == 0 ? 1 : digits.Length;
        }
    }

    public static DecimalValue Parse(string text, string path)
    {
        if (!Pattern.IsMatch(text))
        {
            throw KitxException.TypeMismatch($"{path} must be a canonical decimal string: {text}");
        }

        var negative = text.StartsWith('-');
        var body = negative ? text[1..] : text;
        var dot = body.IndexOf('.');
        var integerDigits = dot >= 0 ? body[..dot] : body;
        var fractionDigits = dot >= 0 ? body[(dot + 1)..] : string.Empty;
        var value = new DecimalValue(negative, integerDigits, fractionDigits);
        if (value.IsZero && negative)
        {
            throw new KitxException("invalid_argument", "negative_zero", $"{path} must not use a negative sign for zero: {text}");
        }

        return value;
    }

    public static int Compare(DecimalValue left, DecimalValue right)
    {
        var scale = Math.Max(left.Scale, right.Scale);
        return left.Scaled(scale).CompareTo(right.Scaled(scale));
    }

    public BigInteger Scaled(int scale)
    {
        if (scale < Scale)
        {
            throw new ArgumentOutOfRangeException(nameof(scale));
        }

        return Unscaled * BigInteger.Pow(10, scale - Scale);
    }

    public static DecimalValue FromConstraint(JsonValue? value, string path)
    {
        if (value is null)
        {
            throw new ArgumentNullException(nameof(value));
        }

        return value.Kind switch
        {
            JsonKind.String => Parse(value.Text, path),
            JsonKind.Number => Parse(value.Text, path),
            _ => throw KitxException.TypeMismatch($"{path} must be a decimal string"),
        };
    }
}
