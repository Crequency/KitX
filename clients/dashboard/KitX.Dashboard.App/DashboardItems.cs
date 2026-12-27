using Avalonia.Media;

namespace KitX.Dashboard.App;

/// <summary>View row for the Home recent-activity list (real invocations.list summaries).</summary>
public sealed class ActivityItem
{
    public string Index { get; init; } = "";
    public string Title { get; init; } = "";
    public string Detail { get; init; } = "";
    public string BadgeText { get; init; } = "";
    public IBrush BadgeBackground { get; init; } = Brushes.Transparent;
    public IBrush BadgeForeground { get; init; } = Brushes.Black;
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
    public IBrush BadgeBackground { get; init; } = Brushes.Transparent;
    public IBrush BadgeForeground { get; init; } = Brushes.Black;
    public string SearchText { get; init; } = "";
}
