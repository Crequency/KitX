using KitX.Standard.Errors;
using KitX.Standard.Types;

namespace KitX.Standard.Security;

public enum GrantDecision
{
    Allow,
    RequiresApproval,
    Deny,
}

public sealed class GrantResult
{
    public required GrantDecision Decision { get; init; }

    public string? Code { get; init; }

    public string? Reason { get; init; }

    public IReadOnlyList<string> Missing { get; init; } = Array.Empty<string>();

    public string? Message { get; init; }

    public static GrantResult Allow() => new() { Decision = GrantDecision.Allow };

    public static GrantResult RequiresApproval() => new() { Decision = GrantDecision.RequiresApproval };

    public static GrantResult Deny(string code, string? reason = null, IReadOnlyList<string>? missing = null, string? message = null) =>
        new() { Decision = GrantDecision.Deny, Code = code, Reason = reason, Missing = missing ?? Array.Empty<string>(), Message = message };
}

/// <summary>
/// spec/09 §5 的判定算法（第 1–6 步的纯函数部分，不访问文件系统、不发起审批）。
/// M1 把“多 Grant 选择”收敛为对单个 Grant 的判定；主体禁用/撤销新鲜度等需要外部状态的步骤留给 M2。
/// </summary>
public static class GrantEvaluator
{
    public static GrantResult Evaluate(Grant grant, GrantRequest request)
    {
        ArgumentNullException.ThrowIfNull(grant);
        ArgumentNullException.ThrowIfNull(request);

        // 1. 解析主体：Grant 的 subject 必须就是调用主体。
        if (request.Principal is not null && !SubjectMatches(grant.Subject, request.Principal))
        {
            return GrantResult.Deny("permission.denied", message: "grant subject does not match the caller principal");
        }

        // 2. 定位 Grant：撤销/过期视为不可用。
        if (!string.IsNullOrEmpty(grant.RevokedAt))
        {
            return GrantResult.Deny("permission.revoked", message: "grant has been revoked");
        }

        var now = request.Now ?? DateTimeOffset.UtcNow;
        if (grant.Constraints.ExpiresAt is { } expiresAt && now > KitxDateTime.ParseUtc(expiresAt))
        {
            return GrantResult.Deny("permission.denied", message: "grant has expired");
        }

        // 3. 能力匹配。
        if (!grant.Capabilities.Any(pattern => CapabilityMatches(pattern, request.Capability, request.Major)))
        {
            return GrantResult.Deny(
                "permission.denied",
                missing: new[] { $"{request.Capability}@{request.Major}" },
                message: "no capability pattern in the grant matches the request");
        }

        // 4. 资源匹配。
        var missing = new List<string>();
        foreach (var required in request.Resources)
        {
            if (!grant.Resources.Any(candidate => ResourceCovers(candidate, required)))
            {
                missing.Add($"{required.Kind}:{required.Pattern}");
            }
        }

        if (missing.Count > 0)
        {
            return GrantResult.Deny("permission.denied", missing: missing, message: "grant does not cover every requested resource");
        }

        // 5. 约束判定。
        var constraints = grant.Constraints;
        if (constraints.MaxCalls is { } maxCalls && request.Usage.Calls >= maxCalls)
        {
            return GrantResult.Deny("permission.denied", "quota_exceeded", message: $"grant maxCalls {maxCalls} is exhausted");
        }

        if (constraints.MaxConcurrency is { } maxConcurrency && request.Usage.Concurrency >= maxConcurrency)
        {
            return GrantResult.Deny("permission.denied", "quota_exceeded", message: $"grant maxConcurrency {maxConcurrency} is reached");
        }

        if (constraints.MaxBytes is { } maxBytes && request.Usage.Bytes > maxBytes)
        {
            return GrantResult.Deny("permission.denied", "quota_exceeded", message: $"grant maxBytes {maxBytes} is exceeded");
        }

        if (constraints.CostUnits is { } costUnits && request.Usage.CostUnits > costUnits)
        {
            return GrantResult.Deny("permission.denied", "quota_exceeded", message: $"grant costUnits {costUnits} is exceeded");
        }

        if (constraints.TimeWindow is { } window && !WithinTimeWindow(window, now))
        {
            return GrantResult.Deny("permission.denied", "outside_time_window", message: "the request is outside the grant time window");
        }

        // 6. 审批判定：不是错误，由宿主进入 waiting_for_approval。
        return constraints.RequireApproval ? GrantResult.RequiresApproval() : GrantResult.Allow();
    }

