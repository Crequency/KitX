using System.Text.Json;
using System.Globalization;
using KitX.Console.Node;

namespace KitX.Dashboard.Core;

/// <summary>Immutable UI-facing snapshot of the controller. No live session references leak out.</summary>
public sealed record DashboardStateSnapshot
{
    public NodeConnectionState State { get; init; }
    public bool IsConnected { get; init; }
    public bool HasSession { get; init; }
    public bool IsConnecting { get; init; }
    public bool IsRefreshing { get; init; }
    public bool IsInvoking { get; init; }
    public bool IsBusy => IsConnecting || IsRefreshing || IsInvoking;

    public NodeReadyInfo? ReadyInfo { get; init; }
    public NodeCapabilitiesResult? Capabilities { get; init; }
    public NodeGrantsResult? Grants { get; init; }
    public NodeInvocationsListResult? Invocations { get; init; }
    public NodeAuditListResult? Audit { get; init; }
    /// <summary>
    /// Latest devices.list state of this connection. Null when disconnected or when no read has
    /// completed yet. Available with zero devices, Unavailable (for example no Account state
    /// configured) and Error (call failed) are three distinct states; see <see cref="DashboardDevicesSnapshot"/>.
    /// </summary>
    public DashboardDevicesSnapshot? Devices { get; init; }
    /// <summary>
    /// Latest discovery.list state of this connection. Null when disconnected or when no read has
    /// completed yet. Available with zero peers, Unavailable (discovery_not_enabled) and Error
    /// are three distinct states; see <see cref="DashboardDiscoverySnapshot"/>. Peers are signed
    /// announces only: not account devices, not verified, not paired and never an online presence.
    /// </summary>
    public DashboardDiscoverySnapshot? Discovery { get; init; }
    public NodeInvokeResult? LastInvoke { get; init; }
    public string? LastInvokeCapability { get; init; }
    /// <summary>Id of the latest invocation that was accepted and sent to the Node (0 = none yet).</summary>
    public long InvokeAttempt { get; init; }
    /// <summary>Id of the attempt that produced <see cref="LastInvoke"/>; equal to InvokeAttempt while a result is visible.</summary>
    public long LastInvokeAttempt { get; init; }
    public int ActiveGrantCount { get; init; }

    public string? ConnectionMessage { get; init; }
    public string? OperationMessage { get; init; }
    public string? DevTestIdentity { get; init; }
    public long Generation { get; init; }
}

/// <summary>
/// UI-independent Dashboard state machine. It owns the connection generation, cancellation scope,
/// busy flags and stale-result fencing; the window only renders snapshots and calls these methods.
/// </summary>
public sealed class DashboardController : IAsyncDisposable
{
    private readonly object _gate = new();
    private readonly Func<string, string?, IDashboardNodeSession> _sessionFactory;

    private long _generation;
    private IDashboardNodeSession? _session;
    private CancellationTokenSource? _scope;
    private bool _connecting;
    private bool _refreshing;
    private bool _invoking;
    private bool _closed;
    private bool _faultHandled;
    private string? _connectionMessage;
    private string? _operationMessage;
    private string? _lastInvokeCapability;
    private NodeInvokeResult? _lastInvoke;
    private long _invokeAttempt;
    private long _lastInvokeAttempt;
    private string? _inFlightInvokeRequestId;
    private DashboardDevicesSnapshot? _devices;
    private DashboardDiscoverySnapshot? _discovery;
    private NodeConnectionState _state = NodeConnectionState.Disconnected;

    /// <summary>Test hook: number of cancellation scopes created (each must also be disposed).</summary>
    internal int CreatedScopeCount { get; private set; }

    /// <summary>Test hook: number of cancellation scopes disposed so far.</summary>
    internal int DisposedScopeCount { get; private set; }

    public DashboardController()
        : this((nodePath, devTestIdentity) => new DashboardSession(nodePath, devTestIdentity))
    {
    }

    public DashboardController(Func<string, string?, IDashboardNodeSession> sessionFactory)
    {
        _sessionFactory = sessionFactory ?? throw new ArgumentNullException(nameof(sessionFactory));
    }

    /// <summary>Raised on every snapshot-affecting state change. May be raised from a worker thread.</summary>
    public event EventHandler? Changed;

    internal bool HasActiveScope
    {
        get { lock (_gate) return _scope is not null; }
    }

