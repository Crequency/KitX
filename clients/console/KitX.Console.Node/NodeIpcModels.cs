using System.Text.Json;

namespace KitX.Console.Node;

/// <summary>Connection state of the Console-side Node IPC client.</summary>
public enum NodeConnectionState
{
    Disconnected,
    Connecting,
    Connected,
    Faulted,
}

public sealed class NodeConnectionStateChangedEventArgs(NodeConnectionState state) : EventArgs
{
    public NodeConnectionState State { get; } = state;
}

/// <summary>The Node's first frame: {protocol:1,event:"ready",...} (runtime/node/PROTOCOL.md §2.1).</summary>
public sealed record NodeReadyInfo(
    int Protocol,
    string StandardVersion,
    string NodeVersion,
    string InstanceId,
    int CapabilityCount,
    NodePrincipalInfo? Principal,
    int? GrantCount,
    bool IsolatedTestIdentity
);

public sealed record NodePrincipalInfo(
    string Kind,
    string Id,
    string? AccountId,
    string? DeviceId,
    NodePrincipalInfo? OnBehalfOf
);

public sealed record NodePermission(string Scope, string? Resource);

/// <summary>One entry of the capabilities result. Fields mirror the JSON; unknown fields are ignored.</summary>
public sealed record NodeCapabilityInfo(
    string Id,
    string Capability,
    int Major,
    string? Summary,
    string? ContractDigest,
    string? ProviderId,
    string? ProviderVersion,
    bool Available,
    string? UnavailableReason,
    bool TestOnly,
    bool Deprecated,
    bool Experimental,
    string? Effects,
    string? Approval,
    IReadOnlyList<NodePermission> Permissions
);

public sealed record NodeCapabilitiesResult(
    string? StandardVersion,
    string? NodeVersion,
    string? InstanceId,
    IReadOnlyList<NodeCapabilityInfo> Capabilities
);

public sealed record NodeError(
    string Code,
    string Layer,
    bool Retryable,
    string Message,
    JsonElement? Details
);

/// <summary>The flat invoke result envelope (standard/spec/06 §4) plus the transport's protocol/id.</summary>
public sealed record NodeInvokeResult(
    string RequestId,
    string InvocationId,
    string Status,
    JsonElement? Output,
    NodeError? Error,
    JsonElement? Binding,
    string? TraceId,
    bool Replayed,
    JsonElement? Timing
)
{
    public bool IsSuccess => string.Equals(Status, "succeeded", StringComparison.Ordinal);
}

/// <summary>Flat cancel response (standard/spec/06 §6); RequestId here is the cancel frame's own id.</summary>
public sealed record NodeCancelResult(string RequestId, bool Cancelled, string? InvocationId, string Reason);

public sealed record NodePingResult(bool Pong, string State, string? NodeVersion, string? InstanceId, string? StandardVersion);

public sealed record NodeStatusResult(bool Found, string? InvocationId, string? Status, JsonElement? Output, NodeError? Error, JsonElement? Binding);

/// <summary>
/// A protocol-1 invoke request. RequestId is the console-generated correlation id; pass it to
/// <see cref="NodeIpcClient.CancelAsync"/> to request cancellation while the call is in flight.
/// </summary>
public sealed record NodeInvokeRequest(
    string Capability,
    int Major,
    JsonElement Input,
    string? RequestId = null,
    int? TimeoutMs = null,
    string? IdempotencyKey = null,
    string? TraceId = null
)
{
    public static NodeInvokeRequest ForSystemInfo(bool includeProcess = false, string? requestId = null)
    {
        var input = includeProcess
            ? JsonSerializer.SerializeToElement(new Dictionary<string, object?> { ["includeProcess"] = true })
            : JsonSerializer.SerializeToElement(new Dictionary<string, object?>());
        return new NodeInvokeRequest("kitx.system.info", 1, input, requestId);
    }
}

// ---------------------------------------------------------------------------
// Console local API (protocol 1 additive; PROTOCOL.md §3.6 / runtime/node/src/console_api.rs)
// grants.list / grants.revoke / audit.list / invocations.list — all ControlResult + ErrorFrame.
// ---------------------------------------------------------------------------

