using System.Globalization;
using System.Text.Json;
using KitX.Console.Node;
using KitX.Dashboard.Core;

namespace KitX.Dashboard.Presentation;

/// <summary>
/// Pure presentation helpers: snapshot -> text/row view data. No Avalonia dependency, so these
/// can be exercised by the headless presentation tests; the window only binds to the results.
/// </summary>
public static class DashboardPresentation
{
    public static IReadOnlyList<ActivityItem> BuildActivity(DashboardStateSnapshot snapshot)
    {
        var rows = new List<ActivityItem>();
        if (snapshot.IsConnected && snapshot.Invocations is not null)
        {
            foreach (var item in snapshot.Invocations.Invocations.Take(4))
            {
                var isSuccess = string.Equals(item.Status, "succeeded", StringComparison.Ordinal);
                var detail = item.Status + (item.ErrorCode is null ? string.Empty : " · " + item.ErrorCode)
                    + " · " + DateTimeOffset.FromUnixTimeMilliseconds(item.StartedAtUnixMs).ToLocalTime().ToString("HH:mm:ss");
                rows.Add(new ActivityItem
                {
                    Index = (rows.Count + 1).ToString("00"),
                    Title = item.Capability + "@" + item.Major,
                    Detail = detail,
                    BadgeText = isSuccess ? "成功" : "未通过",
                    BadgeBackground = isSuccess ? "#E8F7F1" : "#FDECEA",
                    BadgeForeground = isSuccess ? "#15805E" : "#B4473D",
                });
            }
        }

        if (rows.Count == 0)
        {
            rows.Add(new ActivityItem
            {
                Index = "—",
                Title = "暂无活动",
                Detail = snapshot.IsConnected
                    ? "在工具箱调用能力后，真实的调用与审计摘要会出现在这里。"
                    : "连接 Node 后显示最近的调用摘要。",
                BadgeText = "待开始",
                BadgeBackground = "#EEF3FA",
                BadgeForeground = "#66768C",
            });
        }
        return rows;
    }

    public static IReadOnlyList<CapabilityItem> BuildCapabilities(NodeCapabilitiesResult? capabilities)
    {
        if (capabilities is null)
            return Array.Empty<CapabilityItem>();

        var rows = new List<CapabilityItem>(capabilities.Capabilities.Count);
        foreach (var capability in capabilities.Capabilities)
        {
            string badgeText;
            string badgeBackground;
            string badgeForeground;
            if (!capability.Available)
            {
                badgeText = "不可用";
                badgeBackground = "#FFF1DD";
                badgeForeground = "#A35B17";
            }
            else if (capability.TestOnly)
            {
                badgeText = "测试 · 可用";
                badgeBackground = "#F2EEFF";
                badgeForeground = "#6B4FBB";
            }
            else if (capability.Deprecated)
            {
                badgeText = "已弃用";
                badgeBackground = "#FDECEA";
                badgeForeground = "#B4473D";
            }
            else if (capability.Experimental)
            {
                badgeText = "实验";
                badgeBackground = "#FFF1DD";
                badgeForeground = "#A35B17";
            }
            else
            {
                badgeText = "可用";
                badgeBackground = "#E8F7F1";
                badgeForeground = "#15805E";
            }

            var metaParts = new List<string>();
            if (!string.IsNullOrWhiteSpace(capability.ProviderId))
                metaParts.Add("provider " + capability.ProviderId + (string.IsNullOrWhiteSpace(capability.ProviderVersion) ? string.Empty : " " + capability.ProviderVersion));
            if (capability.Permissions.Count > 0)
                metaParts.Add(capability.Permissions.Count + " 项 permission");
            if (!string.IsNullOrWhiteSpace(capability.Approval))
                metaParts.Add("approval " + capability.Approval);
            if (!string.IsNullOrWhiteSpace(capability.UnavailableReason))
                metaParts.Add("原因 " + capability.UnavailableReason);

            var summary = string.IsNullOrWhiteSpace(capability.Summary) ? "暂无摘要" : capability.Summary!;
            var meta = metaParts.Count == 0 ? "未返回额外元数据" : string.Join(" · ", metaParts);
            var title = capability.Capability + "@" + capability.Major;

            rows.Add(new CapabilityItem
            {
                Key = title,
                Capability = capability.Capability,
                Major = capability.Major,
                Index = (rows.Count + 1).ToString("00"),
                Title = title,
                Summary = summary,
                Meta = meta,
                BadgeText = badgeText,
                BadgeBackground = badgeBackground,
                BadgeForeground = badgeForeground,
                SearchText = title + " " + summary + " " + meta,
            });
        }
        return rows;
    }

