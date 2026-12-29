using System.Text.Json;
using System.Text.Json.Serialization;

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
        var input = JsonSerializer.SerializeToElement(
            new SystemInfoInputWire { IncludeProcess = includeProcess ? true : null },
            NodeIpcJsonContext.Default.SystemInfoInputWire);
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
/// Server-derived read-only hint from approvals.list (pending eligible Agent cards and workflow
/// approval cards; workflow scope is gated to the card capability). Not part of cardDigest;
/// never trusted for issuance (run.authorize re-derives scope server-side).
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
    NodeAuthorizationScope? AuthorizationScope = null,
    NodeWorkflowApprovalMaterial? Workflow = null
);

/// <summary>Sanitized workflow approval material: summaries only, no input plaintext.</summary>
public sealed record NodeWorkflowApprovalInput(
    string Node,
    string Port,
    string? Type,
    string? Source,
    bool Resolved,
    string? Digest,
    string? Description
);

public sealed record NodeWorkflowApprovalResource(
    string Node,
    string Port,
    string? FileId,
    string? MediaType,
    string? Size,
    string? Revision,
    string? Digest
);

/// <summary>
/// Workflow approval card material (approvals.list workflow object): prompt, gates, inputs summaries,
/// resources, permissions/effects, materialDigest. No raw input/output. The separate
/// authorizationScope hint may be eligible for a workflow approval card now (run.authorize workflow branch).
/// </summary>
public sealed record NodeWorkflowApprovalMaterial(
    string? ApprovalId,
    string? RunId,
    string? TraceId,
    string? NodeId,
    string? Prompt,
    string? Capability,
    string? MaterialDigest,
    IReadOnlyList<string> Permissions,
    IReadOnlyList<string> Effects,
    IReadOnlyList<string> Gates,
    IReadOnlyList<NodeWorkflowApprovalInput> Inputs,
    IReadOnlyList<NodeWorkflowApprovalResource> Resources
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
    bool CancelRequested,
    string? Kind = null,
    string? WorkflowId = null,
    long? WorkflowRevision = null,
    int? StepCount = null,
    IReadOnlyList<NodeWorkflowStep>? Steps = null,
    JsonElement? ErrorDetail = null,
    JsonElement? Usage = null
);

public sealed record NodeAgentRunCancelResult(
    string RunId,
    bool Cancelled,
    bool CancelRequested,
    int PendingApprovalsCancelled,
    string Status,
    string Note,
    string? Kind = null
);

// ---------------------------------------------------------------------------
// Workflow (PROTOCOL.md §3.7: workflow.validate / run.start kind=workflow / run.trace)
// ---------------------------------------------------------------------------

public sealed record NodeWorkflowIssue(
    string Code,
    string Severity,
    string Message,
    string? NodeId,
    string? EdgeId,
    string? Path
);

public sealed record NodeWorkflowRequirements(
    IReadOnlyList<string> Capabilities,
    IReadOnlyList<string> Permissions,
    IReadOnlyList<string> Effects,
    IReadOnlyList<string> Resources,
    IReadOnlyList<string> Approvals,
    IReadOnlyList<string> ContractApproval,
    IReadOnlyList<string> Unresolved
);

/// <summary>One workflow.validate availability entry: capability, available, testOnly, reason.</summary>
public sealed record NodeWorkflowAvailability(
    string Capability,
    bool Available,
    bool TestOnly,
    string? Reason
);

/// <summary>One server-derived authorizationPlan entry (ungated capability, resources, maxCalls, requireApproval=false).</summary>
public sealed record NodeWorkflowAuthorizationPlanEntry(
    string Capability,
    IReadOnlyList<string> Resources,
    long MaxCalls,
    bool RequireApproval
);

/// <summary>Server-derived workflow authorization plan returned by workflow.validate (consent material, not a grant).</summary>
public sealed record NodeWorkflowAuthorizationPlan(
    string Schema,
    string PlanDigest,
    string WorkflowId,
    long WorkflowRevision,
    IReadOnlyList<NodeWorkflowAuthorizationPlanEntry> Entries,
    IReadOnlyList<string> Gated,
    bool Empty
);

/// <summary>workflow.validate result: static validation only (no run, no authorize).</summary>
public sealed record NodeWorkflowValidateResult(
    string WorkflowId,
    long WorkflowRevision,
    bool Valid,
    int ErrorCount,
    int WarningCount,
    IReadOnlyList<NodeWorkflowIssue> Issues,
    IReadOnlyList<string> Order,
    NodeWorkflowRequirements Requirements,
    long NormalizedEdges,
    IReadOnlyList<NodeWorkflowAvailability> Availability,
    bool Runnable,
    NodeWorkflowAuthorizationPlan? AuthorizationPlan = null,
    string? AuthorizationPlanError = null
);

/// <summary>
/// run.start kind=workflow request. Workflow is an inline IR object (or JSON text string);
/// Inputs is an optional object keyed by declared workflow input names. No principal/policy overrides.
/// </summary>
public sealed record NodeWorkflowRunStartRequest(
    JsonElement Workflow,
    JsonElement? Inputs = null,
    string? RunId = null,
    string? TraceId = null,
    long? DeadlineMs = null,
    string? AuthorizationPlanDigest = null
);

public sealed record NodeWorkflowRunStartResult(
    string RunId,
    string TraceId,
    string Status,
    string? WorkflowId,
    long? WorkflowRevision,
    string? AuthorizationPlanDigest = null,
    int AuthorizationGrants = 0
);

/// <summary>One workflow step summary from run.status (no outputs/inputs).</summary>
public sealed record NodeWorkflowStep(
    string NodeId,
    string Status,
    long? DurationMs,
    string? ErrorCode,
    string? Capability,
    string? SkippedReason
);

