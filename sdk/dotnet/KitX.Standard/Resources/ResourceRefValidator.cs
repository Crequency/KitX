using System.Globalization;
using System.Text.RegularExpressions;
using KitX.Standard.Errors;
using KitX.Standard.Json;
using KitX.Standard.Types;

namespace KitX.Standard.Resources;

/// <summary>spec/08 的 ResourceRef。URI 是派生表示，不是 wire 字段，也不参与授权判定。</summary>
public sealed class KitxResourceRef
{
    public required string Account { get; init; }

    public required string Device { get; init; }

    public required string FileId { get; init; }

    public required ulong Revision { get; init; }

    public required string Digest { get; init; }

    public required ulong Size { get; init; }

    public required string MediaType { get; init; }

    public required bool Immutable { get; init; }

    public required string UploadedAt { get; init; }

    public string? ExpiresAt { get; init; }

    public string? StorageKind { get; init; }

    public string? StorageId { get; init; }

    /// <summary>spec/08 §1.1 的派生表示，只用于日志/调试/UI。</summary>
    public string DerivedUri => $"kitx-tmpfs://{Account}/{Device}/{FileId}@{Revision.ToString(CultureInfo.InvariantCulture)}";
}

public static class ResourceRefValidator
{
    private static readonly Regex AccountPattern = new("^acct-[A-Za-z0-9._-]{1,64}$", RegexOptions.CultureInvariant);
    private static readonly Regex DevicePattern = new("^dev-[A-Za-z0-9._-]{1,64}$", RegexOptions.CultureInvariant);
    private static readonly Regex UuidPattern = new("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$", RegexOptions.CultureInvariant);
    private static readonly Regex UInt64Pattern = new("^(0|[1-9][0-9]{0,19})$", RegexOptions.CultureInvariant);
    private static readonly Regex DigestPattern = new("^sha256:[0-9a-f]{64}$", RegexOptions.CultureInvariant);
    private static readonly Regex MediaTypePattern = new(
        "^[a-z0-9][a-z0-9!#$&^_.+-]{0,63}/[a-z0-9][a-z0-9!#$&^_.+-]{0,63}(;[a-zA-Z0-9=._-]+)*$",
        RegexOptions.CultureInvariant);

    private static readonly HashSet<string> TopLevelKeys = new(StringComparer.Ordinal)
    {
        "owner", "fileId", "revision", "digest", "size", "mediaType", "immutable", "uploadedAt", "expiresAt", "storage",
    };

    public static KitxResourceRef Validate(JsonValue value, KtmConstraints? constraints = null, string path = "resourceRef")
    {
        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be a ResourceRef object");
        }

        foreach (var property in value.Properties)
        {
            if (!TopLevelKeys.Contains(property.Name))
            {
                throw KitxException.UnknownField($"{path}.{property.Name}");
            }
        }

        var owner = RequireObject(value, "owner", path);
        foreach (var property in owner.Properties)
        {
            if (property.Name is not ("account" or "device"))
            {
                throw KitxException.UnknownField($"{path}.owner.{property.Name}");
            }
        }

        var account = RequireString(owner, "account", path + ".owner");
        if (!AccountPattern.IsMatch(account))
        {
            throw KitxException.TypeMismatch($"{path}.owner.account must match acct-[A-Za-z0-9._-]{{1,64}}");
        }

        var device = RequireString(owner, "device", path + ".owner");
        if (!DevicePattern.IsMatch(device))
        {
            throw KitxException.TypeMismatch($"{path}.owner.device must match dev-[A-Za-z0-9._-]{{1,64}}");
        }

        var fileId = RequireString(value, "fileId", path);
        if (!UuidPattern.IsMatch(fileId))
        {
            throw KitxException.TypeMismatch($"{path}.fileId must be a lowercase hyphenated UUID");
        }

        var revision = ParseUInt64(value, "revision", path);
        if (revision == 0)
        {
            throw KitxException.OutOfRange($"{path}.revision must start at 1 (spec/08 §1)");
        }

        var digest = RequireString(value, "digest", path);
        if (!DigestPattern.IsMatch(digest))
        {
            throw KitxException.TypeMismatch($"{path}.digest must be sha256:<64 lowercase hex>");
        }

        var size = ParseUInt64(value, "size", path);

        var mediaType = RequireString(value, "mediaType", path);
        if (mediaType.Length > 255 || !MediaTypePattern.IsMatch(mediaType))
        {
            throw KitxException.TypeMismatch($"{path}.mediaType must be a lowercase type/subtype with optional parameters");
        }

