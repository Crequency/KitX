using System.Globalization;
using System.Text.RegularExpressions;
using KitX.Standard.Errors;
using KitX.Standard.Json;
using KitX.Standard.Types;

namespace KitX.Standard.Security;

public sealed class GrantResourcePattern
{
    private static readonly HashSet<string> Kinds = new(StringComparer.Ordinal)
    {
        "path", "display", "media", "device", "resource", "network",
    };

    public required string Kind { get; init; }

    public required string Pattern { get; init; }

    public static GrantResourcePattern Parse(JsonValue value, string path)
    {
        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be an object");
        }

        foreach (var property in value.Properties)
        {
            if (property.Name is not ("kind" or "pattern"))
            {
                throw KitxException.UnknownField($"{path}.{property.Name}");
            }
        }

        var kind = Principal.RequireString(value, "kind", path);
        if (!Kinds.Contains(kind))
        {
            throw KitxException.Invalid(null, $"{path}.kind is not a known resource kind: {kind}");
        }

        var pattern = Principal.RequireString(value, "pattern", path);
        if (pattern.Length is < 1 or > 512)
        {
            throw KitxException.OutOfRange($"{path}.pattern must be 1..512 characters");
        }

        if (string.Equals(kind, "path", StringComparison.Ordinal) && string.Equals(pattern, "*", StringComparison.Ordinal))
        {
            throw KitxException.Invalid(null, $"{path}.pattern must not be a bare '*' for path scope");
        }

        return new GrantResourcePattern { Kind = kind, Pattern = pattern };
    }
}

public sealed class GrantTimeWindow
{
    private static readonly Regex ClockPattern = new("^([01][0-9]|2[0-3]):[0-5][0-9]$", RegexOptions.CultureInvariant);

    public required string From { get; init; }

    public required string To { get; init; }

    public string? TimeZone { get; init; }

    public static GrantTimeWindow Parse(JsonValue value, string path)
    {
        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be an object");
        }

        foreach (var property in value.Properties)
        {
            if (property.Name is not ("from" or "to" or "timeZone"))
            {
                throw KitxException.UnknownField($"{path}.{property.Name}");
            }
        }

        var from = Principal.RequireString(value, "from", path);
        var to = Principal.RequireString(value, "to", path);
        if (!ClockPattern.IsMatch(from) || !ClockPattern.IsMatch(to))
        {
            throw KitxException.TypeMismatch($"{path}.from/to must be HH:mm");
        }

        var timeZone = Principal.OptionalString(value, "timeZone", path);
        if (timeZone is not null && !PrimitiveValidators.IsPlausibleIanaTimeZone(timeZone))
        {
            throw KitxException.TypeMismatch($"{path}.timeZone must be an IANA time zone name");
        }

        return new GrantTimeWindow { From = from, To = to, TimeZone = timeZone };
    }

    public static int ParseMinutes(string clock) => int.Parse(clock[..2], CultureInfo.InvariantCulture) * 60 + int.Parse(clock[3..], CultureInfo.InvariantCulture);
}

public sealed class GrantConstraints
{
    public string? ExpiresAt { get; init; }

    public int? MaxCalls { get; init; }

    public int? MaxConcurrency { get; init; }

    public long? MaxBytes { get; init; }

    public long? CostUnits { get; init; }

    public GrantTimeWindow? TimeWindow { get; init; }

    public bool RequireApproval { get; init; }

    public static GrantConstraints Parse(JsonValue value, string path)
    {
        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be an object");
        }

        foreach (var property in value.Properties)
        {
            if (property.Name is not ("expiresAt" or "maxCalls" or "maxConcurrency" or "maxBytes" or "costUnits" or "timeWindow" or "requireApproval"))
            {
                throw KitxException.UnknownField($"{path}.{property.Name}");
            }
        }

        var expiresAt = Principal.OptionalString(value, "expiresAt", path);
        if (expiresAt is not null)
        {
            KitxDateTime.ValidateUtc(expiresAt, "ns", path + ".expiresAt");
        }

        var requireApproval = false;
        if (value.GetProperty("requireApproval") is { } approvalValue)
        {
            if (approvalValue.Kind != JsonKind.Boolean)
            {
                throw KitxException.TypeMismatch($"{path}.requireApproval must be a boolean");
            }

            requireApproval = approvalValue.Boolean;
        }

