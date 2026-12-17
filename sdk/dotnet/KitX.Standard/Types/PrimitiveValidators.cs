using System.Globalization;
using System.Numerics;
using System.Text;
using System.Text.RegularExpressions;
using KitX.Standard.Errors;
using KitX.Standard.Json;

namespace KitX.Standard.Types;

/// <summary>spec/02 §2–§5 的 16 种基本类型校验。所有错误都带 spec/07 §6.1 的规范 reason。</summary>
public static class PrimitiveValidators
{
    private static readonly Regex PlainInteger = new("^-?(0|[1-9][0-9]*)$", RegexOptions.CultureInvariant);
    private static readonly Regex CanonicalUnsignedInteger = new("^(0|[1-9][0-9]*)$", RegexOptions.CultureInvariant);
    private static readonly Regex UuidPattern = new("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$", RegexOptions.CultureInvariant);
    private static readonly Regex MapKeyPattern = new("^[A-Za-z0-9_.:@-]{1,128}$", RegexOptions.CultureInvariant);
    private static readonly Regex Base64Pattern = new("^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$", RegexOptions.CultureInvariant);
    private static readonly Regex IanaTimeZone = new("^[A-Za-z0-9_+\\-]+(?:/[A-Za-z0-9_+\\-]+)*$", RegexOptions.CultureInvariant);

    public static void Validate(string primitiveName, KtmConstraints constraints, JsonValue value, KtmValidationContext context, string path)
    {
        switch (primitiveName)
        {
            case "Bool":
                RequireBoolean(value, path);
                return;
            case "Int32":
                ValidateInt32(constraints, value, path);
                return;
            case "UInt32":
                ValidateUInt32(constraints, value, path);
                return;
            case "Int64":
                ValidateInt64(constraints, value, path);
                return;
            case "UInt64":
                ValidateUInt64(constraints, value, path);
                return;
            case "Float32":
                ValidateFloat(constraints, value, path, singlePrecision: true);
                return;
            case "Float64":
                ValidateFloat(constraints, value, path, singlePrecision: false);
                return;
            case "Decimal":
                ValidateDecimal(constraints, value, path);
                return;
            case "String":
                ValidateString(constraints, value, path);
                return;
            case "Bytes":
                ValidateBytes(constraints, value, path);
                return;
            case "DateTime":
                RequireString(value, path);
                KitxDateTime.ValidateUtc(value.Text, constraints.Granularity, path);
                return;
            case "Duration":
                ValidateDuration(value, path);
                return;
            case "Uuid":
                ValidateUuid(value, path);
                return;
            case "Url":
                ValidateUrl(constraints, value, path);
                return;
            case "FsPath":
                ValidateFsPath(constraints, value, path);
                return;
            case "Json":
                if (!context.AllowJson)
                {
                    throw new KitxException("invalid_argument", "json_not_allowed", $"Json type is not allowed at {path}");
                }

                return;
            default:
                throw KitxException.Invalid(null, $"unknown primitive '{primitiveName}' at {path}");
        }
    }

