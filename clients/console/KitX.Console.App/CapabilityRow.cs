using Avalonia.Media;
using KitX.Console.Node;

namespace KitX.Console.App;

/// <summary>Row view data for the capabilities ItemsControl (plain reflected bindings).</summary>
public sealed class CapabilityRow
{
    private static readonly IBrush AvailableBackground = new SolidColorBrush(Color.Parse("#163A2B"));
    private static readonly IBrush AvailableForeground = new SolidColorBrush(Color.Parse("#7BE3A8"));
    private static readonly IBrush UnavailableBackground = new SolidColorBrush(Color.Parse("#2A3340"));
    private static readonly IBrush UnavailableForeground = new SolidColorBrush(Color.Parse("#9FB0C3"));

    public required string Id { get; init; }

    public required string SummaryText { get; init; }

    public required string DetailText { get; init; }

    public required string BadgeText { get; init; }

    public required IBrush BadgeBackground { get; init; }

    public required IBrush BadgeForeground { get; init; }

    public static CapabilityRow From(NodeCapabilityInfo capability)
    {
        var permissions = capability.Permissions.Count == 0
            ? "permissions: —"
            : "permissions: " + string.Join(", ", capability.Permissions.Select(permission =>
                permission.Resource is null ? permission.Scope : permission.Scope + "(" + permission.Resource + ")"));

        var detail = "effects=" + (capability.Effects ?? "—")
            + " · approval=" + (capability.Approval ?? "—")
            + " · " + permissions
            + (capability.Available ? "" : " · unavailableReason=" + (capability.UnavailableReason ?? "—"));

        return new CapabilityRow
        {
            Id = capability.Id,
            SummaryText = capability.Summary ?? "（无 summary）",
            DetailText = detail,
            BadgeText = capability.Available ? "可用" : "不可用",
            BadgeBackground = capability.Available ? AvailableBackground : UnavailableBackground,
            BadgeForeground = capability.Available ? AvailableForeground : UnavailableForeground,
        };
    }
}
