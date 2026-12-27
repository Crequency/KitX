using Avalonia;
using Avalonia.Controls;
using Avalonia.Interactivity;
using Avalonia.Media;
using Avalonia.Threading;
using KitX.Console.Node;
using KitX.Dashboard.Core;

namespace KitX.Dashboard.App;

public partial class MainWindow : Window
{
    private readonly DashboardCli _cli;
    private DashboardSession? _session;
    private bool _connecting;
    private bool _closed;
    private string? _connectionMessage;
    private string? _invokeFeedback;
    private IReadOnlyList<CapabilityItem> _allCapabilityItems = Array.Empty<CapabilityItem>();

    public MainWindow() : this(DashboardCli.Current ?? DashboardCli.Default)
    {
    }

    public MainWindow(DashboardCli cli)
    {
        _cli = cli;
        InitializeComponent();

        SettingsNodePathBox.Text = cli.ResolveNodePath() ?? string.Empty;
        ShowPage("home");
        ApplySnapshot();

        Opened += OnWindowOpened;
        Closed += OnWindowClosed;
    }

    private async void OnWindowOpened(object? sender, EventArgs e)
    {
        if (_cli.AutoCloseMs > 0)
            DispatcherTimer.RunOnce(Close, TimeSpan.FromMilliseconds(_cli.AutoCloseMs));

        var path = SettingsNodePathBox.Text?.Trim();
        if (!string.IsNullOrWhiteSpace(path))
            await ConnectFromUiAsync();

        if (_cli.AutoInvokeInfo && _session is { IsConnected: true })
            await ShowSystemInfoAsync();
    }

    private async void OnWindowClosed(object? sender, EventArgs e)
    {
        _closed = true;
        var session = _session;
        _session = null;
        if (session is not null)
        {
            try { await session.DisposeAsync(); }
            catch { /* closing path: no UI left to report */ }
        }
    }

    // ------------------------------------------------------------------ navigation

