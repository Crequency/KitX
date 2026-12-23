using System.Globalization;
using System.Text;
using System.Text.Json;
using Avalonia.Media;
using KitX.Console.Node;

namespace KitX.Console.App;

internal static class ConsoleText
{
    public static string Time(long? unixMs)
    {
        if (unixMs is null)
            return "—";
        try
        {
            var local = DateTimeOffset.FromUnixTimeMilliseconds(unixMs.Value).ToLocalTime();
            return local.ToString("yyyy-MM-dd HH:mm:ss", CultureInfo.InvariantCulture)
                + " (" + unixMs.Value.ToString(CultureInfo.InvariantCulture) + ")";
        }
        catch
        {
            return unixMs.Value.ToString(CultureInfo.InvariantCulture);
        }
    }

    public static string Optional(string? value) => string.IsNullOrEmpty(value) ? "—" : value;

    public static string Join(IReadOnlyList<string> values) =>
        values.Count == 0 ? "—" : string.Join(", ", values);

    public static string Principal(NodePrincipalInfo? principal)
    {
        if (principal is null)
            return "—";

        var text = principal.Kind + "/" + principal.Id;
        var extras = new List<string>();
        if (!string.IsNullOrEmpty(principal.AccountId))
            extras.Add("accountId=" + principal.AccountId);
        if (!string.IsNullOrEmpty(principal.DeviceId))
            extras.Add("deviceId=" + principal.DeviceId);
        if (principal.OnBehalfOf is not null)
            extras.Add("onBehalfOf=" + Principal(principal.OnBehalfOf));
        return extras.Count == 0 ? text : text + " [" + string.Join(", ", extras) + "]";
    }

    public static string Principal(JsonElement? element)
    {
        if (element is not { ValueKind: JsonValueKind.Object } value)
            return "—";

        var kind = ReadString(value, "kind");
        var id = ReadString(value, "id");
        if (string.IsNullOrEmpty(kind) && string.IsNullOrEmpty(id))
            return Trim(value.GetRawText(), 240);

        var text = (kind ?? "?") + "/" + (id ?? "?");
        if (value.TryGetProperty("accountId", out var accountId) && accountId.ValueKind == JsonValueKind.String)
            text += " [accountId=" + accountId.GetString() + "]";
        if (value.TryGetProperty("deviceId", out var deviceId) && deviceId.ValueKind == JsonValueKind.String)
            text += " [deviceId=" + deviceId.GetString() + "]";
        return text;
    }

    public static string DurationMs(JsonElement? timing)
    {
        if (timing is not { ValueKind: JsonValueKind.Object } value)
            return "—";
        if (value.TryGetProperty("durationMs", out var duration) && duration.ValueKind == JsonValueKind.Number
            && duration.TryGetInt64(out var ms))
            return ms.ToString(CultureInfo.InvariantCulture) + " ms";
        return "—";
    }

    public static string TimeWindow(NodeGrantTimeWindow? window) =>
        window is null
            ? "—"
            : window.From + "–" + window.To + (string.IsNullOrEmpty(window.TimeZone) ? "" : " (" + window.TimeZone + ")");

    public static string Trim(string text, int maxLength) =>
        text.Length <= maxLength ? text : text.Substring(0, maxLength) + "…";

    public static string ReadString(JsonElement element, string propertyName) =>
        element.TryGetProperty(propertyName, out var property) && property.ValueKind == JsonValueKind.String
            ? property.GetString() ?? string.Empty
            : string.Empty;
}

public sealed class GrantRow
{
    private static readonly IBrush ActiveBackground = new SolidColorBrush(Color.Parse("#163A2B"));
    private static readonly IBrush ActiveForeground = new SolidColorBrush(Color.Parse("#7BE3A8"));
    private static readonly IBrush RevokedBackground = new SolidColorBrush(Color.Parse("#3A1E22"));
    private static readonly IBrush RevokedForeground = new SolidColorBrush(Color.Parse("#FF9AA2"));

    public required string GrantId { get; init; }

    public required string StatusText { get; init; }

    public required IBrush StatusBackground { get; init; }