    public DashboardStateSnapshot GetSnapshot()
    {
        lock (_gate)
        {
            var session = _session;
            var connected = !_closed && !_connecting && session is { IsConnected: true };
            return new DashboardStateSnapshot
            {
                State = _state,
                IsConnected = connected,
                HasSession = session is not null,
                IsConnecting = _connecting,
                IsRefreshing = _refreshing,
                IsInvoking = _invoking,
                ReadyInfo = connected ? session!.ReadyInfo : null,
                Capabilities = connected ? session!.Capabilities : null,
                Grants = connected ? session!.Grants : null,
                Invocations = connected ? session!.Invocations : null,
                Audit = connected ? session!.Audit : null,
                Devices = connected ? _devices : null,
                Discovery = connected ? _discovery : null,
                LastInvoke = _lastInvoke,
                LastInvokeCapability = _lastInvokeCapability,
                InvokeAttempt = _invokeAttempt,
                LastInvokeAttempt = _lastInvokeAttempt,
                ActiveGrantCount = connected ? session!.ActiveGrantCount : 0,
                ConnectionMessage = _connectionMessage,
                OperationMessage = _operationMessage,
                DevTestIdentity = session?.DevTestIdentity,
                Generation = _generation,
            };
        }
    }

    /// <summary>
    /// Start a fresh connection generation. A previous connection (and any in-flight connect,
    /// refresh or invoke) is cancelled and its late results are fenced by the new generation.
    /// Connect may supersede an active operation; refresh/invoke require an idle controller.
    /// </summary>
    public async Task<bool> ConnectAsync(string nodePath, string? devTestIdentity = null)
    {
        if (_closed)
            return false;

        // Validate whitespace only; keep a non-blank path verbatim (no Trim normalization).
        nodePath ??= string.Empty;
        if (string.IsNullOrWhiteSpace(nodePath))
        {
            lock (_gate)
                _connectionMessage = "请先填写 kitx-node(.exe) 的路径。";
            NotifyChanged();
            return false;
        }

        long generation;
        CancellationToken scopeToken;
        IDashboardNodeSession? oldSession;
        string? oldCancelRequestId;
        lock (_gate)
        {
            if (_closed)
                return false;

            generation = ++_generation;
            CancelAndDisposeScopeLocked();
            _scope = new CancellationTokenSource();
            CreatedScopeCount++;
            scopeToken = _scope.Token;

            oldSession = _session;
            oldCancelRequestId = _inFlightInvokeRequestId;
            _session = null;
            _connecting = true;
            _refreshing = false;
            _invoking = false;
            _faultHandled = false;
            _state = NodeConnectionState.Connecting;
            _connectionMessage = null;
            _operationMessage = null;
            _inFlightInvokeRequestId = null;
            _devices = null;
            _discovery = null;
            ClearLastInvokeLocked();
        }

        NotifyChanged();

        if (oldSession is not null)
        {
            oldSession.StateChanged -= OnSessionStateChanged;
            if (oldCancelRequestId is not null)
                await TryCancelInvokeAsync(oldSession, oldCancelRequestId).ConfigureAwait(false);
            await QuietDisposeAsync(oldSession).ConfigureAwait(false);
        }

        if (!IsCurrentGeneration(generation))
            return false;

        IDashboardNodeSession session;
        try
        {
            session = _sessionFactory(nodePath, devTestIdentity);
        }
        catch (Exception exception)
        {
            lock (_gate)
            {
                if (generation == _generation)
                {
                    _connecting = false;
                    _state = NodeConnectionState.Disconnected;
                    _connectionMessage = "连接失败：" + DescribeException(exception);
                    CancelAndDisposeScopeLocked();
                }
            }
            NotifyChanged();
            return false;
        }

        session.StateChanged += OnSessionStateChanged;
        var attached = false;
        lock (_gate)
        {
            if (generation == _generation && !_closed)
            {
                _session = session;
                attached = true;
            }
        }
        if (!attached)
        {
            session.StateChanged -= OnSessionStateChanged;
            await QuietDisposeAsync(session).ConfigureAwait(false);
            return false;
        }

        var success = false;
        var failed = false;
        try
        {
            await session.ConnectAsync(scopeToken).ConfigureAwait(false);
            await session.RefreshOverviewAsync(scopeToken).ConfigureAwait(false);
            var devices = await ReadDevicesAsync(session, scopeToken).ConfigureAwait(false);
            var discovery = await ReadDiscoveryAsync(session, scopeToken).ConfigureAwait(false);

            lock (_gate)
            {
                if (generation == _generation && ReferenceEquals(_session, session))
                {
                    if (session.IsConnected)
                    {
                        _connecting = false;
                        _state = NodeConnectionState.Connected;
                        _connectionMessage = null;
                        _operationMessage = null;
                        _devices = devices;
                        _discovery = discovery;
                        success = true;
                    }
                    else
                    {
                        _connecting = false;
                        _session = null;
                        _state = NodeConnectionState.Disconnected;
                        _connectionMessage ??= "Node 连接已断开（进程退出或 transport 关闭）。";
                        CancelAndDisposeScopeLocked();
                        failed = true;
                    }
                }
            }
        }
        catch (Exception exception)
        {
            lock (_gate)
            {
                if (generation == _generation && ReferenceEquals(_session, session))
                {
                    _connecting = false;
                    _session = null;
                    _state = NodeConnectionState.Disconnected;
                    if (exception is OperationCanceledException)
                        _connectionMessage ??= "连接已取消。";
                    else
                        _connectionMessage = "连接失败：" + DescribeException(exception);
                    CancelAndDisposeScopeLocked();
                    failed = true;
                }
            }
        }

        if (success)
        {
            NotifyChanged();
            return true;
        }

        if (failed)
        {
            session.StateChanged -= OnSessionStateChanged;
            await QuietDisposeAsync(session).ConfigureAwait(false);
            NotifyChanged();
        }
        return false;
    }