    public static void ValidateDuration(JsonValue value, string path)
    {
        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be a Duration object {{\"seconds\":\"…\",\"nanos\":…}}");
        }

        foreach (var property in value.Properties)
        {
            if (property.Name is not ("seconds" or "nanos"))
            {
                throw KitxException.UnknownField($"{path}.{property.Name}");
            }
        }

        var secondsValue = value.GetProperty("seconds") ?? throw KitxException.Missing($"{path}.seconds is required", path + ".seconds");
        var nanosValue = value.GetProperty("nanos") ?? throw KitxException.Missing($"{path}.nanos is required", path + ".nanos");

        RequireString(secondsValue, path + ".seconds");
        if (!PlainInteger.IsMatch(secondsValue.Text))
        {
            throw KitxException.TypeMismatch($"{path}.seconds must be a canonical Int64 string");
        }

        if (secondsValue.Text == "-0")
        {
            throw new KitxException("invalid_argument", "negative_zero", $"{path}.seconds must not be written as -0");
        }

        if (!long.TryParse(secondsValue.Text, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out var seconds))
        {
            throw KitxException.OutOfRange($"{path}.seconds is outside Int64 range");
        }

        if (nanosValue.Kind != JsonKind.Number || !PlainInteger.IsMatch(nanosValue.Text) ||
            !long.TryParse(nanosValue.Text, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out var nanos))
        {
            throw KitxException.TypeMismatch($"{path}.nanos must be a signed JSON integer");
        }

        if (nanosValue.Text == "-0")
        {
            throw new KitxException("invalid_argument", "negative_zero", $"{path}.nanos must not be written as -0");
        }

        // Lead 裁决 2026-12-18：nanos 是有符号 Int32，|nanos| < 1e9；nanos==0 允许（seconds 可非零），
        // nanos!=0 时必须与 seconds 同号；seconds=0 时 nanos 可正可负。
        // spec/03 §7.2：符号冲突（3.6）先于范围（6.1）。
        if (nanos != 0 && seconds != 0 && Math.Sign(seconds) != Math.Sign(nanos))
        {
            throw new KitxException("invalid_argument", "duration_sign_mismatch", $"{path}.nanos must have the same sign as seconds (nanos may be 0, or any sign when seconds is 0)");
        }

        if (nanos is <= -1000000000 or >= 1000000000)
        {
            throw KitxException.OutOfRange($"{path}.nanos must satisfy |nanos| < 1000000000");
        }
    }

    private static void ValidateInt32(KtmConstraints constraints, JsonValue value, string path)
    {
        RequireNumber(value, path);
        if (!PlainInteger.IsMatch(value.Text))
        {
            throw KitxException.TypeMismatch($"{path} must be a plain decimal integer (no fraction/exponent/string)");
        }

        var number = BigInteger.Parse(value.Text, CultureInfo.InvariantCulture);
        if (number < int.MinValue || number > int.MaxValue)
        {
            throw KitxException.OutOfRange($"{path} is outside Int32 range");
        }

        CheckIntegerConstraints(constraints, number, path);
    }

    private static void ValidateUInt32(KtmConstraints constraints, JsonValue value, string path)
    {
        RequireNumber(value, path);
        if (!PlainInteger.IsMatch(value.Text))
        {
            throw KitxException.TypeMismatch($"{path} must be a plain decimal integer (no fraction/exponent/string)");
        }

        var number = BigInteger.Parse(value.Text, CultureInfo.InvariantCulture);
        if (number < 0 || number > uint.MaxValue)
        {
            throw KitxException.OutOfRange($"{path} is outside UInt32 range");
        }

        CheckIntegerConstraints(constraints, number, path);
    }

    private static void ValidateInt64(KtmConstraints constraints, JsonValue value, string path)
    {
        if (value.Kind == JsonKind.Number)
        {
            throw new KitxException("invalid_argument", "int64_must_be_string", $"{path} must be a canonical Int64 string, not a JSON number");
        }

        RequireString(value, path);
        if (!PlainInteger.IsMatch(value.Text))
        {
            throw KitxException.TypeMismatch($"{path} must be a canonical Int64 decimal string");
        }

        if (value.Text == "-0")
        {
            throw new KitxException("invalid_argument", "negative_zero", $"{path} must not be written as -0");
        }

        var number = BigInteger.Parse(value.Text, CultureInfo.InvariantCulture);
        if (!long.TryParse(value.Text, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out _))
        {
            throw KitxException.OutOfRange($"{path} is outside Int64 range");
        }

        CheckIntegerConstraints(constraints, number, path);
    }

