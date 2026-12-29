using KitX.Console.Node;

namespace KitX.Dashboard.Core.Tests;

internal sealed class FakeDashboardSession : IDashboardNodeSession
{
    public string NodePath { get; init; } = "fake-node";
    public string? DevTestIdentity { get; init; }
    public NodeConnectionState State { get; set; } = NodeConnectionState.Disconnected;
    public NodeReadyInfo? ReadyInfo { get; set; }
    public NodeCapabilitiesResult? Capabilities { get; set; }
    public NodeGrantsResult? Grants { get; set; }
    public NodeInvocationsListResult? Invocations { get; set; }
    public NodeAuditListResult? Audit { get; set; }
    public bool IsConnected => State == NodeConnectionState.Connected && ReadyInfo is not null;
    public int ActiveGrantCount => Grants?.Grants.Count(g => g.RevokedAtUnixMs is null) ?? 0;

    public event EventHandler<NodeConnectionStateChangedEventArgs>? StateChanged;

    public int ConnectCalls;
    public int RefreshCalls;
    public int ListDevicesCalls;
    public int ListDiscoveryCalls;
    public int InvokeCalls;
    public int DisposeCalls;
    public int CancelInvokeCalls;
    public string? LastCancelRequestId;
    public readonly List<string> Timeline = new();
    public NodeInvokeRequest? LastRequest;

    public Func<CancellationToken, Task> ConnectHandler { get; set; } = _ => Task.CompletedTask;
    public Func<CancellationToken, Task> RefreshHandler { get; set; } = _ => Task.CompletedTask;
    public Func<CancellationToken, Task<NodeDevicesListResult>> ListDevicesHandler { get; set; } =
        _ => Task.FromResult(FakeData.DevicesUnavailable());
    public Func<CancellationToken, Task<NodeDiscoveryListResult>> ListDiscoveryHandler { get; set; } =
        _ => Task.FromResult(FakeData.DiscoveryUnavailable());
    public Func<NodeInvokeRequest, CancellationToken, Task<NodeInvokeResult>> InvokeHandler { get; set; } =
        (_, _) => Task.FromResult(FakeData.FailedInvoke("not-configured"));
    public Func<string, CancellationToken, Task>? CancelInvokeHandler { get; set; }
    public Func<ValueTask>? DisposeHandler { get; set; }

    public async Task ConnectAsync(CancellationToken cancellationToken = default)
    {
        Interlocked.Increment(ref ConnectCalls);
        Timeline.Add("connect");
        await ConnectHandler(cancellationToken);
    }

    public async Task RefreshOverviewAsync(CancellationToken cancellationToken = default)
    {
        Interlocked.Increment(ref RefreshCalls);
        await RefreshHandler(cancellationToken);
    }

    public async Task<NodeDevicesListResult> ListDevicesAsync(CancellationToken cancellationToken = default)
    {
        Interlocked.Increment(ref ListDevicesCalls);
        return await ListDevicesHandler(cancellationToken);
    }

    public async Task<NodeDiscoveryListResult> ListDiscoveryAsync(CancellationToken cancellationToken = default)
    {
        Interlocked.Increment(ref ListDiscoveryCalls);
        return await ListDiscoveryHandler(cancellationToken);
    }

    public async Task<NodeInvokeResult> InvokeAsync(NodeInvokeRequest request, CancellationToken cancellationToken = default)
    {
        Interlocked.Increment(ref InvokeCalls);
        LastRequest = request;
        Timeline.Add("invoke:" + (request.RequestId ?? "—"));
        return await InvokeHandler(request, cancellationToken);
    }

    public async Task<NodeCancelResult> CancelInvokeAsync(string requestId, CancellationToken cancellationToken = default)
    {
        Interlocked.Increment(ref CancelInvokeCalls);
        LastCancelRequestId = requestId;
        Timeline.Add("cancel:" + requestId);
        if (CancelInvokeHandler is not null)
            await CancelInvokeHandler(requestId, cancellationToken);
        return new NodeCancelResult(requestId, false, null, "fake");
    }

    public ValueTask DisposeAsync()
    {
        Interlocked.Increment(ref DisposeCalls);
        Timeline.Add("dispose");
        return DisposeHandler?.Invoke() ?? default;
    }

