using System.Globalization;
using System.Text.RegularExpressions;
using KitX.Standard.Errors;

namespace KitX.Standard.Types;

/// <summary>
/// spec/02 §4.1：DateTime 的线上形态是 UTC 的 'Z' 形式；带偏移必须拒绝（not_utc），不是换算后接受。
/// 解码侧不要求小数秒是“规范形式”（0/3/6/9 位），但不得超过契约声明的 granularity。
/// </summary>
public static class KitxDateTime
{
    private static readonly Regex UtcPattern = new(
        "^(?<year>[0-9]{4})-(?<month>[0-9]{2})-(?<day>[0-9]{2})T(?<hour>[0-9]{2}):(?<minute>[0-9]{2}):(?<second>[0-9]{2})(?:\\.(?<fraction>[0-9]{1,9}))?Z$",
        RegexOptions.CultureInvariant);

    private static readonly Regex OffsetPattern = new("(?:[+-][0-9]{2}:[0-9]{2}|[+-][0-9]{4})$", RegexOptions.CultureInvariant);

    public static void ValidateUtc(string value, string? granularity, string path)
    {
        ArgumentNullException.ThrowIfNull(value);

        if (!value.EndsWith('Z'))
        {
            if (OffsetPattern.IsMatch(value))
            {
                throw new KitxException("invalid_argument", "not_utc", $"{path} must use the UTC 'Z' form: {value}");
            }

            throw KitxException.TypeMismatch($"{path} must be an RFC 3339 UTC timestamp ending in 'Z': {value}");
        }

        var match = UtcPattern.Match(value);
        if (!match.Success)
        {
            throw KitxException.TypeMismatch($"{path} is not a valid RFC 3339 UTC timestamp: {value}");
        }

        var year = ParseGroup(match, "year");
        var month = ParseGroup(match, "month");
        var day = ParseGroup(match, "day");
        var hour = ParseGroup(match, "hour");
        var minute = ParseGroup(match, "minute");
        var second = ParseGroup(match, "second");

        if (year is < 1 or > 9999)
        {
            throw KitxException.OutOfRange($"{path} year must be in 0001..9999");
        }

        if (month is < 1 or > 12)
        {
            throw KitxException.OutOfRange($"{path} month must be in 01..12");
        }

        if (day < 1 || day > DateTime.DaysInMonth(year, month))
        {
            throw KitxException.OutOfRange($"{path} day is out of range for the given month");
        }

        if (hour > 23 || minute > 59 || second > 59)
        {
            throw KitxException.OutOfRange($"{path} time component is out of range");
        }

        var fraction = match.Groups["fraction"];
        if (fraction.Success && fraction.Length > GranularityDigits(granularity))
        {
            throw KitxException.Invalid("constraint_violation", $"{path} fractional seconds exceed granularity '{granularity ?? "ms"}'");
        }
    }

    /// <summary>把已通过 ValidateUtc 的值转成 DateTimeOffset（纳秒精度会截到 tick，仅用于比较/观测）。</summary>
    public static DateTimeOffset ParseUtc(string value)
    {
        ValidateUtc(value, "ns", "timestamp");
        var match = UtcPattern.Match(value);
        var fraction = match.Groups["fraction"];
        var fractionTicks = 0L;
        if (fraction.Success)
        {
            var digits = fraction.Value.PadRight(7, '0')[..7];
            fractionTicks = long.Parse(digits, CultureInfo.InvariantCulture);
        }

        return new DateTimeOffset(
            ParseGroup(match, "year"),
            ParseGroup(match, "month"),
            ParseGroup(match, "day"),
            ParseGroup(match, "hour"),
            ParseGroup(match, "minute"),
            ParseGroup(match, "second"),
            TimeSpan.Zero).AddTicks(fractionTicks);
    }

    public static int GranularityDigits(string? granularity) => granularity switch
    {
        "us" => 6,
        "ns" => 9,
        _ => 3,
    };

    private static int ParseGroup(Match match, string group) => int.Parse(match.Groups[group].Value, CultureInfo.InvariantCulture);
}
