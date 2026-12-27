using KitX.Console.Node;

namespace KitX.Dashboard.Core;

/// <summary>
/// Thin dashboard-facing session over the shared protocol-1 NodeIpcClient.
/// It owns a single dashboard overview refresh: capabilities, grants, recent invocations and audit totals.
/// It does not duplicate protocol framing or JSON parsing; that remains in KitX.Console.Node.
/// </summary>
public sealed class DashboardSession : IAsyncDisposable
{
    private readonly NodeIpcClient _client;

    public DashboardSession(string nodePath, string? devTestIdentity = null)
    {
        if (string.IsNullOrWhiteSpace(nodePath))
            throw new ArgumentException("Node executable path is required.", nameof(nodePath));

        NodePath = nodePath.Trim();
        DevTestIdentity = string.IsNullOrWhiteSpace(devTestIdentity) ? null : devTestIdentity.Trim();

        var options = DevTestIdentity is null
            ? NodeIpcOptions.ForKitxNode(NodePath)
            : NodeIpcOptions.ForKitxNodeWithIsolatedTestIdentity(NodePath, DevTestIdentity);
        _client = new NodeIpcClient(options);
    }

    public string NodePath { get; }

    /// <summary>Only set by an explicit developer/test CLI opt-in. Null means default u-local.</summary>
    public string? DevTestIdentity { get; }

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
    /// Explicit user-triggered invoke of kitx.system.info@1. The default u-local identity has no Grant,
    /// so the real Node returns a failed result (permission.denied); keep that result factual.
    /// </summary>
    public async Task<NodeInvokeResult> InvokeSystemInfoAsync(bool includeProcess = false, CancellationToken cancellationToken = default)
    {
        if (!IsConnected)
            throw new InvalidOperationException("The local Node is not connected.");

        var result = await _client.InvokeAsync(NodeIpcRequestFactory.SystemInfo(includeProcess), cancellationToken);
        LastSystemInfo = result;
        return result;
    }

    public async ValueTask DisposeAsync()
    {
        await _client.DisposeAsync();
    }
}

/// <summary>Factory kept in the dashboard layer to avoid reaching into protocol serialization details.</summary>
internal static class NodeIpcRequestFactory
{
    public static NodeInvokeRequest SystemInfo(bool includeProcess) => NodeInvokeRequest.ForSystemInfo(includeProcess);
}