    public required IBrush StatusForeground { get; init; }

    public required string Details { get; init; }

    public required bool CanRevoke { get; init; }

    public static GrantRow From(NodeGrant grant)
    {
        var revoked = grant.RevokedAtUnixMs is not null;
        var constraints = grant.Constraints;
        var usage = grant.Usage;
        var remaining = grant.Remaining;

        var builder = new StringBuilder();
        builder.Append("subject: ").Append(ConsoleText.Principal(grant.Subject)).Append('\n');
        builder.Append("issuer: ").Append(ConsoleText.Principal(grant.Issuer)).Append('\n');
        builder.Append("capabilities: ").Append(ConsoleText.Join(grant.Capabilities)).Append('\n');
        builder.Append("resources: ");
        if (grant.Resources.Count == 0)
            builder.Append("—");
        else
            builder.Append(string.Join("; ", grant.Resources.Select(resource =>
                string.IsNullOrEmpty(resource.Spec) ? resource.Kind + ":" + resource.Pattern : resource.Spec)));
        builder.Append('\n');

        builder.Append("constraints: expiresAt=").Append(ConsoleText.Time(constraints.ExpiresAtUnixMs))
            .Append(" · maxCalls=").Append(constraints.MaxCalls?.ToString(CultureInfo.InvariantCulture) ?? "—")
            .Append(" · maxConcurrency=").Append(constraints.MaxConcurrency?.ToString(CultureInfo.InvariantCulture) ?? "—")
            .Append(" · maxBytes=").Append(constraints.MaxBytes?.ToString(CultureInfo.InvariantCulture) ?? "—")
            .Append(" · costUnits=").Append(constraints.CostUnits.ToString(CultureInfo.InvariantCulture))
            .Append(" · requireApproval=").Append(constraints.RequireApproval ? "true" : "false")
            .Append(" · timeWindow=").Append(ConsoleText.TimeWindow(constraints.TimeWindow))
            .Append('\n');

        builder.Append("usage: callsUsed=").Append(usage.CallsUsed.ToString(CultureInfo.InvariantCulture))
            .Append(" · bytesUsed=").Append(usage.BytesUsed.ToString(CultureInfo.InvariantCulture))
            .Append(" · costUnitsUsed=").Append(usage.CostUnitsUsed.ToString(CultureInfo.InvariantCulture))
            .Append(" · activeCalls=").Append(usage.ActiveCalls.ToString(CultureInfo.InvariantCulture))
            .Append('\n');

        builder.Append("remaining: calls=").Append(remaining.Calls?.ToString(CultureInfo.InvariantCulture) ?? "—")
            .Append(" · bytes=").Append(remaining.Bytes?.ToString(CultureInfo.InvariantCulture) ?? "—")
            .Append(" · concurrency=").Append(remaining.Concurrency?.ToString(CultureInfo.InvariantCulture) ?? "—")
            .Append(" · costUnits=").Append(remaining.CostUnits.ToString(CultureInfo.InvariantCulture))
            .Append('\n');

        builder.Append("delegable=").Append(grant.Delegable ? "true" : "false")
            .Append(" · delegationChain=").Append(ConsoleText.Join(grant.DelegationChain))
            .Append(" · revokedAt=").Append(ConsoleText.Time(grant.RevokedAtUnixMs));

        return new GrantRow
        {
            GrantId = grant.GrantId,
            StatusText = revoked ? "已撤销" : "生效中",
            StatusBackground = revoked ? RevokedBackground : ActiveBackground,
            StatusForeground = revoked ? RevokedForeground : ActiveForeground,
            Details = builder.ToString(),
            CanRevoke = !revoked,
        };
    }
}

public sealed class InvocationRow
{
    private static readonly IBrush SuccessBackground = new SolidColorBrush(Color.Parse("#163A2B"));
    private static readonly IBrush SuccessForeground = new SolidColorBrush(Color.Parse("#7BE3A8"));
    private static readonly IBrush FailureBackground = new SolidColorBrush(Color.Parse("#3A1E22"));
    private static readonly IBrush FailureForeground = new SolidColorBrush(Color.Parse("#FF9AA2"));
    private static readonly IBrush PendingBackground = new SolidColorBrush(Color.Parse("#3A3016"));
    private static readonly IBrush PendingForeground = new SolidColorBrush(Color.Parse("#F1C56A"));
    private static readonly IBrush NeutralBackground = new SolidColorBrush(Color.Parse("#2A3340"));
    private static readonly IBrush NeutralForeground = new SolidColorBrush(Color.Parse("#9FB0C3"));