    private static void ValidateUInt64(KtmConstraints constraints, JsonValue value, string path)
    {
        if (value.Kind == JsonKind.Number)
        {
            throw new KitxException("invalid_argument", "int64_must_be_string", $"{path} must be a canonical UInt64 string, not a JSON number");
        }

        RequireString(value, path);
        if (!CanonicalUnsignedInteger.IsMatch(value.Text))
        {
            if (value.Text == "-0")
            {
                throw new KitxException("invalid_argument", "negative_zero", $"{path} must not be written as -0");
            }

            throw KitxException.TypeMismatch($"{path} must be a canonical UInt64 decimal string");
        }

        var number = BigInteger.Parse(value.Text, CultureInfo.InvariantCulture);
        if (!ulong.TryParse(value.Text, NumberStyles.None, CultureInfo.InvariantCulture, out _))
        {
            throw KitxException.OutOfRange($"{path} is outside UInt64 range");
        }

        CheckIntegerConstraints(constraints, number, path);
    }

    private static void ValidateFloat(KtmConstraints constraints, JsonValue value, string path, bool singlePrecision)
    {
        RequireNumber(value, path);
        if (IsNegativeZero(value.Text))
        {
            throw new KitxException("invalid_argument", "negative_zero", $"{path} must not be negative zero");
        }

        if (!double.TryParse(value.Text, NumberStyles.Float, CultureInfo.InvariantCulture, out var number) ||
            double.IsNaN(number) || double.IsInfinity(number))
        {
            throw KitxException.OutOfRange($"{path} must be a finite Float64 value");
        }

        if (singlePrecision)
        {
            var narrowed = (float)number;
            if (float.IsNaN(narrowed) || float.IsInfinity(narrowed))
            {
                throw KitxException.OutOfRange($"{path} is outside Float32 range");
            }

            if (!float.TryParse(value.Text, NumberStyles.Float, CultureInfo.InvariantCulture, out var parsed) || parsed != narrowed)
            {
                throw KitxException.TypeMismatch($"{path} does not round-trip through binary32");
            }
        }

        CheckFloatConstraints(constraints, number, path);
    }

    private static void ValidateDecimal(KtmConstraints constraints, JsonValue value, string path)
    {
        RequireString(value, path);
        var decimalValue = DecimalValue.Parse(value.Text, path);

        if (constraints.Scale is { } scale)
        {
            if (decimalValue.Scale != scale)
            {
                throw KitxException.Invalid("constraint_violation", $"{path} must have exactly scale={scale} fractional digits");
            }
        }
        else if (decimalValue.FractionDigits.Length > 0 && decimalValue.FractionDigits.EndsWith('0'))
        {
            throw KitxException.TypeMismatch($"{path} must not carry trailing zeros when no scale is declared");
        }

        if (constraints.Precision is { } precision && decimalValue.SignificantDigits > precision)
        {
            throw KitxException.Invalid("constraint_violation", $"{path} exceeds precision={precision}");
        }

        if (constraints.Minimum is { } minimum && DecimalValue.Compare(decimalValue, DecimalValue.FromConstraint(minimum, path + ".minimum")) < 0)
        {
            throw KitxException.OutOfRange($"{path} is below the declared minimum");
        }

        if (constraints.Maximum is { } maximum && DecimalValue.Compare(decimalValue, DecimalValue.FromConstraint(maximum, path + ".maximum")) > 0)
        {
            throw KitxException.OutOfRange($"{path} is above the declared maximum");
        }

        if (constraints.MultipleOf is { } multipleOf)
        {
            var step = DecimalValue.FromConstraint(multipleOf, path + ".multipleOf");
            if (step.IsZero)
            {
                throw KitxException.Invalid(null, $"{path}.multipleOf must not be zero");
            }

            if (!(decimalValue.Scaled(scale: 18) % step.Scaled(scale: 18)).IsZero)
            {
                throw KitxException.OutOfRange($"{path} is not a multiple of the declared step");
            }
        }
    }

    private static void ValidateString(KtmConstraints constraints, JsonValue value, string path)
    {
        RequireString(value, path);
        var length = CountScalars(value.Text);
        if (length > KitxLimits.StringChars)
        {
            throw KitxException.LimitExceeded($"{path} exceeds {KitxLimits.StringChars} Unicode scalar values");
        }

        if (constraints.MinLength is { } minLength && length < minLength)
        {
            throw KitxException.Invalid("constraint_violation", $"{path} is shorter than minLength={minLength} Unicode scalar values");
        }

        if (constraints.MaxLength is { } maxLength && length > maxLength)
        {
            throw KitxException.Invalid("constraint_violation", $"{path} is longer than maxLength={maxLength} Unicode scalar values");
        }

        if (constraints.Pattern is { } pattern && !MatchPattern(pattern, value.Text))
        {
            throw KitxException.Invalid("constraint_violation", $"{path} does not match the declared pattern");
        }
    }

