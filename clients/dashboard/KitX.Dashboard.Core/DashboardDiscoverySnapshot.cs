using KitX.Console.Node;

namespace KitX.Dashboard.Core;

/// <summary>How the latest discovery.list read ended.</summary>
public enum DashboardDiscoveryStatus
{
    /// <summary>available=true. Peers may still be empty (discovery is running but no signed announce is in the table).</summary>
    Available,
    /// <summary>available=false, normally unavailableReason=discovery_not_enabled. Not an error.</summary>
    Unavailable,
    /// <summary>The discovery.list call itself failed; this must never be shown as an empty discovery table.</summary>
    Error,
}

/// <summary>
/// Immutable dashboard snapshot of the read-only discovery.list result. It keeps the three cases
/// apart: available=true with zero peers is a real empty discovery table; available=false
/// (discovery not enabled) is a normal result, not an error; and a call failure is carried as
/// Status=Error with the code/message instead of being turned into an empty table.
/// A peer is a signed-announce clue only: it is not an account-confirmed device, not verified
/// identity, not paired, and never an online presence.
/// </summary>
public sealed record DashboardDiscoverySnapshot
{
    public DashboardDiscoveryStatus Status { get; init; }
    public string? Source { get; init; }
    public string? SelfNodeId { get; init; }
    public long NowUnixMs { get; init; }
    public long? TableTtlMs { get; init; }
    public IReadOnlyList<NodeDiscoveryPeer> Peers { get; init; } = Array.Empty<NodeDiscoveryPeer>();
    public string? UnavailableReason { get; init; }
    public string? ErrorCode { get; init; }
    public string? ErrorMessage { get; init; }

    public bool IsAvailable => Status == DashboardDiscoveryStatus.Available;
    public bool IsUnavailable => Status == DashboardDiscoveryStatus.Unavailable;
    public bool IsError => Status == DashboardDiscoveryStatus.Error;

    public static DashboardDiscoverySnapshot FromResult(NodeDiscoveryListResult result)
    {
        ArgumentNullException.ThrowIfNull(result);
        return new DashboardDiscoverySnapshot
        {
            Status = result.Available ? DashboardDiscoveryStatus.Available : DashboardDiscoveryStatus.Unavailable,
            Source = result.Source,
            SelfNodeId = result.SelfNodeId,
            NowUnixMs = result.NowUnixMs,
            TableTtlMs = result.TableTtlMs,
            Peers = result.Peers ?? Array.Empty<NodeDiscoveryPeer>(),
            UnavailableReason = result.UnavailableReason,
        };
    }

    public static DashboardDiscoverySnapshot FromError(string? code, string? message) => new()
    {
        Status = DashboardDiscoveryStatus.Error,
        ErrorCode = code,
        ErrorMessage = message,
    };
}