    public required string StatusText { get; init; }

    public required IBrush StatusBackground { get; init; }

    public required IBrush StatusForeground { get; init; }

    public required string TitleText { get; init; }

    public required string Details { get; init; }

    public string? AgentRunId { get; init; }

    public bool HasAgentRunId => !string.IsNullOrEmpty(AgentRunId);

    public string AgentRunText => HasAgentRunId ? "agent: " + AgentRunId : string.Empty;

    public static InvocationRow From(NodeInvocationSummary item)
    {
        var (background, foreground) = item.Status switch
        {
            "succeeded" => (SuccessBackground, SuccessForeground),
            "failed" or "cancelled" or "timed_out" => (FailureBackground, FailureForeground),
            "running" => (PendingBackground, PendingForeground),
            _ => (NeutralBackground, NeutralForeground),
        };

        var builder = new StringBuilder();
        builder.Append("capability: ").Append(item.Capability).Append('@').Append(item.Major).Append('\n');
        builder.Append("principal: ").Append(ConsoleText.Principal(item.Principal)).Append('\n');
        builder.Append("startedAt: ").Append(ConsoleText.Time(item.StartedAtUnixMs)).Append('\n');
        builder.Append("traceId: ").Append(ConsoleText.Optional(item.TraceId)).Append('\n');
        if (!string.IsNullOrEmpty(item.AgentRunId))
            builder.Append("agentRunId: ").Append(item.AgentRunId).Append('\n');
        builder.Append("invocationId: ").Append(ConsoleText.Optional(item.InvocationId)).Append('\n');
        builder.Append("requestId: ").Append(ConsoleText.Optional(item.RequestId)).Append('\n');
        builder.Append("duration: ").Append(ConsoleText.DurationMs(item.Timing))
            .Append(" · replayed=").Append(item.Replayed ? "true" : "false")
            .Append(" · errorCode=").Append(ConsoleText.Optional(item.ErrorCode));
        if (!string.IsNullOrEmpty(item.ParentInvocationId))
            builder.Append('\n').Append("parentInvocationId: ").Append(item.ParentInvocationId);

        return new InvocationRow
        {
            StatusText = item.Status,
            StatusBackground = background,
            StatusForeground = foreground,
            TitleText = item.Capability + "@" + item.Major.ToString(CultureInfo.InvariantCulture),
            Details = builder.ToString(),
            AgentRunId = item.AgentRunId,
        };
    }
}

public sealed class AuditRow
{
    private static readonly IBrush AllowBackground = new SolidColorBrush(Color.Parse("#163A2B"));
    private static readonly IBrush AllowForeground = new SolidColorBrush(Color.Parse("#7BE3A8"));
    private static readonly IBrush DenyBackground = new SolidColorBrush(Color.Parse("#3A1E22"));
    private static readonly IBrush DenyForeground = new SolidColorBrush(Color.Parse("#FF9AA2"));
    private static readonly IBrush OtherBackground = new SolidColorBrush(Color.Parse("#3A3016"));
    private static readonly IBrush OtherForeground = new SolidColorBrush(Color.Parse("#F1C56A"));
    // Operator audit rows for grant revocation: deliberately purple, never the green "allow" look.
    private static readonly IBrush RevokedBackground = new SolidColorBrush(Color.Parse("#2D2148"));
    private static readonly IBrush RevokedForeground = new SolidColorBrush(Color.Parse("#C9A6FF"));

    public required string DecisionText { get; init; }

    public required IBrush DecisionBackground { get; init; }

    public required IBrush DecisionForeground { get; init; }

    public required string TitleText { get; init; }

    public required string Details { get; init; }