    /// <summary>spec/09 §3.1：缺省 @major 等价于 @*；通配只占整段。</summary>
    public static bool CapabilityMatches(string pattern, string capability, int major)
    {
        var atIndex = pattern.IndexOf('@');
        var basePattern = atIndex >= 0 ? pattern[..atIndex] : pattern;
        var majorPattern = atIndex >= 0 ? pattern[(atIndex + 1)..] : "*";

        if (!string.Equals(majorPattern, "*", StringComparison.Ordinal) &&
            !string.Equals(majorPattern, major.ToString(System.Globalization.CultureInfo.InvariantCulture), StringComparison.Ordinal))
        {
            return false;
        }

        if (string.Equals(basePattern, "*", StringComparison.Ordinal))
        {
            return true;
        }

        var patternSegments = basePattern.Split('.');
        var capabilitySegments = capability.Split('.');
        if (patternSegments.Length != capabilitySegments.Length)
        {
            return false;
        }

        for (var i = 0; i < patternSegments.Length; i++)
        {
            if (string.Equals(patternSegments[i], "*", StringComparison.Ordinal))
            {
                continue;
            }

            if (!string.Equals(patternSegments[i], capabilitySegments[i], StringComparison.Ordinal))
            {
                return false;
            }
        }

        return true;
    }

    /// <summary>spec/09 §3.2：Grant 的资源模式必须覆盖请求的资源模式（保守子集判定）。</summary>
    public static bool ResourceCovers(GrantResourcePattern grant, GrantResourcePattern request)
    {
        if (!string.Equals(grant.Kind, request.Kind, StringComparison.Ordinal))
        {
            return false;
        }

        return grant.Kind switch
        {
            "display" or "device" or "resource" => string.Equals(grant.Pattern, "*", StringComparison.Ordinal) ||
                                                      string.Equals(grant.Pattern, request.Pattern, StringComparison.Ordinal),
            "media" => MediaCovers(grant.Pattern, request.Pattern),
            "path" => PathCovers(grant.Pattern, request.Pattern),
            "network" => NetworkCovers(grant.Pattern, request.Pattern),
            _ => string.Equals(grant.Pattern, request.Pattern, StringComparison.Ordinal),
        };
    }

    private static bool MediaCovers(string grantPattern, string requestPattern)
    {
        if (string.Equals(grantPattern, "*", StringComparison.Ordinal) ||
            string.Equals(grantPattern, requestPattern, StringComparison.Ordinal))
        {
            return true;
        }

        return grantPattern.EndsWith("/*", StringComparison.Ordinal) &&
               requestPattern.StartsWith(grantPattern[..^1], StringComparison.Ordinal);
    }

    private static bool PathCovers(string grantPattern, string requestPattern)
    {
        var comparison = OperatingSystem.IsWindows() ? StringComparison.OrdinalIgnoreCase : StringComparison.Ordinal;
        if (string.Equals(grantPattern, requestPattern, comparison))
        {
            return true;
        }

        if (grantPattern.EndsWith("/**", StringComparison.Ordinal))
        {
            return requestPattern.StartsWith(grantPattern[..^2], comparison);
        }

        if (grantPattern.EndsWith("/*", StringComparison.Ordinal))
        {
            var prefix = grantPattern[..^1];
            return requestPattern.StartsWith(prefix, comparison) && requestPattern.IndexOf('/', prefix.Length) < 0;
        }

        return false;
    }

    private static bool NetworkCovers(string grantPattern, string requestPattern)
    {
        if (string.Equals(grantPattern, "*", StringComparison.Ordinal) ||
            string.Equals(grantPattern, requestPattern, StringComparison.OrdinalIgnoreCase))
        {
            return true;
        }

        if (!grantPattern.StartsWith("*.", StringComparison.Ordinal))
        {
            return false;
        }

        var suffix = grantPattern[1..];
        return requestPattern.EndsWith(suffix, StringComparison.OrdinalIgnoreCase);
    }

    private static bool WithinTimeWindow(GrantTimeWindow window, DateTimeOffset now)
    {
        var zone = TimeZoneInfo.Utc;
        if (!string.IsNullOrEmpty(window.TimeZone))
        {
            try
            {
                zone = TimeZoneInfo.FindSystemTimeZoneById(window.TimeZone);
            }
            catch (TimeZoneNotFoundException)
            {
                zone = TimeZoneInfo.Utc;
            }
            catch (InvalidTimeZoneException)
            {
                zone = TimeZoneInfo.Utc;
            }
        }

        var local = TimeZoneInfo.ConvertTime(now, zone);
        var current = local.Hour * 60 + local.Minute;
        var from = GrantTimeWindow.ParseMinutes(window.From);
        var to = GrantTimeWindow.ParseMinutes(window.To);

        if (from == to)
        {
            return true;
        }

        return from < to ? current >= from && current < to : current >= from || current < to;
    }

    private static bool SubjectMatches(Principal subject, Principal caller)
    {
        if (string.Equals(subject.Kind, caller.Kind, StringComparison.Ordinal) &&
            string.Equals(subject.Id, caller.Id, StringComparison.Ordinal))
        {
            return true;
        }

        // 代理链：发起方是 subject（Grant 直接授予的行为方）时也视为匹配。
        for (var current = caller.OnBehalfOf; current is not null; current = current.OnBehalfOf)
        {
            if (string.Equals(subject.Kind, current.Kind, StringComparison.Ordinal) &&
                string.Equals(subject.Id, current.Id, StringComparison.Ordinal))
            {
                return true;
            }
        }

        return false;
    }
}
