using System.Text.Json;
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

    // Console local API data (grants.list / audit.list / invocations.list). Null means "not loaded yet".
    public NodeGrantsResult? Grants { get; private set; }

    public NodeAuditListResult? Audit { get; private set; }

    public NodeInvocationsListResult? Invocations { get; private set; }

    public string? GrantsErrorText { get; private set; }

    public string? AuditErrorText { get; private set; }

    public string? InvocationsErrorText { get; private set; }

    // Console approvals + Agent run (PROTOCOL.md §3.7).
    public NodeApprovalsListResult? Approvals { get; private set; }

    public string? ApprovalsErrorText { get; private set; }

    public NodeApprovalResolution? LastApprovalResolution { get; private set; }

    public NodeRunAuthorizeResult? LastRunAuthorization { get; private set; }

    public NodeAgentRunStartResult? AgentRunStarted { get; private set; }

    public NodeAgentRunStatus? AgentRunStatus { get; private set; }

    public NodeAgentRunCancelResult? AgentRunCancel { get; private set; }

    public string? AgentRunErrorText { get; private set; }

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
        Grants = null;
        Audit = null;
        Invocations = null;
        GrantsErrorText = null;
        AuditErrorText = null;
        InvocationsErrorText = null;
        Approvals = null;
        ApprovalsErrorText = null;
        LastApprovalResolution = null;
        LastRunAuthorization = null;
        AgentRunStarted = null;
        AgentRunStatus = null;
        AgentRunCancel = null;
        AgentRunErrorText = null;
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

    // ------------------------------------------------------------------ Console local API queries

    public async Task<bool> RefreshGrantsAsync(CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
        {
            GrantsErrorText = "尚未连接 Node。";
            RaiseChanged();
            return false;
        }

        try
        {
            Grants = await client.GetGrantsAsync(cancellationToken).ConfigureAwait(false);
            GrantsErrorText = null;
            RaiseChanged();
            return true;
        }
        catch (Exception exception)
        {
            GrantsErrorText = DescribeError(exception);
            RaiseChanged();
            return false;
        }
    }

    public async Task<bool> RefreshAuditAsync(int limit = 50, int offset = 0, CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
        {
            AuditErrorText = "尚未连接 Node。";
            RaiseChanged();
            return false;
        }

        try
        {
            Audit = await client.GetAuditAsync(limit, offset, cancellationToken).ConfigureAwait(false);
            AuditErrorText = null;
            RaiseChanged();
            return true;
        }
        catch (Exception exception)
        {
            AuditErrorText = DescribeError(exception);
            RaiseChanged();
            return false;
        }
    }

    public async Task<bool> RefreshInvocationsAsync(NodeInvocationListQuery? query = null, CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
        {
            InvocationsErrorText = "尚未连接 Node。";
            RaiseChanged();
            return false;
        }

        try
        {
            Invocations = await client.GetInvocationsAsync(query, cancellationToken).ConfigureAwait(false);
            InvocationsErrorText = null;
            RaiseChanged();
            return true;
        }
        catch (Exception exception)
        {
            InvocationsErrorText = DescribeError(exception);
            RaiseChanged();
            return false;
        }
    }

    /// <summary>
    /// grants.revoke — the only mutating Console API. Throws NodeIpcException on a Node error frame
    /// (e.g. invalid_argument + details.reason=grant_not_found) so the page can show the error.
    /// Callers must have obtained explicit user confirmation first.
    /// </summary>
    public async Task<NodeGrantRevokeResult> RevokeGrantAsync(string grantId, CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
            throw new NodeIpcException("transport.closed", "尚未连接 Node，无法撤销 Grant。");

        var result = await client.RevokeGrantAsync(grantId, cancellationToken).ConfigureAwait(false);
        RaiseChanged();
        return result;
    }

    // ------------------------------------------------------------------ console approvals + Agent run

    public async Task<bool> RefreshApprovalsAsync(NodeApprovalsListQuery? query = null, CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
        {
            ApprovalsErrorText = "尚未连接 Node。";
            RaiseChanged();
            return false;
        }

        try
        {
            Approvals = await client.GetApprovalsAsync(query, cancellationToken).ConfigureAwait(false);
            ApprovalsErrorText = null;
            RaiseChanged();
            return true;
        }
        catch (Exception exception)
        {
            Approvals = null;
            ApprovalsErrorText = DescribeError(exception);
            RaiseChanged();
            return false;
        }
    }

    /// <summary>
    /// approvals.resolve — throws NodeIpcException for Node ErrorFrames (approval.* codes) so the
    /// Approval page can show the structured error; repeated same-decision may come back
    /// AlreadyResolved=true; a different decision is the approval.already_resolved conflict.
    /// </summary>
    public async Task<NodeApprovalResolution> ResolveApprovalAsync(
        string approvalId,
        string decision,
        string? reason = null,
        string? expectedCardDigest = null,
        CancellationToken cancellationToken = default
    )
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
            throw new NodeIpcException("transport.closed", "尚未连接 Node，无法处理审批。");

        var result = await client
            .ResolveApprovalAsync(approvalId, decision, reason, expectedCardDigest, cancellationToken)
            .ConfigureAwait(false);
        LastApprovalResolution = result;
        RaiseChanged();
        return result;
    }

    /// <summary>
    /// run.authorize — explicit run-bound narrow grant. Throws NodeIpcException for Node
    /// ErrorFrames (approval.stale / approval.not_pending / run.authorize.* ...) so the approval
    /// page can show the structured error. This does NOT resolve the approval card.
    /// </summary>
    public async Task<NodeRunAuthorizeResult> AuthorizeRunAsync(
        string runId,
        string approvalId,
        string expectedCardDigest,
        CancellationToken cancellationToken = default
    )
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
            throw new NodeIpcException("transport.closed", "尚未连接 Node，无法授权本次运行。");

        var result = await client
            .AuthorizeRunAsync(runId, approvalId, expectedCardDigest, cancellationToken)
            .ConfigureAwait(false);
        LastRunAuthorization = result;
        RaiseChanged();
        return result;
    }

    public async Task<NodeAgentRunStartResult?> StartAgentRunAsync(
        NodeAgentRunStartRequest request,
        CancellationToken cancellationToken = default
    )
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
        {
            AgentRunErrorText = "尚未连接 Node，无法启动 Agent run。";
            RaiseChanged();
            return null;
        }

        try
        {
            var started = await client.StartAgentRunAsync(request, cancellationToken).ConfigureAwait(false);
            AgentRunStarted = started;
            AgentRunStatus = null;
            AgentRunCancel = null;
            LastRunAuthorization = null;
            AgentRunErrorText = null;
            RaiseChanged();
            return started;
        }
        catch (Exception exception)
        {
            AgentRunErrorText = DescribeError(exception);
            RaiseChanged();
            return null;
        }
    }

    public async Task<bool> RefreshAgentRunStatusAsync(CancellationToken cancellationToken = default)
    {
        var client = _client;
        var runId = AgentRunStarted?.RunId;
        if (client is null || State != NodeConnectionState.Connected || string.IsNullOrEmpty(runId))
        {
            AgentRunErrorText = "尚未启动 Agent run（或尚未连接 Node）。";
            RaiseChanged();
            return false;
        }

        try
        {
            AgentRunStatus = await client.GetRunStatusAsync(runId, cancellationToken).ConfigureAwait(false);
            AgentRunErrorText = null;
            RaiseChanged();
            return true;
        }
        catch (Exception exception)
        {
            AgentRunErrorText = DescribeError(exception);
            RaiseChanged();
            return false;
        }
    }

    public async Task<NodeAgentRunCancelResult?> CancelAgentRunAsync(CancellationToken cancellationToken = default)
    {
        var client = _client;
        var runId = AgentRunStarted?.RunId;
        if (client is null || State != NodeConnectionState.Connected || string.IsNullOrEmpty(runId))
        {
            AgentRunErrorText = "尚未启动 Agent run（或尚未连接 Node）。";
            RaiseChanged();
            return null;
        }

        try
        {
            AgentRunCancel = await client.CancelAgentRunAsync(runId, cancellationToken).ConfigureAwait(false);
            AgentRunErrorText = null;
            RaiseChanged();
            return AgentRunCancel;
        }
        catch (Exception exception)
        {
            AgentRunErrorText = DescribeError(exception);
            RaiseChanged();
            return null;
        }
    }

    // ------------------------------------------------------------------ workflow (PROTOCOL §3.7)

    public async Task<NodeWorkflowValidateResult> ValidateWorkflowAsync(JsonElement definition, CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
            throw new NodeIpcException("transport.closed", "尚未连接 Node，无法校验工作流。");
        var result = await client.ValidateWorkflowAsync(definition, cancellationToken).ConfigureAwait(false);
        RaiseChanged();
        return result;
    }

    public async Task<NodeWorkflowValidateResult> ValidateWorkflowAsync(string definitionJsonText, CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
            throw new NodeIpcException("transport.closed", "尚未连接 Node，无法校验工作流。");
        var result = await client.ValidateWorkflowAsync(definitionJsonText, cancellationToken).ConfigureAwait(false);
        RaiseChanged();
        return result;
    }

    public async Task<NodeWorkflowRunStartResult> StartWorkflowRunAsync(
        NodeWorkflowRunStartRequest request,
        CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
            throw new NodeIpcException("transport.closed", "尚未连接 Node，无法启动 Workflow run。");
        var result = await client.StartWorkflowRunAsync(request, cancellationToken).ConfigureAwait(false);
        RaiseChanged();
        return result;
    }

    public async Task<NodeAgentRunStatus> GetWorkflowRunStatusAsync(string runId, CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
            throw new NodeIpcException("transport.closed", "尚未连接 Node，无法刷新 Workflow run 状态。");
        var result = await client.GetRunStatusAsync(runId, cancellationToken).ConfigureAwait(false);
        RaiseChanged();
        return result;
    }

    public async Task<NodeWorkflowTraceResult> GetWorkflowTraceAsync(
        string runId,
        long? afterSeq = null,
        int? limit = null,
        CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
            throw new NodeIpcException("transport.closed", "尚未连接 Node，无法获取 Workflow trace。");
        var result = await client.GetWorkflowTraceAsync(runId, afterSeq, limit, cancellationToken).ConfigureAwait(false);
        RaiseChanged();
        return result;
    }

    public async Task<NodeAgentRunCancelResult> CancelWorkflowRunAsync(string runId, CancellationToken cancellationToken = default)
    {
        var client = _client;
        if (client is null || State != NodeConnectionState.Connected)
            throw new NodeIpcException("transport.closed", "尚未连接 Node，无法取消 Workflow run。");
        var result = await client.CancelAgentRunAsync(runId, cancellationToken).ConfigureAwait(false);
        RaiseChanged();
        return result;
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
        Grants = null;
        Audit = null;
        Invocations = null;
        GrantsErrorText = null;
        AuditErrorText = null;
        InvocationsErrorText = null;
        Approvals = null;
        ApprovalsErrorText = null;
        LastApprovalResolution = null;
        LastRunAuthorization = null;
        AgentRunStarted = null;
        AgentRunStatus = null;
        AgentRunCancel = null;
        AgentRunErrorText = null;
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
        LastErrorText = DescribeError(exception);
        RaiseChanged();
    }

    /// <summary>Stable one-line-ish description of an exception (includes Node error code).</summary>
    public static string DescribeError(Exception exception) => exception switch
    {
        NodeIpcException ipc => "NodeIpcException [" + ipc.Code + "]: " + ipc.Message,
        OperationCanceledException => "操作已取消或超时（CancellationToken）。",
        _ => exception.GetType().Name + ": " + exception.Message,
    };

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