    /// <summary>
    /// Build account-device rows from a devices.list snapshot only (no discovery attached).
    /// Rows only exist for available=true; unavailable (no Account state configured) and Error
    /// never masquerade as an empty list. The self row is matched by exact selfNodeId; displayName
    /// falls back to nodeId when blank. Rows are unique by non-empty nodeId and sorted by nodeId.
    /// </summary>
    public static IReadOnlyList<DeviceItem> BuildDevices(DashboardDevicesSnapshot? devices) =>
        BuildDevices(devices, null, 0);

    /// <summary>
    /// Build the merged devices page rows with discovery read-time freshness (zero local elapsed).
    /// </summary>
    public static IReadOnlyList<DeviceItem> BuildDevices(DashboardDevicesSnapshot? devices,
        DashboardDiscoverySnapshot? discovery) =>
        BuildDevices(devices, discovery, 0);

    /// <summary>
    /// Build the Devices page merged rows: confirmed account devices (devices.list) plus discovery
    /// peers (discovery.list), joined by exact nodeId. An account row always keeps displayName /
    /// self badge / revisions / rename conflict and only gains labelled discovery clue fields; a
    /// peer without an account device becomes its own row named by nodeId (not 本机, not an account
    /// device). Discovery unavailable/error simply contributes no peers; it never hides account rows.
    /// Neither unavailable/error snapshot fabricates rows. Nothing here reads lastSource, signature,
    /// certificate or local bind addresses (they are not in the DTO and are never rendered).
    /// Merged rows are unique by non-empty nodeId (first occurrence of duplicates wins) and sorted
    /// globally by nodeId ordinal, so account and peer-only rows share one deterministic order.
    /// Freshness is effective at discovery.NowUnixMs + discoveryElapsedMs (local elapsed since the
    /// snapshot was applied): once expiresAtUnixMs has passed, a peer is stale and no longer a
    /// dialable candidate even if the Node read-time fresh flag was true.
    /// </summary>
    public static IReadOnlyList<DeviceItem> BuildDevices(DashboardDevicesSnapshot? devices,
        DashboardDiscoverySnapshot? discovery, long discoveryElapsedMs)
    {
        var elapsedMs = discoveryElapsedMs > 0 ? discoveryElapsedMs : 0;
        var accountDevices = devices is { IsAvailable: true } ? devices.Devices : Array.Empty<NodeDeviceSummary>();
        var peers = discovery is { IsAvailable: true } ? discovery.Peers : Array.Empty<NodeDiscoveryPeer>();
        if (accountDevices.Count == 0 && peers.Count == 0)
            return Array.Empty<DeviceItem>();

        var peersByNodeId = new Dictionary<string, NodeDiscoveryPeer>(StringComparer.Ordinal);
        foreach (var peer in peers)
        {
            if (peer is null || string.IsNullOrEmpty(peer.NodeId))
                continue;
            peersByNodeId.TryAdd(peer.NodeId, peer);
        }

        var seeds = new List<DeviceRowSeed>(accountDevices.Count + peersByNodeId.Count);
        var accountNodeIds = new HashSet<string>(StringComparer.Ordinal);
        foreach (var device in accountDevices)
        {
            if (device is null)
                continue;
            if (!string.IsNullOrEmpty(device.NodeId) && !accountNodeIds.Add(device.NodeId))
                continue; // duplicate account nodeId: first occurrence wins, one row per nodeId
            peersByNodeId.TryGetValue(device.NodeId ?? string.Empty, out var matchedPeer);
            seeds.Add(new DeviceRowSeed(device.NodeId ?? string.Empty, device, matchedPeer));
        }
        foreach (var peer in peersByNodeId.Values)
        {
            if (accountNodeIds.Contains(peer.NodeId))
                continue; // already attached to its account row
            seeds.Add(new DeviceRowSeed(peer.NodeId, null, peer));
        }
        // Global nodeId order (ordinal: base64url ids are case-sensitive) across account + peer-only.
        seeds.Sort((left, right) => string.CompareOrdinal(left.NodeId, right.NodeId));

        var nowUnixMs = discovery?.NowUnixMs ?? 0;
        var rows = new List<DeviceItem>(seeds.Count);
        foreach (var seed in seeds)
        {
            var index = (rows.Count + 1).ToString("00", CultureInfo.InvariantCulture);
            if (seed.Device is { } device)
            {
                var peer = seed.Peer;
                var isSelf = !string.IsNullOrEmpty(devices!.SelfNodeId)
                    && string.Equals(device.NodeId, devices.SelfNodeId, StringComparison.Ordinal);
                var displayName = string.IsNullOrWhiteSpace(device.DisplayName)
                    ? (string.IsNullOrWhiteSpace(device.NodeId) ? "—" : device.NodeId)
                    : device.DisplayName;
                var display = peer is null ? null : DescribeDiscovery(peer, nowUnixMs, elapsedMs);
                var searchText = displayName + " " + device.NodeId;
                if (display is not null)
                    searchText += " " + DiscoverySearchText(display);
                rows.Add(new DeviceItem
                {
                    Index = index,
                    DisplayName = displayName,
                    NodeId = device.NodeId,
                    IsSelf = isSelf,
                    BadgeText = isSelf ? "本机" : "",
                    BadgeBackground = isSelf ? "#E8F7F1" : "#00000000",
                    BadgeForeground = isSelf ? "#15805E" : "#00000000",
                    NodeIdText = "nodeId " + device.NodeId,
                    RevisionsText = "nameRevision " + device.NameRevision.ToString(CultureInfo.InvariantCulture)
                        + " · preferenceRevision " + device.PreferenceRevision.ToString(CultureInfo.InvariantCulture)
                        + " · renameConflictCount " + device.RenameConflictCount.ToString(CultureInfo.InvariantCulture),
                    HasRenameConflicts = device.RenameConflictCount > 0,
                    RenameConflictBadgeText = device.RenameConflictCount > 0
                        ? "改名冲突 " + device.RenameConflictCount.ToString(CultureInfo.InvariantCulture)
                        : "",
                    SearchText = searchText,
                    HasDiscovery = display is not null,
                    IsDiscoveryOnly = false,
                    DiscoveryBadgeText = display?.BadgeText ?? "",
                    DiscoveryBadgeBackground = display?.BadgeBackground ?? "#00000000",
                    DiscoveryBadgeForeground = display?.BadgeForeground ?? "#00000000",
                    DiscoveryEndpointsText = display?.EndpointsText ?? "",
                    DiscoveryTrustText = display?.TrustText ?? "",
                    DiscoveryFreshText = display?.FreshText ?? "",
                    DiscoveryDialableText = display?.DialableText ?? "",
                    DiscoveryAnnouncedText = display?.AnnouncedText ?? "",
                    IsEffectivelyFresh = display?.IsEffectivelyFresh ?? false,
                    IsDialableCandidate = display?.IsDialableCandidate ?? false,
                    AccountPresenceText = "",
                });
            }
            else if (seed.Peer is { } peer)
            {
                var display = DescribeDiscovery(peer, nowUnixMs, elapsedMs);
                rows.Add(new DeviceItem
                {
                    Index = index,
                    DisplayName = peer.NodeId,
                    NodeId = peer.NodeId,
                    IsSelf = false,
                    BadgeText = "",
                    BadgeBackground = "#00000000",
                    BadgeForeground = "#00000000",
                    NodeIdText = "nodeId " + peer.NodeId,
                    RevisionsText = "",
                    HasRenameConflicts = false,
                    RenameConflictBadgeText = "",
                    SearchText = peer.NodeId + " " + DiscoverySearchText(display),
                    HasDiscovery = true,
                    IsDiscoveryOnly = true,
                    DiscoveryBadgeText = display.BadgeText,
                    DiscoveryBadgeBackground = display.BadgeBackground,
                    DiscoveryBadgeForeground = display.BadgeForeground,
                    DiscoveryEndpointsText = display.EndpointsText,
                    DiscoveryTrustText = display.TrustText,
                    DiscoveryFreshText = display.FreshText,
                    DiscoveryDialableText = display.DialableText,
                    DiscoveryAnnouncedText = display.AnnouncedText,
                    IsEffectivelyFresh = display.IsEffectivelyFresh,
                    IsDialableCandidate = display.IsDialableCandidate,
                    AccountPresenceText = "未出现在账户已确认设备中 · 非账户设备（只是发现线索）",
                });
            }
        }
        return rows;
    }