/// <summary>A sanitized workflow trace event (backend redacted; never raw input/output).</summary>
public sealed record NodeWorkflowTraceEvent(
    long Seq,
    long AtMs,
    string? RunId,
    string? TraceId,
    string Kind,
    string? NodeId,
    string? Capability,
    JsonElement? Detail,
    string? DetailDigest
);

public sealed record NodeWorkflowTraceRedaction(string? Policy, IReadOnlyList<string> Fields);

/// <summary>run.trace page: sanitized workflow trace compatibility view.</summary>
public sealed record NodeWorkflowTraceResult(
    string RunId,
    string TraceId,
    bool Available,
    string? Reason,
    IReadOnlyList<NodeWorkflowTraceEvent> Events,
    long Total,
    int Returned,
    bool Truncated,
    JsonElement? Redaction,
    long? AfterSeq,
    NodeWorkflowTraceRedaction? RedactionInfo
);

// ---------------------------------------------------------------------------
// devices.list (protocol 1 additive; PROTOCOL.md §3.8)
// Read-only confirmed AccountReplica device snapshot; not an online/discovery peer list.
// ---------------------------------------------------------------------------

/// <summary>Account scope returned by devices.list (issuerId/accountId).</summary>
public sealed record NodeAccountScope(
    [property: JsonPropertyName("issuerId")] string IssuerId,
    [property: JsonPropertyName("accountId")] string AccountId
);

/// <summary>One confirmed account device summary. Preferences are deliberately not exposed.</summary>
public sealed record NodeDeviceSummary(
    [property: JsonPropertyName("nodeId")] string NodeId,
    [property: JsonPropertyName("displayName")] string DisplayName,
    [property: JsonPropertyName("nameRevision")] long NameRevision,
    [property: JsonPropertyName("preferenceRevision")] long PreferenceRevision,
    [property: JsonPropertyName("renameConflictCount")] int RenameConflictCount
);

/// <summary>
/// devices.list result: confirmed account devices from the injected AccountResolver.
/// available=false with unavailableReason is a normal result (not an error frame);
/// available=true with devices=[] is a real empty confirmed snapshot.
/// </summary>
public sealed record NodeDevicesListResult(
    [property: JsonPropertyName("available")] bool Available,
    [property: JsonPropertyName("source")] string? Source,
    [property: JsonPropertyName("scope")] NodeAccountScope? Scope,
    [property: JsonPropertyName("selfNodeId")] string? SelfNodeId,
    [property: JsonPropertyName("revision")] long? Revision,
    [property: JsonPropertyName("devices")] IReadOnlyList<NodeDeviceSummary> Devices,
    [property: JsonPropertyName("unavailableReason")] string? UnavailableReason
);

// ---------------------------------------------------------------------------
// discovery.list (protocol 1 additive; PROTOCOL.md §3.9)
// Read-only network discovery snapshot. A peer is a signed-announce clue, not an
// account-confirmed device, not paired/verified trust and never "online" presence.
// ---------------------------------------------------------------------------

/// <summary>Account key recorded on a discovery peer after a verified handshake; normally null.</summary>
public sealed record NodeDiscoveryAccount(
    [property: JsonPropertyName("issuerId")] string IssuerId,
    [property: JsonPropertyName("accountId")] string AccountId
);

/// <summary>One discovery table entry projected by the Node (fresh/dialable computed by the Node).</summary>
public sealed record NodeDiscoveryPeer(
    [property: JsonPropertyName("nodeId")] string NodeId,
    [property: JsonPropertyName("endpoints")] IReadOnlyList<string> Endpoints,
    [property: JsonPropertyName("trust")] string Trust,
    [property: JsonPropertyName("seq")] ulong Seq,
    [property: JsonPropertyName("lastAnnouncedUnixMs")] long LastAnnouncedUnixMs,
    [property: JsonPropertyName("expiresAtUnixMs")] long ExpiresAtUnixMs,
    [property: JsonPropertyName("certificateExpiresAtUnixMs")]
    [property: JsonIgnore(Condition = JsonIgnoreCondition.Never)] long? CertificateExpiresAtUnixMs,
    [property: JsonPropertyName("account")]
    [property: JsonIgnore(Condition = JsonIgnoreCondition.Never)] NodeDiscoveryAccount? Account,
    [property: JsonPropertyName("fresh")] bool Fresh,
    [property: JsonPropertyName("dialable")] bool Dialable
);

/// <summary>
/// discovery.list result. available=false with unavailableReason="discovery_not_enabled" is a
/// normal ControlResult when the Node was not started with --discover; available=true with
/// peers=[] means discovery is running but no signed announce is currently in the table.
/// </summary>
public sealed record NodeDiscoveryListResult(
    [property: JsonPropertyName("available")] bool Available,
    [property: JsonPropertyName("source")]
    [property: JsonIgnore(Condition = JsonIgnoreCondition.Never)] string? Source,
    [property: JsonPropertyName("selfNodeId")]
    [property: JsonIgnore(Condition = JsonIgnoreCondition.Never)] string? SelfNodeId,
    [property: JsonPropertyName("nowUnixMs")] long NowUnixMs,
    [property: JsonPropertyName("tableTtlMs")]
    [property: JsonIgnore(Condition = JsonIgnoreCondition.Never)] long? TableTtlMs,
    [property: JsonPropertyName("peers")] IReadOnlyList<NodeDiscoveryPeer> Peers,
    [property: JsonPropertyName("unavailableReason")]
    [property: JsonIgnore(Condition = JsonIgnoreCondition.Never)] string? UnavailableReason
);
