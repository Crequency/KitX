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
    /// Build account-device rows from a devices.list snapshot. Rows only exist for available=true;
    /// unavailable (no Account state configured) and Error never masquerade as an empty list.
    /// The self row is matched by exact selfNodeId; displayName falls back to nodeId when blank.
    /// </summary>
    public static IReadOnlyList<DeviceItem> BuildDevices(DashboardDevicesSnapshot? devices)
    {
        if (devices is null || !devices.IsAvailable)
            return Array.Empty<DeviceItem>();

        var rows = new List<DeviceItem>(devices.Devices.Count);
        foreach (var device in devices.Devices)
        {
            var isSelf = !string.IsNullOrEmpty(devices.SelfNodeId)
                && string.Equals(device.NodeId, devices.SelfNodeId, StringComparison.Ordinal);
            var displayName = string.IsNullOrWhiteSpace(device.DisplayName)
                ? (string.IsNullOrWhiteSpace(device.NodeId) ? "—" : device.NodeId)
                : device.DisplayName;
            rows.Add(new DeviceItem
            {
                Index = (rows.Count + 1).ToString("00", CultureInfo.InvariantCulture),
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
                SearchText = displayName + " " + device.NodeId,
            });
        }
        return rows;
    }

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