    private readonly record struct DeviceRowSeed(string NodeId, NodeDeviceSummary? Device, NodeDiscoveryPeer? Peer);

    private sealed record DiscoveryDisplay(
        string BadgeText, string BadgeBackground, string BadgeForeground,
        string EndpointsText, string TrustText, string FreshText, string DialableText,
        string AnnouncedText, bool IsEffectivelyFresh, bool IsDialableCandidate);

    /// <summary>
    /// Node's read-time fresh flag is only true while expiresAtUnixMs was ahead of the snapshot
    /// nowUnixMs. The UI keeps counting local elapsed time since the snapshot was applied; once
    /// nowUnixMs + elapsed reaches expiresAtUnixMs the peer is effectively stale, regardless of
    /// the flag the Node reported at read time.
    /// </summary>
    public static bool IsEffectivelyFresh(NodeDiscoveryPeer? peer, long discoveryNowUnixMs, long elapsedMs)
    {
        if (peer is null || !peer.Fresh)
            return false;
        if (elapsedMs < 0)
            elapsedMs = 0;
        if (peer.ExpiresAtUnixMs <= discoveryNowUnixMs)
            return false;
        return elapsedMs < peer.ExpiresAtUnixMs - discoveryNowUnixMs;
    }

    private static DiscoveryDisplay DescribeDiscovery(NodeDiscoveryPeer peer, long discoveryNowUnixMs, long elapsedMs)
    {
        var trust = peer.Trust ?? string.Empty;
        var (badgeText, badgeBackground, badgeForeground) = trust switch
        {
            "discovered" => ("已发现 · 未验证", "#FFF1DD", "#A35B17"),
            "verified" => ("已验证 · 握手", "#E8F7F1", "#15805E"),
            "shared" => ("共享信任", "#E8F7F1", "#15805E"),
            "blocked" => ("已阻止", "#FDECEA", "#B4473D"),
            "revoked" => ("已吊销", "#FDECEA", "#B4473D"),
            _ => ("线索 " + (trust.Length == 0 ? "—" : trust), "#F1F5FA", "#66768C"),
        };
        var endpointsText = peer.Endpoints is { Count: > 0 }
            ? "endpoints " + string.Join(", ", peer.Endpoints)
            : "endpoints 未返回";
        var trustText = "trust " + (trust.Length == 0 ? "—" : trust) + " · " + TrustMeaning(trust);
        var effectiveFresh = IsEffectivelyFresh(peer, discoveryNowUnixMs, elapsedMs);
        var freshText = effectiveFresh
            ? "fresh=true · 宣告仍在 TTL 内"
            : peer.Fresh
                ? "fresh=false · 快照后已过期（本地经过时间已超过 expiresAtUnixMs）"
                : "fresh=false · 宣告已过期";
        var candidate = effectiveFresh && peer.Dialable;
        var dialableText = candidate
            ? "dialable=true · 可拨号候选（仅 fresh && dialable）"
            : "dialable=" + (peer.Dialable ? "true" : "false") + " · 非可拨号候选（需 fresh && dialable）";
        var announcedText = "lastAnnouncedUnixMs " + peer.LastAnnouncedUnixMs.ToString(CultureInfo.InvariantCulture)
            + " · " + FormatUnixTime(peer.LastAnnouncedUnixMs)
            + " · expiresAtUnixMs " + peer.ExpiresAtUnixMs.ToString(CultureInfo.InvariantCulture)
            + " · 最近发现 / 公告 sender 时间戳（不是在线或已配对）";
        return new DiscoveryDisplay(badgeText, badgeBackground, badgeForeground, endpointsText, trustText,
            freshText, dialableText, announcedText, effectiveFresh, candidate);
    }

