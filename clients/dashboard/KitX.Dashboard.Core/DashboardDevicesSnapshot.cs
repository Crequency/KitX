using KitX.Console.Node;

namespace KitX.Dashboard.Core;

/// <summary>How the latest devices.list read ended.</summary>
public enum DashboardDevicesStatus
{
    /// <summary>available=true. Devices may still be empty (a real empty confirmed snapshot).</summary>
    Available,
    /// <summary>available=false, for example unavailableReason=account_state_not_configured. Not an error.</summary>
    Unavailable,
    /// <summary>The devices.list call itself failed; this must never be shown as an empty device list.</summary>
    Error,
}

/// <summary>
/// Immutable dashboard snapshot of the read-only devices.list result. It keeps the three cases
/// apart: available=true with zero devices is a real empty confirmed snapshot; available=false
/// (no Account state configured) is a normal result, not an error; and a call failure is carried
/// as Status=Error with the code/message instead of being turned into an empty list.
/// </summary>
public sealed record DashboardDevicesSnapshot
{
    public DashboardDevicesStatus Status { get; init; }
    public string? Source { get; init; }
    public string? IssuerId { get; init; }
    public string? AccountId { get; init; }
    public string? SelfNodeId { get; init; }
    public long? Revision { get; init; }
    public IReadOnlyList<NodeDeviceSummary> Devices { get; init; } = Array.Empty<NodeDeviceSummary>();
    public string? UnavailableReason { get; init; }
    public string? ErrorCode { get; init; }
    public string? ErrorMessage { get; init; }

    public bool IsAvailable => Status == DashboardDevicesStatus.Available;
    public bool IsUnavailable => Status == DashboardDevicesStatus.Unavailable;
    public bool IsError => Status == DashboardDevicesStatus.Error;

    public static DashboardDevicesSnapshot FromResult(NodeDevicesListResult result)
    {
        ArgumentNullException.ThrowIfNull(result);
        return new DashboardDevicesSnapshot
        {
            Status = result.Available ? DashboardDevicesStatus.Available : DashboardDevicesStatus.Unavailable,
            Source = result.Source,
            IssuerId = result.Scope?.IssuerId,
            AccountId = result.Scope?.AccountId,
            SelfNodeId = result.SelfNodeId,
            Revision = result.Revision,
            Devices = result.Devices ?? Array.Empty<NodeDeviceSummary>(),
            UnavailableReason = result.UnavailableReason,
        };
    }

    public static DashboardDevicesSnapshot FromError(string? code, string? message) => new()
    {
        Status = DashboardDevicesStatus.Error,
        ErrorCode = code,
        ErrorMessage = message,
    };
}