    public void MarkConnected()
    {
        State = NodeConnectionState.Connected;
        StateChanged?.Invoke(this, new NodeConnectionStateChangedEventArgs(State));
    }

    public void RaiseFault()
    {
        State = NodeConnectionState.Faulted;
        StateChanged?.Invoke(this, new NodeConnectionStateChangedEventArgs(State));
    }
}

internal static class FakeData
{
    public static NodeReadyInfo Ready(string instanceId = "node-test", string principal = "u-local",
        bool isolated = false, int capabilityCount = 1, int grantCount = 0) =>
        new(1, "1.0.0-test", "0.1.0-test", instanceId, capabilityCount,
            new NodePrincipalInfo("local_user", principal, null, null, null), grantCount, isolated);

    public static NodeCapabilityInfo Capability(string capability, int major = 1, bool available = true,
        string? approval = "never", string? effects = "pure", string? summary = "test capability",
        int maxPermissions = 0)
    {
        NodePermission[] permissions = maxPermissions switch
        {
            >= 2 => new[] { new NodePermission("resource.read", "media:image/*"), new NodePermission("desktop.wallpaper.write", null) },
            1 => new[] { new NodePermission("resource.read", "media:image/*") },
            _ => Array.Empty<NodePermission>(),
        };
        return new NodeCapabilityInfo(
            capability + "@" + major, capability, major, summary, "digest", "fake.provider", "1.0",
            available, available ? null : "no_registered_provider", false, false, false,
            effects, approval, permissions);
    }

    public static NodeCapabilitiesResult Caps(params NodeCapabilityInfo[] capabilities) =>
        new("1.0.0-test", "0.1.0-test", "node-test", capabilities);

    public static NodeGrantsResult NoGrants() => new(Array.Empty<NodeGrant>(), 0, 0);

    public static NodeDevicesListResult DevicesUnavailable(string reason = "account_state_not_configured") =>
        new(false, "account_replica", null, null, null, Array.Empty<NodeDeviceSummary>(), reason);

    public static NodeDevicesListResult DevicesAvailable(params NodeDeviceSummary[] devices) =>
        new(true, "account_replica", new NodeAccountScope("issuer.test", "acct-1"), "node-test", 12, devices, null);

    public static NodeDiscoveryListResult DiscoveryUnavailable(string reason = "discovery_not_enabled",
        long nowUnixMs = 1_766_990_000_000) =>
        new(false, "network_discovery", null, nowUnixMs, null, Array.Empty<NodeDiscoveryPeer>(), reason);

    public static NodeDiscoveryListResult DiscoveryAvailable(params NodeDiscoveryPeer[] peers) =>
        DiscoveryAvailable("self-discovery-node", peers);

    public static NodeDiscoveryListResult DiscoveryAvailable(string selfNodeId, params NodeDiscoveryPeer[] peers) =>
        new(true, "network_discovery", selfNodeId, 1_766_990_000_000, 7000, peers, null);

    public static NodeDiscoveryPeer Peer(string nodeId, string trust = "discovered", bool fresh = true,
        bool dialable = true, string[]? endpoints = null, ulong seq = 12,
        long lastAnnouncedUnixMs = 1_766_989_999_000, long expiresAtUnixMs = 1_766_990_006_000,
        long? certificateExpiresAtUnixMs = null, NodeDiscoveryAccount? account = null) =>
        new(nodeId, endpoints ?? new[] { "127.0.0.1:24040" }, trust, seq, lastAnnouncedUnixMs,
            expiresAtUnixMs, certificateExpiresAtUnixMs, account, fresh, dialable);

    public static NodeInvokeResult FailedInvoke(string code = "permission.denied")
    {
        var error = code == "permission.denied"
            ? new NodeError("permission.denied", "permission", false, "no grant matches capability kitx.system.info@1", null)
            : new NodeError(code, "test", false, "synthetic failure", null);
        return new NodeInvokeResult("console-test", "inv-failed", "failed", null, error, null, "tr-1", false, null);
    }

    public static NodeInvokeResult SuccessInvoke()
    {
        var output = System.Text.Json.JsonDocument.Parse("{\"ok\":true}").RootElement.Clone();
        return new NodeInvokeResult("console-test", "inv-ok", "succeeded", output, null, null, "tr-2", false, null);
    }
}
