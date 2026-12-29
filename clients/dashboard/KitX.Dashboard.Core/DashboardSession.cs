using KitX.Console.Node;

namespace KitX.Dashboard.Core;

/// <summary>
/// Thin dashboard-facing session over the shared protocol-1 NodeIpcClient.
/// It owns a single dashboard overview refresh: capabilities, grants, recent invocations and audit totals.
/// It does not duplicate protocol framing or JSON parsing; that remains in KitX.Console.Node.
/// </summary>
public sealed class DashboardSession : IDashboardNodeSession
{
    private readonly NodeIpcClient _client;

    public DashboardSession(string nodePath, string? devTestIdentity = null, string? accountStatePath = null,
        DashboardDiscoveryOptions? discoveryOptions = null)
    {
        if (string.IsNullOrWhiteSpace(nodePath))
            throw new ArgumentException("Node executable path is required.", nameof(nodePath));

        // Only whitespace validation happens here: non-blank values are kept exactly as given
        // (paths and labels are passed through to Node untouched, not normalized with Trim).
        NodePath = nodePath;
        DevTestIdentity = string.IsNullOrWhiteSpace(devTestIdentity) ? null : devTestIdentity;
        AccountStatePath = string.IsNullOrWhiteSpace(accountStatePath) ? null : accountStatePath;
        DiscoveryOptions = discoveryOptions is { IsEmpty: false } ? discoveryOptions : null;

        var extraArguments = new List<string>();
        if (DevTestIdentity is not null)
        {
            extraArguments.Add("--identity");
            extraArguments.Add(DevTestIdentity);
        }
        if (AccountStatePath is not null)
        {
            extraArguments.Add("--account-state");
            extraArguments.Add(AccountStatePath);
        }
        if (DiscoveryOptions is not null)
            extraArguments.AddRange(DiscoveryOptions.BuildNodeArguments());
        var options = extraArguments.Count == 0
            ? NodeIpcOptions.ForKitxNode(NodePath)
            : NodeIpcOptions.ForKitxNode(NodePath, extraArguments);
        NodeArguments = options.Arguments;
        _client = new NodeIpcClient(options);
        _client.StateChanged += OnClientStateChanged;
    }

    public string NodePath { get; }

    /// <summary>Test/diagnostic hook: the exact argv tail passed to Node (never shell-joined).</summary>
    internal IReadOnlyList<string> NodeArguments { get; }

    /// <summary>Only set by an explicit developer/test CLI opt-in. Null means default u-local.</summary>
    public string? DevTestIdentity { get; }

    /// <summary>
    /// Optional account state file explicitly chosen on the Dashboard CLI. It is forwarded verbatim as
    /// Node's own --account-state flag; null keeps Node's default (no account state, no env lookup).
    /// </summary>
    public string? AccountStatePath { get; }

    /// <summary>
    /// Optional explicit discovery/listen flags chosen on the Dashboard CLI. Null keeps Node's default
    /// (no --listen/--discover: discovery.list returns available=false, unavailableReason=discovery_not_enabled).
    /// </summary>
    public DashboardDiscoveryOptions? DiscoveryOptions { get; }

    public event EventHandler<NodeConnectionStateChangedEventArgs>? StateChanged;

    public NodeConnectionState State => _client.State;
    public NodeReadyInfo? ReadyInfo => _client.ReadyInfo;
    public NodeCapabilitiesResult? Capabilities { get; private set; }
    public NodeGrantsResult? Grants { get; private set; }
    public NodeInvocationsListResult? Invocations { get; private set; }
    public NodeAuditListResult? Audit { get; private set; }
    public NodeInvokeResult? LastSystemInfo { get; private set; }

    public bool IsConnected => _client.State == NodeConnectionState.Connected && ReadyInfo is not null;

    /// <summary>Count of grants in the latest grants.list snapshot whose revokedAt is unset.</summary>
    public int ActiveGrantCount => Grants?.Grants.Count(grant => grant.RevokedAtUnixMs is null) ?? 0;

    public async Task ConnectAsync(CancellationToken cancellationToken = default)
    {
        await _client.ConnectAsync(cancellationToken);
    }