    /// <summary>
    /// Disconnect is always allowed, including while a connect/refresh/invoke is in flight.
    /// It increments the generation, cancels the scope, detaches events and disposes the session.
    /// </summary>
    public async Task DisconnectAsync()
    {
        IDashboardNodeSession? session;
        string? cancelRequestId;
        var generation = 0L;
        lock (_gate)
        {
            generation = ++_generation;
            CancelAndDisposeScopeLocked();
            session = _session;
            cancelRequestId = _inFlightInvokeRequestId;
            _session = null;
            _connecting = false;
            _refreshing = false;
            _invoking = false;
            _faultHandled = false;
            _state = NodeConnectionState.Disconnected;
            _connectionMessage = null;
            _operationMessage = null;
            _inFlightInvokeRequestId = null;
            _devices = null;
            _discovery = null;
            ClearLastInvokeLocked();
        }

        NotifyChanged();

        if (session is not null)
        {
            session.StateChanged -= OnSessionStateChanged;
            if (cancelRequestId is not null)
                await TryCancelInvokeAsync(session, cancelRequestId).ConfigureAwait(false);
            try
            {
                await session.DisposeAsync().ConfigureAwait(false);
            }
            catch (Exception exception)
            {
                lock (_gate)
                {
                    if (generation == _generation)
                        _connectionMessage = "断开时出错：" + DescribeException(exception);
                }
                NotifyChanged();
            }
        }
    }

    /// <summary>
    /// Refresh is single-flight and refused while another operation is running. The result is
    /// published only if this exact connection generation is still current.
    /// </summary>
    public async Task<bool> RefreshAsync()
    {
        IDashboardNodeSession session;
        long generation;
        CancellationToken token;

        lock (_gate)
        {
            if (_closed)
                return false;
            if (_connecting || _refreshing || _invoking)
            {
                _operationMessage = "有操作正在进行，请稍候再试。";
                goto Rejected;
            }
            if (_session is not { IsConnected: true } current || _scope is null)
            {
                _operationMessage = "请先连接 Node。";
                goto Rejected;
            }

            session = current;
            generation = _generation;
            token = _scope.Token;
            _refreshing = true;
            _operationMessage = null;
        }

        NotifyChanged();
        try
        {
            await session.RefreshOverviewAsync(token).ConfigureAwait(false);
            var devices = await ReadDevicesAsync(session, token).ConfigureAwait(false);
            var discovery = await ReadDiscoveryAsync(session, token).ConfigureAwait(false);
            var completed = false;
            lock (_gate)
            {
                if (generation == _generation && ReferenceEquals(_session, session))
                {
                    _devices = devices;
                    _discovery = discovery;
                    _refreshing = false;
                    _connectionMessage = null;
                    _operationMessage = null;
                    completed = true;
                }
            }
            if (completed)
                NotifyChanged();
            return completed;
        }
        catch (Exception exception)
        {
            var changed = false;
            IDashboardNodeSession? released = null;
            lock (_gate)
            {
                if (generation == _generation && ReferenceEquals(_session, session))
                {
                    if (IsTransportFailure(exception))
                    {
                        changed = MarkSessionLostLocked(generation, session, "Node 连接已断开：" + DescribeException(exception), out released);
                    }
                    else
                    {
                        _refreshing = false;
                        _operationMessage = "刷新失败：" + DescribeException(exception);
                        changed = true;
                    }
                }
            }
            if (changed)
                NotifyChanged();
            if (released is not null)
                await ReleaseSessionAsync(released).ConfigureAwait(false);
            return false;
        }

    Rejected:
        NotifyChanged();
        return false;
    }