    private static void ValidateBytes(KtmConstraints constraints, JsonValue value, string path)
    {
        RequireString(value, path);
        if (!Base64Pattern.IsMatch(value.Text))
        {
            throw KitxException.TypeMismatch($"{path} must be standard base64 with padding and no whitespace");
        }

        var buffer = new byte[Math.Max(1, value.Text.Length)];
        if (!Convert.TryFromBase64String(value.Text, buffer, out var written))
        {
            throw KitxException.TypeMismatch($"{path} is not valid base64");
        }

        if (written > KitxLimits.BytesDecoded)
        {
            throw KitxException.LimitExceeded($"{path} decodes to more than {KitxLimits.BytesDecoded} bytes");
        }

        if (!string.Equals(Convert.ToBase64String(buffer, 0, written), value.Text, StringComparison.Ordinal))
        {
            throw KitxException.TypeMismatch($"{path} is not canonical base64 (padding/whitespace differ)");
        }

        if (constraints.MinSize is { } minSize && written < minSize)
        {
            throw KitxException.Invalid("constraint_violation", $"{path} is smaller than minSize={minSize} bytes");
        }

        if (constraints.MaxSize is { } maxSize && written > maxSize)
        {
            throw KitxException.Invalid("constraint_violation", $"{path} is larger than maxSize={maxSize} bytes");
        }
    }

    private static void ValidateUuid(JsonValue value, string path)
    {
        RequireString(value, path);
        if (!UuidPattern.IsMatch(value.Text))
        {
            throw KitxException.TypeMismatch($"{path} must be a lowercase hyphenated UUID (8-4-4-4-12)");
        }
    }

    private static void ValidateUrl(KtmConstraints constraints, JsonValue value, string path)
    {
        RequireString(value, path);
        if (!Uri.TryCreate(value.Text, UriKind.Absolute, out var uri))
        {
            throw KitxException.TypeMismatch($"{path} must be an absolute URI");
        }

        var schemes = constraints.Schemes ?? new[] { "https" };
        if (!schemes.Contains(uri.Scheme, StringComparer.OrdinalIgnoreCase))
        {
            throw KitxException.Invalid(null, $"{path} scheme '{uri.Scheme}' is not in the allowed scheme set");
        }

        if (value.Text.IndexOf(' ') >= 0)
        {
            throw KitxException.TypeMismatch($"{path} must not contain spaces");
        }
    }

    private static void ValidateFsPath(KtmConstraints constraints, JsonValue value, string path)
    {
        RequireString(value, path);
        var scope = constraints.Scope ?? "kitx-fs";
        if (string.Equals(scope, "kitx-fs", StringComparison.Ordinal))
        {
            if (!value.Text.StartsWith("kitx-fs://", StringComparison.Ordinal) || value.Text.Length == "kitx-fs://".Length)
            {
                throw KitxException.TypeMismatch($"{path} must start with kitx-fs:// for scope 'kitx-fs'");
            }

            return;
        }

        if (string.Equals(scope, "host", StringComparison.Ordinal))
        {
            if (value.Text.IndexOf('\\') >= 0)
            {
                throw KitxException.TypeMismatch($"{path} must use '/' separators for host scope");
            }

            var isDriveAbsolute = value.Text.Length >= 3 && char.IsAsciiLetter(value.Text[0]) && value.Text[1] == ':' && value.Text[2] == '/';
            if (!value.Text.StartsWith('/') && !isDriveAbsolute)
            {
                throw KitxException.TypeMismatch($"{path} must be an absolute host path");
            }

            return;
        }

        throw KitxException.Invalid(null, $"{path} uses unknown FsPath scope '{scope}'");
    }

