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

/// <summary>
/// View row for the Devices page merged list: account devices from devices.list and discovery peers
/// from discovery.list, keyed by nodeId. Account fields (displayName, self badge, revision, conflict)
/// are kept; discovery fields are an additional, clearly labelled clue (never an online state).
/// </summary>
public sealed class DeviceItem
{
    public string Index { get; init; } = "";
    public string DisplayName { get; init; } = "";
    public string NodeId { get; init; } = "";
    /// <summary>本机 badge: only from devices.list selfNodeId (never from discovery).</summary>
    public bool IsSelf { get; init; }
    public string BadgeText { get; init; } = "";
    public string BadgeBackground { get; init; } = "#00000000";
    public string BadgeForeground { get; init; } = "#00000000";
    public string NodeIdText { get; init; } = "";
    public string RevisionsText { get; init; } = "";
    public bool HasRenameConflicts { get; init; }
    public string RenameConflictBadgeText { get; init; } = "";
    public string SearchText { get; init; } = "";

    // discovery.list clue, attached by exact nodeId match. No lastSource/signature/certificate/local bind.
    public bool HasDiscovery { get; init; }
    /// <summary>Peer exists in discovery.list but has no account-confirmed device row.</summary>
    public bool IsDiscoveryOnly { get; init; }
    public string DiscoveryBadgeText { get; init; } = "";
    public string DiscoveryBadgeBackground { get; init; } = "#00000000";
    public string DiscoveryBadgeForeground { get; init; } = "#00000000";
    public string DiscoveryEndpointsText { get; init; } = "";
    public string DiscoveryTrustText { get; init; } = "";
    public string DiscoveryFreshText { get; init; } = "";
    public string DiscoveryDialableText { get; init; } = "";
    public string DiscoveryAnnouncedText { get; init; } = "";
    /// <summary>
    /// True only when Node reported fresh=true and the local elapsed time since this snapshot was
    /// applied has not yet reached expiresAtUnixMs. Effective fresh degrades to false once the
    /// snapshot is older than the peer's remaining TTL (no stale peer stays a dial candidate).
    /// </summary>
    public bool IsEffectivelyFresh { get; init; }
    /// <summary>True only when effective fresh &amp;&amp; dialable; dialable alone is not a dial candidate.</summary>
    public bool IsDialableCandidate { get; init; }
    public string AccountPresenceText { get; init; } = "";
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
