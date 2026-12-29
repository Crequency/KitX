using KitX.Console.Node;
using KitX.Dashboard.Core;

namespace KitX.Dashboard.Presentation.Tests;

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
    public int ActiveGrantCount => Grants?.Grants.Count(grant => grant.RevokedAtUnixMs is null) ?? 0;

    public event EventHandler<NodeConnectionStateChangedEventArgs>? StateChanged;

    public int ConnectCalls;
    public int RefreshCalls;
    public int ListDevicesCalls;
    public int ListDiscoveryCalls;
    public int InvokeCalls;
    public int DisposeCalls;
    public NodeInvokeRequest? LastRequest;

    public Func<CancellationToken, Task> ConnectHandler { get; set; } = _ => Task.CompletedTask;
    public Func<CancellationToken, Task> RefreshHandler { get; set; } = _ => Task.CompletedTask;
    public Func<CancellationToken, Task<NodeDevicesListResult>> ListDevicesHandler { get; set; } =
        _ => Task.FromResult(TestData.DevicesUnavailableResult());
    public Func<CancellationToken, Task<NodeDiscoveryListResult>> ListDiscoveryHandler { get; set; } =
        _ => Task.FromResult(TestData.DiscoveryUnavailableResult());
    public Func<NodeInvokeRequest, CancellationToken, Task<NodeInvokeResult>> InvokeHandler { get; set; } =
        (_, _) => Task.FromResult(TestData.FailedInvoke("not-configured"));

    public async Task ConnectAsync(CancellationToken cancellationToken = default)
    {
        Interlocked.Increment(ref ConnectCalls);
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
        return await InvokeHandler(request, cancellationToken);
    }

    public Task<NodeCancelResult> CancelInvokeAsync(string requestId, CancellationToken cancellationToken = default) =>
        Task.FromResult(new NodeCancelResult(requestId, false, null, "fake"));

    public ValueTask DisposeAsync()
    {
        Interlocked.Increment(ref DisposeCalls);
        return default;
    }

    public void MarkConnected()
    {
        State = NodeConnectionState.Connected;
        StateChanged?.Invoke(this, new NodeConnectionStateChangedEventArgs(State));
    }
}
