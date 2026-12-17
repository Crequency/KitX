using System;
using System.Threading;
using System.Threading.Tasks;

namespace KitX.Dashboard.Node;

/// <summary>
/// Desktop-side boundary to the Rust KitX Node (M0 draft).
/// The desktop Console talks to the Node only through this interface; transport
/// (stdio, named pipe, ...) and process lifetime are implementation details.
/// Nothing here may reference the retired KitX.Core / KitX.Workflow / KitX.Standard types.
/// </summary>
public interface INodeClient : IAsyncDisposable
{
    /// <summary>Latest known connection state. May be read from any thread.</summary>
    NodeConnectionState State { get; }

    /// <summary>Raised whenever <see cref="State"/> changes. May be raised on a non-UI thread.</summary>
    event EventHandler<NodeConnectionStateChangedEventArgs>? StateChanged;

    /// <summary>
    /// Establish the connection to a Node. For a child-process transport this starts the
    /// process and waits for its ready signal. Safe to call again after a failure (reconnect).
    /// Throws <see cref="NodeTransportException"/> when the Node cannot be reached.
    /// </summary>
    Task ConnectAsync(CancellationToken cancellationToken = default);

    /// <summary>
    /// Invoke one capability on the connected Node. A structured Node-side failure is returned
    /// as <see cref="NodeInvocationResult.IsSuccess"/> == false (do not throw for those).
    /// Throws <see cref="NodeTransportException"/> when the call could not be delivered or
    /// no correlated response was received. Cancellation is requested through
    /// <paramref name="cancellationToken"/>.
    /// </summary>
    Task<NodeInvocationResult> InvokeAsync(NodeInvocationRequest request, CancellationToken cancellationToken = default);

    /// <summary>
    /// Request cancellation of an in-flight capability invocation by the desktop-side
    /// request id (the <see cref="NodeInvocationRequest.RequestId"/> passed to
    /// <see cref="InvokeAsync"/>, or the id the client auto-generated for it). The M0
    /// runtime maps requestId to invocationId when it accepts the invoke, so this can be
    /// called while the invocation is still pending. cancelled=false means no in-flight
    /// request matched (not an error).
    /// </summary>
    Task<NodeCancelResult> CancelAsync(string requestId, CancellationToken cancellationToken = default);

    /// <summary>Close the connection / stop the child process started by this client.</summary>
    Task DisconnectAsync(CancellationToken cancellationToken = default);
}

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