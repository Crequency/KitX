namespace KitX.Dashboard.Presentation;

/// <summary>View row for the Home recent-activity list (real invocations.list summaries).</summary>
/// <remarks>Colours are hex strings; the App maps them to brushes with an explicit AOT-safe converter.</remarks>
public sealed class ActivityItem
{
    public string Index { get; init; } = "";
    public string Title { get; init; } = "";
    public string Detail { get; init; } = "";
    public string BadgeText { get; init; } = "";
    public string BadgeBackground { get; init; } = "#00000000";
    public string BadgeForeground { get; init; } = "#FF000000";
}

/// <summary>View row for the Devices page account-device list (real devices.list results).</summary>
public sealed class DeviceItem
{
    public string Index { get; init; } = "";
    public string DisplayName { get; init; } = "";
    public string NodeId { get; init; } = "";
    public bool IsSelf { get; init; }
    public string BadgeText { get; init; } = "";
    public string BadgeBackground { get; init; } = "#00000000";
    public string BadgeForeground { get; init; } = "#00000000";
    public string NodeIdText { get; init; } = "";
    public string RevisionsText { get; init; } = "";
    public bool HasRenameConflicts { get; init; }
    public string RenameConflictBadgeText { get; init; } = "";
    public string SearchText { get; init; } = "";
}

/// <summary>View row for the Toolbox capability catalogue (real capabilities.list results).</summary>
public sealed class CapabilityItem
{
    public string Key { get; init; } = "";
    public string Capability { get; init; } = "";
    public int Major { get; init; }
    public string Index { get; init; } = "";
    public string Title { get; init; } = "";
    public string Summary { get; init; } = "";
    public string Meta { get; init; } = "";
    public string BadgeText { get; init; } = "";
    public string BadgeBackground { get; init; } = "#00000000";
    public string BadgeForeground { get; init; } = "#FF000000";
    public string SearchText { get; init; } = "";
}