    public static AuditRow From(NodeAuditRecord record)
    {
        var (background, foreground, decisionLabel) = record.Decision switch
        {
            "allow" => (AllowBackground, AllowForeground, "allow"),
            "deny" => (DenyBackground, DenyForeground, "deny"),
            "revoked" => (RevokedBackground, RevokedForeground, "Grant 已撤销 · revoked"),
            _ => (OtherBackground, OtherForeground, record.Decision),
        };

        var builder = new StringBuilder();
        builder.Append("at: ").Append(ConsoleText.Time(record.AtUnixMs)).Append('\n');
        builder.Append("principal: ").Append(record.Principal.Kind).Append('/').Append(record.Principal.Id);
        if (record.Principal.OnBehalfOf.Count > 0)
            builder.Append(" · onBehalfOf=").Append(string.Join(", ", record.Principal.OnBehalfOf));
        builder.Append('\n');
        builder.Append("grantId: ").Append(ConsoleText.Optional(record.GrantId))
            .Append(" · capabilityPattern: ").Append(ConsoleText.Optional(record.CapabilityPattern)).Append('\n');
        builder.Append("errorCode: ").Append(ConsoleText.Optional(record.ErrorCode))
            .Append(" · reason: ").Append(ConsoleText.Optional(record.Reason))
            .Append(" · approvalId: ").Append(ConsoleText.Optional(record.ApprovalId)).Append('\n');
        builder.Append("matchedResources: ").Append(ConsoleText.Join(record.MatchedResources))
            .Append(" · requestedResources: ").Append(ConsoleText.Join(record.RequestedResources))
            .Append(" · missing: ").Append(ConsoleText.Join(record.Missing)).Append('\n');
        builder.Append("inputDigest: ").Append(ConsoleText.Optional(record.InputDigest))
            .Append(" · binding: ").Append(ConsoleText.Optional(record.Binding)).Append('\n');
        builder.Append("traceId: ").Append(ConsoleText.Optional(record.TraceId))
            .Append(" · runId: ").Append(ConsoleText.Optional(record.RunId))
            .Append(" · nodeId: ").Append(ConsoleText.Optional(record.NodeId));

        return new AuditRow
        {
            DecisionText = decisionLabel,
            DecisionBackground = background,
            DecisionForeground = foreground,
            TitleText = record.Capability + "@" + record.Major.ToString(CultureInfo.InvariantCulture),
            Details = builder.ToString(),
        };
    }
}

/// <summary>
/// Approval card row view data. Built only from the sanitized NodeApprovalView whitelist:
/// this type and its source contain no raw input field.
/// </summary>
public sealed class ApprovalRow
{
    private static readonly IBrush PendingBackground = new SolidColorBrush(Color.Parse("#3A3016"));
    private static readonly IBrush PendingForeground = new SolidColorBrush(Color.Parse("#F1C56A"));
    private static readonly IBrush ApprovedBackground = new SolidColorBrush(Color.Parse("#163A2B"));
    private static readonly IBrush ApprovedForeground = new SolidColorBrush(Color.Parse("#7BE3A8"));
    private static readonly IBrush DeniedBackground = new SolidColorBrush(Color.Parse("#3A1E22"));
    private static readonly IBrush DeniedForeground = new SolidColorBrush(Color.Parse("#FF9AA2"));
    private static readonly IBrush OtherBackground = new SolidColorBrush(Color.Parse("#2A3340"));
    private static readonly IBrush OtherForeground = new SolidColorBrush(Color.Parse("#9FB0C3"));

    public required string ApprovalId { get; init; }

    public required string RunId { get; init; }

    public required string CardDigest { get; init; }

    public NodeAuthorizationScope? AuthorizationScope { get; init; }

    public NodeWorkflowApprovalMaterial? Workflow { get; init; }

    public bool IsWorkflowCard => Workflow is not null;

    public bool IsAuthorizationEligible => AuthorizationScope is { Eligible: true };

    public required string Status { get; init; }

    public required bool CanResolve { get; init; }

    public required string StatusText { get; init; }

    public required IBrush StatusBackground { get; init; }

    public required IBrush StatusForeground { get; init; }

