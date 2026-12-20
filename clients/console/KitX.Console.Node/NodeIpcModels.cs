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