    private static void CheckIntegerConstraints(KtmConstraints constraints, BigInteger number, string path)
    {
        if (constraints.Minimum is { } minimum && number < IntegerConstraint(minimum, path + ".minimum"))
        {
            throw KitxException.OutOfRange($"{path} is below the declared minimum");
        }

        if (constraints.Maximum is { } maximum && number > IntegerConstraint(maximum, path + ".maximum"))
        {
            throw KitxException.OutOfRange($"{path} is above the declared maximum");
        }

        if (constraints.MultipleOf is { } multipleOf)
        {
            var step = IntegerConstraint(multipleOf, path + ".multipleOf");
            if (step.IsZero)
            {
                throw KitxException.Invalid(null, $"{path}.multipleOf must not be zero");
            }

            if (!(number % step).IsZero)
            {
                throw KitxException.OutOfRange($"{path} is not a multiple of the declared step");
            }
        }
    }

    private static BigInteger IntegerConstraint(JsonValue value, string path) => value.Kind switch
    {
        JsonKind.Number when PlainInteger.IsMatch(value.Text) => BigInteger.Parse(value.Text, CultureInfo.InvariantCulture),
        JsonKind.String when PlainInteger.IsMatch(value.Text) => BigInteger.Parse(value.Text, CultureInfo.InvariantCulture),
        _ => throw KitxException.TypeMismatch($"{path} must be an integer"),
    };

    private static void CheckFloatConstraints(KtmConstraints constraints, double number, string path)
    {
        if (constraints.Minimum is { } minimum)
        {
            var bound = FloatConstraint(minimum, path + ".minimum");
            if (number < bound)
            {
                throw KitxException.OutOfRange($"{path} is below the declared minimum");
            }
        }

        if (constraints.Maximum is { } maximum)
        {
            var bound = FloatConstraint(maximum, path + ".maximum");
            if (number > bound)
            {
                throw KitxException.OutOfRange($"{path} is above the declared maximum");
            }
        }
    }

    private static double FloatConstraint(JsonValue value, string path) =>
        value.Kind == JsonKind.Number && double.TryParse(value.Text, NumberStyles.Float, CultureInfo.InvariantCulture, out var parsed)
            ? parsed
            : throw KitxException.TypeMismatch($"{path} must be a number");

    private static bool MatchPattern(string pattern, string value)
    {
        try
        {
            return Regex.IsMatch(value, pattern, RegexOptions.CultureInvariant, TimeSpan.FromSeconds(2));
        }
        catch (ArgumentException exception)
        {
            throw KitxException.Invalid(null, "declared pattern is not a valid regular expression", exception);
        }
    }

    private static int CountScalars(string value)
    {
        var count = 0;
        foreach (var _ in value.EnumerateRunes())
        {
            count++;
        }

        return count;
    }

    private static bool IsNegativeZero(string lexeme) =>
        lexeme is "-0" or "-0.0" || (lexeme.StartsWith("-0", StringComparison.Ordinal) && lexeme.TrimStart('-', '0', '.').Length == 0);

    private static void RequireBoolean(JsonValue value, string path)
    {
        if (value.Kind != JsonKind.Boolean)
        {
            throw KitxException.TypeMismatch($"{path} must be a boolean");
        }
    }

    private static void RequireNumber(JsonValue value, string path)
    {
        if (value.Kind != JsonKind.Number)
        {
            throw KitxException.TypeMismatch($"{path} must be a number");
        }
    }

    private static void RequireString(JsonValue value, string path)
    {
        if (value.Kind != JsonKind.String)
        {
            throw KitxException.TypeMismatch($"{path} must be a string");
        }
    }

    // 供 Map 与其它校验器复用的键规则。
    public static bool IsValidMapKey(string key) => MapKeyPattern.IsMatch(key);

    // Asia/Hong_Kong 这类 IANA 时区名的粗校验（grant.timeWindow 用）。
    public static bool IsPlausibleIanaTimeZone(string name) => IanaTimeZone.IsMatch(name);
}
