using System;
using System.Threading;
using System.Threading.Tasks;

namespace KitX.Dashboard.Node;

/// <summary>
/// Explicit "Node client not available" registration. It deliberately does NOT fake a
/// connection or a greeting: every operation reports
/// <see cref="NodeErrorCodes.TransportNotImplemented"/>, which the Account page shows as
/// an error. App.axaml.cs uses it when KITX_NODE_PATH is not set, so the UI reports the
/// missing configuration instead of failing silently; otherwise StdioNodeClient is used.
/// </summary>
public sealed class UnavailableNodeClient : INodeClient
{
    private readonly string _message;

    public UnavailableNodeClient() : this(null) { }

    public UnavailableNodeClient(string? message)
    {
        _message = string.IsNullOrWhiteSpace(message)
            ? "未设置 KITX_NODE_PATH，无法定位 kitx-node 可执行文件（或当前注册的是不可用桩）。"
            : message;
    }

    public NodeConnectionState State => NodeConnectionState.Disconnected;

    public event EventHandler<NodeConnectionStateChangedEventArgs>? StateChanged
    {
        add { }
        remove { }
    }

    public Task ConnectAsync(CancellationToken cancellationToken = default)
    {
        cancellationToken.ThrowIfCancellationRequested();
        throw CreateNotImplementedException();
    }

    public Task<NodeInvocationResult> InvokeAsync(
        NodeInvocationRequest request,
        CancellationToken cancellationToken = default
    )
    {
        ArgumentNullException.ThrowIfNull(request);
        cancellationToken.ThrowIfCancellationRequested();
        throw CreateNotImplementedException();
    }

    public Task<NodeCancelResult> CancelAsync(string requestId, CancellationToken cancellationToken = default)
    {
        if (string.IsNullOrWhiteSpace(requestId))
            throw new ArgumentException("requestId must be a non-empty string.", nameof(requestId));
        cancellationToken.ThrowIfCancellationRequested();
        throw CreateNotImplementedException();
    }

    public Task DisconnectAsync(CancellationToken cancellationToken = default) => Task.CompletedTask;

    public ValueTask DisposeAsync() => ValueTask.CompletedTask;

    private NodeTransportException CreateNotImplementedException() =>
        new(NodeErrorCodes.TransportNotImplemented, _message);
}