    /// <summary>
    /// Generic capability invocation. The controller enforces availability / approval gates,
    /// keeps invoke single-flight, and fences the result by connection generation and cancellation.
    /// A Node business failure (for example permission.denied) is stored as LastInvoke and returned
    /// factually; it is NOT treated as a transport disconnect.
    /// </summary>
    public async Task<bool> InvokeAsync(string capability, int major, JsonElement input)
    {
        IDashboardNodeSession session;
        long generation;
        CancellationToken token;
        string capabilityTitle = capability + "@" + major;
        long attempt = 0;
        var requestId = string.Empty;

        lock (_gate)
        {
            if (_closed)
                return false;
            if (_connecting || _refreshing || _invoking)
            {
                _operationMessage = "有操作正在进行，请稍候再试。";
                // The rejected call must not leave an older result looking like its outcome.
                // If an invoke is actually in flight, its own attempt (capability + result) stays.
                if (!_invoking)
                    ClearLastInvokeLocked();
                goto Rejected;
            }
            if (_session is not { IsConnected: true } current || _scope is null)
            {
                _operationMessage = "请先连接 Node。";
                ClearLastInvokeLocked();
                goto Rejected;
            }

            var declared = current.Capabilities?.Capabilities.FirstOrDefault(
                item => string.Equals(item.Capability, capability, StringComparison.Ordinal) && item.Major == major);
            if (declared is null)
            {
                _operationMessage = "能力不在当前能力目录中：" + capabilityTitle;
                ClearLastInvokeLocked();
                goto Rejected;
            }
            if (!declared.Available)
            {
                _operationMessage = "该能力当前不可用：" + (string.IsNullOrWhiteSpace(declared.UnavailableReason)
                    ? "available=false"
                    : declared.UnavailableReason);
                ClearLastInvokeLocked();
                goto Rejected;
            }
            if (RequiresApproval(declared))
            {
                _operationMessage = "该能力声明 approval=required；Dashboard 不提供审批/授权流程，请到 Console 中处理。";
                ClearLastInvokeLocked();
                goto Rejected;
            }

            session = current;
            generation = _generation;
            token = _scope.Token;
            attempt = ++_invokeAttempt;
            requestId = "dashboard-invoke-" + attempt.ToString(CultureInfo.InvariantCulture);
            _invoking = true;
            _operationMessage = null;
            _lastInvoke = null;
            _lastInvokeAttempt = attempt;
            _lastInvokeCapability = capabilityTitle;
            _inFlightInvokeRequestId = requestId;
        }

        NotifyChanged();
        var completed = false;
        try
        {
            NodeInvokeResult result;
            try
            {
                result = await session.InvokeAsync(new NodeInvokeRequest(capability, major, input, requestId), token)
                    .ConfigureAwait(false);
            }
            catch (Exception exception)
            {
                var changed = false;
                IDashboardNodeSession? released = null;
                lock (_gate)
                {
                    if (generation == _generation && ReferenceEquals(_session, session))
                    {
                        if (IsTransportFailure(exception))
                            changed = MarkSessionLostLocked(generation, session, "Node 连接已断开：" + DescribeException(exception), out released);
                        else
                        {
                            _invoking = false;
                            _inFlightInvokeRequestId = null;
                            _operationMessage = "调用失败：" + DescribeException(exception);
                            changed = true;
                        }
                    }
                }
                if (changed)
                    NotifyChanged();
                if (released is not null)
                    await ReleaseSessionAsync(released).ConfigureAwait(false);
                return false;
            }

            lock (_gate)
            {
                if (generation != _generation || !ReferenceEquals(_session, session))
                    return false;
                // Only the accepted attempt identified by this request id may publish a result.
                if (!_invoking || _lastInvokeAttempt != attempt || !string.Equals(_inFlightInvokeRequestId, requestId, StringComparison.Ordinal))
                    return false;
                _lastInvoke = result;
                _inFlightInvokeRequestId = null;
            }
            NotifyChanged();

            try
            {
                await session.RefreshOverviewAsync(token).ConfigureAwait(false);
                var devices = await ReadDevicesAsync(session, token).ConfigureAwait(false);
                var discovery = await ReadDiscoveryAsync(session, token).ConfigureAwait(false);
                lock (_gate)
                {
                    if (generation == _generation && ReferenceEquals(_session, session))
                    {
                        _devices = devices;
                        _discovery = discovery;
                        _invoking = false;
                        _connectionMessage = null;
                        _operationMessage = null;
                        completed = true;
                    }
                }
            }
            catch (Exception exception)
            {
                IDashboardNodeSession? released = null;
                lock (_gate)
                {
                    if (generation == _generation && ReferenceEquals(_session, session))
                    {
                        if (IsTransportFailure(exception))
                        {
                            if (MarkSessionLostLocked(generation, session, "Node 连接已断开：" + DescribeException(exception), out released))
                                completed = true;
                        }
                        else
                        {
                            _invoking = false;
                            _operationMessage = "调用后刷新失败：" + DescribeException(exception);
                            completed = true;
                        }
                    }
                }
                if (released is not null)
                    await ReleaseSessionAsync(released).ConfigureAwait(false);
            }

            if (completed)
                NotifyChanged();
            return generation == _generation && ReferenceEquals(_session, session);
        }
        catch (OperationCanceledException)
        {
            return false;
        }

    Rejected:
        NotifyChanged();
        return false;
    }

