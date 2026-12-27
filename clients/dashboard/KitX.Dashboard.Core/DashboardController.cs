using System.Text.Json;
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
    public NodeInvokeResult? LastInvoke { get; init; }
    public string? LastInvokeCapability { get; init; }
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

    public DashboardStateSnapshot GetSnapshot()
    {
        lock (_gate)
        {
            var session = _session;
            var connected = !_closed && !_connecting && session is { IsConnected: true };
            return new DashboardStateSnapshot
            {
                State = session?.State ?? NodeConnectionState.Disconnected,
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
                LastInvoke = _lastInvoke,
                LastInvokeCapability = _lastInvokeCapability,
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

        nodePath = nodePath?.Trim() ?? string.Empty;
        if (nodePath.Length == 0)
        {
            lock (_gate)
                _connectionMessage = "请先填写 kitx-node(.exe) 的路径。";
            NotifyChanged();
            return false;
        }

        long generation;
        CancellationToken scopeToken;
        IDashboardNodeSession? oldSession;
        lock (_gate)
        {
            if (_closed)
                return false;

            generation = ++_generation;
            _scope?.Cancel();
            _scope = new CancellationTokenSource();
            scopeToken = _scope.Token;

            oldSession = _session;
            _session = null;
            _connecting = true;
            _refreshing = false;
            _invoking = false;
            _faultHandled = false;
            _connectionMessage = null;
            _operationMessage = null;
            _lastInvoke = null;
            _lastInvokeCapability = null;
        }

        NotifyChanged();

        if (oldSession is not null)
        {
            oldSession.StateChanged -= OnSessionStateChanged;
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
                    _connectionMessage = "连接失败：" + DescribeException(exception);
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

            lock (_gate)
            {
                if (generation == _generation && ReferenceEquals(_session, session))
                {
                    if (session.IsConnected)
                    {
                        _connecting = false;
                        _connectionMessage = null;
                        _operationMessage = null;
                        success = true;
                    }
                    else
                    {
                        _connecting = false;
                        _session = null;
                        _connectionMessage ??= "Node 连接已断开（进程退出或 transport 关闭）。";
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
                    if (exception is OperationCanceledException)
                        _connectionMessage ??= "连接已取消。";
                    else
                        _connectionMessage = "连接失败：" + DescribeException(exception);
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
        var generation = 0L;
        lock (_gate)
        {
            generation = ++_generation;
            _scope?.Cancel();
            _scope = null;
            session = _session;
            _session = null;
            _connecting = false;
            _refreshing = false;
            _invoking = false;
            _faultHandled = false;
            _connectionMessage = null;
            _operationMessage = null;
            _lastInvoke = null;
            _lastInvokeCapability = null;
        }

        NotifyChanged();

        if (session is not null)
        {
            session.StateChanged -= OnSessionStateChanged;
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
            var completed = false;
            lock (_gate)
            {
                if (generation == _generation && ReferenceEquals(_session, session))
                {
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
            lock (_gate)
            {
                if (generation == _generation && ReferenceEquals(_session, session))
                {
                    if (IsTransportFailure(exception))
                    {
                        changed = MarkSessionLostLocked(generation, session, "Node 连接已断开：" + DescribeException(exception));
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

            var declared = current.Capabilities?.Capabilities.FirstOrDefault(
                item => string.Equals(item.Capability, capability, StringComparison.Ordinal) && item.Major == major);
            if (declared is null)
            {
                _operationMessage = "能力不在当前能力目录中：" + capabilityTitle;
                goto Rejected;
            }
            if (!declared.Available)
            {
                _operationMessage = "该能力当前不可用：" + (string.IsNullOrWhiteSpace(declared.UnavailableReason)
                    ? "available=false"
                    : declared.UnavailableReason);
                goto Rejected;
            }
            if (RequiresApproval(declared))
            {
                _operationMessage = "该能力声明 approval=required；Dashboard 不提供审批/授权流程，请到 Console 中处理。";
                goto Rejected;
            }

            session = current;
            generation = _generation;
            token = _scope.Token;
            _invoking = true;
            _operationMessage = null;
            _lastInvoke = null;
            _lastInvokeCapability = capabilityTitle;
        }

        NotifyChanged();
        var completed = false;
        try
        {
            NodeInvokeResult result;
            try
            {
                result = await session.InvokeAsync(new NodeInvokeRequest(capability, major, input), token)
                    .ConfigureAwait(false);
            }
            catch (Exception exception)
            {
                var changed = false;
                lock (_gate)
                {
                    if (generation == _generation && ReferenceEquals(_session, session))
                    {
                        if (IsTransportFailure(exception))
                            changed = MarkSessionLostLocked(generation, session, "Node 连接已断开：" + DescribeException(exception));
                        else
                        {
                            _invoking = false;
                            _operationMessage = "调用失败：" + DescribeException(exception);
                            changed = true;
                        }
                    }
                }
                if (changed)
                    NotifyChanged();
                return false;
            }

            lock (_gate)
            {
                if (generation != _generation || !ReferenceEquals(_session, session))
                    return false;
                _lastInvoke = result;
            }
            NotifyChanged();

            try
            {
                await session.RefreshOverviewAsync(token).ConfigureAwait(false);
                lock (_gate)
                {
                    if (generation == _generation && ReferenceEquals(_session, session))
                    {
                        _invoking = false;
                        _connectionMessage = null;
                        _operationMessage = null;
                        completed = true;
                    }
                }
            }
            catch (Exception exception)
            {
                lock (_gate)
                {
                    if (generation == _generation && ReferenceEquals(_session, session))
                    {
                        if (IsTransportFailure(exception))
                        {
                            if (MarkSessionLostLocked(generation, session, "Node 连接已断开：" + DescribeException(exception)))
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
                changed = MarkSessionLostLocked(_generation, session, null);
            }
        }
        if (changed)
            NotifyChanged();
    }

    private bool MarkSessionLostLocked(long generation, IDashboardNodeSession session, string? message)
    {
        if (generation != _generation || !ReferenceEquals(_session, session) || _faultHandled)
            return false;

        _faultHandled = true;
        _generation++;
        _scope?.Cancel();
        _connecting = false;
        _refreshing = false;
        _invoking = false;
        _connectionMessage = message ?? "Node 连接已断开（进程退出或 transport 关闭）。";
        _operationMessage = null;
        return true;
    }

    private bool IsCurrentGeneration(long generation)
    {
        lock (_gate)
            return !_closed && generation == _generation;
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
