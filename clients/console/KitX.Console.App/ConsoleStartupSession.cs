using KitX.Console.Node;

namespace KitX.Console.App;

/// <summary>
/// UI-agnostic orchestration over NodeIpcClient used by both the window and --probe:
/// connect -> ready -> ping -> capabilities -> invoke kitx.system.info@1 -> disconnect.
/// It never talks to a Node except through the protocol-1 stdio adapter.
/// </summary>
public sealed class ConsoleStartupSession : IAsyncDisposable
{
    private NodeIpcClient? _client;

    public NodeConnectionState State => _client?.State ?? NodeConnectionState.Disconnected;

    public NodeReadyInfo? ReadyInfo { get; private set; }

    public NodePingResult? Ping { get; private set; }

    public NodeCapabilitiesResult? Capabilities { get; private set; }

    public NodeInvokeResult? LastInvoke { get; private set; }

    /// <summary>Last transport/protocol exception text (not a contract error returned by invoke).</summary>
    public string? LastErrorText { get; private set; }

    public NodeIpcException? LastException { get; private set; }

    public bool HasClient => _client is not null;

    /// <summary>Raised from whatever thread caused the change; the window posts it to the UI thread.</summary>
    public event Action? Changed;

    public async Task<bool> ConnectAsync(NodeIpcOptions options, CancellationToken cancellationToken = default)
    {
        await DisposeClientAsync().ConfigureAwait(false);

        ReadyInfo = null;
        Ping = null;
        Capabilities = null;
        LastInvoke = null;
        ClearError();
        RaiseChanged();

        var client = new NodeIpcClient(options);
        client.StateChanged += OnClientStateChanged;
        _client = client;
        RaiseChanged();

        try
        {
            await client.ConnectAsync(cancellationToken).ConfigureAwait(false);
            ReadyInfo = client.ReadyInfo;
            RaiseChanged();
        }
        catch (Exception exception)
        {
            RecordError(exception);
            return false;
        }

        await RefreshAsync(cancellationToken).ConfigureAwait(false);
        return State == NodeConnectionState.Connected;
    }

    public async Task<bool> RefreshAsync(CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
            return false;

        try
        {
            Ping = await client.PingAsync(cancellationToken).ConfigureAwait(false);
            Capabilities = await client.GetCapabilitiesAsync(false, cancellationToken).ConfigureAwait(false);
            ClearError();
            RaiseChanged();
            return true;
        }
        catch (Exception exception)
        {
            RecordError(exception);
            return false;
        }
    }

    public async Task<NodeInvokeResult?> InvokeSystemInfoAsync(CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
        {
            LastErrorText = "尚未连接 Node，无法调用 kitx.system.info@1。";
            RaiseChanged();
            return null;
        }

        try
        {
            var result = await client
                .InvokeAsync(NodeInvokeRequest.ForSystemInfo(includeProcess: true), cancellationToken)
                .ConfigureAwait(false);
            LastInvoke = result;
            ClearError();
            RaiseChanged();
            return result;
        }
        catch (Exception exception)
        {
            RecordError(exception);
            return null;
        }
    }

    public async Task DisconnectAsync(CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null)
            return;

        try
        {
            await client.DisconnectAsync(cancellationToken).ConfigureAwait(false);
        }
        catch (Exception exception)
        {
            RecordError(exception);
        }

        ReadyInfo = null;
        Ping = null;
        Capabilities = null;
        LastInvoke = null;
        ClearErrorAfterDisconnect();
        RaiseChanged();
    }

    public async ValueTask DisposeAsync()
    {
        await DisposeClientAsync().ConfigureAwait(false);
    }

    private async Task DisposeClientAsync()
    {
        var client = _client;
        _client = null;
        if (client is null)
            return;

        client.StateChanged -= OnClientStateChanged;
        try
        {
            await client.DisposeAsync().ConfigureAwait(false);
        }
        catch
        {
            // best effort during window close / reconnect
        }
    }

    private void OnClientStateChanged(object? sender, NodeConnectionStateChangedEventArgs e) => RaiseChanged();

    private void RecordError(Exception exception)
    {
        LastException = exception as NodeIpcException;
        LastErrorText = exception switch
        {
            NodeIpcException ipc => "NodeIpcException [" + ipc.Code + "]: " + ipc.Message,
            OperationCanceledException => "操作已取消或超时（CancellationToken）。",
            _ => exception.GetType().Name + ": " + exception.Message,
        };
        RaiseChanged();
    }

    private void ClearError()
    {
        LastErrorText = null;
        LastException = null;
    }

    private void ClearErrorAfterDisconnect()
    {
        // Disconnect can surface a shutdown transport message; state is Disconnected anyway.
        LastErrorText = null;
        LastException = null;
    }

    private void RaiseChanged() => Changed?.Invoke();
}