    private static string TrustMeaning(string trust) => trust switch
    {
        "discovered" => "已发现（未验证）",
        "verified" => "已通过 KSH-1 握手验证",
        "shared" => "共享信任",
        "blocked" => "已阻止",
        "revoked" => "已吊销",
        _ => "未知 trust（按未验证线索处理）",
    };

    private static string FormatUnixTime(long unixMs)
    {
        try
        {
            return "本地 " + DateTimeOffset.FromUnixTimeMilliseconds(unixMs).ToLocalTime()
                .ToString("yyyy-MM-dd HH:mm:ss", CultureInfo.InvariantCulture);
        }
        catch (ArgumentOutOfRangeException)
        {
            return "本地 —";
        }
    }

    private static string DiscoverySearchText(DiscoveryDisplay display) =>
        display.BadgeText + " " + display.EndpointsText + " " + display.TrustText + " "
        + display.FreshText + " " + display.DialableText + " " + display.AnnouncedText;

    public static string FormatInvokeText(NodeInvokeResult result)
    {
        if (result.IsSuccess)
        {
            var raw = result.Output?.GetRawText() ?? "(no output)";
            if (raw.Length > 1600)
                raw = raw[..1600] + "…";
            return "status=succeeded · invocationId=" + result.InvocationId
                + " · traceId=" + (result.TraceId ?? "—") + Environment.NewLine + raw;
        }

        var error = result.Error;
        var details = error?.Details is { } detail ? Environment.NewLine + "details=" + detail.GetRawText() : string.Empty;
        return "status=" + result.Status
            + " · error.code=" + (error?.Code ?? "unknown")
            + " · layer=" + (error?.Layer ?? "unknown")
            + Environment.NewLine + (error?.Message ?? "Node 未返回错误说明")
            + details;
    }