        return new GrantConstraints
        {
            ExpiresAt = expiresAt,
            MaxCalls = OptionalInt(value, "maxCalls", path, minimum: 0),
            MaxConcurrency = OptionalInt(value, "maxConcurrency", path, minimum: 1),
            MaxBytes = OptionalLong(value, "maxBytes", path),
            CostUnits = OptionalLong(value, "costUnits", path),
            TimeWindow = value.GetProperty("timeWindow") is { } timeWindow
                ? GrantTimeWindow.Parse(timeWindow, path + ".timeWindow")
                : null,
            RequireApproval = requireApproval,
        };
    }

    private static int? OptionalInt(JsonValue value, string name, string path, int minimum)
    {
        if (!value.TryGetProperty(name, out var property))
        {
            return null;
        }

        if (property.Kind != JsonKind.Number || !int.TryParse(property.Text, NumberStyles.None, CultureInfo.InvariantCulture, out var parsed) || parsed < minimum)
        {
            throw KitxException.TypeMismatch($"{path}.{name} must be an integer >= {minimum}");
        }

        return parsed;
    }

    private static long? OptionalLong(JsonValue value, string name, string path)
    {
        if (!value.TryGetProperty(name, out var property))
        {
            return null;
        }

        if (property.Kind != JsonKind.Number || !long.TryParse(property.Text, NumberStyles.None, CultureInfo.InvariantCulture, out var parsed) || parsed < 0)
        {
            throw KitxException.TypeMismatch($"{path}.{name} must be a non-negative integer");
        }

        return parsed;
    }
}

/// <summary>spec/09 §2 的 Grant。</summary>
public sealed class Grant
{
    // schemas/principal-grant.schema.json 的能力模式语法。
    private static readonly Regex CapabilityPattern = new(
        "^(\\*|[a-z]([a-z0-9-]*[a-z0-9])?)(\\.([a-z]([a-z0-9-]*[a-z0-9])?|\\*))*(@([1-9][0-9]*|\\*))?$",
        RegexOptions.CultureInvariant);

    private static readonly Regex GrantIdPattern = new("^grant-[A-Za-z0-9._-]{1,64}$", RegexOptions.CultureInvariant);

    public required string GrantId { get; init; }

    public required Principal Issuer { get; init; }

    public required Principal Subject { get; init; }

    public required IReadOnlyList<string> Capabilities { get; init; }

    public required IReadOnlyList<GrantResourcePattern> Resources { get; init; }

    public GrantConstraints Constraints { get; init; } = new();

    public required bool Delegable { get; init; }

    public IReadOnlyList<string> DelegationChain { get; init; } = Array.Empty<string>();

    public string? RevokedAt { get; init; }

    public static Grant Parse(JsonValue value, string path = "grant")
    {
        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be an object");
        }

        foreach (var property in value.Properties)
        {
            if (property.Name is not ("grantId" or "issuer" or "subject" or "capabilities" or "resources" or "constraints" or "delegable" or "delegationChain" or "revokedAt"))
            {
                throw KitxException.UnknownField($"{path}.{property.Name}");
            }
        }

        var grantId = Principal.RequireString(value, "grantId", path);
        if (!GrantIdPattern.IsMatch(grantId))
        {
            throw KitxException.Invalid(null, $"{path}.grantId must match grant-[A-Za-z0-9._-]{{1,64}}");
        }

        var issuerValue = value.GetProperty("issuer") ?? throw KitxException.Missing($"{path}.issuer is required", path + ".issuer");
        var subjectValue = value.GetProperty("subject") ?? throw KitxException.Missing($"{path}.subject is required", path + ".subject");
        var issuer = Principal.Parse(issuerValue, path + ".issuer");
        var subject = Principal.Parse(subjectValue, path + ".subject");

        var capabilitiesValue = value.GetProperty("capabilities") ?? throw KitxException.Missing($"{path}.capabilities is required", path + ".capabilities");
        if (capabilitiesValue.Kind != JsonKind.Array || capabilitiesValue.Items.Count < 1)
        {
            throw KitxException.TypeMismatch($"{path}.capabilities must be a non-empty array");
        }

        var capabilities = new List<string>(capabilitiesValue.Items.Count);
        foreach (var item in capabilitiesValue.Items)
        {
            if (item.Kind != JsonKind.String || !CapabilityPattern.IsMatch(item.Text))
            {
                throw KitxException.Invalid(null, $"{path}.capabilities contains an invalid capability pattern");
            }

            capabilities.Add(item.Text);
        }

        var resourcesValue = value.GetProperty("resources") ?? throw KitxException.Missing($"{path}.resources is required", path + ".resources");
        if (resourcesValue.Kind != JsonKind.Array)
        {
            throw KitxException.TypeMismatch($"{path}.resources must be an array");
        }

        var resources = new List<GrantResourcePattern>(resourcesValue.Items.Count);
        for (var i = 0; i < resourcesValue.Items.Count; i++)
        {
            resources.Add(GrantResourcePattern.Parse(resourcesValue.Items[i], $"{path}.resources[{i}]"));
        }

        var delegableValue = value.GetProperty("delegable") ?? throw KitxException.Missing($"{path}.delegable is required", path + ".delegable");
        if (delegableValue.Kind != JsonKind.Boolean)
        {
            throw KitxException.TypeMismatch($"{path}.delegable must be a boolean");
        }

