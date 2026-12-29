using System.Runtime.CompilerServices;
using System.Text.Json;
using System.Text.Json.Serialization;

[assembly: InternalsVisibleTo("KitX.Console.Node.SerializationSmoke")]

namespace KitX.Console.Node;

/// <summary>
/// Source-generated System.Text.Json metadata for every wire payload the protocol-1 client emits.
/// These shapes intentionally mirror the previous Dictionary&lt;string, object?&gt; payloads:
/// exact camelCase names, insertion order, optional keys omitted when null/whitespace, and
/// JsonElement values written verbatim (including JsonElement? inputs for workflow definitions).
/// No reflection serializer is used for request frames or params.
/// </summary>
[JsonSourceGenerationOptions(DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull)]
[JsonSerializable(typeof(NodeIpcRequestFrameWire))]
[JsonSerializable(typeof(SystemInfoInputWire))]
[JsonSerializable(typeof(CapabilitiesParamsWire))]
[JsonSerializable(typeof(InvokeParamsWire))]
[JsonSerializable(typeof(CancelParamsWire))]
[JsonSerializable(typeof(StatusParamsWire))]
[JsonSerializable(typeof(GrantRevokeParamsWire))]
[JsonSerializable(typeof(AuditListParamsWire))]
[JsonSerializable(typeof(InvocationsListParamsWire))]
[JsonSerializable(typeof(ApprovalsListParamsWire))]
[JsonSerializable(typeof(ApprovalResolveParamsWire))]
[JsonSerializable(typeof(AgentRunStartParamsWire))]
[JsonSerializable(typeof(RunIdParamsWire))]
[JsonSerializable(typeof(RunAuthorizeParamsWire))]
[JsonSerializable(typeof(WorkflowValidateParamsWire))]
[JsonSerializable(typeof(WorkflowRunStartParamsWire))]
[JsonSerializable(typeof(WorkflowTraceParamsWire))]
[JsonSerializable(typeof(NodeDevicesListResult))]
[JsonSerializable(typeof(NodeAccountScope))]
[JsonSerializable(typeof(NodeDeviceSummary))]
[JsonSerializable(typeof(NodeDiscoveryListResult))]
[JsonSerializable(typeof(NodeDiscoveryPeer))]
[JsonSerializable(typeof(NodeDiscoveryAccount))]
[JsonSerializable(typeof(string))]
internal partial class NodeIpcJsonContext : JsonSerializerContext
{
}

internal sealed class NodeIpcRequestFrameWire
{
    [JsonPropertyName("protocol")] public int Protocol { get; init; }
    [JsonPropertyName("id")] public string Id { get; init; } = string.Empty;
    [JsonPropertyName("method")] public string Method { get; init; } = string.Empty;
    [JsonPropertyName("params")] public JsonElement? Params { get; init; }
}

internal sealed class SystemInfoInputWire
{
    [JsonPropertyName("includeProcess")] public bool? IncludeProcess { get; init; }
}

internal sealed class CapabilitiesParamsWire
{
    [JsonPropertyName("includeTestOnly")] public bool IncludeTestOnly { get; init; }
}

internal sealed class InvokeParamsWire
{
    [JsonPropertyName("capability")] public string Capability { get; init; } = string.Empty;
    [JsonPropertyName("major")] public int Major { get; init; }
    [JsonPropertyName("input")] public JsonElement Input { get; init; }
    [JsonPropertyName("timeoutMs")] public int? TimeoutMs { get; init; }
    [JsonPropertyName("idempotencyKey")] public string? IdempotencyKey { get; init; }
    [JsonPropertyName("traceId")] public string? TraceId { get; init; }
}

internal sealed class CancelParamsWire
{
    [JsonPropertyName("requestId")] public string RequestId { get; init; } = string.Empty;
}

internal sealed class StatusParamsWire
{
    [JsonPropertyName("invocationId")] public string InvocationId { get; init; } = string.Empty;
}

internal sealed class GrantRevokeParamsWire
{
    [JsonPropertyName("grantId")] public string GrantId { get; init; } = string.Empty;
}

internal sealed class AuditListParamsWire
{
    [JsonPropertyName("limit")] public int Limit { get; init; }
    [JsonPropertyName("offset")] public int Offset { get; init; }
}

internal sealed class InvocationsListParamsWire
{
    [JsonPropertyName("limit")] public int Limit { get; init; }
    [JsonPropertyName("offset")] public int Offset { get; init; }
    [JsonPropertyName("status")] public string? Status { get; init; }
    [JsonPropertyName("capability")] public string? Capability { get; init; }
    [JsonPropertyName("major")] public int? Major { get; init; }
    [JsonPropertyName("traceId")] public string? TraceId { get; init; }
    [JsonPropertyName("agentRunId")] public string? AgentRunId { get; init; }
}

internal sealed class ApprovalsListParamsWire
{
    [JsonPropertyName("limit")] public int Limit { get; init; }
    [JsonPropertyName("offset")] public int Offset { get; init; }
    [JsonPropertyName("status")] public string? Status { get; init; }
    [JsonPropertyName("runId")] public string? RunId { get; init; }
    [JsonPropertyName("source")] public string? Source { get; init; }
    [JsonPropertyName("includeResolved")] public bool? IncludeResolved { get; init; }
}

internal sealed class ApprovalResolveParamsWire
{
    [JsonPropertyName("approvalId")] public string ApprovalId { get; init; } = string.Empty;
    [JsonPropertyName("decision")] public string Decision { get; init; } = string.Empty;
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("expectedCardDigest")] public string? ExpectedCardDigest { get; init; }
}

internal sealed class AgentRunStartParamsWire
{
    [JsonPropertyName("kind")] public string Kind { get; init; } = "agent";
    [JsonPropertyName("goal")] public string Goal { get; init; } = string.Empty;
    [JsonPropertyName("script")] public JsonElement Script { get; init; }
    [JsonPropertyName("goalId")] public string? GoalId { get; init; }
    [JsonPropertyName("traceId")] public string? TraceId { get; init; }
}

internal sealed class RunIdParamsWire
{
    [JsonPropertyName("runId")] public string RunId { get; init; } = string.Empty;
}

internal sealed class RunAuthorizeParamsWire
{
    [JsonPropertyName("runId")] public string RunId { get; init; } = string.Empty;
    [JsonPropertyName("approvalId")] public string ApprovalId { get; init; } = string.Empty;
    [JsonPropertyName("expectedCardDigest")] public string ExpectedCardDigest { get; init; } = string.Empty;
}

internal sealed class WorkflowValidateParamsWire
{
    [JsonPropertyName("workflow")] public JsonElement Workflow { get; init; }
}

internal sealed class WorkflowRunStartParamsWire
{
    [JsonPropertyName("kind")] public string Kind { get; init; } = "workflow";
    [JsonPropertyName("workflow")] public JsonElement Workflow { get; init; }
    [JsonPropertyName("inputs")] public JsonElement? Inputs { get; init; }
    [JsonPropertyName("runId")] public string? RunId { get; init; }
    [JsonPropertyName("traceId")] public string? TraceId { get; init; }
    [JsonPropertyName("deadline")] public long? Deadline { get; init; }
    [JsonPropertyName("authorizationPlanDigest")] public string? AuthorizationPlanDigest { get; init; }
}

internal sealed class WorkflowTraceParamsWire
{
    [JsonPropertyName("runId")] public string RunId { get; init; } = string.Empty;
    [JsonPropertyName("afterSeq")] public long? AfterSeq { get; init; }
    [JsonPropertyName("limit")] public int? Limit { get; init; }
}