/// <summary>grants.list result (includes a snapshot timestamp; no pagination in the Node API).</summary>
public sealed record NodeGrantsResult(
    IReadOnlyList<NodeGrant> Grants,
    long Total,
    long NowUnixMs
);

public sealed record NodeGrant(
    string GrantId,
    NodePrincipalInfo? Issuer,
    NodePrincipalInfo? Subject,
    IReadOnlyList<string> Capabilities,
    IReadOnlyList<NodeGrantResource> Resources,
    NodeGrantConstraints Constraints,
    bool Delegable,
    IReadOnlyList<string> DelegationChain,
    long? RevokedAtUnixMs,
    NodeGrantUsage Usage,
    NodeGrantRemaining Remaining
);

public sealed record NodeGrantResource(string Kind, string Pattern, string? Spec);

public sealed record NodeGrantTimeWindow(string? From, string? To, string? TimeZone);

public sealed record NodeGrantConstraints(
    long? ExpiresAtUnixMs,
    long? MaxCalls,
    long? MaxConcurrency,
    long? MaxBytes,
    long CostUnits,
    bool RequireApproval,
    NodeGrantTimeWindow? TimeWindow
);

public sealed record NodeGrantUsage(long CallsUsed, long BytesUsed, long CostUnitsUsed, long ActiveCalls);

public sealed record NodeGrantRemaining(long? Calls, long? Bytes, long? Concurrency, long CostUnits);

/// <summary>grants.revoke result. Revocation is immediate and not revivable; alreadyRevoked is idempotent.</summary>
public sealed record NodeGrantRevokeResult(string GrantId, bool Revoked, bool AlreadyRevoked, long RevokedAtUnixMs);

/// <summary>audit.list result. Records are summaries only (no input/output plaintext; inputDigest is a digest).</summary>
public sealed record NodeAuditListResult(
    IReadOnlyList<NodeAuditRecord> Records,
    int Total,
    int Limit,
    int Offset,
    bool HasMore,
    bool NewestFirst
);

public sealed record NodeAuditPrincipal(string Kind, string Id, IReadOnlyList<string> OnBehalfOf);

public sealed record NodeAuditRecord(
    long AtUnixMs,
    NodeAuditPrincipal Principal,
    string Capability,
    int Major,
    string? GrantId,
    string? CapabilityPattern,
    IReadOnlyList<string> MatchedResources,
    IReadOnlyList<string> RequestedResources,
    string Decision,
    string? ErrorCode,
    string? Reason,
    IReadOnlyList<string> Missing,
    string? ApprovalId,
    string? InputDigest,
    string? Binding,
    string? TraceId,
    string? RunId,
    string? NodeId
);

/// <summary>Optional filters for invocations.list; all provided fields are ANDed by the Node.</summary>
public sealed record NodeInvocationListQuery(
    int Limit = 50,
    int Offset = 0,
    string? Status = null,
    string? Capability = null,
    int? Major = null,
    string? TraceId = null,
    string? AgentRunId = null
);

public sealed record NodeInvocationsListResult(
    bool Available,
    string? Source,
    string? Retention,
    int MaxRetained,
    IReadOnlyList<NodeInvocationSummary> Invocations,
    int Total,
    int Limit,
    int Offset,
    bool HasMore
);

/// <summary>
/// One in-memory invocation summary from invocations.list (no output/error.message/binding).
/// Principal and Timing are kept as raw JSON because they mirror the invoke frames.
/// </summary>
public sealed record NodeInvocationSummary(
    string InvocationId,
    string RequestId,
    string Capability,
    int Major,
    string Status,
    string? TraceId,
    JsonElement? Principal,
    long StartedAtUnixMs,
    JsonElement? Timing,
    bool Replayed,
    string? ParentInvocationId,
    string? ErrorCode,
    string? AgentRunId = null
);

