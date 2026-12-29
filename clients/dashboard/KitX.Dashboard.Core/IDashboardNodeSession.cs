using KitX.Console.Node;

namespace KitX.Dashboard.Core;

/// <summary>
/// Minimal Node session surface consumed by DashboardController. The production implementation
/// is DashboardSession over the shared Console.Node NodeIpcClient; tests substitute a fake.
/// </summary>
public interface IDashboardNodeSession : IAsyncDisposable
{
    string NodePath { get; }
    string? DevTestIdentity { get; }
    NodeConnectionState State { get; }
    NodeReadyInfo? ReadyInfo { get; }
    NodeCapabilitiesResult? Capabilities { get; }
    NodeGrantsResult? Grants { get; }
    NodeInvocationsListResult? Invocations { get; }
    NodeAuditListResult? Audit { get; }
    bool IsConnected { get; }
    int ActiveGrantCount { get; }

    event EventHandler<NodeConnectionStateChangedEventArgs>? StateChanged;

    Task ConnectAsync(CancellationToken cancellationToken = default);
    Task RefreshOverviewAsync(CancellationToken cancellationToken = default);
    /// <summary>Read-only devices.list call (confirmed account device snapshot). Does not publish a snapshot.</summary>
    Task<NodeDevicesListResult> ListDevicesAsync(CancellationToken cancellationToken = default);
    /// <summary>Read-only discovery.list call (signed-announce clue snapshot; not account devices, not online).</summary>
    Task<NodeDiscoveryListResult> ListDiscoveryAsync(CancellationToken cancellationToken = default);
    Task<NodeInvokeResult> InvokeAsync(NodeInvokeRequest request, CancellationToken cancellationToken = default);
    /// <summary>
    /// Ask Node to cancel an in-flight invoke by its console-side request id. This is the protocol
    /// 'cancel' request (cooperative, best effort); it does not wait for the invocation to settle.
    /// </summary>
    Task<NodeCancelResult> CancelInvokeAsync(string requestId, CancellationToken cancellationToken = default);
}