    public async ValueTask DisposeAsync()
    {
        lock (_gate)
            _closed = true;
        await DisconnectAsync().ConfigureAwait(false);
    }

    private void OnSessionStateChanged(object? sender, NodeConnectionStateChangedEventArgs args)
    {
        if (args.State != NodeConnectionState.Faulted || sender is not IDashboardNodeSession session)
            return;

        var changed = false;
        IDashboardNodeSession? released = null;
        lock (_gate)
        {
            if (!ReferenceEquals(_session, session))
                return;

            if (_connecting)
            {
                // Let ConnectAsync classify the awaiting exception, but cancel its token now.
                _scope?.Cancel();
                _connectionMessage ??= "Node 连接已断开（进程退出或 transport 关闭）。";
                changed = true;
            }
            else
            {
                changed = MarkSessionLostLocked(_generation, session, null, out released);
            }
        }
        if (changed)
            NotifyChanged();
        // Release a faulted session immediately instead of keeping it until the next operation.
        if (released is not null)
            _ = ReleaseSessionAsync(released);
    }

    private bool MarkSessionLostLocked(long generation, IDashboardNodeSession session, string? message,
        out IDashboardNodeSession? released)
    {
        released = null;
        if (generation != _generation || !ReferenceEquals(_session, session) || _faultHandled)
            return false;

        _faultHandled = true;
        _generation++;
        CancelAndDisposeScopeLocked();
        _connecting = false;
        _refreshing = false;
        _invoking = false;
        _state = NodeConnectionState.Faulted;
        _connectionMessage = message ?? "Node 连接已断开（进程退出或 transport 关闭）。";
        _operationMessage = null;
        _inFlightInvokeRequestId = null;
        _devices = null;
        _discovery = null;
        ClearLastInvokeLocked();
        _session = null;
        released = session;
        return true;
    }

    private void CancelAndDisposeScopeLocked()
    {
        var scope = _scope;
        if (scope is null)
            return;
        _scope = null;
        try
        {
            scope.Cancel();
        }
        finally
        {
            scope.Dispose();
            DisposedScopeCount++;
        }
    }

    private void ClearLastInvokeLocked()
    {
        _lastInvoke = null;
        _lastInvokeCapability = null;
        _lastInvokeAttempt = 0;
    }

    private bool IsCurrentGeneration(long generation)
    {
        lock (_gate)
            return !_closed && generation == _generation;
    }