    public required string TitleText { get; init; }

    public required string Details { get; init; }

    public static ApprovalRow From(NodeApprovalView item)
    {
        var (background, foreground) = item.Status switch
        {
            "pending" => (PendingBackground, PendingForeground),
            "approved" => (ApprovedBackground, ApprovedForeground),
            "denied" => (DeniedBackground, DeniedForeground),
            _ => (OtherBackground, OtherForeground),
        };

        var builder = new StringBuilder();
        builder.Append("approvalId: ").Append(ConsoleText.Optional(item.ApprovalId)).Append('\n');
        builder.Append("kind: ").Append(ConsoleText.Optional(item.Kind))
            .Append(" · capability: ").Append(ConsoleText.Optional(item.Capability)).Append('\n');
        builder.Append("summary: ").Append(ConsoleText.Optional(item.Summary)).Append('\n');
        builder.Append("effects: ").Append(ConsoleText.Optional(item.Effects))
            .Append(" · permissions: ").Append(ConsoleText.Join(item.Permissions)).Append('\n');
        builder.Append("createdAt: ").Append(ConsoleText.Time(item.CreatedAtMs))
            .Append(" · expiresAt: ").Append(ConsoleText.Time(item.ExpiresAtMs)).Append('\n');
        builder.Append("runId: ").Append(ConsoleText.Optional(item.RunId))
            .Append(" · traceId: ").Append(ConsoleText.Optional(item.TraceId)).Append('\n');
        builder.Append("status: ").Append(ConsoleText.Optional(item.Status))
            .Append(" · requiresApproval: ").Append(item.RequiresApproval ? "true" : "false").Append('\n');
        builder.Append("cardDigest: ").Append(ConsoleText.Optional(item.CardDigest)).Append('\n');
        builder.Append(DescribeAuthorizationScope(item.AuthorizationScope)).Append('\n');
        if (item.Workflow is { } workflow)
            builder.Append(DescribeWorkflowMaterial(workflow)).Append('\n');

        if (item.Resolution is { } resolution)
        {
            builder.Append("resolvedBy: ").Append(ConsoleText.Optional(resolution.ResolvedBy))
                .Append(" · resolvedAt: ").Append(ConsoleText.Time(resolution.ResolvedAtMs)).Append('\n');
            builder.Append("resolution: status=").Append(resolution.Status)
                .Append(" · decision=").Append(resolution.Decision ?? "—")
                .Append(" · scope=").Append(ConsoleText.Optional(resolution.Scope))
                .Append(" · alreadyResolved=").Append(resolution.AlreadyResolved ? "true" : "false");
            if (!string.IsNullOrEmpty(resolution.Reason))
                builder.Append(" · reason=").Append(resolution.Reason);
        }
        else
        {
            builder.Append("resolvedBy: — · resolvedAt: — · resolution: —");
        }

        return new ApprovalRow
        {
            ApprovalId = item.ApprovalId,
            RunId = item.RunId,
            CardDigest = item.CardDigest,
            AuthorizationScope = item.AuthorizationScope,
            Workflow = item.Workflow,
            Status = item.Status,
            CanResolve = item.Status == "pending",
            StatusText = item.Status,
            StatusBackground = background,
            StatusForeground = foreground,
            TitleText = item.Capability ?? item.Kind,
            Details = builder.ToString(),
        };
    }

    public static string DescribePrincipal(NodePrincipalInfo? principal)
    {
        if (principal is null)
            return "—";
        var text = ConsoleText.Optional(principal.Kind) + "/" + ConsoleText.Optional(principal.Id);
        if (principal.OnBehalfOf is { } parent)
            text += " onBehalfOf " + DescribePrincipal(parent);
        return text;
    }

