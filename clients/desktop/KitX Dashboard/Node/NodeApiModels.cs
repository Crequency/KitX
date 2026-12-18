using System;
using System.Collections.Generic;
using System.Text.Json;

namespace KitX.Dashboard.Node;

/// <summary>Capability ids the M0 desktop spike knows about (experimental; M1 replaces this).</summary>
public static class NodeCapabilityIds
{
    /// <summary>The hello-kitx example contract: { name } -&gt; { message }.</summary>
    public const string ExampleGreet = "kitx.example.greet@1";
}

/// <summary>
/// One capability invocation request. The transport puts this in its envelope.
/// RequestId is the desktop-generated wire id ("desk-1", ...) that CancelAsync can use
/// while the call is in flight. Leave it null to let the client auto-generate a unique id.
/// </summary>
public sealed record NodeInvocationRequest(string Capability, JsonElement Input, string? RequestId = null)
{
    /// <summary>kitx.example.greet@1 with input { "name": name }.</summary>
    public static NodeInvocationRequest ForGreet(string name, string? requestId = null) =>
        new(
            NodeCapabilityIds.ExampleGreet,
            JsonSerializer.SerializeToElement(new Dictionary<string, string> { ["name"] = name }),
            requestId
        );
}

/// <summary>
/// Result of a cancel control frame. Cancelled=false means no in-flight request matched
/// (or the request had already finished) — this is not an error.
/// </summary>
public sealed record NodeCancelResult(bool Cancelled, string? RequestId, string? InvocationId, NodeApiError? Error);

/// <summary>
/// Structured result of one Node invocation. Node-side errors come back here too.
/// InvocationId is the Node-assigned call id (call-NNNN); it is empty for frames that
/// carry no invocationId (e.g. node_not_ready).
/// </summary>
public sealed record NodeInvocationResult(
    string InvocationId,
    bool IsSuccess,
    JsonElement? Output,
    NodeApiError? Error
);

/// <summary>Error reported by the Node (structured failure, not a transport failure).</summary>
public sealed record NodeApiError(string Code, string Message, bool Retryable = false);

/// <summary>Thrown when the desktop could not talk to the Node at all (launch failed, pipe closed, timeout, ...).</summary>
public sealed class NodeTransportException : Exception
{
    public NodeTransportException(string errorCode, string message, Exception? innerException = null)
        : base(message, innerException)
    {
        ErrorCode = errorCode;
    }

    public string ErrorCode { get; }
}

/// <summary>
/// Error-code strings, aligned with the m0-runtime receipt of 2026-12-17
/// (external relaunch record §6 and runtime/kernel/src/error.rs).
/// </summary>
public static class NodeErrorCodes
{
    // The 7 contract wire codes (Node emits exactly these, no prefix).
    public const string InvalidArgument = "invalid_argument";
    public const string CapabilityUnavailable = "capability_unavailable";
    public const string VersionNotSupported = "version_not_supported";
    public const string ExecutionFailed = "execution_failed";
    public const string Cancelled = "cancelled";

    /// <summary>Reserved contract code in M0; M0 desktop measures its own timeout locally.</summary>
    public const string TimedOut = "timed_out";

    public const string Internal = "internal";

    // Protocol-level wire codes (not part of the 7 contract codes).
    public const string ProtocolError = "protocol_error";
    public const string NodeNotReady = "node_not_ready";

    // Desktop-local transport codes (never sent by Node).
    public const string Unreachable = "node.unreachable";
    public const string Timeout = "node.timeout";

    /// <summary>Client-local: no Node executable configured / transport not wired (M0 stub only).</summary>
    public const string TransportNotImplemented = "node.transport_not_implemented";
}