    /// <summary>
    /// Title for the latest finished invoke. It is deliberately worded as a past attempt: the
    /// controller clears it on every new attempt, so it is never shown for a rejected call.
    /// </summary>
    public static string FormatLastInvokeTitle(string? capability) =>
        "最近一次调用结果（上次尝试） · " + (capability ?? "—");

    public static string FormatResultMeta(NodeInvokeResult result) =>
        "invocationId=" + (string.IsNullOrWhiteSpace(result.InvocationId) ? "—" : result.InvocationId)
        + " · traceId=" + (result.TraceId ?? "—")
        + " · binding=" + (result.Binding?.GetRawText() ?? "—");

    public static string FormatResultBody(NodeInvokeResult result)
    {
        if (result.IsSuccess)
            return result.Output?.GetRawText() ?? "(no output)";

        var error = result.Error;
        var lines = new List<string>
        {
            "error.code=" + (error?.Code ?? "unknown"),
            "error.layer=" + (error?.Layer ?? "unknown"),
            "error.message=" + (error?.Message ?? "Node 未返回错误说明"),
            "error.retryable=" + (error?.Retryable == true ? "true" : "false"),
        };
        if (error?.Details is { } details)
            lines.Add("details=" + details.GetRawText());
        if (result.Output is { } output)
            lines.Add("output=" + output.GetRawText());
        return string.Join(Environment.NewLine, lines);
    }
}
