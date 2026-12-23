using KitX.Standard.Json;

namespace KitX.Standard.Errors;

/// <summary>spec/07 §1 的错误对象。它是 open 对象；code/layer/retryable 必须与冻结码表一致。</summary>
public sealed class KitxErrorObject
{
    private static readonly HashSet<string> Layers = new(StringComparer.Ordinal)
    {
        "contract", "protocol", "lifecycle", "permission", "resource", "transport",
    };

    public required string Code { get; init; }

    public required string Layer { get; init; }

    public required bool Retryable { get; init; }

    public required string Message { get; init; }

    public JsonValue? Details { get; init; }

    public int? RetryAfterMs { get; init; }

    public static KitxErrorObject Validate(JsonValue value, string path = "error")
    {
        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be an object");
        }

        var code = RequireString(value, "code", path);
        if (!KitxErrorCodes.TryGet(code, out var info) || info is null)
        {
            throw KitxException.Invalid(null, $"{path}.code is not a known KitX error code: {code}");
        }

        var layer = RequireString(value, "layer", path);
        if (!Layers.Contains(layer))
        {
            throw KitxException.Invalid(null, $"{path}.layer is not a known error layer: {layer}");
        }

        if (!string.Equals(info.Layer, layer, StringComparison.Ordinal))
        {
            throw KitxException.Invalid(null, $"{path}.code '{code}' belongs to layer '{info.Layer}', not '{layer}'");
        }

        var retryableValue = value.GetProperty("retryable") ?? throw KitxException.Missing($"{path}.retryable is required", path + ".retryable");
        if (retryableValue.Kind != JsonKind.Boolean)
        {
            throw KitxException.TypeMismatch($"{path}.retryable must be a boolean");
        }

        if (info.Retryable is { } expectedRetryable && expectedRetryable != retryableValue.Boolean)
        {
            throw KitxException.Invalid(null, $"{path}.retryable must be {expectedRetryable.ToString().ToLowerInvariant()} for code '{code}'");
        }

        var message = RequireString(value, "message", path);
        if (message.Length is < 1 or > 512)
        {
            throw KitxException.OutOfRange($"{path}.message must be 1..512 characters");
        }

        if (message.IndexOf('\n') >= 0 || message.IndexOf('\r') >= 0)
        {
            throw KitxException.Invalid(null, $"{path}.message must be a single line");
        }

        JsonValue? details = null;
        if (value.GetProperty("details") is { } detailsValue)
        {
            if (detailsValue.Kind != JsonKind.Object)
            {
                throw KitxException.TypeMismatch($"{path}.details must be an object");
            }

            details = detailsValue;
        }

        int? retryAfterMs = null;
        if (value.GetProperty("retryAfterMs") is { } retryAfterValue)
        {
            if (retryAfterValue.Kind != JsonKind.Number ||
                !int.TryParse(retryAfterValue.Text, System.Globalization.NumberStyles.None, System.Globalization.CultureInfo.InvariantCulture, out var parsed) ||
                parsed < 0)
            {
                throw KitxException.TypeMismatch($"{path}.retryAfterMs must be a non-negative integer");
            }

            retryAfterMs = parsed;
        }

        return new KitxErrorObject
        {
            Code = code,
            Layer = layer,
            Retryable = retryableValue.Boolean,
            Message = message,
            Details = details,
            RetryAfterMs = retryAfterMs,
        };
    }

    private static string RequireString(JsonValue value, string name, string path)
    {
        if (!value.TryGetProperty(name, out var property))
        {
            throw KitxException.Missing($"{path}.{name} is required", $"{path}.{name}");
        }

        return property.Kind == JsonKind.String
            ? property.Text
            : throw KitxException.TypeMismatch($"{path}.{name} must be a string");
    }
}