        var immutableValue = value.GetProperty("immutable") ?? throw KitxException.Missing($"{path}.immutable is required", path + ".immutable");
        if (immutableValue.Kind != JsonKind.Boolean)
        {
            throw KitxException.TypeMismatch($"{path}.immutable must be a boolean");
        }

        var uploadedAt = RequireString(value, "uploadedAt", path);
        KitxDateTime.ValidateUtc(uploadedAt, "ns", path + ".uploadedAt");

        string? expiresAt = null;
        if (value.GetProperty("expiresAt") is { } expiresValue)
        {
            if (expiresValue.Kind != JsonKind.String)
            {
                throw KitxException.TypeMismatch($"{path}.expiresAt must be a string");
            }

            expiresAt = expiresValue.Text;
            KitxDateTime.ValidateUtc(expiresAt, "ns", path + ".expiresAt");
            if (KitxDateTime.ParseUtc(expiresAt) < KitxDateTime.ParseUtc(uploadedAt))
            {
                throw KitxException.Invalid(null, $"{path}.expiresAt must not precede uploadedAt");
            }
        }

        string? storageKind = null;
        string? storageId = null;
        if (value.GetProperty("storage") is { } storage)
        {
            if (storage.Kind != JsonKind.Object)
            {
                throw KitxException.TypeMismatch($"{path}.storage must be an object");
            }

            if (storage.GetProperty("kind") is { } kindValue)
            {
                if (kindValue.Kind != JsonKind.String || kindValue.Text is not ("node" or "object" or "disk"))
                {
                    throw KitxException.TypeMismatch($"{path}.storage.kind must be node/object/disk");
                }

                storageKind = kindValue.Text;
            }

            if (storage.GetProperty("id") is { } idValue)
            {
                if (idValue.Kind != JsonKind.String)
                {
                    throw KitxException.TypeMismatch($"{path}.storage.id must be a string");
                }

                storageId = idValue.Text;
            }
        }

        if (constraints is not null)
        {
            if (constraints.Immutable == true && immutableValue.Boolean != true)
            {
                throw KitxException.Invalid(null, $"{path}.immutable must be true for this contract");
            }

            if (constraints.MediaType is { } requiredMediaType && !MediaTypeMatches(requiredMediaType, mediaType))
            {
                throw KitxException.Invalid(null, $"{path}.mediaType '{mediaType}' does not satisfy '{requiredMediaType}'");
            }
        }

        return new KitxResourceRef
        {
            Account = account,
            Device = device,
            FileId = fileId,
            Revision = revision,
            Digest = digest,
            Size = size,
            MediaType = mediaType,
            Immutable = immutableValue.Boolean,
            UploadedAt = uploadedAt,
            ExpiresAt = expiresAt,
            StorageKind = storageKind,
            StorageId = storageId,
        };
    }

    /// <summary>契约约束里的 mediaType 支持精确值或 <c>image/*</c> 前缀。</summary>
    public static bool MediaTypeMatches(string required, string actual)
    {
        if (string.Equals(required, actual, StringComparison.Ordinal))
        {
            return true;
        }

        if (required.EndsWith("/*", StringComparison.Ordinal))
        {
            var prefix = required[..^1];
            return actual.StartsWith(prefix, StringComparison.Ordinal);
        }

        return false;
    }

    private static ulong ParseUInt64(JsonValue value, string name, string path)
    {
        var text = RequireString(value, name, path);
        if (!UInt64Pattern.IsMatch(text))
        {
            throw KitxException.TypeMismatch($"{path}.{name} must be a canonical UInt64 string");
        }

        if (!ulong.TryParse(text, NumberStyles.None, CultureInfo.InvariantCulture, out var parsed))
        {
            throw KitxException.OutOfRange($"{path}.{name} is outside UInt64 range");
        }

        return parsed;
    }

    private static JsonValue RequireObject(JsonValue value, string name, string path) =>
        value.GetProperty(name) is { } result
            ? result.Kind == JsonKind.Object ? result : throw KitxException.TypeMismatch($"{path}.{name} must be an object")
            : throw KitxException.Missing($"{path}.{name} is required", $"{path}.{name}");

    private static string RequireString(JsonValue value, string name, string path) =>
        value.GetProperty(name) is { } result
            ? result.Kind == JsonKind.String ? result.Text : throw KitxException.TypeMismatch($"{path}.{name} must be a string")
            : throw KitxException.Missing($"{path}.{name} is required", $"{path}.{name}");
}
