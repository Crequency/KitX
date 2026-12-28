using System.Text.Json;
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
    private readonly DashboardController _controller;
    private bool _uiReady;
    private bool _closed;

    private IReadOnlyList<CapabilityItem> _allCapabilityItems = Array.Empty<CapabilityItem>();
    private string? _selectedCapabilityKey;
    private string? _inputCapabilityKey;
    private bool _suppressCapabilitySelection;
    private bool _suppressToolboxInput;

    private static readonly JsonElement EmptyObjectInput = JsonDocument.Parse("{}").RootElement.Clone();
    private static readonly JsonElement SystemInfoPrefill = JsonDocument.Parse("{\"includeProcess\":false}").RootElement.Clone();

    public MainWindow() : this(DashboardCli.Current ?? DashboardCli.Default)
    {
    }

    public MainWindow(DashboardCli cli)
    {
        _cli = cli;
        _controller = new DashboardController();
        InitializeComponent();
        _uiReady = true;

        _controller.Changed += OnControllerChanged;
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

        if (_cli.AutoInvokeInfo && _controller.GetSnapshot().IsConnected)
            await ShowSystemInfoAsync();

        if (_cli.AutoToolboxInfo && _controller.GetSnapshot().IsConnected)
            await ShowToolboxInfoAutomaticallyAsync();
    }

    private async void OnWindowClosed(object? sender, EventArgs e)
    {
        _closed = true;
        _controller.Changed -= OnControllerChanged;
        try { await _controller.DisposeAsync(); }
        catch (Exception exception)
        {
            System.Console.WriteLine("[dashboard] close dispose warning: " + DashboardController.DescribeException(exception));
        }
    }

    // ------------------------------------------------------------------ controller notifications

    private void OnControllerChanged(object? sender, EventArgs e)
    {
        if (_closed || !_uiReady)
            return;

        if (Dispatcher.UIThread.CheckAccess())
            ApplySnapshot();
        else
            Dispatcher.UIThread.Post(() =>
            {
                if (!_closed)
                    ApplySnapshot();
            });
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
            "toolbox" => ("工具箱", "选择能力、编辑 JSON 输入并调用真实 Node"),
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

    // ------------------------------------------------------------------ controller actions

    private async void OnConnectClick(object? sender, RoutedEventArgs e) => await ConnectFromUiAsync();
    private async void OnDisconnectClick(object? sender, RoutedEventArgs e) => await DisconnectFromUiAsync();
    private async void OnRefreshClick(object? sender, RoutedEventArgs e) => await RefreshFromUiAsync();
    private async void OnShowInfoClick(object? sender, RoutedEventArgs e) => await ShowSystemInfoAsync();
    private async void OnToolboxInvokeClick(object? sender, RoutedEventArgs e) => await InvokeSelectedToolboxAsync();

    private async Task ConnectFromUiAsync()
    {
        var ok = await _controller.ConnectAsync(SettingsNodePathBox.Text ?? string.Empty, _cli.DevTestIdentity);
        var snapshot = _controller.GetSnapshot();
        if (ok)
        {
            var ready = snapshot.ReadyInfo;
            System.Console.WriteLine("[dashboard] connected instanceId=" + (ready?.InstanceId ?? "—")
                + " principal=" + (ready?.Principal?.Id ?? "—")
                + " capabilities=" + (snapshot.Capabilities?.Capabilities.Count.ToString() ?? "—")
                + " grants=" + (snapshot.Grants?.Total.ToString() ?? "—")
                + " isolated=" + (ready?.IsolatedTestIdentity == true ? "true" : "false"));
        }
        else if (snapshot.ConnectionMessage is not null)
        {
            System.Console.WriteLine("[dashboard] connect failed: " + snapshot.ConnectionMessage);
        }
        if (!_closed)
            ApplySnapshot();
    }

    private async Task DisconnectFromUiAsync()
    {
        await _controller.DisconnectAsync();
        System.Console.WriteLine("[dashboard] disconnected");
        if (!_closed)
            ApplySnapshot();
    }

    private async Task RefreshFromUiAsync()
    {
        var ok = await _controller.RefreshAsync();
        var snapshot = _controller.GetSnapshot();
        if (ok)
        {
            System.Console.WriteLine("[dashboard] refreshed capabilities=" + (snapshot.Capabilities?.Capabilities.Count.ToString() ?? "—")
                + " grants=" + (snapshot.Grants?.Total.ToString() ?? "—")
                + " invocations=" + (snapshot.Invocations?.Total.ToString() ?? "—")
                + " audit=" + (snapshot.Audit?.Total.ToString() ?? "—"));
        }
        else if (snapshot.OperationMessage is not null)
        {
            System.Console.WriteLine("[dashboard] refresh: " + snapshot.OperationMessage);
        }
        if (!_closed)
            ApplySnapshot();
    }

    private async Task ShowSystemInfoAsync()
    {
        await _controller.InvokeAsync("kitx.system.info", 1, EmptyObjectInput);
        var snapshot = _controller.GetSnapshot();
        if (snapshot.LastInvoke is { } result)
        {
            System.Console.WriteLine("[dashboard] system.info status=" + result.Status
                + " error=" + (result.Error?.Code ?? "—")
                + " invocationId=" + result.InvocationId);
        }
        else if (snapshot.OperationMessage is not null)
        {
            System.Console.WriteLine("[dashboard] system.info blocked: " + snapshot.OperationMessage);
        }
        if (!_closed)
            ApplySnapshot();
    }

    /// <summary>Local UI verification only: select kitx.system.info in the real Toolbox list,
    /// use its prefilled JSON example, and invoke via the same button handler path.</summary>
    private async Task ShowToolboxInfoAutomaticallyAsync()
    {
        ShowPage("toolbox");
        ApplySnapshot();
        var item = _allCapabilityItems.FirstOrDefault(row => row.Key == "kitx.system.info@1");
        if (item is null)
        {
            System.Console.WriteLine("[dashboard] auto-toolbox-info failed: kitx.system.info@1 not in list");
            return;
        }

        ToolboxCapabilityList.SelectedItem = item;
        if (_selectedCapabilityKey != item.Key)
        {
            _selectedCapabilityKey = item.Key;
            EnsureInputForSelection(_controller.GetSnapshot());
            RenderSelectedCapability(_controller.GetSnapshot());
        }
        ApplySnapshot();
        System.Console.WriteLine("[dashboard] auto-toolbox-info selected=" + (_selectedCapabilityKey ?? "—")
            + " prefill=" + (ToolboxInputBox.Text ?? string.Empty).Replace("\n", " "));
        await InvokeSelectedToolboxAsync();
    }

    private async Task InvokeSelectedToolboxAsync()
    {
        var snapshot = _controller.GetSnapshot();
        if (!snapshot.IsConnected || _selectedCapabilityKey is null)
            return;

        var capability = FindCapability(snapshot, _selectedCapabilityKey);
        if (capability is null || !capability.Available || DashboardController.RequiresApproval(capability))
        {
            RenderSelectedCapability(snapshot);
            return;
        }
        if (!TryParseToolboxInput(out var input))
            return;

        await _controller.InvokeAsync(capability.Capability, capability.Major, input);
        var after = _controller.GetSnapshot();
        if (after.LastInvoke is { } result && after.LastInvokeCapability == _selectedCapabilityKey)
        {
            System.Console.WriteLine("[dashboard] invoke " + after.LastInvokeCapability
                + " status=" + result.Status
                + " error=" + (result.Error?.Code ?? "—")
                + " invocationId=" + result.InvocationId);
        }
        else if (after.OperationMessage is not null)
        {
            System.Console.WriteLine("[dashboard] invoke blocked: " + after.OperationMessage);
        }
        if (!_closed)
            ApplySnapshot();
    }

    // ------------------------------------------------------------------ state -> UI

    private void ApplySnapshot()
    {
        if (_closed || !_uiReady)
            return;

        var snapshot = _controller.GetSnapshot();
        var connected = snapshot.IsConnected;
        var ready = snapshot.ReadyInfo;
        var principal = ready?.Principal;
        var capabilities = snapshot.Capabilities;
        var grants = snapshot.Grants;
        var capabilityCount = capabilities?.Capabilities.Count ?? ready?.CapabilityCount;
        long? grantTotal = grants?.Total ?? (ready?.GrantCount is int readyGrants ? readyGrants : null);
        var activeGrants = snapshot.ActiveGrantCount;
        var isConnecting = snapshot.IsConnecting;
        var broken = !connected && !isConnecting && snapshot.State == NodeConnectionState.Faulted;
        var connectionMessage = snapshot.ConnectionMessage;
        var operationMessage = snapshot.OperationMessage;

        var statusText = isConnecting ? "正在连接" : connected ? "Node 在线" : broken ? "Node 已掉线" : "Node 未连接";
        ConnectionStatusText.Text = statusText;
        ConnectionStatusDot.Fill = BrushOf(connected ? "#199269" : isConnecting ? "#D5912D" : broken ? "#B4473D" : "#9BA9BC");
        ConnectionStatusBadge.Background = BrushOf(connected ? "#E9F7F2" : isConnecting ? "#FFF4DE" : broken ? "#FDECEA" : "#F1F5FA");

        SidebarNodeText.Text = isConnecting ? "正在连接 Node…" : connected ? "Node 已连接" : broken ? "Node 已掉线" : "Node 未连接";
        SidebarNodeSubText.Text = connected
            ? (principal?.Id ?? "—") + " · " + (capabilityCount?.ToString() ?? "—") + " 项能力"
            : isConnecting ? "等待 Node ready…" : connectionMessage ?? "在设置中连接本机 Node";
        SidebarNodeDot.Fill = BrushOf(connected ? "#199269" : isConnecting ? "#D5912D" : broken ? "#B4473D" : "#9BA9BC");

        var devLabel = _cli.DevTestIdentity ?? snapshot.DevTestIdentity;
        var devIdentityActive = !string.IsNullOrWhiteSpace(devLabel) || ready?.IsolatedTestIdentity == true;
        DevTestBanner.IsVisible = devIdentityActive;
        if (devIdentityActive)
            DevTestBannerText.Text = "DEV / TEST · 隔离测试身份 " + (devLabel ?? ready?.Principal?.Id ?? "unknown") + " · 仅开发验证";

        TopRefreshButton.IsEnabled = connected && !snapshot.IsBusy;
        SettingsRefreshButton.IsEnabled = connected && !snapshot.IsBusy;
        SettingsDisconnectButton.IsEnabled = snapshot.HasSession || isConnecting;
        SettingsDisconnectButton.Content = isConnecting ? "取消连接" : "断开";
        SettingsConnectButton.IsEnabled = !isConnecting;
        SettingsConnectButton.Content = isConnecting ? "连接中…" : connected ? "重新连接" : "连接 Node";
        SettingsNodePathBox.IsEnabled = !isConnecting;

        var settingsMessage = connectionMessage ?? operationMessage;
        if (settingsMessage is null)
            settingsMessage = isConnecting ? "正在连接 Node…"
                : connected && ready is not null ? "已连接 · " + ready.InstanceId + " · protocol " + ready.Protocol
                : "尚未连接";
        SettingsConnectionMessageText.Text = settingsMessage;
        SettingsConnectionMessageText.Foreground = BrushOf(connectionMessage is not null || operationMessage is not null ? "#B4473D" : "#66768C");

        SettingsIdentityValueText.Text = connected && principal is not null
            ? principal.Id
            : devIdentityActive ? "DEV/TEST" : "u-local";
        SettingsIdentityDetailText.Text = connected && ready is not null && principal is not null
            ? principal.Kind + (ready.IsolatedTestIdentity ? " · 隔离测试身份" : " · 本机默认身份")
            : devIdentityActive
                ? "显式 DEV/TEST 开关（未连接）：仅开发验证，非生产身份"
                : "默认 u-local · grants=0 时不授予调用权限";

        // ---- home hero + metrics ----
        HeroStatusBadgeText.Text = isConnecting
            ? "正在连接本机 Node…"
            : connected ? "本机 Node 在线 · " + (principal?.Id ?? "—") : broken ? "Node 已掉线" : "等待连接本机 Node";
        HeroSubtitleText.Text = connected
            ? (capabilityCount?.ToString() ?? "—") + " 项能力已经就绪。让设备与工具在你的工作台里各就各位。"
            : isConnecting ? "正在等待本机 Node 的 ready 帧…"
            : connectionMessage ?? "连接本机 Node，Dashboard 会在这里展示真实的状态、能力与活动。";

        HomeNodeStateText.Text = isConnecting ? "连接中" : connected ? "已连接" : broken ? "已掉线" : "未连接";
        HomeNodeDetailText.Text = connected && ready is not null
            ? operationMessage ?? "protocol " + ready.Protocol + " · Node " + ready.NodeVersion
            : isConnecting ? "等待 Node ready…" : connectionMessage ?? "在设置中连接本机 Node";
        HomeNodeDot.Fill = BrushOf(connected ? "#199269" : isConnecting ? "#D5912D" : broken ? "#B4473D" : "#9BA9BC");

        HomeIdentityText.Text = connected ? principal?.Id ?? "—" : "—";
        HomeIdentityDetailText.Text = connected
            ? (principal?.Kind ?? "principal") + (ready?.IsolatedTestIdentity == true ? " · 隔离测试身份" : " · 本机默认身份")
            : "尚未连接";

        HomeCapabilityCountText.Text = connected ? capabilityCount?.ToString() ?? "—" : "—";
        HomeCapabilityDetailText.Text = connected ? "capabilities.list 返回" : "capabilities.list";

        HomeGrantCountText.Text = connected ? grantTotal?.ToString() ?? "—" : "—";
        HomeGrantDetailText.Text = connected
            ? "生效 " + activeGrants + " / 总 " + (grantTotal?.ToString() ?? "—")
            : "grants.list";

        if (snapshot.LastInvoke is { } lastInvoke)
        {
            HomeInvokeResultCard.IsVisible = true;
            HomeInvokeResultTitleText.Text = DashboardPresentation.FormatLastInvokeTitle(snapshot.LastInvokeCapability);
            HomeInvokeResultText.Text = DashboardPresentation.FormatInvokeText(lastInvoke);
        }
        else if (snapshot.IsInvoking)
        {
            HomeInvokeResultCard.IsVisible = true;
            HomeInvokeResultTitleText.Text = "正在调用 · " + (snapshot.LastInvokeCapability ?? "能力");
            HomeInvokeResultText.Text = "正在调用 " + (snapshot.LastInvokeCapability ?? "能力") + "…";
        }
        else
        {
            HomeInvokeResultCard.IsVisible = false;
            HomeInvokeResultText.Text = string.Empty;
        }

        HomeDeviceStateText.Text = connected ? "在线" : broken ? "已掉线" : "未连接";
        HomeDeviceStateText.Foreground = BrushOf(connected ? "#15805E" : broken ? "#B4473D" : "#66768C");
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
        DevicesStateText.Text = connected ? "已连接" : isConnecting ? "连接中" : broken ? "已掉线" : "未连接";
        DevicesStateText.Foreground = BrushOf(connected ? "#15805E" : broken ? "#B4473D" : "#66768C");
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

        UpdateActivity(snapshot);
        UpdateToolbox(snapshot);
    }

    private void UpdateActivity(DashboardStateSnapshot snapshot)
    {
        HomeActivityList.ItemsSource = DashboardPresentation.BuildActivity(snapshot);
        HomeActivitySummaryText.Text = snapshot.IsConnected
            ? "invocations " + (snapshot.Invocations?.Total ?? 0) + " · audit " + (snapshot.Audit?.Total ?? 0)
            : "等待连接";
    }

    // ------------------------------------------------------------------ toolbox

    private void UpdateToolbox(DashboardStateSnapshot snapshot)
    {
        if (!snapshot.IsConnected)
        {
            _allCapabilityItems = Array.Empty<CapabilityItem>();
            _selectedCapabilityKey = null;
            _inputCapabilityKey = null;
            _suppressCapabilitySelection = true;
            ToolboxCapabilityList.ItemsSource = _allCapabilityItems;
            ToolboxCapabilityList.SelectedItem = null;
            _suppressCapabilitySelection = false;
            ToolboxSearchBox.IsEnabled = false;
            ToolboxCountText.Text = snapshot.IsConnecting ? "正在连接 Node…" : "尚未连接 Node";
            ToolboxEmptyPanel.IsVisible = true;
            ToolboxEmptyText.Text = snapshot.IsConnecting ? "正在读取能力目录…" : "连接 Node 后加载能力目录。";
            ToolboxDetailPlaceholderText.IsVisible = true;
            ToolboxDetailPlaceholderText.Text = "连接 Node 后从左侧选择能力，查看详情并试调用。";
            ToolboxDetailPanel.IsVisible = false;
            ToolboxGateNoticeText.IsVisible = false;
            ToolboxResultPanel.IsVisible = false;
            ToolboxBusyText.Text = string.Empty;
            ToolboxInvokeButton.IsEnabled = false;
            _suppressToolboxInput = true;
            ToolboxInputBox.Text = string.Empty;
            _suppressToolboxInput = false;
            ToolboxValidationText.Text = string.Empty;
            return;
        }

        ToolboxSearchBox.IsEnabled = true;
        _allCapabilityItems = DashboardPresentation.BuildCapabilities(snapshot.Capabilities);
        if (_selectedCapabilityKey is not null && !_allCapabilityItems.Any(i => i.Key == _selectedCapabilityKey))
            _selectedCapabilityKey = null;
        if (_selectedCapabilityKey is null && _allCapabilityItems.Count > 0)
        {
            var preferred = _allCapabilityItems.FirstOrDefault(i => i.Key == "kitx.system.info@1")
                            ?? _allCapabilityItems.FirstOrDefault(i => i.BadgeText == "可用")
                            ?? _allCapabilityItems[0];
            _selectedCapabilityKey = preferred.Key;
        }

        ApplyCapabilityFilter(snapshot);
        EnsureInputForSelection(snapshot);
        RenderSelectedCapability(snapshot);
    }

    private void ApplyCapabilityFilter(DashboardStateSnapshot snapshot)
    {
        if (!snapshot.IsConnected)
            return;

        var query = ToolboxSearchBox.Text?.Trim() ?? string.Empty;
        var filtered = query.Length == 0
            ? _allCapabilityItems.ToList()
            : _allCapabilityItems.Where(item => item.SearchText.Contains(query, StringComparison.OrdinalIgnoreCase)).ToList();

        _suppressCapabilitySelection = true;
        ToolboxCapabilityList.ItemsSource = filtered;
        var selected = _selectedCapabilityKey is null
            ? null
            : filtered.FirstOrDefault(item => item.Key == _selectedCapabilityKey);
        ToolboxCapabilityList.SelectedItem = selected;
        _suppressCapabilitySelection = false;

        if (selected is null)
        {
            _selectedCapabilityKey = null;
            _inputCapabilityKey = null;
        }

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

    private void OnToolboxSearchChanged(object? sender, TextChangedEventArgs e)
    {
        if (!_uiReady || _closed || _suppressCapabilitySelection)
            return;
        ApplySnapshot();
    }

    private void OnCapabilitySelectionChanged(object? sender, SelectionChangedEventArgs e)
    {
        if (!_uiReady || _closed || _suppressCapabilitySelection)
            return;
        var key = (ToolboxCapabilityList.SelectedItem as CapabilityItem)?.Key;
        if (key == _selectedCapabilityKey)
            return;

        _selectedCapabilityKey = key;
        if (key is null)
            _inputCapabilityKey = null;
        var snapshot = _controller.GetSnapshot();
        EnsureInputForSelection(snapshot);
        RenderSelectedCapability(snapshot);
    }

    private void EnsureInputForSelection(DashboardStateSnapshot snapshot)
    {
        if (_selectedCapabilityKey is null || _inputCapabilityKey == _selectedCapabilityKey)
            return;
        var capability = FindCapability(snapshot, _selectedCapabilityKey);
        if (capability is null)
            return;

        _inputCapabilityKey = _selectedCapabilityKey;
        _suppressToolboxInput = true;
        ToolboxInputBox.Text = DefaultInputFor(capability);
        _suppressToolboxInput = false;
        ToolboxValidationText.Text = string.Empty;
    }

    private void OnToolboxInputChanged(object? sender, TextChangedEventArgs e)
    {
        if (!_uiReady || _closed || _suppressToolboxInput || _selectedCapabilityKey is null)
            return;
        TryParseToolboxInput(out _);
    }

    private bool TryParseToolboxInput(out JsonElement input)
    {
        input = default;
        var text = ToolboxInputBox.Text ?? string.Empty;
        if (string.IsNullOrWhiteSpace(text))
        {
            ToolboxValidationText.Text = "请输入 JSON object，例如 {}。";
            return false;
        }
        try
        {
            using var document = JsonDocument.Parse(text);
            if (document.RootElement.ValueKind != JsonValueKind.Object)
            {
                ToolboxValidationText.Text = "JSON 输入必须是一个 object（{ ... }）。";
                return false;
            }
            input = document.RootElement.Clone();
            ToolboxValidationText.Text = string.Empty;
            return true;
        }
        catch (JsonException exception)
        {
            ToolboxValidationText.Text = "JSON 解析失败：" + exception.Message;
            return false;
        }
    }

    private static string DefaultInputFor(NodeCapabilityInfo capability) =>
        capability.Capability == "kitx.system.info" && capability.Major == 1
            ? "{\n  \"includeProcess\": false\n}"
            : "{}";

    private static string KeyOf(NodeCapabilityInfo capability) => capability.Capability + "@" + capability.Major;

    private static NodeCapabilityInfo? FindCapability(DashboardStateSnapshot snapshot, string key) =>
        snapshot.Capabilities?.Capabilities.FirstOrDefault(capability => KeyOf(capability) == key);

    private void RenderSelectedCapability(DashboardStateSnapshot snapshot)
    {
        var capability = snapshot.IsConnected && _selectedCapabilityKey is not null
            ? FindCapability(snapshot, _selectedCapabilityKey)
            : null;
        var item = _selectedCapabilityKey is null
            ? null
            : _allCapabilityItems.FirstOrDefault(row => row.Key == _selectedCapabilityKey);

        if (capability is null || item is null)
        {
            ToolboxDetailPlaceholderText.IsVisible = true;
            ToolboxDetailPlaceholderText.Text = snapshot.IsConnected
                ? "从左侧选择一个能力，查看详情并试调用。"
                : "连接 Node 后从左侧选择能力，查看详情并试调用。";
            ToolboxDetailPanel.IsVisible = false;
            ToolboxInvokeButton.IsEnabled = false;
            ToolboxBusyText.Text = string.Empty;
            return;
        }

        ToolboxDetailPlaceholderText.IsVisible = false;
        ToolboxDetailPanel.IsVisible = true;
        ToolboxDetailTitleText.Text = item.Title;
        ToolboxDetailSummaryText.Text = item.Summary;
        ToolboxDetailBadgeText.Text = item.BadgeText;
        ToolboxDetailBadgeText.Foreground = item.BadgeForeground;

        ToolboxDetailEffectsText.Text = string.IsNullOrWhiteSpace(capability.Effects) ? "未返回" : capability.Effects!;
        ToolboxDetailApprovalText.Text = (string.IsNullOrWhiteSpace(capability.Approval) ? "未返回" : capability.Approval!)
            + (DashboardController.RequiresApproval(capability) ? " · Dashboard 不执行审批流" : string.Empty);
        ToolboxDetailProviderText.Text = (string.IsNullOrWhiteSpace(capability.ProviderId) ? "未返回" : capability.ProviderId!)
            + (string.IsNullOrWhiteSpace(capability.ProviderVersion) ? string.Empty : " · version " + capability.ProviderVersion)
            + (string.IsNullOrWhiteSpace(capability.ContractDigest) ? string.Empty : " · digest " + capability.ContractDigest);
        ToolboxDetailPermissionsText.Text = capability.Permissions.Count == 0
            ? "无（permissions=[]）"
            : string.Join("\n", capability.Permissions.Select(permission =>
                "• " + permission.Scope + (string.IsNullOrWhiteSpace(permission.Resource) ? string.Empty : " → " + permission.Resource)));

        var flags = new List<string> { "available=" + (capability.Available ? "true" : "false") };
        if (capability.TestOnly) flags.Add("testOnly=true");
        if (capability.Deprecated) flags.Add("deprecated=true");
        if (capability.Experimental) flags.Add("experimental=true");
        if (!string.IsNullOrWhiteSpace(capability.UnavailableReason)) flags.Add("unavailableReason=" + capability.UnavailableReason);
        ToolboxDetailFlagsText.Text = string.Join(" · ", flags);

        string? gateNotice = null;
        if (!capability.Available)
            gateNotice = "该能力当前不可用：" + (string.IsNullOrWhiteSpace(capability.UnavailableReason) ? "available=false" : capability.UnavailableReason);
        else if (DashboardController.RequiresApproval(capability))
            gateNotice = "该能力声明 approval=required；Dashboard 不提供审批/授权流程，请到 Console 中处理。";
        if (gateNotice is null && snapshot.OperationMessage is not null)
            gateNotice = snapshot.OperationMessage;
        ToolboxGateNoticeText.Text = gateNotice ?? string.Empty;
        ToolboxGateNoticeText.IsVisible = !string.IsNullOrWhiteSpace(gateNotice);

        ToolboxInvokeButton.IsEnabled = snapshot.IsConnected && capability.Available
            && !DashboardController.RequiresApproval(capability) && !snapshot.IsBusy;
        ToolboxBusyText.Text = snapshot.IsInvoking ? "正在调用能力…"
            : snapshot.IsRefreshing ? "正在刷新概览…"
            : snapshot.IsConnecting ? "正在连接 Node…" : string.Empty;

        if (snapshot.LastInvoke is { } result && snapshot.LastInvokeCapability == _selectedCapabilityKey)
        {
            ToolboxResultPanel.IsVisible = true;
            ToolboxResultTitleText.Text = DashboardPresentation.FormatLastInvokeTitle(snapshot.LastInvokeCapability);
            ToolboxResultStatusText.Text = result.Status;
            ToolboxResultStatusText.Foreground = BrushOf(result.IsSuccess ? "#15805E" : "#B4473D");
            ToolboxResultMetaText.Text = DashboardPresentation.FormatResultMeta(result);
            ToolboxResultBodyText.Text = DashboardPresentation.FormatResultBody(result);
        }
        else
        {
            ToolboxResultPanel.IsVisible = false;
            ToolboxResultMetaText.Text = string.Empty;
            ToolboxResultBodyText.Text = string.Empty;
        }
    }

    private static IBrush BrushOf(string hex) => DashboardPresentation.BrushOf(hex);
}