    /// <summary>
    /// Display-only rendering of the server-derived authorizationScope hint. The hint is not part
    /// of cardDigest and must never be sent to run.authorize; only the three ids/digest are sent.
    /// </summary>
    public static string DescribeAuthorizationScope(NodeAuthorizationScope? scope)
    {
        if (scope is null)
            return "authorizationScope: —（Node 未返回该 hint）";

        var text = new StringBuilder();
        text.Append("authorizationScope（server-derived hint；只是提示，不参与 cardDigest，不能用来覆盖签发 scope）:");
        text.Append("\n  eligible: ").Append(scope.Eligible ? "true" : "false");
        if (!string.IsNullOrEmpty(scope.Reason))
            text.Append(" · reason: ").Append(scope.Reason);
        text.Append("\n  subject: ").Append(DescribePrincipal(scope.Subject));
        text.Append(" · capabilities: ");
        if (scope.Capabilities.Count == 0)
            text.Append("—");
        else
            text.Append(string.Join(", ", scope.Capabilities));
        text.Append("\n  resources: ");
        if (scope.Resources.Count == 0)
            text.Append("[]");
        else
            text.Append(string.Join("; ", scope.Resources.Select(resource =>
                ConsoleText.Optional(resource.Kind) + ":" + ConsoleText.Optional(resource.Pattern)
                + (string.IsNullOrEmpty(resource.Spec) ? "" : " [" + resource.Spec + "]"))));
        text.Append("\n  maxCalls: ").Append(scope.MaxCalls.ToString(CultureInfo.InvariantCulture))
            .Append(" · expiresAt: ").Append(ConsoleText.Time(scope.ExpiresAtMs));
        return text.ToString();
    }

    /// <summary>
    /// Display-only rendering of workflow approval material (sanitized summaries only; the backend
    /// never sends raw input values). Whether run.authorize is eligible comes from the separate
    /// server-derived authorizationScope hint (workflow branch signs only the gated card capability).
    /// </summary>
    public static string DescribeWorkflowMaterial(NodeWorkflowApprovalMaterial material)
    {
        var text = new StringBuilder();
        text.Append("workflow approval 材料（已脱敏；authorizationScope hint 见上，不覆盖 Node scope）:");
        text.Append("\n  prompt: ").Append(ConsoleText.Optional(material.Prompt));
        text.Append("\n  capability: ").Append(ConsoleText.Optional(material.Capability))
            .Append(" · materialDigest: ").Append(ConsoleText.Optional(material.MaterialDigest));
        text.Append("\n  gates: ").Append(material.Gates.Count == 0 ? "—" : string.Join(", ", material.Gates));
        text.Append("\n  permissions: ").Append(material.Permissions.Count == 0 ? "—" : string.Join(", ", material.Permissions));
        text.Append(" · effects: ").Append(material.Effects.Count == 0 ? "—" : string.Join(", ", material.Effects));
        text.Append("\n  inputs (").Append(material.Inputs.Count).Append("):");
        foreach (var input in material.Inputs)
        {
            text.Append("\n    ").Append(ConsoleText.Optional(input.Node)).Append('.').Append(ConsoleText.Optional(input.Port))
                .Append(" · type=").Append(ConsoleText.Optional(input.Type))
                .Append(" · source=").Append(ConsoleText.Optional(input.Source))
                .Append(" · resolved=").Append(input.Resolved ? "true" : "false");
            if (!string.IsNullOrEmpty(input.Digest)) text.Append(" · digest=").Append(input.Digest);
            if (!string.IsNullOrEmpty(input.Description)) text.Append(" · description=").Append(input.Description);
        }
        text.Append("\n  resources (").Append(material.Resources.Count).Append("):");
        foreach (var resource in material.Resources)
        {
            text.Append("\n    ").Append(ConsoleText.Optional(resource.Node)).Append('.').Append(ConsoleText.Optional(resource.Port));
            if (!string.IsNullOrEmpty(resource.MediaType)) text.Append(" · mediaType=").Append(resource.MediaType);
            if (!string.IsNullOrEmpty(resource.Size)) text.Append(" · size=").Append(resource.Size);
            if (!string.IsNullOrEmpty(resource.Revision)) text.Append(" · revision=").Append(resource.Revision);
            if (!string.IsNullOrEmpty(resource.FileId)) text.Append(" · fileId=").Append(resource.FileId);
            if (!string.IsNullOrEmpty(resource.Digest)) text.Append(" · digest=").Append(resource.Digest);
        }
        return text.ToString();
    }
}