    /// <summary>Read the local read-only dashboard APIs from the connected Node.</summary>
    public async Task RefreshOverviewAsync(CancellationToken cancellationToken = default)
    {
        if (!IsConnected)
            throw new InvalidOperationException("The local Node is not connected.");

        var capabilities = await _client.GetCapabilitiesAsync(cancellationToken: cancellationToken);
        var grants = await _client.GetGrantsAsync(cancellationToken);
        var invocations = await _client.GetInvocationsAsync(new NodeInvocationListQuery(Limit: 20), cancellationToken);
        var audit = await _client.GetAuditAsync(limit: 20, offset: 0, cancellationToken);

        // Publish the snapshot only after every read succeeded.
        Capabilities = capabilities;
        Grants = grants;
        Invocations = invocations;
        Audit = audit;
    }

    /// <summary>
    /// Read-only devices.list call. Returns the Node result as-is (available=false with an
    /// unavailableReason is a normal result; available=true with devices=[] is a real empty snapshot).
    /// Protocol/transport failures throw <see cref="NodeIpcException"/> and are classified by the caller.
    /// </summary>
    public async Task<NodeDevicesListResult> ListDevicesAsync(CancellationToken cancellationToken = default)
    {
        if (!IsConnected)
            throw new InvalidOperationException("The local Node is not connected.");
        return await _client.ListDevicesAsync(cancellationToken).ConfigureAwait(false);
    }

    /// <summary>
    /// Read-only discovery.list call. Returns the Node result as-is (available=false with
    /// unavailableReason=discovery_not_enabled is a normal result; available=true with peers=[] is a
    /// real empty discovery table). Protocol/transport failures throw and are classified by the caller.
    /// </summary>
    public async Task<NodeDiscoveryListResult> ListDiscoveryAsync(CancellationToken cancellationToken = default)
    {
        if (!IsConnected)
            throw new InvalidOperationException("The local Node is not connected.");
        return await _client.ListDiscoveryAsync(cancellationToken).ConfigureAwait(false);
    }

    /// <summary>
    /// Generic capability invocation: the caller supplies the exact JSON input and the Node remains
    /// the authority for grants / approval / contract checks. Failed Node results are returned
    /// factually (for example u-local permission.denied); transport failures throw NodeIpcException.
    /// </summary>
    public async Task<NodeInvokeResult> InvokeAsync(NodeInvokeRequest request, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(request);
        if (!IsConnected)
            throw new InvalidOperationException("The local Node is not connected.");

        var result = await _client.InvokeAsync(request, cancellationToken);
        if (string.Equals(request.Capability, "kitx.system.info", StringComparison.Ordinal) && request.Major == 1)
            LastSystemInfo = result;
        return result;
    }

    /// <summary>
    /// Send the protocol cancel request for an in-flight invoke. The Node decides the outcome
    /// (cancelled / already_completed / not_found); this never claims that side effects were undone.
    /// </summary>
    public async Task<NodeCancelResult> CancelInvokeAsync(string requestId, CancellationToken cancellationToken = default)
    {
        if (!IsConnected)
            throw new InvalidOperationException("The local Node is not connected.");
        return await _client.CancelAsync(requestId, cancellationToken).ConfigureAwait(false);
    }

    /// <summary>Convenience used by queue-free callers / earlier smoke tests.</summary>
    public async Task<NodeInvokeResult> InvokeSystemInfoAsync(bool includeProcess = false, CancellationToken cancellationToken = default)
    {
        var result = await InvokeAsync(NodeIpcRequestFactory.SystemInfo(includeProcess), cancellationToken);
        LastSystemInfo = result;
        return result;
    }

    public async ValueTask DisposeAsync()
    {
        _client.StateChanged -= OnClientStateChanged;
        await _client.DisposeAsync();
    }

    private void OnClientStateChanged(object? sender, NodeConnectionStateChangedEventArgs args)
    {
        StateChanged?.Invoke(this, args);
    }
}

/// <summary>Factory kept in the dashboard layer to avoid reaching into protocol serialization details.</summary>
internal static class NodeIpcRequestFactory
{
    public static NodeInvokeRequest SystemInfo(bool includeProcess) => NodeInvokeRequest.ForSystemInfo(includeProcess);
}
