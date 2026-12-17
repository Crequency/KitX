using KitX.Standard.Json;

namespace KitX.Standard.Errors;

/// <summary>
/// 校验失败的内部载体：携带 spec/07 的 code 与 details.reason。
/// 适配器把它映射成 verdict 的 code/reason；库调用方可以 catch 后取 Details。
/// </summary>
public sealed class KitxException : Exception
{
    private readonly Dictionary<string, JsonValue> _details = new(StringComparer.Ordinal);

    public KitxException(string code, string? reason = null, string? message = null, Exception? inner = null)
        : base(message ?? reason ?? code, inner)
    {
        if (string.IsNullOrWhiteSpace(code))
        {
            throw new ArgumentException("code must be a non-empty KitX error code", nameof(code));
        }

        Code = code;
        Reason = string.IsNullOrEmpty(reason) ? null : reason;
        Layer = KitxErrorCodes.LayerOf(code);
    }

    public string Code { get; }

    public string? Reason { get; }

    public string Layer { get; }

    public IReadOnlyDictionary<string, JsonValue> Details => _details;

    public KitxException WithDetail(string key, JsonValue value)
    {
        _details[key] = value;
        return this;
    }

    public static KitxException Invalid(string? reason, string message, Exception? inner = null) =>
        new("invalid_argument", reason, message, inner);

    public static KitxException Missing(string message, string? field = null)
    {
        var exception = new KitxException("invalid_argument", "missing", message);
        if (!string.IsNullOrEmpty(field))
        {
            exception.WithDetail("field", JsonValue.String(field));
        }

        return exception;
    }

    public static KitxException Protocol(string code, string? reason, string message) => new(code, reason, message);

    public static KitxException VersionNotSupported(string? reason, string message) => new("version_not_supported", reason, message);

    public static KitxException ContractMismatch(string message) => new("contract_mismatch", null, message);

    public static KitxException CapabilityUnavailable(string message) => new("capability_unavailable", null, message);

    public static KitxException PermissionDenied(string message, IEnumerable<string>? missing = null)
    {
        var exception = new KitxException("permission.denied", null, message);
        if (missing is not null)
        {
            var items = missing.Select(JsonValue.String).ToArray();
            exception.WithDetail("missing", JsonValue.ArrayOf(items));
        }

        return exception;
    }

    public static KitxException TypeMismatch(string message) => new("invalid_argument", "type_mismatch", message);

    public static KitxException UnknownField(string field) => new("invalid_argument", "unknown_field", $"unknown field: {field}");

    public static KitxException NullNotAllowed(string field) => new("invalid_argument", "null_not_allowed", $"null is not a valid value for: {field}");

    public static KitxException OutOfRange(string message) => new("invalid_argument", "out_of_range", message);

    public static KitxException LimitExceeded(string message) => new("invalid_argument", "limit_exceeded", message);
}