    private async Task ReleaseSessionAsync(IDashboardNodeSession session)
    {
        session.StateChanged -= OnSessionStateChanged;
        await QuietDisposeAsync(session).ConfigureAwait(false);
    }

    /// <summary>
    /// Read devices.list and normalize the result for the snapshot. available=false and an empty
    /// available=true list stay distinct. A non-transport Node error (for example protocol.error)
    /// becomes an explicit Devices error state instead of an empty list; transport failures still
    /// propagate so the caller applies the existing disconnect semantics.
    /// </summary>
    internal static async Task<DashboardDevicesSnapshot> ReadDevicesAsync(IDashboardNodeSession session, CancellationToken token)
    {
        try
        {
            var result = await session.ListDevicesAsync(token).ConfigureAwait(false);
            return DashboardDevicesSnapshot.FromResult(result);
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested)
        {
            // Cancellation of the connection scope is lifecycle control, not a snapshot error.
            throw;
        }
        catch (NodeIpcException exception) when (IsTransportFailure(exception))
        {
            throw;
        }
        catch (NodeIpcException exception)
        {
            return DashboardDevicesSnapshot.FromError(exception.Code, exception.Message);
        }
        catch (Exception exception)
        {
            // Any other unexpected, non-transport failure stays inside this snapshot: it becomes
            // an explicit Devices error and must not fail the whole connect/refresh/invoke or drop
            // a discovery snapshot read in the same refresh.
            return DashboardDevicesSnapshot.FromError("unexpected_error", DescribeException(exception));
        }
    }

    /// <summary>
    /// Read discovery.list and normalize the result for the snapshot. available=false and an empty
    /// available=true table stay distinct. A non-transport Node error (for example protocol.error)
    /// becomes an explicit Discovery error state instead of an empty table; transport failures still
    /// propagate so the caller applies the existing disconnect semantics.
    /// </summary>
    internal static async Task<DashboardDiscoverySnapshot> ReadDiscoveryAsync(IDashboardNodeSession session, CancellationToken token)
    {
        try
        {
            var result = await session.ListDiscoveryAsync(token).ConfigureAwait(false);
            return DashboardDiscoverySnapshot.FromResult(result);
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested)
        {
            throw;
        }
        catch (NodeIpcException exception) when (IsTransportFailure(exception))
        {
            throw;
        }
        catch (NodeIpcException exception)
        {
            return DashboardDiscoverySnapshot.FromError(exception.Code, exception.Message);
        }
        catch (Exception exception)
        {
            // Same isolation as devices: an unexpected non-transport failure is this snapshot's
            // Error state, never a connection failure and never an empty table.
            return DashboardDiscoverySnapshot.FromError("unexpected_error", DescribeException(exception));
        }
    }

    /// <summary>
    /// Ask the old Node to cancel an in-flight invoke by its correlation id before the session
    /// is disposed. Best effort only: a slow/unresponsive Node is timed out and the caller still
    /// disposes the session (which shuts its Node process down).
    /// </summary>
    private static async Task TryCancelInvokeAsync(IDashboardNodeSession session, string requestId)
    {
        try
        {
            using var timeout = new CancellationTokenSource(TimeSpan.FromMilliseconds(750));
            await session.CancelInvokeAsync(requestId, timeout.Token).ConfigureAwait(false);
        }
        catch
        {
            // Best effort; lifecycle teardown always continues after this call.
        }
    }

    private static async Task QuietDisposeAsync(IDashboardNodeSession session)
    {
        try { await session.DisposeAsync().ConfigureAwait(false); }
        catch { /* cleanup path: the state has already been fenced/cleared */ }
    }

    private void NotifyChanged() => Changed?.Invoke(this, EventArgs.Empty);

    public static bool RequiresApproval(NodeCapabilityInfo capability) =>
        string.Equals(capability.Approval?.Trim(), "required", StringComparison.OrdinalIgnoreCase);

    public static bool IsTransportFailure(Exception exception) =>
        exception is NodeIpcException ipc && ipc.Code.StartsWith("transport.", StringComparison.Ordinal);

    public static string DescribeException(Exception exception) =>
        exception is NodeIpcException ipc
            ? ipc.Code + ": " + ipc.Message
            : exception.GetType().Name + ": " + exception.Message;
}