        var chainValue = value.GetProperty("delegationChain");
        var chain = new List<string>();
        if (chainValue is not null)
        {
            if (chainValue.Kind != JsonKind.Array)
            {
                throw KitxException.TypeMismatch($"{path}.delegationChain must be an array");
            }

            foreach (var item in chainValue.Items)
            {
                if (item.Kind != JsonKind.String)
                {
                    throw KitxException.TypeMismatch($"{path}.delegationChain entries must be strings");
                }

                chain.Add(item.Text);
            }
        }

        var revokedAt = Principal.OptionalString(value, "revokedAt", path);
        if (revokedAt is not null)
        {
            KitxDateTime.ValidateUtc(revokedAt, "ns", path + ".revokedAt");
        }

        return new Grant
        {
            GrantId = grantId,
            Issuer = issuer,
            Subject = subject,
            Capabilities = capabilities,
            Resources = resources,
            Constraints = value.GetProperty("constraints") is { } constraintsValue
                ? GrantConstraints.Parse(constraintsValue, path + ".constraints")
                : new GrantConstraints(),
            Delegable = delegableValue.Boolean,
            DelegationChain = chain,
            RevokedAt = revokedAt,
        };
    }
}

/// <summary>授权判定输入：spec/12 §2.2 的 <c>{grant, request}</c> 里的 request。</summary>
public sealed class GrantRequest
{
    public required string Capability { get; init; }

    public required int Major { get; init; }

    public required IReadOnlyList<GrantResourcePattern> Resources { get; init; }

    public Principal? Principal { get; init; }

    public GrantUsage Usage { get; init; } = new();

    public DateTimeOffset? Now { get; init; }

    public static GrantRequest Parse(JsonValue value, string path = "request")
    {
        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be an object");
        }

        var capability = Principal.RequireString(value, "capability", path);
        var majorValue = value.GetProperty("major") ?? throw KitxException.Missing($"{path}.major is required", path + ".major");
        if (majorValue.Kind != JsonKind.Number || !int.TryParse(majorValue.Text, NumberStyles.None, CultureInfo.InvariantCulture, out var major) || major < 1)
        {
            throw KitxException.TypeMismatch($"{path}.major must be a positive integer");
        }

        var resources = new List<GrantResourcePattern>();
        if (value.GetProperty("resources") is { } resourcesValue)
        {
            if (resourcesValue.Kind != JsonKind.Array)
            {
                throw KitxException.TypeMismatch($"{path}.resources must be an array");
            }

            for (var i = 0; i < resourcesValue.Items.Count; i++)
            {
                resources.Add(GrantResourcePattern.Parse(resourcesValue.Items[i], $"{path}.resources[{i}]"));
            }
        }

        var principal = value.GetProperty("principal") is { } principalValue
            ? Principal.Parse(principalValue, path + ".principal")
            : null;

        var usage = value.GetProperty("usage") is { } usageValue
            ? GrantUsage.Parse(usageValue, path + ".usage")
            : new GrantUsage();

        DateTimeOffset? now = null;
        if (value.GetProperty("now") is { } nowValue)
        {
            if (nowValue.Kind != JsonKind.String)
            {
                throw KitxException.TypeMismatch($"{path}.now must be a UTC timestamp string");
            }

            now = KitxDateTime.ParseUtc(nowValue.Text);
        }

        return new GrantRequest
        {
            Capability = capability,
            Major = major,
            Resources = resources,
            Principal = principal,
            Usage = usage,
            Now = now,
        };
    }
}

public sealed class GrantUsage
{
    public int Calls { get; init; }

    public int Concurrency { get; init; }

    public long Bytes { get; init; }

    public long CostUnits { get; init; }

    public static GrantUsage Parse(JsonValue value, string path)
    {
        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be an object");
        }

        return new GrantUsage
        {
            Calls = ReadInt(value, "calls", path),
            Concurrency = ReadInt(value, "concurrency", path),
            Bytes = ReadLong(value, "bytes", path),
            CostUnits = ReadLong(value, "costUnits", path),
        };
    }

    private static int ReadInt(JsonValue usage, string name, string path)
    {
        if (!usage.TryGetProperty(name, out var property))
        {
            return 0;
        }

        if (property.Kind != JsonKind.Number ||
            !int.TryParse(property.Text, NumberStyles.None, CultureInfo.InvariantCulture, out var parsed) ||
            parsed < 0)
        {
            throw KitxException.TypeMismatch($"{path}.{name} must be a non-negative integer");
        }

        return parsed;
    }

    private static long ReadLong(JsonValue usage, string name, string path)
    {
        if (!usage.TryGetProperty(name, out var property))
        {
            return 0;
        }

        if (property.Kind != JsonKind.Number ||
            !long.TryParse(property.Text, NumberStyles.None, CultureInfo.InvariantCulture, out var parsed) ||
            parsed < 0)
        {
            throw KitxException.TypeMismatch($"{path}.{name} must be a non-negative integer");
        }

        return parsed;
    }
}