// ---------------------------------------------------------------------------
// Console approvals + Agent run (protocol 1 additive; PROTOCOL.md §3.7)
// All ControlResult + ErrorFrame. Approval cards are sanitized projections:
// there is deliberately no action.input / raw input field in these DTOs.
// ---------------------------------------------------------------------------

/// <summary>approvals.list query. status: pending|all|approved|denied|expired|cancelled (null == Node default pending).</summary>
public sealed record NodeApprovalsListQuery(
    string? Status = null,
    string? RunId = null,
    string? Source = null,
    bool? IncludeResolved = null,
    int Limit = 50,
    int Offset = 0
);

public sealed record NodeApprovalRetention(int Terminal, int MaxPending);

/// <summary>
/// Server-derived read-only hint from approvals.list (only pending eligible Agent tool cards).
/// Not part of cardDigest; never trusted for issuance (run.authorize re-derives scope server-side).
/// </summary>
public sealed record NodeAuthorizationScope(
    bool Eligible,
    string? Reason,
    NodePrincipalInfo? Subject,
    IReadOnlyList<string> Capabilities,
    IReadOnlyList<NodeGrantResource> Resources,
    long MaxCalls,
    long ExpiresAtMs
);

/// <summary>A sanitized approval card projection. No input plaintext is modeled or exposed.</summary>
public sealed record NodeApprovalView(
    string ApprovalId,
    string RequestId,
    string Source,
    string Kind,
    string Status,
    string RunId,
    string TraceId,
    string? NodeId,
    string? Capability,
    string? Provider,
    string Summary,
    string Reason,
    IReadOnlyList<string> Permissions,
    string? Effects,
    bool RequiresApproval,
    long CreatedAtMs,
    long ExpiresAtMs,
    long? ResolvedAtMs,
    NodeApprovalResolution? Resolution,
    string CardDigest,
    NodeAuthorizationScope? AuthorizationScope = null
);

/// <summary>run.authorize response constraints (narrow: maxCalls, expiresAtMs, requireApproval).</summary>
public sealed record NodeRunAuthorizeConstraints(long MaxCalls, long ExpiresAtMs, bool RequireApproval);

/// <summary>
/// Result of run.authorize: a run-bound narrow grant issued from the pending card + kernel contract.
/// This is not approvals.resolve: the caller must still approve the approval card separately.
/// </summary>
public sealed record NodeRunAuthorizeResult(
    string RunId,
    string ApprovalId,
    string GrantId,
    bool Reused,
    NodePrincipalInfo? Issuer,
    NodePrincipalInfo? Subject,
    IReadOnlyList<string> Capabilities,
    IReadOnlyList<NodeGrantResource> Resources,
    NodeRunAuthorizeConstraints Constraints
);

/// <summary>approvals.resolve result (also embedded as a resolved card's Resolution).</summary>
public sealed record NodeApprovalResolution(
    string ApprovalId,
    string Status,
    string? Decision,
    string Scope,
    long ResolvedAtMs,
    string ResolvedBy,
    string? Reason,
    bool AlreadyResolved
);

public sealed record NodeApprovalsListResult(
    IReadOnlyList<NodeApprovalView> Approvals,
    int Total,
    int Pending,
    long NowUnixMs,
    bool HasMore,
    NodeApprovalRetention Retention
);

/// <summary>Explicit Console run.start request; only kind=agent is ever sent (no principal/policy/grant overrides).</summary>
public sealed record NodeAgentRunStartRequest(
    string Goal,
    JsonElement Script,
    string? GoalId = null,
    string? TraceId = null
);

public sealed record NodeAgentRunStartResult(string RunId, string TraceId, string Status);

public sealed record NodeAgentRunStatus(
    string RunId,
    string TraceId,
    string Status,
    long StartedAtMs,
    long? EndedAtMs,
    int? ExitCode,
    string? Error,
    int PendingApprovals,
    bool CancelRequested
);

public sealed record NodeAgentRunCancelResult(
    string RunId,
    bool Cancelled,
    bool CancelRequested,
    int PendingApprovalsCancelled,
    string Status,
    string Note
);