    private void OnNavClick(object? sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string page })
            ShowPage(page);
    }

    private void ShowPage(string page)
    {
        var isHome = page == "home";
        var isDevices = page == "devices";
        var isToolbox = page == "toolbox";
        var isSettings = page == "settings";

        HomePage.IsVisible = isHome;
        DevicesPage.IsVisible = isDevices;
        ToolboxPage.IsVisible = isToolbox;
        SettingsPage.IsVisible = isSettings;

        SetActive(NavHomeButton, isHome);
        SetActive(NavDevicesButton, isDevices);
        SetActive(NavToolboxButton, isToolbox);
        SetActive(NavSettingsButton, isSettings);

        (TopPageTitleText.Text, TopPageSubtitleText.Text) = page switch
        {
            "devices" => ("设备", "本机 Node 与设备身份"),
            "toolbox" => ("工具箱", "由 Node capabilities.list 提供的真实能力目录"),
            "settings" => ("设置", "连接、身份与这一片的边界"),
            _ => ("首页", "你的设备、能力与活动，一屏掌握"),
        };

        MainScrollViewer.Offset = new Vector(0, 0);
    }

    private static void SetActive(Button button, bool active)
    {
        if (active)
        {
            if (!button.Classes.Contains("active"))
                button.Classes.Add("active");
        }
        else
        {
            button.Classes.Remove("active");
        }
    }

    // ------------------------------------------------------------------ connection actions

    private async void OnConnectClick(object? sender, RoutedEventArgs e) => await ConnectFromUiAsync();
    private async void OnDisconnectClick(object? sender, RoutedEventArgs e) => await DisconnectFromUiAsync();
    private async void OnRefreshClick(object? sender, RoutedEventArgs e) => await RefreshFromUiAsync();
    private async void OnShowInfoClick(object? sender, RoutedEventArgs e) => await ShowSystemInfoAsync();

    private async Task ConnectFromUiAsync()
    {
        if (_connecting)
            return;

        var nodePath = SettingsNodePathBox.Text?.Trim();
        if (string.IsNullOrWhiteSpace(nodePath))
        {
            _connectionMessage = "请先填写 kitx-node(.exe) 的路径。";
            ApplySnapshot();
            return;
        }

        _connecting = true;
        _connectionMessage = null;
        _invokeFeedback = null;

        var oldSession = _session;
        _session = null;
        if (oldSession is not null)
        {
            try { await oldSession.DisposeAsync(); }
            catch { /* previous session is gone; start a clean one below */ }
        }

        ApplySnapshot();

        var session = new DashboardSession(nodePath, _cli.DevTestIdentity);
        _session = session;
        try
        {
            await session.ConnectAsync();
            await session.RefreshOverviewAsync();

            var ready = session.ReadyInfo;
            System.Console.WriteLine("[dashboard] connected instanceId=" + (ready?.InstanceId ?? "—")
                + " principal=" + (ready?.Principal?.Id ?? "—")
                + " capabilities=" + (session.Capabilities?.Capabilities.Count.ToString() ?? "—")
                + " grants=" + (session.Grants?.Total.ToString() ?? "—")
                + " isolated=" + (ready?.IsolatedTestIdentity == true ? "true" : "false"));
        }
        catch (Exception exception)
        {
            _connectionMessage = "连接失败：" + DescribeException(exception);
            System.Console.WriteLine("[dashboard] connect failed: " + DescribeException(exception));
            try { await session.DisposeAsync(); }
            catch { }
            if (ReferenceEquals(_session, session))
                _session = null;
        }
        finally
        {
            _connecting = false;
            if (!_closed)
                ApplySnapshot();
        }
    }

    private async Task DisconnectFromUiAsync()
    {
        if (_connecting)
            return;

        var session = _session;
        _session = null;
        _connectionMessage = null;
        _invokeFeedback = null;
        if (session is not null)
        {
            try { await session.DisposeAsync(); }
            catch (Exception exception)
            {
                System.Console.WriteLine("[dashboard] disconnect warning: " + DescribeException(exception));
            }
        }
        System.Console.WriteLine("[dashboard] disconnected");
        ApplySnapshot();
    }

    private async Task RefreshFromUiAsync()
    {
        var session = _session;
        if (_connecting || session is not { IsConnected: true })
        {
            _connectionMessage = "请先连接 Node。";
            ApplySnapshot();
            return;
        }

        try
        {
            await session.RefreshOverviewAsync();
            if (!ReferenceEquals(_session, session))
                return;
            _connectionMessage = null;
            System.Console.WriteLine("[dashboard] refreshed capabilities=" + (session.Capabilities?.Capabilities.Count.ToString() ?? "—")
                + " grants=" + (session.Grants?.Total.ToString() ?? "—")
                + " invocations=" + (session.Invocations?.Total.ToString() ?? "—")
                + " audit=" + (session.Audit?.Total.ToString() ?? "—"));
        }
        catch (Exception exception)
        {
            _connectionMessage = "刷新失败：" + DescribeException(exception);
            System.Console.WriteLine("[dashboard] refresh failed: " + DescribeException(exception));
        }

        if (!_closed)
            ApplySnapshot();
    }

    private async Task ShowSystemInfoAsync()
    {
        var session = _session;
        if (_connecting || session is not { IsConnected: true })
        {
            _connectionMessage = "请先连接 Node。";
            ApplySnapshot();
            return;
        }

        _invokeFeedback = "正在调用 kitx.system.info@1…";
        ApplySnapshot();

        try
        {
            var result = await session.InvokeSystemInfoAsync();
            if (!ReferenceEquals(_session, session))
                return;

            _invokeFeedback = FormatInvokeResult(result);
            System.Console.WriteLine("[dashboard] system.info status=" + result.Status
                + " error=" + (result.Error?.Code ?? "—")
                + " invocationId=" + result.InvocationId);

            try
            {
                await session.RefreshOverviewAsync();
                if (ReferenceEquals(_session, session))
                    _connectionMessage = null;
            }
            catch (Exception exception)
            {
                _connectionMessage = "调用后刷新失败：" + DescribeException(exception);
            }
        }
        catch (Exception exception)
        {
            _invokeFeedback = "调用失败：" + DescribeException(exception);
            System.Console.WriteLine("[dashboard] system.info transport failure: " + DescribeException(exception));
        }

        if (!_closed)
            ApplySnapshot();
    }

    // ------------------------------------------------------------------ state -> UI

    private void ApplySnapshot()
    {
        if (_closed)
            return;

        var session = _session;
        var connected = !_connecting && session is { IsConnected: true };
        var ready = connected ? session!.ReadyInfo : null;
        var principal = ready?.Principal;
        var capabilities = connected ? session!.Capabilities : null;
        var grants = connected ? session!.Grants : null;
        var invocationResult = connected ? session!.Invocations : null;
        var audit = connected ? session!.Audit : null;

        var capabilityCount = capabilities?.Capabilities.Count ?? ready?.CapabilityCount;
        var grantTotal = grants?.Total ?? (ready?.GrantCount is int readyGrants ? readyGrants : null);
        var activeGrants = connected ? session!.ActiveGrantCount : 0;

        var statusText = _connecting ? "正在连接" : connected ? "Node 在线" : "Node 未连接";
        ConnectionStatusText.Text = statusText;
        ConnectionStatusDot.Fill = BrushOf(connected ? "#199269" : _connecting ? "#D5912D" : "#9BA9BC");
        ConnectionStatusBadge.Background = BrushOf(connected ? "#E9F7F2" : _connecting ? "#FFF4DE" : "#F1F5FA");

        SidebarNodeText.Text = _connecting ? "正在连接 Node…" : connected ? "Node 已连接" : "Node 未连接";
        SidebarNodeSubText.Text = connected
            ? (principal?.Id ?? "—") + " · " + (capabilityCount?.ToString() ?? "—") + " 项能力"
            : _connecting ? "等待 Node ready…" : "在设置中连接本机 Node";
        SidebarNodeDot.Fill = BrushOf(connected ? "#199269" : _connecting ? "#D5912D" : "#9BA9BC");

        var devIdentityActive = !string.IsNullOrWhiteSpace(_cli.DevTestIdentity) || ready?.IsolatedTestIdentity == true;
        DevTestBanner.IsVisible = devIdentityActive;
        if (devIdentityActive)
        {
            var devLabel = _cli.DevTestIdentity ?? ready?.Principal?.Id ?? "unknown";
            DevTestBannerText.Text = "DEV / TEST · 隔离测试身份 " + devLabel + " · 仅开发验证";
        }

        TopRefreshButton.IsEnabled = connected && !_connecting;
        SettingsRefreshButton.IsEnabled = connected && !_connecting;
        SettingsDisconnectButton.IsEnabled = session is not null && !_connecting;
        SettingsConnectButton.IsEnabled = !_connecting;
        SettingsConnectButton.Content = _connecting ? "连接中…" : connected ? "重新连接" : "连接 Node";
        SettingsNodePathBox.IsEnabled = !_connecting;

        var settingsMessage = _connecting
            ? "正在连接 Node…"
            : _connectionMessage ?? (connected && ready is not null
                ? "已连接 · " + ready.InstanceId + " · protocol " + ready.Protocol
                : "尚未连接");
        SettingsConnectionMessageText.Text = settingsMessage;
        SettingsConnectionMessageText.Foreground = BrushOf(_connectionMessage is not null ? "#B4473D" : "#66768C");

        SettingsIdentityValueText.Text = connected && principal is not null
            ? principal.Id
            : devIdentityActive ? "DEV/TEST" : "u-local";
        SettingsIdentityDetailText.Text = connected && ready is not null && principal is not null
            ? principal.Kind + (ready.IsolatedTestIdentity ? " · 隔离测试身份" : " · 本机默认身份")
            : devIdentityActive
                ? "显式 DEV/TEST 开关（未连接）：仅开发验证，非生产身份"
                : "默认 u-local · grants=0 时不授予调用权限";

        // ---- home hero + metrics ----
        HeroStatusBadgeText.Text = _connecting
            ? "正在连接本机 Node…"
            : connected
                ? "本机 Node 在线 · " + (principal?.Id ?? "—")
                : "等待连接本机 Node";
        HeroSubtitleText.Text = connected
            ? (capabilityCount?.ToString() ?? "—") + " 项能力已经就绪。让设备与工具在你的工作台里各就各位。"
            : _connecting
                ? "正在等待本机 Node 的 ready 帧…"
                : "连接本机 Node，Dashboard 会在这里展示真实的状态、能力与活动。";

        HomeNodeStateText.Text = _connecting ? "连接中" : connected ? "已连接" : "未连接";
        HomeNodeDetailText.Text = connected && ready is not null
            ? "protocol " + ready.Protocol + " · Node " + ready.NodeVersion
            : _connecting ? "等待 Node ready…" : _connectionMessage ?? "在设置中连接本机 Node";
        HomeNodeDot.Fill = BrushOf(connected ? "#199269" : _connecting ? "#D5912D" : "#9BA9BC");

        HomeIdentityText.Text = connected ? principal?.Id ?? "—" : "—";
        HomeIdentityDetailText.Text = connected
            ? (principal?.Kind ?? "principal") + (ready?.IsolatedTestIdentity == true ? " · 隔离测试身份" : " · 本机默认身份")
            : "尚未连接";

        HomeCapabilityCountText.Text = connected ? (capabilityCount?.ToString() ?? "—") : "—";
        HomeCapabilityDetailText.Text = connected ? "capabilities.list 返回" : "capabilities.list";

        HomeGrantCountText.Text = connected ? (grantTotal?.ToString() ?? "—") : "—";
        HomeGrantDetailText.Text = connected
            ? "生效 " + activeGrants + " / 总 " + (grantTotal?.ToString() ?? "—")
            : "grants.list";

        HomeInvokeResultCard.IsVisible = !string.IsNullOrWhiteSpace(_invokeFeedback);
        HomeInvokeResultText.Text = _invokeFeedback ?? string.Empty;

        HomeDeviceStateText.Text = connected ? "在线" : _connecting ? "连接中" : "未连接";
        HomeDeviceStateText.Foreground = BrushOf(connected ? "#15805E" : "#66768C");
        HomeInstanceIdText.Text = connected && ready is not null ? ready.InstanceId : "—";
        HomeDeviceProtocolText.Text = connected && ready is not null
            ? ready.NodeVersion + " · p" + ready.Protocol
            : "—";
        HomeDevicePrincipalText.Text = connected ? principal?.Id ?? "—" : "—";

        // ---- devices page ----
        DevicesTitleText.Text = connected ? "本机设备 · " + (principal?.Id ?? "—") : "等待连接";
        DevicesSubtitleText.Text = connected && ready is not null
            ? ready.InstanceId + " · " + ready.NodeVersion
            : "连接 Node 后，这里显示真实设备身份与就绪信息。";
        DevicesStateText.Text = connected ? "已连接" : _connecting ? "连接中" : "未连接";
        DevicesStateText.Foreground = BrushOf(connected ? "#15805E" : "#66768C");
        DevicesInstanceIdText.Text = connected && ready is not null ? ready.InstanceId : "—";
        DevicesNodeVersionText.Text = connected && ready is not null ? ready.NodeVersion : "—";
        DevicesStandardVersionText.Text = connected && ready is not null ? ready.StandardVersion : "—";
        DevicesProtocolText.Text = connected && ready is not null ? ready.Protocol.ToString() : "—";
        DevicesPrincipalText.Text = connected ? principal?.Id ?? "—" : "—";
        DevicesPrincipalKindText.Text = connected ? principal?.Kind ?? "—" : "—";
        DevicesAccountText.Text = connected && principal is not null
            ? (principal.AccountId ?? "未报告") + " / " + (principal.DeviceId ?? "未报告")
            : "—";
        DevicesIdentityText.Text = connected && ready is not null
            ? (ready.IsolatedTestIdentity ? "隔离测试身份（DEV/TEST）" : "u-local 本机默认身份")
            : "—";
        DevicesCountsText.Text = connected
            ? (capabilityCount?.ToString() ?? "—") + " 项能力 · " + (grantTotal?.ToString() ?? "—")
              + " 个 grant（生效 " + activeGrants + "）"
            : "—";

        UpdateActivity(connected, invocationResult, audit);
        UpdateCapabilityCatalogue(connected, capabilities);
    }

    private void UpdateActivity(bool connected, NodeInvocationsListResult? invocations, NodeAuditListResult? audit)
    {
        var rows = new List<ActivityItem>();

        if (connected && invocations is not null)
        {
            foreach (var item in invocations.Invocations.Take(4))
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
                    BadgeBackground = BrushOf(isSuccess ? "#E8F7F1" : "#FDECEA"),
                    BadgeForeground = BrushOf(isSuccess ? "#15805E" : "#B4473D"),
                });
            }
        }

        if (rows.Count == 0)
        {
            rows.Add(new ActivityItem
            {
                Index = "—",
                Title = "暂无活动",
                Detail = connected
                    ? "点击“查看本机信息”后，调用与审计摘要会记录在这里。"
                    : "连接 Node 后显示最近的调用摘要。",
                BadgeText = "待开始",
                BadgeBackground = BrushOf("#EEF3FA"),
                BadgeForeground = BrushOf("#66768C"),
            });
        }

        HomeActivityList.ItemsSource = rows;
        HomeActivitySummaryText.Text = connected
            ? "invocations " + (invocations?.Total ?? 0) + " · audit " + (audit?.Total ?? 0)
            : "等待连接";
    }

    private void UpdateCapabilityCatalogue(bool connected, NodeCapabilitiesResult? capabilities)
    {
        if (!connected || capabilities is null)
        {
            _allCapabilityItems = Array.Empty<CapabilityItem>();
            ApplyCapabilityFilter();
            return;
        }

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
                Index = (rows.Count + 1).ToString("00"),
                Title = title,
                Summary = summary,
                Meta = meta,
                BadgeText = badgeText,
                BadgeBackground = BrushOf(badgeBackground),
                BadgeForeground = BrushOf(badgeForeground),
                SearchText = title + " " + summary + " " + meta,
            });
        }

        _allCapabilityItems = rows;
        ApplyCapabilityFilter();
    }

    private void OnToolboxSearchChanged(object? sender, TextChangedEventArgs e) => ApplyCapabilityFilter();

    private void ApplyCapabilityFilter()
    {
        var connected = !_connecting && _session is { IsConnected: true };
        if (!connected)
        {
            ToolboxSearchBox.IsEnabled = false;
            ToolboxCountText.Text = "尚未连接 Node";
            ToolboxCapabilityList.ItemsSource = Array.Empty<CapabilityItem>();
            ToolboxEmptyPanel.IsVisible = true;
            ToolboxEmptyText.Text = "连接 Node 后加载能力目录。";
            return;
        }

        ToolboxSearchBox.IsEnabled = true;
        var query = ToolboxSearchBox.Text?.Trim() ?? string.Empty;
        var filtered = query.Length == 0
            ? _allCapabilityItems.ToList()
            : _allCapabilityItems.Where(item => item.SearchText.Contains(query, StringComparison.OrdinalIgnoreCase)).ToList();

        ToolboxCapabilityList.ItemsSource = filtered;
        ToolboxEmptyPanel.IsVisible = filtered.Count == 0;

        if (query.Length == 0)
        {
            ToolboxCountText.Text = "共 " + _allCapabilityItems.Count + " 项能力";
            ToolboxEmptyText.Text = _allCapabilityItems.Count == 0 ? "Node 没有返回能力。" : string.Empty;
        }
        else
        {
            ToolboxCountText.Text = "共 " + _allCapabilityItems.Count + " 项能力 · 匹配 " + filtered.Count;
            ToolboxEmptyText.Text = filtered.Count == 0 ? "没有匹配的能力，试试清空搜索。" : string.Empty;
        }
    }

    // ------------------------------------------------------------------ formatting helpers

    private static IBrush BrushOf(string hex) => new SolidColorBrush(Color.Parse(hex));

    private static string DescribeException(Exception exception) =>
        exception is NodeIpcException ipc
            ? ipc.Code + ": " + ipc.Message
            : exception.GetType().Name + ": " + exception.Message;

    private static string FormatInvokeResult(NodeInvokeResult result)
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
}
