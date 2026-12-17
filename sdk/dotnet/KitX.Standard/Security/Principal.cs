using KitX.Standard.Errors;
using KitX.Standard.Json;

namespace KitX.Standard.Security;

/// <summary>spec/09 §1 的 Principal。</summary>
public sealed class Principal
{
    private static readonly HashSet<string> Kinds = new(StringComparer.Ordinal)
    {
        "account", "device", "local_user", "provider_instance", "workflow_instance", "agent_session",
    };

    public required string Kind { get; init; }

    public required string Id { get; init; }

    public string? AccountId { get; init; }

    public string? DeviceId { get; init; }

    public Principal? OnBehalfOf { get; init; }

    public static Principal Parse(JsonValue value, string path = "principal") => Parse(value, path, 0);

    private static Principal Parse(JsonValue value, string path, int depth)
    {
        if (depth > 8)
        {
            throw KitxException.LimitExceeded($"principal chain is too deep at {path}");
        }

        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be an object");
        }

        foreach (var property in value.Properties)
        {
            if (property.Name is not ("kind" or "id" or "accountId" or "deviceId" or "onBehalfOf"))
            {
                throw KitxException.UnknownField($"{path}.{property.Name}");
            }
        }

        var kind = RequireString(value, "kind", path);
        if (!Kinds.Contains(kind))
        {
            throw KitxException.Invalid(null, $"{path}.kind is not a known principal kind: {kind}");
        }

        var id = RequireString(value, "id", path);
        if (id.Length is < 1 or > 128)
        {
            throw KitxException.OutOfRange($"{path}.id must be 1..128 characters");
        }

        var accountId = OptionalString(value, "accountId", path);
        if (accountId is { Length: > 128 })
        {
            throw KitxException.OutOfRange($"{path}.accountId must be at most 128 characters");
        }

        var deviceId = OptionalString(value, "deviceId", path);
        if (deviceId is { Length: > 128 })
        {
            throw KitxException.OutOfRange($"{path}.deviceId must be at most 128 characters");
        }

        var onBehalfOf = value.GetProperty("onBehalfOf") is { } onBehalfOfValue
            ? Parse(onBehalfOfValue, path + ".onBehalfOf", depth + 1)
            : null;

        return new Principal
        {
            Kind = kind,
            Id = id,
            AccountId = accountId,
            DeviceId = deviceId,
            OnBehalfOf = onBehalfOf,
        };
    }

    internal static string RequireString(JsonValue value, string name, string path)
    {
        if (!value.TryGetProperty(name, out var property))
        {
            throw KitxException.Missing($"{path}.{name} is required", $"{path}.{name}");
        }

        return property.Kind == JsonKind.String
            ? property.Text
            : throw KitxException.TypeMismatch($"{path}.{name} must be a string");
    }

    internal static string? OptionalString(JsonValue value, string name, string path)
    {
        if (!value.TryGetProperty(name, out var property))
        {
            return null;
        }

        return property.Kind == JsonKind.String
            ? property.Text
            : throw KitxException.TypeMismatch($"{path}.{name} must be a string");
    }
}
