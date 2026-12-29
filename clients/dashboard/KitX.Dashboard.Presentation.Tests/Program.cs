using System.Text.Json;
using KitX.Console.Node;
using KitX.Dashboard.Core;

namespace KitX.Dashboard.Presentation.Tests;

internal static class Program
{
    private static int _checks;
    private static int _failures;

    private static async Task<int> Main()
    {
        await Run("disconnected baseline", DisconnectedBaselineAsync);
        await Run("connecting state and dev banner", ConnectingAndDevBannerAsync);
        await Run("connected status/text derivation", ConnectedDerivationAsync);
        await Run("faulted state resets toolbox", FaultedResetAsync);
        await Run("busy states and command availability", BusyAndCommandAvailabilityAsync);
        await Run("capability filtering", CapabilityFilteringAsync);
        await Run("selection/prefill and snapshot re-apply", SelectionAndPrefillAsync);
        await Run("capability detail/gates/flags", DetailGatesAndFlagsAsync);
        await Run("JSON input validation", InputValidationAsync);
        await Run("result attempt fencing", ResultAttemptAsync);
        await Run("activity rows and formatting", ActivityAndFormattingAsync);
        await Run("page navigation and titles", PageNavigationAsync);
        await Run("dev/test banner sources", DevBannerSourcesAsync);
        await Run("view model + controller integration", ControllerIntegrationAsync);
        await Run("device rows: available multi-device, self badge, fallback and filter", DevicesRowsAsync);
        await Run("device states: empty vs unavailable vs error vs not loaded", DevicesStatesAsync);
        await Run("devices view model + controller integration (toolbox unaffected)", DevicesControllerIntegrationAsync);
        await Run("discovery rows merge by nodeId and keep account fields", DiscoveryMergeAsync);
        await Run("discovery states: unavailable/empty/error/hint preserve account list", DiscoveryStatesAsync);
        await Run("discovery view model + controller integration", DiscoveryControllerIntegrationAsync);
        await Run("discovery freshness degrades on local elapsed time", DiscoveryFreshnessElapsedAsync);

        System.Console.WriteLine("[dashboard-presentation-tests] " + (_failures == 0 ? "PASS" : "FAIL")
            + " checks=" + _checks + " failures=" + _failures);
        return _failures == 0 ? 0 : 1;
    }

    private static void Check(bool condition, string name)
    {
        _checks++;
        if (condition) return;
        _failures++;
        System.Console.Error.WriteLine("[dashboard-presentation-tests] FAIL " + name);
    }

    private static void Eq(string name, string expected, string actual)
    {
        _checks++;
        if (string.Equals(expected, actual, StringComparison.Ordinal)) return;
        _failures++;
        System.Console.Error.WriteLine("[dashboard-presentation-tests] FAIL " + name
            + " expected=[" + Shorten(expected) + "] actual=[" + Shorten(actual) + "]");
    }

    private static string Shorten(string value) => value.Length <= 300 ? value.Replace("\r", "\\r").Replace("\n", "\\n") : value[..300] + "…";

    private static void Has(string name, string expectedPart, string actual) =>
        Check(actual.Contains(expectedPart, StringComparison.Ordinal), name + " expected to contain [" + Shorten(expectedPart) + "] actual=[" + Shorten(actual) + "]");

    private static async Task Run(string name, Func<Task> body)
    {
        try
        {
            await body();
        }
        catch (Exception exception)
        {
            _failures++;
            System.Console.Error.WriteLine("[dashboard-presentation-tests] EXCEPTION " + name + ": " + exception);
        }
    }

    private static DashboardStateSnapshot Snapshot(
        bool connected = true, bool connecting = false, bool refreshing = false, bool invoking = false,
        NodeConnectionState? state = null, NodeReadyInfo? ready = null, NodeCapabilitiesResult? capabilities = null,
        NodeGrantsResult? grants = null, NodeInvocationsListResult? invocations = null, NodeAuditListResult? audit = null,
        NodeInvokeResult? lastInvoke = null, string? lastInvokeCapability = null, long invokeAttempt = 0,
        long lastInvokeAttempt = 0, int activeGrantCount = 0, string? connectionMessage = null,
        string? operationMessage = null, string? devTestIdentity = null, bool? hasSession = null,
        DashboardDevicesSnapshot? devices = null, DashboardDiscoverySnapshot? discovery = null)
    {
        var resolvedCaps = capabilities ?? (connected ? TestData.Caps(TestData.InfoCap(), TestData.ImageCap()) : null);
        var resolvedReady = ready ?? (connected ? TestData.Ready(capabilityCount: resolvedCaps?.Capabilities.Count ?? 0) : null);
        return new DashboardStateSnapshot
        {
            State = state ?? (connected ? NodeConnectionState.Connected : connecting ? NodeConnectionState.Connecting : NodeConnectionState.Disconnected),
            IsConnected = connected,
            HasSession = hasSession ?? (connected || connecting),
            IsConnecting = connecting,
            IsRefreshing = refreshing,
            IsInvoking = invoking,
            ReadyInfo = resolvedReady,
            Capabilities = resolvedCaps,
            Grants = grants ?? (connected ? TestData.NoGrants() : null),
            Invocations = invocations ?? (connected ? TestData.Invocations() : null),
            Audit = audit ?? (connected ? TestData.Audit() : null),
            Devices = devices,
            Discovery = discovery,
            LastInvoke = lastInvoke,
            LastInvokeCapability = lastInvokeCapability,
            InvokeAttempt = invokeAttempt,
            LastInvokeAttempt = lastInvokeAttempt,
            ActiveGrantCount = activeGrantCount,
            ConnectionMessage = connectionMessage,
            OperationMessage = operationMessage,
            DevTestIdentity = devTestIdentity,
            Generation = connected ? 1 : 0,
        };
    }

    // ------------------------------------------------------------------ scenarios

    private static Task DisconnectedBaselineAsync()
    {
        var vm = new DashboardViewModel();
        Eq("status text", "Node 未连接", vm.ConnectionStatusText);
        Eq("status dot", "#9BA9BC", vm.ConnectionStatusDotColor);
        Eq("status badge", "#F1F5FA", vm.ConnectionStatusBadgeBackground);
        Eq("sidebar text", "Node 未连接", vm.SidebarNodeText);
        Eq("sidebar sub", "在设置中连接本机 Node", vm.SidebarNodeSubText);
        Eq("hero badge", "等待连接本机 Node", vm.HeroStatusBadgeText);
        Has("hero subtitle", "连接本机 Node", vm.HeroSubtitleText);
        Eq("home node state", "未连接", vm.HomeNodeStateText);
        Eq("home device state", "未连接", vm.HomeDeviceStateText);
        Eq("home device colour", "#66768C", vm.HomeDeviceStateColor);
        Eq("home identity", "—", vm.HomeIdentityText);
        Eq("home identity detail", "尚未连接", vm.HomeIdentityDetailText);
        Eq("home capability count", "—", vm.HomeCapabilityCountText);
        Eq("home capability detail", "capabilities.list", vm.HomeCapabilityDetailText);
        Eq("home grant count", "—", vm.HomeGrantCountText);
        Eq("home grant detail", "grants.list", vm.HomeGrantDetailText);
        Check(!vm.IsHomeInvokeResultVisible, "home invoke card hidden initially");
        Eq("home invoke text empty", "", vm.HomeInvokeResultText);
        Eq("activity placeholder title", "暂无活动", vm.ActivityItems[0].Title);
        Eq("activity placeholder detail", "连接 Node 后显示最近的调用摘要。", vm.ActivityItems[0].Detail);
        Eq("activity placeholder badge", "待开始", vm.ActivityItems[0].BadgeText);
        Eq("activity summary", "等待连接", vm.ActivitySummaryText);
        Eq("devices title", "等待连接", vm.DevicesTitleText);
        Has("devices subtitle", "连接 Node 后", vm.DevicesSubtitleText);
        Eq("devices state", "未连接", vm.DevicesStateText);
        Eq("devices state colour", "#66768C", vm.DevicesStateColor);
        Eq("settings connect text", "连接 Node", vm.ConnectButtonText);
        Eq("settings disconnect text", "断开", vm.DisconnectButtonText);
        Check(vm.CanConnect, "connect enabled while disconnected");
        Check(!vm.CanDisconnect, "disconnect disabled with no session");
        Check(!vm.CanRefresh, "refresh disabled while disconnected");
        Check(vm.IsNodePathEnabled, "node path enabled while disconnected");
        Eq("settings message", "尚未连接", vm.SettingsConnectionMessageText);
        Eq("settings message colour", "#66768C", vm.SettingsConnectionMessageColor);
        Eq("settings identity", "u-local", vm.SettingsIdentityValueText);
        Eq("settings identity detail", "默认 u-local · grants=0 时不授予调用权限", vm.SettingsIdentityDetailText);
        Check(!vm.IsDevTestBannerVisible, "dev banner hidden without dev identity");
        Check(!vm.IsToolboxSearchEnabled, "toolbox search disabled disconnected");
        Eq("toolbox count disconnected", "尚未连接 Node", vm.ToolboxCountText);
        Check(vm.IsToolboxEmptyPanelVisible, "toolbox empty panel visible disconnected");
        Eq("toolbox empty text", "连接 Node 后加载能力目录。", vm.ToolboxEmptyText);
        Check(vm.IsToolboxDetailPlaceholderVisible, "toolbox detail placeholder visible disconnected");
        Eq("toolbox placeholder text", "连接 Node 后从左侧选择能力，查看详情并试调用。", vm.ToolboxDetailPlaceholderText);
        Check(!vm.IsToolboxDetailPanelVisible, "toolbox detail hidden disconnected");
        Check(!vm.CanInvokeSelected, "invoke disabled disconnected");
        Eq("toolbox busy empty", "", vm.ToolboxBusyText);
        Check(!vm.IsToolboxResultVisible, "toolbox result hidden disconnected");
        Check(vm.IsHomePage && !vm.IsDevicesPage && !vm.IsToolboxPage && !vm.IsSettingsPage, "home page is the default page");
        Eq("top title", "首页", vm.PageTitle);
        Eq("top subtitle", "你的设备、能力与活动，一屏掌握", vm.PageSubtitle);
        return Task.CompletedTask;
    }

    private static Task ConnectingAndDevBannerAsync()
    {
        var vm = new DashboardViewModel(null, "dev-label");
        vm.Apply(Snapshot(connected: false, connecting: true, hasSession: false));
        Eq("connecting status text", "正在连接", vm.ConnectionStatusText);
        Eq("connecting status dot", "#D5912D", vm.ConnectionStatusDotColor);
        Eq("connecting badge", "#FFF4DE", vm.ConnectionStatusBadgeBackground);
        Eq("connecting sidebar text", "正在连接 Node…", vm.SidebarNodeText);
        Eq("connecting sidebar sub", "等待 Node ready…", vm.SidebarNodeSubText);
        Eq("connecting hero badge", "正在连接本机 Node…", vm.HeroStatusBadgeText);
        Eq("connecting hero subtitle", "正在等待本机 Node 的 ready 帧…", vm.HeroSubtitleText);
        Eq("connecting home node state", "连接中", vm.HomeNodeStateText);
        Eq("connecting home detail", "等待 Node ready…", vm.HomeNodeDetailText);
        Eq("connecting devices state", "连接中", vm.DevicesStateText);
        Eq("connecting disconnect text", "取消连接", vm.DisconnectButtonText);
        Eq("connecting connect text", "连接中…", vm.ConnectButtonText);
        Check(!vm.CanConnect, "connect disabled while connecting");
        Check(vm.CanDisconnect, "cancel-connect enabled while connecting");
        Check(!vm.IsNodePathEnabled, "node path disabled while connecting");
        Check(!vm.CanRefresh, "refresh disabled while connecting");
        Eq("connecting settings message", "正在连接 Node…", vm.SettingsConnectionMessageText);
        Eq("connecting settings message colour", "#66768C", vm.SettingsConnectionMessageColor);
        Check(vm.IsDevTestBannerVisible, "dev banner visible with explicit label");
        Eq("dev banner text", "DEV / TEST · 隔离测试身份 dev-label · 仅开发验证", vm.DevTestBannerText);
        Eq("connecting dev identity", "DEV/TEST", vm.SettingsIdentityValueText);
        Eq("connecting dev identity detail", "显式 DEV/TEST 开关（未连接）：仅开发验证，非生产身份", vm.SettingsIdentityDetailText);
        Check(!vm.IsToolboxSearchEnabled, "search disabled while connecting");
        Eq("connecting toolbox count", "正在连接 Node…", vm.ToolboxCountText);
        Eq("connecting toolbox empty text", "正在读取能力目录…", vm.ToolboxEmptyText);
        Eq("connecting toolbox busy empty", "", vm.ToolboxBusyText);
        Check(!vm.CanInvokeSelected, "invoke disabled while connecting");
        return Task.CompletedTask;
    }

    private static Task ConnectedDerivationAsync()
    {
        var vm = new DashboardViewModel();
        var caps = TestData.Caps(TestData.InfoCap(), TestData.ImageCap());
        vm.Apply(Snapshot(
            capabilities: caps,
            ready: TestData.Ready(principalId: "alice", capabilityCount: 2, grantCount: 3),
            grants: new NodeGrantsResult(Array.Empty<NodeGrant>(), 3, 0),
            invocations: new NodeInvocationsListResult(true, "memory", "1h", 100, Array.Empty<NodeInvocationSummary>(), 4, 50, 0, false),
            audit: TestData.Audit(7),
            activeGrantCount: 1));

        Eq("connected status text", "Node 在线", vm.ConnectionStatusText);
        Eq("connected status dot", "#199269", vm.ConnectionStatusDotColor);
        Eq("connected status badge", "#E9F7F2", vm.ConnectionStatusBadgeBackground);
        Eq("connected sidebar text", "Node 已连接", vm.SidebarNodeText);
        Eq("connected sidebar sub", "alice · 2 项能力", vm.SidebarNodeSubText);
        Eq("connected hero badge", "本机 Node 在线 · alice", vm.HeroStatusBadgeText);
        Eq("connected hero subtitle", "2 项能力已经就绪。让设备与工具在你的工作台里各就各位。", vm.HeroSubtitleText);
        Eq("connected home node state", "已连接", vm.HomeNodeStateText);
        Eq("connected home node detail", "protocol 1 · Node 0.1.0-test", vm.HomeNodeDetailText);
        Eq("connected home node dot", "#199269", vm.HomeNodeDotColor);
        Eq("connected home identity", "alice", vm.HomeIdentityText);
        Eq("connected home identity detail", "local_user · 本机默认身份", vm.HomeIdentityDetailText);
        Eq("connected home capability count", "2", vm.HomeCapabilityCountText);
        Eq("connected home capability detail", "capabilities.list 返回", vm.HomeCapabilityDetailText);
        Eq("connected home grant count", "3", vm.HomeGrantCountText);
        Eq("connected home grant detail", "生效 1 / 总 3", vm.HomeGrantDetailText);
        Eq("connected home device state", "在线", vm.HomeDeviceStateText);
        Eq("connected home device colour", "#15805E", vm.HomeDeviceStateColor);
        Eq("connected home instance", "node-test", vm.HomeInstanceIdText);
        Eq("connected home protocol", "0.1.0-test · p1", vm.HomeDeviceProtocolText);
        Eq("connected home principal", "alice", vm.HomeDevicePrincipalText);
        Eq("connected devices title", "本机设备 · alice", vm.DevicesTitleText);
        Eq("connected devices subtitle", "node-test · 0.1.0-test", vm.DevicesSubtitleText);
        Eq("connected devices state", "已连接", vm.DevicesStateText);
        Eq("connected devices state colour", "#15805E", vm.DevicesStateColor);
        Eq("connected devices instance", "node-test", vm.DevicesInstanceIdText);
        Eq("connected devices node version", "0.1.0-test", vm.DevicesNodeVersionText);
        Eq("connected devices standard version", "1.0.0-test", vm.DevicesStandardVersionText);
        Eq("connected devices protocol", "1", vm.DevicesProtocolText);
        Eq("connected devices principal", "alice", vm.DevicesPrincipalText);
        Eq("connected devices principal kind", "local_user", vm.DevicesPrincipalKindText);
        Eq("connected devices account", "acct-1 / dev-1", vm.DevicesAccountText);
        Eq("connected devices identity", "u-local 本机默认身份", vm.DevicesIdentityText);
        Eq("connected devices counts", "2 项能力 · 3 个 grant（生效 1）", vm.DevicesCountsText);
        Eq("connected activity summary", "invocations 4 · audit 7", vm.ActivitySummaryText);
        Eq("connected activity placeholder detail", "在工具箱调用能力后，真实的调用与审计摘要会出现在这里。", vm.ActivityItems[0].Detail);
        Eq("connected settings connect text", "重新连接", vm.ConnectButtonText);
        Eq("connected settings disconnect text", "断开", vm.DisconnectButtonText);
        Check(vm.CanConnect, "connect enabled when connected");
        Check(vm.CanDisconnect, "disconnect enabled when connected");
        Check(vm.CanRefresh, "refresh enabled when connected and idle");
        Eq("connected settings message", "已连接 · node-test · protocol 1", vm.SettingsConnectionMessageText);
        Eq("connected settings message colour", "#66768C", vm.SettingsConnectionMessageColor);
        Eq("connected settings identity", "alice", vm.SettingsIdentityValueText);
        Eq("connected settings identity detail", "local_user · 本机默认身份", vm.SettingsIdentityDetailText);
        Check(!vm.IsDevTestBannerVisible, "dev banner hidden for default identity");
        Check(vm.IsToolboxSearchEnabled, "search enabled when connected");
        Eq("connected toolbox count", "共 2 项能力", vm.ToolboxCountText);
        Check(!vm.IsToolboxEmptyPanelVisible, "empty panel hidden when capabilities exist");
        Eq("connected toolbox empty text", "", vm.ToolboxEmptyText);
        Eq("auto-selected preferred capability", "kitx.system.info@1", vm.SelectedCapabilityKey ?? "null");
        Check(vm.IsToolboxDetailPanelVisible, "detail panel visible when selected");
        Check(!vm.IsToolboxDetailPlaceholderVisible, "placeholder hidden when selected");
        Eq("prefill info input", "{\n  \"includeProcess\": false\n}", vm.InputText);
        Eq("info detail title", "kitx.system.info@1", vm.ToolboxDetailTitleText);
        Eq("info detail summary", "Return runtime info", vm.ToolboxDetailSummaryText);
        Eq("info detail badge", "可用", vm.ToolboxDetailBadgeText);
        Eq("info detail badge colour", "#15805E", vm.ToolboxDetailBadgeForeground);
        Eq("info detail effects", "pure", vm.ToolboxDetailEffectsText);
        Eq("info detail approval", "never", vm.ToolboxDetailApprovalText);
        Eq("info detail provider", "kitx.core · version 1.0 · digest sha256:info", vm.ToolboxDetailProviderText);
        Eq("info detail permissions", "无（permissions=[]）", vm.ToolboxDetailPermissionsText);
        Eq("info detail flags", "available=true", vm.ToolboxDetailFlagsText);
        Check(!vm.IsToolboxGateNoticeVisible, "no gate notice for available capability");
        Check(vm.CanInvokeSelected, "invoke enabled for available capability while idle");
        Eq("connected toolbox busy empty", "", vm.ToolboxBusyText);
        Check(!vm.IsToolboxResultVisible, "no result card before any invoke");
        return Task.CompletedTask;
    }

    private static Task FaultedResetAsync()
    {
        const string message = "Node 连接已断开（进程退出或 transport 关闭）。";
        var vm = new DashboardViewModel();
        vm.Apply(Snapshot());
        Check(vm.SelectedCapabilityKey is not null, "precondition: capability selected before fault");
        vm.Apply(Snapshot(connected: false, state: NodeConnectionState.Faulted, hasSession: false, connectionMessage: message));
        Eq("faulted status text", "Node 已掉线", vm.ConnectionStatusText);
        Eq("faulted dot", "#B4473D", vm.ConnectionStatusDotColor);
        Eq("faulted badge", "#FDECEA", vm.ConnectionStatusBadgeBackground);
        Eq("faulted sidebar text", "Node 已掉线", vm.SidebarNodeText);
        Eq("faulted sidebar sub", message, vm.SidebarNodeSubText);
        Eq("faulted hero badge", "Node 已掉线", vm.HeroStatusBadgeText);
        Eq("faulted hero subtitle", message, vm.HeroSubtitleText);
        Eq("faulted home node state", "已掉线", vm.HomeNodeStateText);
        Eq("faulted home node detail", message, vm.HomeNodeDetailText);
        Eq("faulted home device state", "已掉线", vm.HomeDeviceStateText);
        Eq("faulted home device colour", "#B4473D", vm.HomeDeviceStateColor);
        Eq("faulted devices state", "已掉线", vm.DevicesStateText);
        Eq("faulted devices colour", "#B4473D", vm.DevicesStateColor);
        Eq("faulted settings message", message, vm.SettingsConnectionMessageText);
        Eq("faulted settings message colour", "#B4473D", vm.SettingsConnectionMessageColor);
        Eq("faulted settings identity", "u-local", vm.SettingsIdentityValueText);
        Eq("faulted toolbox count", "尚未连接 Node", vm.ToolboxCountText);
        Eq("faulted toolbox empty text", "连接 Node 后加载能力目录。", vm.ToolboxEmptyText);
        Eq("faulted placeholder text", "连接 Node 后从左侧选择能力，查看详情并试调用。", vm.ToolboxDetailPlaceholderText);
        Check(!vm.IsToolboxDetailPanelVisible, "faulted detail hidden");
        Check(vm.FilteredCapabilities.Count == 0, "faulted catalogue cleared");
        Check(vm.SelectedCapabilityItem is null, "faulted selection cleared");
        Eq("faulted input cleared", "", vm.InputText);
        Eq("faulted validation cleared", "", vm.InputValidationMessage);
        Check(!vm.CanInvokeSelected, "faulted invoke disabled");
        Check(!vm.CanRefresh, "faulted refresh disabled");
        Check(!vm.CanDisconnect, "faulted disconnect disabled without session");
        Eq("faulted activity placeholder detail", "连接 Node 后显示最近的调用摘要。", vm.ActivityItems[0].Detail);
        return Task.CompletedTask;
    }

    private static Task BusyAndCommandAvailabilityAsync()
    {
        var vm = new DashboardViewModel();
        vm.Apply(Snapshot(refreshing: true));
        Check(!vm.CanRefresh, "refresh disabled while refreshing");
        Check(!vm.CanInvokeSelected, "invoke disabled while refreshing");
        Eq("busy text while refreshing", "正在刷新概览…", vm.ToolboxBusyText);
        Check(!vm.IsToolboxResultVisible, "no result while refreshing without last invoke");
        Eq("busy home node detail falls back to protocol", "protocol 1 · Node 0.1.0-test", vm.HomeNodeDetailText);

        vm.Apply(Snapshot(invoking: true, invokeAttempt: 2, lastInvokeAttempt: 2, lastInvokeCapability: "kitx.system.info@1"));
        Check(!vm.CanInvokeSelected, "invoke disabled while invoking");
        Check(!vm.CanRefresh, "refresh disabled while invoking");
        Eq("busy text while invoking", "正在调用能力…", vm.ToolboxBusyText);
        Check(!vm.IsToolboxResultVisible, "in-flight invoke without result shows no result card");
        Check(vm.IsHomeInvokeResultVisible, "home invoke card visible while invoking");
        Eq("home invoking title", "正在调用 · kitx.system.info@1", vm.HomeInvokeResultTitle);
        Eq("home invoking text", "正在调用 kitx.system.info@1…", vm.HomeInvokeResultText);

        var success = TestData.SuccessInvoke();
        vm.Apply(Snapshot(invoking: true, lastInvoke: success, lastInvokeCapability: "kitx.system.info@1",
            invokeAttempt: 2, lastInvokeAttempt: 2));
        Check(vm.IsToolboxResultVisible, "result visible as soon as last invoke is published even if refresh still in flight");
        Eq("busy text still invoking after result publication", "正在调用能力…", vm.ToolboxBusyText);
        Check(!vm.CanInvokeSelected, "invoke still disabled during post-invoke refresh");
        Eq("home result title after publication", "最近一次调用结果（上次尝试） · kitx.system.info@1", vm.HomeInvokeResultTitle);
        Eq("toolbox result status", "succeeded", vm.ToolboxResultStatusText);
        Eq("toolbox result status colour", "#15805E", vm.ToolboxResultStatusColor);
        Check(!vm.CanRefresh, "refresh disabled while post-invoke refresh in flight");

        var failed = TestData.FailedInvoke();
        vm.Apply(Snapshot(lastInvoke: failed, lastInvokeCapability: "kitx.system.info@1", invokeAttempt: 3, lastInvokeAttempt: 3,
            operationMessage: "有操作正在进行，请稍候再试。"));
        Eq("failed result status colour", "#B4473D", vm.ToolboxResultStatusColor);
        Check(vm.CanInvokeSelected, "operation message alone does not disable invoke when idle");
        Eq("operation message becomes gate notice", "有操作正在进行，请稍候再试。", vm.ToolboxGateNoticeText);
        Check(vm.IsToolboxGateNoticeVisible, "gate notice visible for operation message");
        return Task.CompletedTask;
    }

    private static Task CapabilityFilteringAsync()
    {
        var vm = new DashboardViewModel();
        var caps = TestData.Caps(
            TestData.InfoCap(),
            TestData.ImageCap(),
            TestData.ApprovalCap(),
            TestData.UnavailableCap(),
            TestData.Capability("kitx.test.echo", 1, testOnly: true, summary: "Echo test input", providerId: "kitx.test", providerVersion: "9.9", digest: "sha256:echo"),
            TestData.Capability("kitx.experimental.telemetry", 1, experimental: true, summary: "Telemetry experiment", providerId: "kitx.lab", providerVersion: "0.0.1", digest: "sha256:exp"));
        vm.Apply(Snapshot(capabilities: caps, ready: TestData.Ready(capabilityCount: 6)));

        Check(vm.FilteredCapabilities.Count == 6, "all capabilities listed without query");
        Eq("filter title for first item", "kitx.system.info@1", vm.FilteredCapabilities[0].Title);
        Eq("filter index second item", "02", vm.FilteredCapabilities[1].Index);
        Eq("selected after connected", "kitx.system.info@1", vm.SelectedCapabilityKey ?? "null");

        vm.SearchQuery = "IMAGE";
        Check(vm.FilteredCapabilities.Count == 1, "case-insensitive filter on title");
        Eq("filtered image key", "kitx.media.image.read@1", vm.FilteredCapabilities[0].Key);
        Check(vm.SelectedCapabilityKey is null, "selection cleared when filtered out");
        Check(!vm.IsToolboxDetailPanelVisible, "detail hidden after selection filtered out");
        Eq("placeholder after selection filtered out", "从左侧选择一个能力，查看详情并试调用。", vm.ToolboxDetailPlaceholderText);
        Eq("count with filter", "共 6 项能力 · 匹配 1", vm.ToolboxCountText);
        Check(!vm.IsToolboxEmptyPanelVisible, "empty panel hidden when some match");
        Eq("empty text when some match", "", vm.ToolboxEmptyText);
        Eq("input text preserved when selection filtered out", "{\n  \"includeProcess\": false\n}", vm.InputText);

        vm.SearchQuery = "kitx.media";
        Check(vm.FilteredCapabilities.Count == 1 && vm.FilteredCapabilities[0].Key == "kitx.media.image.read@1", "filter matches provider meta");
        Check(vm.SelectedCapabilityKey is null, "selected remains null after different filter");

        vm.SearchQuery = "approval required";
        Check(vm.FilteredCapabilities.Count == 1 && vm.FilteredCapabilities[0].Key == "kitx.file.write@1", "filter matches approval meta");

        vm.SearchQuery = "return runtime";
        Check(vm.FilteredCapabilities.Count == 1 && vm.FilteredCapabilities[0].Key == "kitx.system.info@1", "filter matches summary case-insensitively");
        Eq("selection restored to preferred after filtering", "kitx.system.info@1", vm.SelectedCapabilityKey ?? "null");

        vm.SearchQuery = "return runtime";
        vm.SelectCapability("kitx.system.info@1");
        vm.InputText = "{\"x\":1}";
        vm.SearchQuery = "return";
        Eq("selection retained when filter still contains selected", "kitx.system.info@1", vm.SelectedCapabilityKey ?? "null");
        Eq("edited input preserved while selection retained", "{\"x\":1}", vm.InputText);
        Check(vm.IsToolboxDetailPanelVisible, "detail stays visible when selection retained by filter");

        vm.SearchQuery = "zzz-no-match";
        Check(vm.FilteredCapabilities.Count == 0, "no match produces empty result");
        Check(vm.IsToolboxEmptyPanelVisible, "empty panel visible on no match");
        Eq("empty text on no match", "没有匹配的能力，试试清空搜索。", vm.ToolboxEmptyText);
        Eq("count on no match", "共 6 项能力 · 匹配 0", vm.ToolboxCountText);
        Check(vm.SelectedCapabilityKey is null, "selection cleared on no match");
        Check(!vm.CanInvokeSelected, "invoke disabled with no selection");

        vm.SearchQuery = "   ";
        Check(vm.FilteredCapabilities.Count == 6, "whitespace query treated as empty");
        Eq("count with whitespace query", "共 6 项能力", vm.ToolboxCountText);
        Eq("selection after clearing filter", "kitx.system.info@1", vm.SelectedCapabilityKey ?? "null");
        Eq("input default after filter-clear auto-select", "{\n  \"includeProcess\": false\n}", vm.InputText);

        // No capabilities at all.
        vm.Apply(Snapshot(capabilities: TestData.Caps(), ready: TestData.Ready(capabilityCount: 0)));
        Check(vm.FilteredCapabilities.Count == 0, "empty catalogue has no rows");
        Check(vm.SelectedCapabilityKey is null, "empty catalogue has no selection");
        Check(vm.IsToolboxEmptyPanelVisible, "empty panel visible for empty catalogue");
        Eq("empty text for empty catalogue", "Node 没有返回能力。", vm.ToolboxEmptyText);
        Eq("count for empty catalogue", "共 0 项能力", vm.ToolboxCountText);
        Check(!vm.CanInvokeSelected, "invoke disabled for empty catalogue");
        return Task.CompletedTask;
    }

    private static Task SelectionAndPrefillAsync()
    {
        var vm = new DashboardViewModel();
        var caps = TestData.Caps(TestData.InfoCap(), TestData.ImageCap());
        vm.Apply(Snapshot(capabilities: caps, ready: TestData.Ready(capabilityCount: 2)));
        Eq("prefill for system.info@1", "{\n  \"includeProcess\": false\n}", vm.InputText);

        vm.SelectCapability("kitx.media.image.read@1");
        Eq("selected image key", "kitx.media.image.read@1", vm.SelectedCapabilityKey ?? "null");
        Eq("default input for other capability", "{}", vm.InputText);
        Eq("image detail title", "kitx.media.image.read@1", vm.ToolboxDetailTitleText);
        Eq("image detail summary", "Read images from disk", vm.ToolboxDetailSummaryText);
        Eq("image detail badge", "可用", vm.ToolboxDetailBadgeText);
        Eq("image detail effects", "pure", vm.ToolboxDetailEffectsText);
        Eq("image detail approval", "never", vm.ToolboxDetailApprovalText);
        Eq("image detail provider", "kitx.media · version 2.0 · digest sha256:image", vm.ToolboxDetailProviderText);
        Eq("image detail permissions", "• resource.read → media:image/*\n• desktop.wallpaper.write", vm.ToolboxDetailPermissionsText);
        Eq("image detail flags", "available=true", vm.ToolboxDetailFlagsText);

        vm.InputText = "{\"a\":1}";
        vm.SelectCapability("kitx.media.image.read@1");
        Eq("reselect same capability keeps edited input", "{\"a\":1}", vm.InputText);

        vm.SelectCapability("kitx.system.info@1");
        Eq("switch back resets input to prefill", "{\n  \"includeProcess\": false\n}", vm.InputText);
        vm.InputText = "{\"includeProcess\":true}";
        vm.Apply(Snapshot(capabilities: TestData.Caps(TestData.InfoCap(), TestData.ImageCap()), ready: TestData.Ready(capabilityCount: 2)));
        Eq("snapshot re-apply keeps selection", "kitx.system.info@1", vm.SelectedCapabilityKey ?? "null");
        Eq("snapshot re-apply keeps edited input for same selection", "{\"includeProcess\":true}", vm.InputText);

        // Selected capability disappears from the new catalogue.
        vm.Apply(Snapshot(capabilities: TestData.Caps(TestData.ImageCap(), TestData.ApprovalCap()), ready: TestData.Ready(capabilityCount: 2)));
        Eq("selection falls back to first available capability", "kitx.media.image.read@1", vm.SelectedCapabilityKey ?? "null");
        Eq("fallback resets input to default", "{}", vm.InputText);

        vm.SelectCapability(null);
        Check(vm.SelectedCapabilityKey is null, "explicit null clears selection");
        Check(!vm.IsToolboxDetailPanelVisible, "detail hidden after clearing selection");
        Eq("placeholder after clearing selection", "从左侧选择一个能力，查看详情并试调用。", vm.ToolboxDetailPlaceholderText);
        Check(!vm.CanInvokeSelected, "invoke disabled after clearing selection");
        Eq("busy text after clearing selection", "", vm.ToolboxBusyText);

        // Preferred selection fallback when system.info@1 is absent.
        var vm2 = new DashboardViewModel();
        vm2.Apply(Snapshot(capabilities: TestData.Caps(
            TestData.UnavailableCap(),
            TestData.ApprovalCap(),
            TestData.ImageCap()), ready: TestData.Ready(capabilityCount: 3)));
        Eq("preferred fallback picks first available badge", "kitx.file.write@1", vm2.SelectedCapabilityKey ?? "null");
        Check(vm2.IsToolboxDetailPanelVisible, "fallback detail visible");
        Eq("fallback approval gate", "该能力声明 approval=required；Dashboard 不提供审批/授权流程，请到 Console 中处理。", vm2.ToolboxGateNoticeText);

        var vm3 = new DashboardViewModel();
        vm3.Apply(Snapshot(capabilities: TestData.Caps(TestData.UnavailableCap(), TestData.UnavailableCap() with { Capability = "kitx.legacy.two", Id = "kitx.legacy.two@1" }), ready: TestData.Ready(capabilityCount: 2)));
        Eq("fallback with no available capability picks first", "kitx.legacy@1", vm3.SelectedCapabilityKey ?? "null");
        return Task.CompletedTask;
    }

    private static Task DetailGatesAndFlagsAsync()
    {
        var vm = new DashboardViewModel();
        var flagsCap = TestData.Capability("kitx.flags", 1, available: true, approval: "required", effects: "",
            summary: "Flags demo", testOnly: true, deprecated: true, experimental: true,
            providerId: "", providerVersion: "", digest: "", unavailableReason: "custom-reason");
        vm.Apply(Snapshot(capabilities: TestData.Caps(TestData.InfoCap(), TestData.ApprovalCap(), TestData.UnavailableCap(), flagsCap),
            ready: TestData.Ready(capabilityCount: 4)));

        vm.SelectCapability("kitx.file.write@1");
        Eq("approval suffix", "required · Dashboard 不执行审批流", vm.ToolboxDetailApprovalText);
        Eq("approval gate notice", "该能力声明 approval=required；Dashboard 不提供审批/授权流程，请到 Console 中处理。", vm.ToolboxGateNoticeText);
        Check(vm.IsToolboxGateNoticeVisible, "approval gate notice visible");
        Check(!vm.CanInvokeSelected, "approval=required disables invoke");

        vm.SelectCapability("kitx.legacy@1");
        Eq("unavailable gate notice", "该能力当前不可用：no_registered_provider", vm.ToolboxGateNoticeText);
        Check(vm.IsToolboxGateNoticeVisible, "unavailable gate notice visible");
        Check(!vm.CanInvokeSelected, "unavailable capability disables invoke");
        Eq("unavailable badge", "不可用", vm.ToolboxDetailBadgeText);
        Eq("unavailable badge colour", "#A35B17", vm.ToolboxDetailBadgeForeground);
        Eq("unavailable flags", "available=false · unavailableReason=no_registered_provider", vm.ToolboxDetailFlagsText);
        Eq("unavailable approval text", "never", vm.ToolboxDetailApprovalText);

        vm.SelectCapability("kitx.flags@1");
        Eq("flags text order", "available=true · testOnly=true · deprecated=true · experimental=true · unavailableReason=custom-reason", vm.ToolboxDetailFlagsText);
        Eq("empty effects fallback", "未返回", vm.ToolboxDetailEffectsText);
        Eq("empty provider fallback", "未返回", vm.ToolboxDetailProviderText);
        Eq("flags badge priority testOnly", "测试 · 可用", vm.ToolboxDetailBadgeText);
        Eq("flags badge colour", "#6B4FBB", vm.ToolboxDetailBadgeForeground);
        Eq("approval-required wins over operation message", "该能力声明 approval=required；Dashboard 不提供审批/授权流程，请到 Console 中处理。", vm.ToolboxGateNoticeText);

        // Approval required still wins even when an operation message is present.
        vm.Apply(Snapshot(capabilities: TestData.Caps(TestData.InfoCap(), TestData.ApprovalCap(), TestData.UnavailableCap(), flagsCap),
            ready: TestData.Ready(capabilityCount: 4), operationMessage: "该能力当前不可用：no_registered_provider"));
        Eq("approval declaration wins over operation message after re-apply", "该能力声明 approval=required；Dashboard 不提供审批/授权流程，请到 Console 中处理。", vm.ToolboxGateNoticeText);

        // Selecting an available capability with operation message present shows the operation message.
        vm.SelectCapability("kitx.system.info@1");
        Eq("operation message gate on available capability", "该能力当前不可用：no_registered_provider", vm.ToolboxGateNoticeText);
        Check(vm.IsToolboxGateNoticeVisible, "operation message gate visible");
        Check(vm.CanInvokeSelected, "available idle capability still invokable despite operation message");
        return Task.CompletedTask;
    }

    private static Task InputValidationAsync()
    {
        var vm = new DashboardViewModel();
        vm.Apply(Snapshot());
        Check(vm.TryParseInput(out var parsed), "prefill parses");
        Check(parsed.ValueKind == JsonValueKind.Object, "prefill parsed as object");
        Check(parsed.TryGetProperty("includeProcess", out var includeProcess) && includeProcess.ValueKind == JsonValueKind.False, "prefill includeProcess=false");
        Eq("valid input has no validation message", "", vm.InputValidationMessage);

        vm.InputText = "";
        Eq("empty input message", "请输入 JSON object，例如 {}。", vm.InputValidationMessage);
        Check(!vm.TryParseInput(out _), "empty input rejected");
        Eq("empty input message preserved after TryParse", "请输入 JSON object，例如 {}。", vm.InputValidationMessage);

        vm.InputText = "   \t ";
        Eq("whitespace input message", "请输入 JSON object，例如 {}。", vm.InputValidationMessage);

        vm.InputText = "[1,2,3]";
        Eq("array root message", "JSON 输入必须是一个 object（{ ... }）。", vm.InputValidationMessage);
        Check(!vm.TryParseInput(out _), "array root rejected");

        vm.InputText = "{ not valid json";
        Has("invalid JSON message prefix", "JSON 解析失败：", vm.InputValidationMessage);
        Check(!vm.TryParseInput(out _), "invalid JSON rejected");

        vm.InputText = "{\"x\": 1}";
        Eq("valid input clears validation message", "", vm.InputValidationMessage);
        Check(vm.TryParseInput(out var parsedX), "valid JSON accepted");
        Check(parsedX.TryGetProperty("x", out var x) && x.GetInt32() == 1, "valid JSON value available");

        vm.InputText = "not json";
        Check(vm.InputValidationMessage.StartsWith("JSON 解析失败：", StringComparison.Ordinal), "invalid state before switch");
        vm.SelectCapability("kitx.media.image.read@1");
        Eq("selection change clears validation", "", vm.InputValidationMessage);
        Eq("selection change resets input", "{}", vm.InputText);
        Check(vm.TryParseInput(out _), "default {} parses");

        vm.SelectCapability(null);
        vm.InputText = "still not json";
        Eq("input change while no selection does not validate", "", vm.InputValidationMessage);
        return Task.CompletedTask;
    }

    private static Task ResultAttemptAsync()
    {
        var vm = new DashboardViewModel();
        var failed = TestData.FailedInvoke();
        vm.Apply(Snapshot(lastInvoke: failed, lastInvokeCapability: "kitx.system.info@1", invokeAttempt: 1, lastInvokeAttempt: 1));
        Check(vm.IsToolboxResultVisible, "matching failed result visible");
        Eq("result title", "最近一次调用结果（上次尝试） · kitx.system.info@1", vm.ToolboxResultTitleText);
        Eq("result status", "failed", vm.ToolboxResultStatusText);
        Eq("result status colour", "#B4473D", vm.ToolboxResultStatusColor);
        Has("result meta invocationId", "invocationId=inv-failed", vm.ToolboxResultMetaText);
        Has("result meta traceId", "traceId=tr-1", vm.ToolboxResultMetaText);
        Has("result meta binding", "binding=—", vm.ToolboxResultMetaText);
        Has("result body error code", "error.code=permission.denied", vm.ToolboxResultBodyText);
        Has("result body error layer", "error.layer=permission", vm.ToolboxResultBodyText);
        Has("result body error message", "error.message=no grant matches capability kitx.system.info@1", vm.ToolboxResultBodyText);
        Has("result body retryable", "error.retryable=false", vm.ToolboxResultBodyText);
        Check(vm.IsHomeInvokeResultVisible, "home result card visible for last invoke");
        Eq("home result title", "最近一次调用结果（上次尝试） · kitx.system.info@1", vm.HomeInvokeResultTitle);
        Has("home result text status", "status=failed", vm.HomeInvokeResultText);

        // Result belongs to another capability than the one selected.
        vm.SelectCapability("kitx.media.image.read@1");
        Check(!vm.IsToolboxResultVisible, "result hidden for non-matching selected capability");
        Eq("hidden result meta empty", "", vm.ToolboxResultMetaText);
        Eq("hidden result body empty", "", vm.ToolboxResultBodyText);
        Eq("hidden result title empty", "", vm.ToolboxResultTitleText);
        Check(vm.IsHomeInvokeResultVisible, "home result is global and stays visible");
        vm.SelectCapability("kitx.system.info@1");
        Check(vm.IsToolboxResultVisible, "result visible again after reselecting matching capability");

        // Attempt fence: result of an older attempt must not be displayed.
        vm.Apply(Snapshot(lastInvoke: failed, lastInvokeCapability: "kitx.system.info@1", invokeAttempt: 3, lastInvokeAttempt: 2));
        Check(!vm.IsToolboxResultVisible, "result hidden when LastInvokeAttempt != InvokeAttempt");
        Eq("attempt mismatch meta empty", "", vm.ToolboxResultMetaText);

        // New in-flight attempt with no result yet.
        vm.Apply(Snapshot(invoking: true, lastInvokeCapability: "kitx.system.info@1", invokeAttempt: 4, lastInvokeAttempt: 4));
        Check(!vm.IsToolboxResultVisible, "in-flight attempt without result hides card");
        Eq("in-flight attempt busy text", "正在调用能力…", vm.ToolboxBusyText);
        Check(!vm.CanInvokeSelected, "in-flight attempt disables invoke");

        // Success result with binding JSON.
        var success = TestData.SuccessInvoke(withBinding: true);
        vm.Apply(Snapshot(lastInvoke: success, lastInvokeCapability: "kitx.system.info@1", invokeAttempt: 5, lastInvokeAttempt: 5));
        Check(vm.IsToolboxResultVisible, "matching success result visible");
        Eq("success result status", "succeeded", vm.ToolboxResultStatusText);
        Eq("success result colour", "#15805E", vm.ToolboxResultStatusColor);
        Eq("success result title", "最近一次调用结果（上次尝试） · kitx.system.info@1", vm.ToolboxResultTitleText);
        Eq("success result meta", "invocationId=inv-ok · traceId=tr-2 · binding={\"adapter\":\"test\"}", vm.ToolboxResultMetaText);
        Eq("success result body", "{\"ok\":true}", vm.ToolboxResultBodyText);
        Eq("success home result text", "status=succeeded · invocationId=inv-ok · traceId=tr-2" + Environment.NewLine + "{\"ok\":true}", vm.HomeInvokeResultText);

        // A result for a different capability is never shown in the selected detail panel.
        vm.Apply(Snapshot(lastInvoke: success, lastInvokeCapability: "kitx.media.image.read@1", invokeAttempt: 6, lastInvokeAttempt: 6));
        Check(!vm.IsToolboxResultVisible, "result for other capability hidden");

        // Missing/edge fields in error results.
        var emptyError = new NodeInvokeResult("req", "", "failed", null, null, null, null, false, null);
        vm.Apply(Snapshot(lastInvoke: emptyError, lastInvokeCapability: "kitx.system.info@1", invokeAttempt: 7, lastInvokeAttempt: 7));
        Check(vm.IsToolboxResultVisible, "error with missing fields still visible");
        Eq("missing error status", "failed", vm.ToolboxResultStatusText);
        Eq("missing error meta", "invocationId=— · traceId=— · binding=—", vm.ToolboxResultMetaText);
        Eq("missing error body", "error.code=unknown" + Environment.NewLine + "error.layer=unknown" + Environment.NewLine
            + "error.message=Node 未返回错误说明" + Environment.NewLine + "error.retryable=false", vm.ToolboxResultBodyText);

        // Retryable error with details and output.
        var details = JsonDocument.Parse("{\"why\":\"x\"}").RootElement.Clone();
        var output = JsonDocument.Parse("{\"partial\":true}").RootElement.Clone();
        var richError = new NodeInvokeResult("req", "inv-rich", "failed", output,
            new NodeError("rate.limited", "provider", true, "slow down", details), null, null, false, null);
        vm.Apply(Snapshot(lastInvoke: richError, lastInvokeCapability: "kitx.system.info@1", invokeAttempt: 8, lastInvokeAttempt: 8));
        Eq("rich error body", "error.code=rate.limited" + Environment.NewLine + "error.layer=provider" + Environment.NewLine
            + "error.message=slow down" + Environment.NewLine + "error.retryable=true" + Environment.NewLine
            + "details={\"why\":\"x\"}" + Environment.NewLine + "output={\"partial\":true}", vm.ToolboxResultBodyText);
        return Task.CompletedTask;
    }

    private static Task ActivityAndFormattingAsync()
    {
        var invocations = TestData.Invocations(
            TestData.Invocation("kitx.system.info", "succeeded"),
            TestData.Invocation("kitx.media.image.read", "failed", "permission.denied"),
            TestData.Invocation("kitx.file.write", "succeeded"),
            TestData.Invocation("kitx.test.echo", "succeeded"),
            TestData.Invocation("kitx.fifth", "succeeded"));
        var vm = new DashboardViewModel();
        vm.Apply(Snapshot(invocations: invocations, audit: TestData.Audit(7)));
        Check(vm.ActivityItems.Count == 4, "activity list shows at most four rows");
        Eq("activity 1 index", "01", vm.ActivityItems[0].Index);
        Eq("activity 1 title", "kitx.system.info@1", vm.ActivityItems[0].Title);
        Eq("activity 1 badge", "成功", vm.ActivityItems[0].BadgeText);
        Eq("activity 1 badge bg", "#E8F7F1", vm.ActivityItems[0].BadgeBackground);
        Eq("activity 1 badge fg", "#15805E", vm.ActivityItems[0].BadgeForeground);
        Eq("activity 2 index", "02", vm.ActivityItems[1].Index);
        Eq("activity 2 title", "kitx.media.image.read@1", vm.ActivityItems[1].Title);
        Eq("activity 2 badge", "未通过", vm.ActivityItems[1].BadgeText);
        Eq("activity 2 badge bg", "#FDECEA", vm.ActivityItems[1].BadgeBackground);
        Eq("activity 2 badge fg", "#B4473D", vm.ActivityItems[1].BadgeForeground);
        Has("activity 2 detail status", "failed · permission.denied · ", vm.ActivityItems[1].Detail);
        Eq("activity summary", "invocations 5 · audit 7", vm.ActivitySummaryText);

        var expectedTime = DateTimeOffset.FromUnixTimeMilliseconds(1_700_000_000_000).ToLocalTime().ToString("HH:mm:ss");
        Has("activity detail time", expectedTime, vm.ActivityItems[0].Detail);

        // Disconnected snapshot ignores stale invocation lists.
        vm.Apply(Snapshot(connected: false, invocations: invocations));
        Check(vm.ActivityItems.Count == 1 && vm.ActivityItems[0].Title == "暂无活动", "disconnected ignores invocation rows");
        Eq("disconnected activity summary", "等待连接", vm.ActivitySummaryText);

        // Pure formatters.
        Eq("last invoke title null", "最近一次调用结果（上次尝试） · —", DashboardPresentation.FormatLastInvokeTitle(null));
        Eq("last invoke title capability", "最近一次调用结果（上次尝试） · kitx.system.info@1", DashboardPresentation.FormatLastInvokeTitle("kitx.system.info@1"));

        var success = TestData.SuccessInvoke(withBinding: true);
        Eq("format meta success", "invocationId=inv-ok · traceId=tr-2 · binding={\"adapter\":\"test\"}", DashboardPresentation.FormatResultMeta(success));
        Eq("format body success", "{\"ok\":true}", DashboardPresentation.FormatResultBody(success));
        var nullOutput = new NodeInvokeResult("req", "inv", "succeeded", null, null, null, null, false, null);
        Eq("format body success no output", "(no output)", DashboardPresentation.FormatResultBody(nullOutput));
        Eq("format invoke text success no output", "status=succeeded · invocationId=inv · traceId=—" + Environment.NewLine + "(no output)", DashboardPresentation.FormatInvokeText(nullOutput));

        var bigOutput = JsonDocument.Parse("{\"big\":\"" + new string('x', 2000) + "\"}").RootElement.Clone();
        var bigResult = new NodeInvokeResult("req", "inv-big", "succeeded", bigOutput, null, null, "trace", false, null);
        var bigText = DashboardPresentation.FormatInvokeText(bigResult);
        Has("format invoke text truncates", "…", bigText);
        Check(bigText.Length <= 1700, "format invoke text bounded length");

        var failed = TestData.FailedInvoke();
        var failedText = DashboardPresentation.FormatInvokeText(failed);
        Has("format invoke text failure status", "status=failed", failedText);
        Has("format invoke text failure code", "error.code=permission.denied", failedText);
        Has("format invoke text failure layer", "layer=permission", failedText);
        Has("format invoke text failure message", "no grant matches capability kitx.system.info@1", failedText);

        var details = JsonDocument.Parse("{\"d\":1}").RootElement.Clone();
        var detailedFailure = new NodeInvokeResult("req", "inv-d", "failed", null,
            new NodeError("e", "l", false, "msg", details), null, "t", false, null);
        Has("format invoke text failure details", "details={\"d\":1}", DashboardPresentation.FormatInvokeText(detailedFailure));
        Has("format body failure details", "details={\"d\":1}", DashboardPresentation.FormatResultBody(detailedFailure));

        // Capability badge/row derivation.
        var rows = DashboardPresentation.BuildCapabilities(TestData.Caps(
            TestData.Capability("a.unavailable", available: false, unavailableReason: "gone", providerId: null, providerVersion: null, digest: null, approval: null, summary: null),
            TestData.Capability("a.testonly", testOnly: true),
            TestData.Capability("a.deprecated", deprecated: true),
            TestData.Capability("a.experimental", experimental: true),
            TestData.Capability("a.plain", providerId: null, providerVersion: null, digest: null, approval: null, permissionCount: 1),
            TestData.Capability("a.bare", providerId: null, providerVersion: null, digest: null, approval: null, summary: null)));
        Check(rows.Count == 6, "build capabilities keeps order/count");
        Eq("unavailable badge", "不可用", rows[0].BadgeText);
        Eq("unavailable badge bg", "#FFF1DD", rows[0].BadgeBackground);
        Eq("unavailable badge fg", "#A35B17", rows[0].BadgeForeground);
        Eq("testonly badge", "测试 · 可用", rows[1].BadgeText);
        Eq("deprecated badge", "已弃用", rows[2].BadgeText);
        Eq("experimental badge", "实验", rows[3].BadgeText);
        Eq("available badge", "可用", rows[4].BadgeText);
        Eq("missing summary fallback", "暂无摘要", rows[0].Summary);
        Eq("unavailable reason meta", "原因 gone", rows[0].Meta);
        Eq("provider + approval meta", "provider fake.provider 1.0 · approval never", rows[1].Meta);
        Eq("missing meta fallback", "未返回额外元数据", rows[5].Meta);
        Eq("permission count meta", "1 项 permission", rows[4].Meta);
        Eq("row index", "05", rows[4].Index);
        Eq("last row index", "06", rows[5].Index);
        Eq("row title", "a.plain@1", rows[4].Title);
        Eq("row search text", "a.plain@1 test capability 1 项 permission", rows[4].SearchText);
        Eq("bare row search text", "a.bare@1 暂无摘要 未返回额外元数据", rows[5].SearchText);
        Check(DashboardPresentation.BuildCapabilities(null).Count == 0, "null capabilities produces no rows");
        return Task.CompletedTask;
    }

    private static Task PageNavigationAsync()
    {
        var vm = new DashboardViewModel();
        vm.ShowPage("devices");
        Check(vm.IsDevicesPage && !vm.IsHomePage && !vm.IsToolboxPage && !vm.IsSettingsPage, "devices page flags");
        Eq("devices page title", "设备", vm.PageTitle);
        Eq("devices page subtitle", "本机 Node 与设备身份", vm.PageSubtitle);
        vm.ShowPage("toolbox");
        Check(vm.IsToolboxPage && !vm.IsDevicesPage, "toolbox page flags");
        Eq("toolbox page title", "工具箱", vm.PageTitle);
        Eq("toolbox page subtitle", "选择能力、编辑 JSON 输入并调用真实 Node", vm.PageSubtitle);
        vm.ShowPage("settings");
        Check(vm.IsSettingsPage && !vm.IsToolboxPage, "settings page flags");
        Eq("settings page title", "设置", vm.PageTitle);
        Eq("settings page subtitle", "连接、身份与这一片的边界", vm.PageSubtitle);
        vm.ShowPage("home");
        Check(vm.IsHomePage && !vm.IsSettingsPage, "home page flags");
        Eq("home page title", "首页", vm.PageTitle);
        Eq("home page subtitle", "你的设备、能力与活动，一屏掌握", vm.PageSubtitle);
        return Task.CompletedTask;
    }

    private static Task DevBannerSourcesAsync()
    {
        // Isolated ready identity with no CLI label falls back to the ready principal id.
        var vm = new DashboardViewModel();
        vm.Apply(Snapshot(ready: TestData.Ready(principalId: "isolated-user", isolated: true, capabilityCount: 2)));
        Check(vm.IsDevTestBannerVisible, "isolated ready shows dev banner");
        Eq("banner uses ready principal when label missing", "DEV / TEST · 隔离测试身份 isolated-user · 仅开发验证", vm.DevTestBannerText);
        Eq("isolated identity value", "isolated-user", vm.SettingsIdentityValueText);
        Eq("isolated identity detail", "local_user · 隔离测试身份", vm.SettingsIdentityDetailText);
        Eq("isolated devices identity", "隔离测试身份（DEV/TEST）", vm.DevicesIdentityText);
        Eq("isolated home identity detail", "local_user · 隔离测试身份", vm.HomeIdentityDetailText);

        // Session-provided dev identity label is used when no CLI override was given.
        vm = new DashboardViewModel();
        vm.Apply(Snapshot(devTestIdentity: "session-label"));
        Check(vm.IsDevTestBannerVisible, "session dev identity shows dev banner");
        Eq("banner uses session label", "DEV / TEST · 隔离测试身份 session-label · 仅开发验证", vm.DevTestBannerText);
        Eq("connected non-isolated with dev label identity value", "u-local", vm.SettingsIdentityValueText);
        Eq("connected non-isolated with dev label identity detail", "local_user · 本机默认身份", vm.SettingsIdentityDetailText);

        // CLI override wins over snapshot label; disconnected still shows the banner.
        vm = new DashboardViewModel(null, "cli-label");
        vm.Apply(Snapshot(connected: false));
        Check(vm.IsDevTestBannerVisible, "cli dev label keeps banner visible while disconnected");
        Eq("banner uses cli label", "DEV / TEST · 隔离测试身份 cli-label · 仅开发验证", vm.DevTestBannerText);
        Eq("disconnected cli label identity", "DEV/TEST", vm.SettingsIdentityValueText);
        Eq("disconnected cli label identity detail", "显式 DEV/TEST 开关（未连接）：仅开发验证，非生产身份", vm.SettingsIdentityDetailText);
        return Task.CompletedTask;
    }

    private static async Task ControllerIntegrationAsync()
    {
        var session = new FakeDashboardSession
        {
            Capabilities = TestData.Caps(TestData.InfoCap(), TestData.ImageCap(), TestData.ApprovalCap()),
            Grants = TestData.NoGrants(),
            Invocations = TestData.Invocations(),
            Audit = TestData.Audit(),
        };
        session.ConnectHandler = _ =>
        {
            session.ReadyInfo = TestData.Ready(capabilityCount: 3, grantCount: 0);
            session.MarkConnected();
            return Task.CompletedTask;
        };
        session.InvokeHandler = (request, _) => Task.FromResult(
            request.Capability == "kitx.system.info" ? TestData.SuccessInvoke() : TestData.FailedInvoke());

        var controller = new DashboardController((_, _) => session);
        await using var controllerScope = controller;
        var vm = new DashboardViewModel(controller, nodePath: "fake-node");
        vm.Apply(controller.GetSnapshot());
        Eq("integration initial node path", "fake-node", vm.NodePath);

        await vm.ConnectAsync();
        Check(controller.GetSnapshot().IsConnected, "integration connected through VM");
        Check(vm.ConnectionStatusText == "Node 在线", "integration VM reflects connected snapshot");
        Eq("integration auto-selected info", "kitx.system.info@1", vm.SelectedCapabilityKey ?? "null");
        Eq("integration prefill", "{\n  \"includeProcess\": false\n}", vm.InputText);

        await vm.InvokeSelectedAsync();
        var snap = controller.GetSnapshot();
        Check(snap.LastInvoke is not null && snap.LastInvokeAttempt == snap.InvokeAttempt, "integration accepted attempt recorded");
        Check(snap.InvokeAttempt == 1 && snap.LastInvokeAttempt == 1, "integration first attempt is 1");
        Check(vm.IsToolboxResultVisible, "integration result visible after invoke");
        Eq("integration result status", "succeeded", vm.ToolboxResultStatusText);
        Eq("integration result title", "最近一次调用结果（上次尝试） · kitx.system.info@1", vm.ToolboxResultTitleText);
        Eq("integration invoke count", "1", session.InvokeCalls.ToString());
        Eq("integration invoked capability", "kitx.system.info", session.LastRequest?.Capability ?? "null");

        vm.SelectCapability("kitx.media.image.read@1");
        Eq("integration switch resets input", "{}", vm.InputText);
        await vm.InvokeSelectedAsync();
        snap = controller.GetSnapshot();
        Check(snap.InvokeAttempt == 2 && snap.LastInvokeAttempt == 2, "integration second attempt recorded");
        Check(vm.IsToolboxResultVisible, "integration failed result visible for image");
        Eq("integration failed result status", "failed", vm.ToolboxResultStatusText);
        Eq("integration failed result colour", "#B4473D", vm.ToolboxResultStatusColor);
        Eq("integration invoke count 2", "2", session.InvokeCalls.ToString());

        // Selecting another capability hides the image result (global last invoke still there for home).
        vm.SelectCapability("kitx.system.info@1");
        Check(!vm.IsToolboxResultVisible, "integration result hidden for different selected capability");
        Check(vm.IsHomeInvokeResultVisible, "integration home result still visible");

        // Invalid input blocks the invoke before it reaches the controller.
        vm.SelectCapability("kitx.media.image.read@1");
        vm.InputText = "not json";
        await vm.InvokeSelectedAsync();
        Eq("integration invalid input does not invoke", "2", session.InvokeCalls.ToString());
        Check(vm.InputValidationMessage.Length > 0, "integration invalid input leaves validation message");
        snap = controller.GetSnapshot();
        Check(snap.InvokeAttempt == 2, "integration invalid input does not consume attempt");

        // approval=required is gated locally before invoke.
        vm.SelectCapability("kitx.file.write@1");
        Eq("integration approval gate input default", "{}", vm.InputText);
        await vm.InvokeSelectedAsync();
        Eq("integration approval gate does not invoke", "2", session.InvokeCalls.ToString());
        Has("integration approval gate notice", "approval=required", vm.ToolboxGateNoticeText);
        Check(!vm.CanInvokeSelected, "integration approval gate disables invoke");

        // Disconnect resets toolbox and command availability.
        await vm.DisconnectAsync();
        Check(vm.ConnectionStatusText == "Node 未连接", "integration disconnect status");
        Check(vm.SelectedCapabilityKey is null, "integration disconnect clears selection");
        Eq("integration disconnect input cleared", "", vm.InputText);
        Check(vm.IsToolboxEmptyPanelVisible, "integration disconnect shows empty toolbox");
        Check(!vm.CanDisconnect, "integration disconnect disables disconnect button");

        // Reconnect + auto-toolbox path selects system.info, prefill and invoke via the same gate path.
        await vm.ConnectAsync();
        vm.ShowPage("home");
        vm.SelectCapability("kitx.media.image.read@1");
        await vm.ShowToolboxInfoAutomaticallyAsync();
        Check(vm.IsToolboxPage, "integration auto-toolbox switches to toolbox page");
        Eq("integration auto-toolbox selects info", "kitx.system.info@1", vm.SelectedCapabilityKey ?? "null");
        Eq("integration auto-toolbox prefill", "{\n  \"includeProcess\": false\n}", vm.InputText);
        Eq("integration auto-toolbox invoked", "kitx.system.info", session.LastRequest?.Capability ?? "null");
        Check(vm.IsToolboxResultVisible, "integration auto-toolbox result visible");
        Eq("integration auto-toolbox attempt", "3", controller.GetSnapshot().InvokeAttempt.ToString());
    }

    private static Task DevicesRowsAsync()
    {
        var vm = new DashboardViewModel();
        vm.Apply(Snapshot(devices: TestData.DevicesAvailable(
            TestData.Device("node-other", "Other Device"),
            TestData.Device("node-self", "Laptop", 7, 2, 1),
            TestData.Device("node-blank", "   "))));

        Check(vm.IsDevicesListVisible, "devices rows: list visible for available non-empty snapshot");
        Check(!vm.IsDevicesEmptyVisible && !vm.IsDevicesUnavailableVisible && !vm.IsDevicesErrorVisible && !vm.IsDevicesHintVisible,
            "devices rows: other state panels hidden");
        Eq("devices rows: badge", "已加载", vm.DevicesListBadgeText);
        Eq("devices rows: badge colour", "#15805E", vm.DevicesListBadgeColor);
        Eq("devices rows: summary",
            "revision 12 · source account_replica · scope issuer.test / acct-1 · selfNodeId node-self",
            vm.DevicesListSummaryText);
        Eq("devices rows: count", "共 3 台已确认设备", vm.DevicesCountText);
        Eq("devices rows: empty text unused", "Account state 已加载，但确认快照中没有设备（available=true, devices=[]）。这不是错误。",
            vm.DevicesEmptyText);
        Check(vm.IsDevicesToolbarVisible && vm.IsDeviceSearchEnabled, "devices rows: filter enabled when devices exist");

        Check(vm.DeviceItems.Count == 3, "devices rows: one row per device, globally sorted by nodeId ordinal");
        var fallback = vm.DeviceItems[0];
        Eq("devices rows: fallback node id sorts first", "node-blank", fallback.NodeId);
        Eq("devices rows: fallback index", "01", fallback.Index);
        Eq("devices rows: blank displayName falls back to nodeId", "node-blank", fallback.DisplayName);
        Check(!fallback.IsSelf, "devices rows: fallback device is not self");

        var other = vm.DeviceItems[1];
        Eq("devices rows: first index", "02", other.Index);
        Eq("devices rows: first display name", "Other Device", other.DisplayName);
        Eq("devices rows: first node id", "node-other", other.NodeId);
        Eq("devices rows: first node id text", "nodeId node-other", other.NodeIdText);
        Check(!other.IsSelf, "devices rows: other device is not self");
        Eq("devices rows: other badge empty", "", other.BadgeText);
        Eq("devices rows: first revisions", "nameRevision 0 · preferenceRevision 0 · renameConflictCount 0", other.RevisionsText);
        Check(!other.HasRenameConflicts && other.RenameConflictBadgeText.Length == 0, "devices rows: no conflict badge for zero conflicts");

        var self = vm.DeviceItems[2];
        Eq("devices rows: self index", "03", self.Index);
        Eq("devices rows: self display name", "Laptop", self.DisplayName);
        Check(self.IsSelf, "devices rows: self matched by selfNodeId");
        Eq("devices rows: self badge", "本机", self.BadgeText);
        Eq("devices rows: self badge bg", "#E8F7F1", self.BadgeBackground);
        Eq("devices rows: self badge fg", "#15805E", self.BadgeForeground);
        Eq("devices rows: self revisions", "nameRevision 7 · preferenceRevision 2 · renameConflictCount 1", self.RevisionsText);
        Check(self.HasRenameConflicts, "devices rows: self has rename conflicts");
        Eq("devices rows: self conflict badge", "改名冲突 1", self.RenameConflictBadgeText);

        vm.DeviceSearchQuery = "other";
        Check(vm.DeviceItems.Count == 1 && vm.DeviceItems[0].NodeId == "node-other", "devices filter: matches display name case-insensitively");
        Check(vm.IsDevicesListVisible && !vm.IsDevicesFilterEmptyVisible, "devices filter: list stays visible with one match");
        Eq("devices filter: count with match", "共 3 台已确认设备 · 匹配 1", vm.DevicesCountText);
        vm.DeviceSearchQuery = "NODE-SELF";
        Check(vm.DeviceItems.Count == 1 && vm.DeviceItems[0].IsSelf, "devices filter: matches nodeId");
        vm.DeviceSearchQuery = "zzz-no-device";
        Check(vm.DeviceItems.Count == 0, "devices filter: no match yields no rows");
        Check(!vm.IsDevicesListVisible && vm.IsDevicesFilterEmptyVisible, "devices filter: filter-empty panel visible on no match");
        Check(vm.IsDevicesToolbarVisible, "devices filter: toolbar/search remains visible so the filter can be cleared");
        Eq("devices filter: empty text", "没有匹配的设备，试试清空筛选。", vm.DevicesFilterEmptyText);
        Eq("devices filter: count with no match", "共 3 台已确认设备 · 匹配 0", vm.DevicesCountText);
        vm.DeviceSearchQuery = "   ";
        Check(vm.DeviceItems.Count == 3, "devices filter: whitespace treated as empty query");
        Eq("devices filter: count after clear", "共 3 台已确认设备", vm.DevicesCountText);

        // Pure row derivation: only available=true produces rows.
        Check(DashboardPresentation.BuildDevices(null).Count == 0, "build devices: null yields no rows");
        Check(DashboardPresentation.BuildDevices(TestData.DevicesEmpty()).Count == 0, "build devices: available empty yields no rows");
        Check(DashboardPresentation.BuildDevices(TestData.DevicesUnavailable()).Count == 0, "build devices: unavailable yields no rows");
        Check(DashboardPresentation.BuildDevices(TestData.DevicesError()).Count == 0, "build devices: error yields no rows");
        var rows = DashboardPresentation.BuildDevices(TestData.DevicesAvailable(TestData.Device("n1", "")));
        Check(rows.Count == 1 && rows[0].DisplayName == "n1", "build devices: blank displayName falls back to nodeId");
        return Task.CompletedTask;
    }

    private static Task DevicesStatesAsync()
    {
        // available=true with devices=[] is a real empty confirmed snapshot, not unavailable/error.
        var vm = new DashboardViewModel();
        vm.Apply(Snapshot(devices: TestData.DevicesEmpty()));
        Check(vm.IsDevicesEmptyVisible, "devices empty: empty panel visible");
        Check(!vm.IsDevicesListVisible && !vm.IsDevicesUnavailableVisible && !vm.IsDevicesErrorVisible && !vm.IsDevicesHintVisible,
            "devices empty: other panels hidden");
        Eq("devices empty: badge", "已加载", vm.DevicesListBadgeText);
        Eq("devices empty: summary",
            "revision 12 · source account_replica · scope issuer.test / acct-1 · selfNodeId node-self",
            vm.DevicesListSummaryText);
        Eq("devices empty: count", "共 0 台已确认设备", vm.DevicesCountText);
        Check(vm.DeviceItems.Count == 0, "devices empty: no device rows");
        Check(!vm.IsDevicesToolbarVisible && !vm.IsDeviceSearchEnabled, "devices empty: filter disabled with zero devices");

        // available=false means Account state is not configured: a normal result, not an error.
        vm.Apply(Snapshot(devices: TestData.DevicesUnavailable()));
        Check(vm.IsDevicesUnavailableVisible, "devices unavailable: unavailable panel visible");
        Check(!vm.IsDevicesEmptyVisible && !vm.IsDevicesErrorVisible && !vm.IsDevicesListVisible && !vm.IsDevicesHintVisible,
            "devices unavailable: empty/error/list panels hidden");
        Eq("devices unavailable: badge", "未配置账户", vm.DevicesListBadgeText);
        Eq("devices unavailable: badge colour", "#A35B17", vm.DevicesListBadgeColor);
        Eq("devices unavailable: summary",
            "available=false · unavailableReason=account_state_not_configured · source account_replica",
            vm.DevicesListSummaryText);
        Eq("devices unavailable: title", "Account state 未配置（不是错误）", vm.DevicesUnavailableTitleText);
        Eq("devices unavailable: reason", "available=false · unavailableReason=account_state_not_configured", vm.DevicesUnavailableReasonText);
        Has("devices unavailable: copy says not an error", "不是调用失败", vm.DevicesUnavailableText);
        Has("devices unavailable: copy says not empty", "不是空设备列表", vm.DevicesUnavailableText);
        Has("devices unavailable: hint names dashboard flag", "--account-state <file>", vm.DevicesUnavailableHintText);
        Has("devices unavailable: hint names kitx node form", "kitx node --stdio --account-state <file>", vm.DevicesUnavailableHintText);
        Has("devices unavailable: hint names kitx-node form", "kitx-node --stdio --account-state <file>", vm.DevicesUnavailableHintText);
        Has("devices unavailable: hint says no env lookup", "不会自动读 KITX_ACCOUNT_STATE", vm.DevicesUnavailableHintText);
        Eq("devices unavailable: count empty", "", vm.DevicesCountText);
        Check(vm.DeviceItems.Count == 0, "devices unavailable: no device rows fabricated");
        Check(!vm.IsDeviceSearchEnabled, "devices unavailable: filter disabled");

        // A devices.list call error must not masquerade as an empty snapshot.
        vm.Apply(Snapshot(devices: TestData.DevicesError("protocol.error", "bad devices payload")));
        Check(vm.IsDevicesErrorVisible, "devices error: error panel visible");
        Check(!vm.IsDevicesEmptyVisible && !vm.IsDevicesListVisible && !vm.IsDevicesUnavailableVisible && !vm.IsDevicesHintVisible,
            "devices error: empty/list/unavailable panels hidden");
        Eq("devices error: badge", "读取失败", vm.DevicesListBadgeText);
        Eq("devices error: badge colour", "#B4473D", vm.DevicesListBadgeColor);
        Eq("devices error: summary", "devices.list 调用失败 · protocol.error: bad devices payload", vm.DevicesListSummaryText);
        Eq("devices error: title", "读取设备列表失败", vm.DevicesErrorTitleText);
        Eq("devices error: text",
            "devices.list 调用失败：protocol.error: bad devices payload。这不是空设备列表，也不代表账户没有设备；请检查 Node 连接/协议版本后重试刷新。",
            vm.DevicesErrorText);
        Eq("devices error: count empty", "", vm.DevicesCountText);
        Check(vm.DeviceItems.Count == 0, "devices error: no device rows fabricated");

        // Connected snapshot without a devices result yet.
        vm.Apply(Snapshot());
        Check(vm.IsDevicesHintVisible, "devices hint: connected without devices shows hint");
        Eq("devices hint: badge", "未读取", vm.DevicesListBadgeText);
        Eq("devices hint: summary", "尚未读取 devices.list。", vm.DevicesListSummaryText);
        Eq("devices hint: text", "当前快照还没有 devices.list 结果，点击刷新重新读取。", vm.DevicesHintText);

        // Disconnected snapshot ignores any stale devices payload.
        vm.Apply(Snapshot(connected: false, devices: TestData.DevicesAvailable(TestData.Device("node-self", "Laptop"))));
        Check(vm.IsDevicesHintVisible, "devices hint: disconnected shows hint");
        Check(!vm.IsDevicesListVisible && vm.DeviceItems.Count == 0, "devices hint: disconnected ignores stale devices");
        Eq("devices hint: disconnected badge", "未连接", vm.DevicesListBadgeText);
        Eq("devices hint: disconnected summary", "devices.list · 等待连接", vm.DevicesListSummaryText);
        Eq("devices hint: disconnected text", "连接 Node 后，这里显示 devices.list 返回的已确认账户设备。", vm.DevicesHintText);

        vm.Apply(Snapshot(connected: false, connecting: true, hasSession: false));
        Eq("devices hint: connecting badge", "等待连接", vm.DevicesListBadgeText);
        Eq("devices hint: connecting summary", "正在等待 Node 连接…", vm.DevicesListSummaryText);
        Eq("devices hint: connecting text", "正在连接 Node，连接完成后读取 devices.list…", vm.DevicesHintText);

        // Account state CLI selection shown in Settings; default never implies env lookup.
        var withState = new DashboardViewModel(accountStatePath: "C:/temp/account-state.json");
        Eq("settings account state path", "C:/temp/account-state.json", withState.SettingsAccountStateText);
        var spacedState = new DashboardViewModel(accountStatePath: "  C:/temp/account state.json  ");
        Eq("settings account state path preserved verbatim (no Trim)", "  C:/temp/account state.json  ", spacedState.SettingsAccountStateText);
        var blankState = new DashboardViewModel(accountStatePath: "   ");
        Has("settings account state whitespace-only considered unspecified", "未指定", blankState.SettingsAccountStateText);
        Has("settings account state hint flag", "--account-state <file>", withState.SettingsAccountStateHintText);
        var withoutState = new DashboardViewModel();
        Has("settings account state default", "未指定", withoutState.SettingsAccountStateText);
        Has("settings account state default mentions unavailable", "account_state_not_configured", withoutState.SettingsAccountStateText);
        Has("settings account state no env", "不读取 KITX_ACCOUNT_STATE", withoutState.SettingsAccountStateHintText);
        return Task.CompletedTask;
    }

    private static async Task DevicesControllerIntegrationAsync()
    {
        var session = new FakeDashboardSession
        {
            Capabilities = TestData.Caps(TestData.InfoCap(), TestData.ImageCap()),
            Grants = TestData.NoGrants(),
            Invocations = TestData.Invocations(),
            Audit = TestData.Audit(),
        };
        session.ConnectHandler = _ =>
        {
            session.ReadyInfo = TestData.Ready(capabilityCount: 2);
            session.MarkConnected();
            return Task.CompletedTask;
        };
        session.InvokeHandler = (request, _) => Task.FromResult(
            request.Capability == "kitx.system.info" ? TestData.SuccessInvoke() : TestData.FailedInvoke());
        session.ListDevicesHandler = _ => Task.FromResult(TestData.DevicesResult(
            TestData.Device("node-other", "Other Device"),
            TestData.Device("node-self", "Laptop", 7, 2, 1)));

        var controller = new DashboardController((_, _) => session);
        await using var controllerScope = controller;
        var vm = new DashboardViewModel(controller, nodePath: "fake-node");
        vm.Apply(controller.GetSnapshot());
        await vm.ConnectAsync();

        Check(vm.IsDevicesListVisible && vm.DeviceItems.Count == 2, "devices integration: connect fills the device list");
        Check(vm.DeviceItems[1].IsSelf && vm.DeviceItems[1].BadgeText == "本机", "devices integration: self badge from selfNodeId");
        Check(session.ListDevicesCalls == 1, "devices integration: one devices.list call on connect");
        Check(vm.SelectedCapabilityKey == "kitx.system.info@1" && vm.CanInvokeSelected,
            "devices integration: toolbox still auto-selects the preferred capability");

        await vm.InvokeSelectedAsync();
        var snap = controller.GetSnapshot();
        Check(snap.LastInvoke is not null && snap.InvokeAttempt == 1, "devices integration: invoke still works alongside devices");
        Check(session.ListDevicesCalls == 2, "devices integration: post-invoke refresh re-reads devices.list");

        // Refresh -> available empty.
        session.ListDevicesHandler = _ => Task.FromResult(TestData.DevicesResult());
        await vm.RefreshAsync();
        Check(vm.IsDevicesEmptyVisible && vm.DeviceItems.Count == 0, "devices integration: refresh shows available empty state");
        Check(vm.SelectedCapabilityKey == "kitx.system.info@1" && vm.CanInvokeSelected, "devices integration: refresh keeps toolbox selection");

        // Refresh -> unavailable (not error).
        session.ListDevicesHandler = _ => Task.FromResult(new NodeDevicesListResult(false, "account_replica", null, null, null,
            Array.Empty<NodeDeviceSummary>(), "account_state_not_configured"));
        await vm.RefreshAsync();
        Check(vm.IsDevicesUnavailableVisible && !vm.IsDevicesErrorVisible && !vm.IsDevicesEmptyVisible,
            "devices integration: refresh shows the unavailable state, not empty/error");
        Check(controller.GetSnapshot().IsConnected, "devices integration: unavailable does not disconnect");

        // Refresh -> explicit error (still connected, toolbox intact).
        session.ListDevicesHandler = _ => throw new NodeIpcException("protocol.error", "devices.list payload rejected");
        await vm.RefreshAsync();
        Check(vm.IsDevicesErrorVisible && !vm.IsDevicesEmptyVisible && !vm.IsDevicesUnavailableVisible,
            "devices integration: call error shows the error state, not empty");
        Has("devices integration: error text carries code", "protocol.error", vm.DevicesErrorText);
        Check(controller.GetSnapshot().IsConnected, "devices integration: protocol error keeps the connection");
        Check(vm.SelectedCapabilityKey == "kitx.system.info@1" && vm.CanInvokeSelected,
            "devices integration: toolbox remains usable after device error");
        await vm.InvokeSelectedAsync();
        Check(controller.GetSnapshot().LastInvokeAttempt == 2, "devices integration: invoke after device error still works");

        // Device filter survives unrelated snapshot updates until cleared.
        session.ListDevicesHandler = _ => Task.FromResult(TestData.DevicesResult(
            TestData.Device("node-other", "Other Device"), TestData.Device("node-self", "Laptop")));
        await vm.RefreshAsync();
        vm.DeviceSearchQuery = "laptop";
        Check(vm.DeviceItems.Count == 1 && vm.DeviceItems[0].IsSelf, "devices integration: filter selects the self row");
        await vm.RefreshAsync();
        Check(vm.DeviceItems.Count == 1 && vm.DeviceItems[0].IsSelf, "devices integration: filter survives refresh");
        vm.DeviceSearchQuery = "";
        Check(vm.DeviceItems.Count == 2, "devices integration: clearing the filter restores all rows");

        await vm.DisconnectAsync();
        Check(vm.IsDevicesHintVisible && vm.DeviceItems.Count == 0, "devices integration: disconnect clears device rows");
        Check(vm.SelectedCapabilityKey is null, "devices integration: disconnect still resets the toolbox");
    }

    // ------------------------------------------------------------------ discovery.list presentation

    private static Task DiscoveryMergeAsync()
    {
        var vm = new DashboardViewModel();
        vm.Apply(Snapshot(
            devices: TestData.DevicesAvailable(
                TestData.Device("node-other", "Other Device"),
                TestData.Device("node-self", "Laptop", 7, 2, 1),
                TestData.Device("node-blank", "   ")),
            discovery: TestData.DiscoveryAvailable("node-self",
                TestData.Peer("node-other", trust: "discovered", fresh: true, dialable: true,
                    endpoints: new[] { "127.0.0.1:24040", "127.0.0.1:24041" }),
                TestData.Peer("node-self", trust: "verified", fresh: true, dialable: true,
                    endpoints: new[] { "127.0.0.1:24042" }),
                TestData.Peer("node-stale", trust: "discovered", fresh: false, dialable: true,
                    endpoints: new[] { "127.0.0.1:24043" }),
                TestData.Peer("node-blocked", trust: "blocked", fresh: true, dialable: false,
                    endpoints: Array.Empty<string>()))));

        Check(vm.IsDevicesListVisible && vm.IsDevicesToolbarVisible, "discovery merge: merged list visible with rows");
        Check(!vm.IsDevicesEmptyVisible && !vm.IsDevicesUnavailableVisible && !vm.IsDevicesErrorVisible && !vm.IsDevicesHintVisible,
            "discovery merge: account device state panels hidden for available list");
        Check(vm.IsDiscoveryHintVisible == false && vm.IsDiscoveryUnavailableVisible == false
            && vm.IsDiscoveryEmptyVisible == false && vm.IsDiscoveryErrorVisible == false,
            "discovery merge: discovery state panels hidden when available with peers");
        Check(!vm.IsDiscoveryIdentityMismatchVisible, "discovery merge: matching selfNodeId does not show mismatch");
        Eq("discovery merge: badge", "已启用", vm.DiscoveryBadgeText);
        Eq("discovery merge: badge colour", "#15805E", vm.DiscoveryBadgeColor);
        Eq("discovery merge: summary",
            "source network_discovery · selfNodeId node-self · 快照于 nowUnixMs 1766990000000 · tableTtlMs 7000 · peers 4",
            vm.DiscoverySummaryText);
        Eq("discovery merge: merged count",
            "设备页 5 行（纯发现 2 行） · 账户已确认 3 台 · discovery 表 4 条（原始条目，含已匹配/过期/阻止）", vm.DevicesCountText);

        Check(vm.DeviceItems.Count == 5, "discovery merge: account 3 + unmatched peers 2 = 5 rows (no duplicate nodeId rows)");
        Check(vm.DeviceItems.Select(row => row.NodeId).SequenceEqual(new[] { "node-blank", "node-blocked", "node-other", "node-self", "node-stale" }),
            "discovery merge: account and peer-only rows are globally sorted by nodeId ordinal");
        var blank = vm.DeviceItems[0];
        Eq("discovery merge: unmatched account row sorts first", "node-blank", blank.NodeId);
        Eq("discovery merge: unmatched account index", "01", blank.Index);
        Check(!blank.HasDiscovery && !blank.IsDiscoveryOnly, "discovery merge: unmatched account device has no discovery fields");
        Eq("discovery merge: blank displayName fallback kept", "node-blank", blank.DisplayName);
        Eq("discovery merge: blank discovery text empty", "", blank.DiscoveryTrustText);
        Check(!blank.IsDialableCandidate && !blank.IsEffectivelyFresh, "discovery merge: no discovery means no dialable candidate");

        var blocked = vm.DeviceItems[1];
        Eq("discovery merge: peer-only blocked index", "02", blocked.Index);
        Check(blocked.IsDiscoveryOnly && blocked.HasDiscovery && !blocked.IsSelf, "discovery merge: blocked peer-only row is not self and not account");
        Eq("discovery merge: blocked trust wording", "trust blocked · 已阻止", blocked.DiscoveryTrustText);
        Eq("discovery merge: blocked badge", "已阻止", blocked.DiscoveryBadgeText);
        Eq("discovery merge: blocked badge background", "#FDECEA", blocked.DiscoveryBadgeBackground);
        Eq("discovery merge: blocked endpoints empty", "endpoints 未返回", blocked.DiscoveryEndpointsText);
        Eq("discovery merge: blocked dialable wording", "dialable=false · 非可拨号候选（需 fresh && dialable）", blocked.DiscoveryDialableText);
        Check(!blocked.IsDialableCandidate, "discovery merge: dialable=false is not a candidate");

        var other = vm.DeviceItems[2];
        Eq("discovery merge: matched row keeps displayName", "Other Device", other.DisplayName);
        Eq("discovery merge: matched row index", "03", other.Index);
        Check(other.HasDiscovery && !other.IsDiscoveryOnly && !other.IsSelf, "discovery merge: matched account row keeps account identity");
        Eq("discovery merge: matched row revisions", "nameRevision 0 · preferenceRevision 0 · renameConflictCount 0", other.RevisionsText);
        Eq("discovery merge: endpoints", "endpoints 127.0.0.1:24040, 127.0.0.1:24041", other.DiscoveryEndpointsText);
        Eq("discovery merge: trust discovered wording", "trust discovered · 已发现（未验证）", other.DiscoveryTrustText);
        Eq("discovery merge: fresh wording", "fresh=true · 宣告仍在 TTL 内", other.DiscoveryFreshText);
        Eq("discovery merge: dialable wording", "dialable=true · 可拨号候选（仅 fresh && dialable）", other.DiscoveryDialableText);
        Check(other.IsDialableCandidate && other.IsEffectivelyFresh, "discovery merge: effective fresh && dialable is a dialable candidate");
        Eq("discovery merge: discovered badge", "已发现 · 未验证", other.DiscoveryBadgeText);
        Eq("discovery merge: discovered badge background", "#FFF1DD", other.DiscoveryBadgeBackground);
        Eq("discovery merge: discovered badge foreground", "#A35B17", other.DiscoveryBadgeForeground);
        Has("discovery merge: announced number", "lastAnnouncedUnixMs 1766989999000", other.DiscoveryAnnouncedText);
        Has("discovery merge: announced is sender time", "最近发现 / 公告 sender 时间戳", other.DiscoveryAnnouncedText);
        Has("discovery merge: announced is not online/paired", "不是在线或已配对", other.DiscoveryAnnouncedText);
        Has("discovery merge: announced expiry", "expiresAtUnixMs 1766990006000", other.DiscoveryAnnouncedText);
        Eq("discovery merge: account presence empty for matched row", "", other.AccountPresenceText);
        Check(!other.DiscoveryTrustText.Contains("在线", StringComparison.Ordinal), "discovery merge: trust text makes no online claim");

        var self = vm.DeviceItems[3];
        Check(self.IsSelf && self.BadgeText == "本机", "discovery merge: self badge only from devices.list selfNodeId");
        Eq("discovery merge: self displayName kept", "Laptop", self.DisplayName);
        Eq("discovery merge: self revisions kept", "nameRevision 7 · preferenceRevision 2 · renameConflictCount 1", self.RevisionsText);
        Check(self.HasRenameConflicts && self.RenameConflictBadgeText == "改名冲突 1", "discovery merge: rename conflict kept");
        Eq("discovery merge: verified wording", "trust verified · 已通过 KSH-1 握手验证", self.DiscoveryTrustText);
        Eq("discovery merge: verified badge", "已验证 · 握手", self.DiscoveryBadgeText);
        Eq("discovery merge: verified badge foreground", "#15805E", self.DiscoveryBadgeForeground);
        Check(self.HasDiscovery && self.IsDialableCandidate, "discovery merge: verified fresh peer is a candidate, not marked verified account");

        var stale = vm.DeviceItems[4];
        Check(stale.IsDiscoveryOnly && stale.HasDiscovery && !stale.IsSelf, "discovery merge: peer-only row is not self and not account");
        Eq("discovery merge: peer-only display falls back to nodeId", "node-stale", stale.DisplayName);
        Eq("discovery merge: peer-only nodeId text", "nodeId node-stale", stale.NodeIdText);
        Eq("discovery merge: peer-only index", "05", stale.Index);
        Eq("discovery merge: peer-only account badge empty", "", stale.BadgeText);
        Eq("discovery merge: peer-only revisions empty", "", stale.RevisionsText);
        Has("discovery merge: peer-only presence", "非账户设备", stale.AccountPresenceText);
        Eq("discovery merge: stale wording", "fresh=false · 宣告已过期", stale.DiscoveryFreshText);
        Eq("discovery merge: stale dialable-true wording", "dialable=true · 非可拨号候选（需 fresh && dialable）", stale.DiscoveryDialableText);
        Check(!stale.IsDialableCandidate && !stale.IsEffectivelyFresh, "discovery merge: stale + dialable=true is NOT a dialable candidate");

        Eq("discovery merge: note says discovered is not verified", "discovery.list 只读显示最近收到的签名公告线索：trust=discovered 是已发现（未验证），不等于已验证身份、已配对或账户已确认，也不是在线状态。fresh 以快照 nowUnixMs 计；快照放置后本地经过时间超过 expiresAtUnixMs 时，界面会降级为过期、不再是拨号候选。只有当前有效 fresh && dialable 才是可拨号候选，仍不代表已连接。", vm.DiscoveryNoteText);

        // Filters apply to the merged rows (including peer-only rows and endpoints).
        vm.DeviceSearchQuery = "node-stale";
        Check(vm.DeviceItems.Count == 1 && vm.DeviceItems[0].NodeId == "node-stale" && vm.DeviceItems[0].IsDiscoveryOnly,
            "discovery filter: matches peer-only nodeId");
        Eq("discovery filter: count", "设备页 5 行（纯发现 2 行） · 账户已确认 3 台 · discovery 表 4 条（原始条目，含已匹配/过期/阻止） · 匹配 1", vm.DevicesCountText);
        vm.DeviceSearchQuery = "24041";
        Check(vm.DeviceItems.Count == 1 && vm.DeviceItems[0].NodeId == "node-other", "discovery filter: matches peer endpoint");
        vm.DeviceSearchQuery = "zzz-no-match";
        Check(vm.DeviceItems.Count == 0 && vm.IsDevicesFilterEmptyVisible && !vm.IsDevicesListVisible,
            "discovery filter: no match shows filter-empty, not data-empty");
        vm.DeviceSearchQuery = "";
        Check(vm.DeviceItems.Count == 5, "discovery filter: clearing restores merged rows");

        // Pure merge: unavailable/error discovery contributes no rows but never removes account rows.
        var onlyAccount = DashboardPresentation.BuildDevices(
            TestData.DevicesAvailable(TestData.Device("node-other", "Other Device")), TestData.DiscoveryUnavailable());
        Check(onlyAccount.Count == 1 && onlyAccount[0].DisplayName == "Other Device" && !onlyAccount[0].HasDiscovery,
            "discovery merge pure: unavailable discovery keeps account rows");
        var onlyPeers = DashboardPresentation.BuildDevices(TestData.DevicesUnavailable(),
            TestData.DiscoveryAvailable("self-discovery-node",
                TestData.Peer("peer-a"), TestData.Peer("peer-b", fresh: false)));
        Check(onlyPeers.Count == 2 && onlyPeers.All(r => r.IsDiscoveryOnly && !r.IsSelf && r.DisplayName == r.NodeId),
            "discovery merge pure: available peers show without account snapshot, named by nodeId, not self");
        var none = DashboardPresentation.BuildDevices(TestData.DevicesUnavailable(), TestData.DiscoveryUnavailable());
        Check(none.Count == 0, "discovery merge pure: both unavailable yields no fabricated rows");
        var errorNoRows = DashboardPresentation.BuildDevices(TestData.DevicesAvailable(TestData.Device("node-other", "Other")),
            TestData.DiscoveryError());
        Check(errorNoRows.Count == 1 && !errorNoRows[0].HasDiscovery, "discovery merge pure: discovery error yields no peer rows");

        // No forbidden fields leak into any rendered text.
        var allText = string.Join(" | ", vm.DeviceItems.SelectMany(r => new[]
        {
            r.DisplayName, r.NodeIdText, r.RevisionsText, r.AccountPresenceText, r.DiscoveryBadgeText,
            r.DiscoveryEndpointsText, r.DiscoveryTrustText, r.DiscoveryFreshText, r.DiscoveryDialableText, r.DiscoveryAnnouncedText
        })) + " | " + vm.DiscoverySummaryText + " | " + vm.DiscoveryNoteText;
        foreach (var forbidden in new[] { "lastSource", "signature", "certificate", "bind", "local bind" })
            Check(!allText.Contains(forbidden, StringComparison.OrdinalIgnoreCase), "discovery merge: rendered text never includes " + forbidden);
        return Task.CompletedTask;
    }

    private static Task DiscoveryStatesAsync()
    {
        var twoDevices = TestData.DevicesAvailable(
            TestData.Device("node-other", "Other Device"),
            TestData.Device("node-self", "Laptop"));
        var vm = new DashboardViewModel();

        // Connected but no discovery result yet: independent hint, account list normal.
        vm.Apply(Snapshot(devices: twoDevices));
        Check(vm.IsDiscoveryHintVisible && !vm.IsDiscoveryUnavailableVisible && !vm.IsDiscoveryEmptyVisible && !vm.IsDiscoveryErrorVisible,
            "discovery states: not loaded shows only the hint");
        Eq("discovery states: not loaded badge", "未读取", vm.DiscoveryBadgeText);
        Eq("discovery states: not loaded summary", "尚未读取 discovery.list。", vm.DiscoverySummaryText);
        Eq("discovery states: not loaded hint", "当前快照还没有 discovery.list 结果，点击刷新重新读取。", vm.DiscoveryHintText);
        Eq("discovery states: not loaded colour", "#66768C", vm.DiscoveryBadgeColor);
        Check(vm.IsDevicesListVisible && vm.DeviceItems.Count == 2, "discovery states: no discovery result keeps account list");

        // Unavailable (discovery not enabled) is a normal result and must not block account devices.
        vm.Apply(Snapshot(devices: twoDevices, discovery: TestData.DiscoveryUnavailable()));
        Check(vm.IsDiscoveryUnavailableVisible && !vm.IsDiscoveryHintVisible && !vm.IsDiscoveryEmptyVisible && !vm.IsDiscoveryErrorVisible,
            "discovery unavailable: only unavailable panel is visible");
        Eq("discovery unavailable: badge", "未启用", vm.DiscoveryBadgeText);
        Eq("discovery unavailable: badge colour", "#A35B17", vm.DiscoveryBadgeColor);
        Eq("discovery unavailable: summary", "available=false · unavailableReason=discovery_not_enabled · source network_discovery", vm.DiscoverySummaryText);
        Eq("discovery unavailable: title", "在线发现未启用（不是错误）", vm.DiscoveryUnavailableTitleText);
        Eq("discovery unavailable: reason", "available=false · unavailableReason=discovery_not_enabled", vm.DiscoveryUnavailableReasonText);
        Has("discovery unavailable: not a call failure", "这不是调用失败", vm.DiscoveryUnavailableText);
        Has("discovery unavailable: not empty snapshot", "也不是「尚未发现」的已启用空发现表", vm.DiscoveryUnavailableText);
        Has("discovery unavailable: does not block account list", "不会阻塞上面的账户设备清单", vm.DiscoveryUnavailableText);
        Has("discovery unavailable: hint listen", "--listen <addr> --discover", vm.DiscoveryUnavailableHintText);
        Has("discovery unavailable: hint identity", "--identity-file <file>", vm.DiscoveryUnavailableHintText);
        Has("discovery unavailable: hint revocations", "--revocations-url <url>", vm.DiscoveryUnavailableHintText);
        Has("discovery unavailable: hint default off", "默认不启用", vm.DiscoveryUnavailableHintText);
        Check(vm.IsDevicesListVisible && vm.DeviceItems.Count == 2 && vm.DeviceItems[1].IsSelf,
            "discovery unavailable: account list and self badge remain visible");
        Check(!vm.IsDevicesUnavailableVisible && !vm.IsDevicesErrorVisible && !vm.IsDevicesEmptyVisible,
            "discovery unavailable: account state unchanged");
        Eq("discovery unavailable: account count unchanged", "共 2 台已确认设备", vm.DevicesCountText);
        Check(!vm.DeviceItems[0].HasDiscovery, "discovery unavailable: no discovery fields on account rows");

        // Account unavailable + discovery unavailable: both normal hints, no rows.
        vm.Apply(Snapshot(devices: TestData.DevicesUnavailable(), discovery: TestData.DiscoveryUnavailable()));
        Check(vm.IsDevicesUnavailableVisible && vm.IsDiscoveryUnavailableVisible, "discovery unavailable: both unavailable panels visible");
        Check(vm.DeviceItems.Count == 0 && !vm.IsDevicesListVisible && !vm.IsDevicesToolbarVisible,
            "discovery unavailable: no rows or toolbar when account is also unavailable");

        // Account unavailable + discovery peers: peer-only rows still render (not account devices).
        vm.Apply(Snapshot(devices: TestData.DevicesUnavailable(),
            discovery: TestData.DiscoveryAvailable("self-discovery-node", TestData.Peer("peer-only"))));
        Check(vm.IsDevicesUnavailableVisible && vm.IsDevicesListVisible && vm.DeviceItems.Count == 1,
            "discovery available: peers render even when account snapshot is unavailable");
        Check(vm.DeviceItems[0].IsDiscoveryOnly && vm.DeviceItems[0].DisplayName == "peer-only" && !vm.DeviceItems[0].IsSelf,
            "discovery available: peer-only row named by nodeId, not self");
        Eq("discovery available: peer-only count", "设备页 1 行（纯发现 1 行） · 账户未配置 · discovery 表 1 条（原始条目，含已匹配/过期/阻止）", vm.DevicesCountText);

        // Available with zero peers is a real enabled-but-empty discovery table.
        vm.Apply(Snapshot(devices: twoDevices, discovery: TestData.DiscoveryEmpty()));
        Check(vm.IsDiscoveryEmptyVisible && !vm.IsDiscoveryUnavailableVisible && !vm.IsDiscoveryErrorVisible && !vm.IsDiscoveryHintVisible,
            "discovery empty: only empty panel visible");
        Eq("discovery empty: badge", "已启用", vm.DiscoveryBadgeText);
        Eq("discovery empty: badge colour", "#15805E", vm.DiscoveryBadgeColor);
        Eq("discovery empty: summary", "source network_discovery · selfNodeId self-discovery-node · 快照于 nowUnixMs 1766990000000 · tableTtlMs 7000 · peers 0", vm.DiscoverySummaryText);
        Has("discovery empty: says not discovered yet", "尚未发现", vm.DiscoveryEmptyText);
        Has("discovery empty: available=true peers=[]", "available=true, peers=[]", vm.DiscoveryEmptyText);
        Check(vm.IsDevicesListVisible && vm.DeviceItems.Count == 2, "discovery empty: account list still shown");
        Eq("discovery empty: merged count", "设备页 2 行（纯发现 0 行） · 账户已确认 2 台 · discovery 表 0 条（原始条目，含已匹配/过期/阻止）", vm.DevicesCountText);

        // Account available empty + discovery available empty: both empty states are distinct from unavailable.
        vm.Apply(Snapshot(devices: TestData.DevicesEmpty(), discovery: TestData.DiscoveryEmpty()));
        Check(vm.IsDevicesEmptyVisible && vm.IsDiscoveryEmptyVisible, "discovery empty: account-empty and discovery-empty can both be shown");

        // Error must not masquerade as empty/unavailable and must not remove account rows.
        vm.Apply(Snapshot(devices: twoDevices, discovery: TestData.DiscoveryError("protocol.error", "bad discovery payload")));
        Check(vm.IsDiscoveryErrorVisible && !vm.IsDiscoveryUnavailableVisible && !vm.IsDiscoveryEmptyVisible && !vm.IsDiscoveryHintVisible,
            "discovery error: only error panel visible");
        Eq("discovery error: badge", "读取失败", vm.DiscoveryBadgeText);
        Eq("discovery error: badge colour", "#B4473D", vm.DiscoveryBadgeColor);
        Eq("discovery error: summary", "discovery.list 调用失败 · protocol.error: bad discovery payload", vm.DiscoverySummaryText);
        Eq("discovery error: title", "读取发现快照失败", vm.DiscoveryErrorTitleText);
        Has("discovery error: text carries code", "protocol.error: bad discovery payload", vm.DiscoveryErrorText);
        Has("discovery error: not empty table", "这不是空发现表", vm.DiscoveryErrorText);
        Has("discovery error: not unavailable", "也不代表在线发现未启用", vm.DiscoveryErrorText);
        Check(vm.IsDevicesListVisible && vm.DeviceItems.Count == 2 && vm.DeviceItems.All(r => !r.HasDiscovery),
            "discovery error: account list stays intact without fabricated peers");

        // Disconnected / connecting snapshots ignore stale discovery payloads.
        vm.Apply(Snapshot(connected: false, devices: twoDevices, discovery: TestData.DiscoveryAvailable("self-discovery-node", TestData.Peer("peer-1"))));
        Check(vm.IsDiscoveryHintVisible && !vm.IsDiscoveryEmptyVisible && vm.DeviceItems.Count == 0 && !vm.IsDevicesListVisible,
            "discovery hint: disconnected ignores stale discovery payload");
        Eq("discovery hint: disconnected badge", "未连接", vm.DiscoveryBadgeText);
        Eq("discovery hint: disconnected summary", "discovery.list · 等待连接", vm.DiscoverySummaryText);
        Eq("discovery hint: disconnected text", "连接 Node 后，这里显示 discovery.list 的只读发现表快照。", vm.DiscoveryHintText);
        vm.Apply(Snapshot(connected: false, connecting: true, hasSession: false));
        Eq("discovery hint: connecting badge", "等待连接", vm.DiscoveryBadgeText);
        Eq("discovery hint: connecting summary", "正在等待 Node 连接…", vm.DiscoverySummaryText);
        Eq("discovery hint: connecting text", "正在连接 Node，连接完成后读取 discovery.list…", vm.DiscoveryHintText);

        // Identity mismatch between devices.list selfNodeId and discovery.list selfNodeId.
        vm.Apply(Snapshot(devices: twoDevices,
            discovery: TestData.DiscoveryAvailable("other-discovery-self", TestData.Peer("other-discovery-self"), TestData.Peer("peer-x"))));
        Check(vm.IsDiscoveryIdentityMismatchVisible, "discovery mismatch: different selfNodeIds show the warning");
        Has("discovery mismatch: names devices id", "devices.list selfNodeId node-self", vm.DiscoveryIdentityMismatchText);
        Has("discovery mismatch: names discovery id", "discovery.list selfNodeId other-discovery-self", vm.DiscoveryIdentityMismatchText);
        Has("discovery mismatch: self badge stays devices-only", "本机徽标仍只来自 devices.list", vm.DiscoveryIdentityMismatchText);
        Check(vm.DeviceItems.Count(i => i.IsSelf) == 1 && vm.DeviceItems.Single(i => i.IsSelf).NodeId == "node-self",
            "discovery mismatch: self badge only on devices.list self row");
        Check(vm.DeviceItems.Where(i => i.IsDiscoveryOnly).All(i => !i.IsSelf),
            "discovery mismatch: no discovery-only row marked self");

        // Trust wording for all five trust values (account unavailable: peer-only rows).
        vm.Apply(Snapshot(devices: TestData.DevicesUnavailable(),
            discovery: TestData.DiscoveryAvailable("self-discovery-node",
                TestData.Peer("p-disc", trust: "discovered", fresh: true, dialable: true),
                TestData.Peer("p-ver", trust: "verified", fresh: false, dialable: true),
                TestData.Peer("p-shared", trust: "shared", fresh: true, dialable: true),
                TestData.Peer("p-block", trust: "blocked", fresh: true, dialable: false),
                TestData.Peer("p-rev", trust: "revoked", fresh: false, dialable: false))));
        Check(vm.DeviceItems.Count == 5, "discovery trust: five peer-only rows");
        Check(vm.DeviceItems.Select(row => row.NodeId).SequenceEqual(new[] { "p-block", "p-disc", "p-rev", "p-shared", "p-ver" }),
            "discovery trust: five peer-only rows sorted by nodeId ordinal");
        var block = vm.DeviceItems[0];
        Eq("discovery trust: blocked text", "trust blocked · 已阻止", block.DiscoveryTrustText);
        Check(block.DiscoveryBadgeText == "已阻止" && !block.IsDialableCandidate && block.DiscoveryDialableText.Contains("非可拨号候选", StringComparison.Ordinal),
            "discovery trust: blocked with endpoints & fresh is not dialable");
        var disc = vm.DeviceItems[1];
        Eq("discovery trust: discovered text", "trust discovered · 已发现（未验证）", disc.DiscoveryTrustText);
        Check(!disc.DiscoveryTrustText.Contains("已验证", StringComparison.Ordinal), "discovery trust: discovered is not worded verified");
        Eq("discovery trust: discovered badge", "已发现 · 未验证", disc.DiscoveryBadgeText);
        Check(disc.IsDialableCandidate, "discovery trust: fresh discovered peer is a dial candidate");
        var rev = vm.DeviceItems[2];
        Eq("discovery trust: revoked text", "trust revoked · 已吊销", rev.DiscoveryTrustText);
        Check(rev.DiscoveryBadgeText == "已吊销" && !rev.IsDialableCandidate, "discovery trust: revoked is not dialable");
        var shared = vm.DeviceItems[3];
        Eq("discovery trust: shared text", "trust shared · 共享信任", shared.DiscoveryTrustText);
        Check(shared.DiscoveryBadgeText == "共享信任" && shared.IsDialableCandidate, "discovery trust: fresh shared peer is a dial candidate");
        var ver = vm.DeviceItems[4];
        Eq("discovery trust: verified text", "trust verified · 已通过 KSH-1 握手验证", ver.DiscoveryTrustText);
        Check(ver.DiscoveryBadgeText == "已验证 · 握手" && !ver.IsDialableCandidate,
            "discovery trust: verified but stale is not dialable candidate");
        Eq("discovery trust: verified stale dialable wording", "dialable=true · 非可拨号候选（需 fresh && dialable）", ver.DiscoveryDialableText);
        return Task.CompletedTask;
    }

    private static async Task DiscoveryControllerIntegrationAsync()
    {
        var session = new FakeDashboardSession
        {
            Capabilities = TestData.Caps(TestData.InfoCap(), TestData.ImageCap()),
            Grants = TestData.NoGrants(),
            Invocations = TestData.Invocations(),
            Audit = TestData.Audit(),
        };
        session.ConnectHandler = _ =>
        {
            session.ReadyInfo = TestData.Ready(capabilityCount: 2);
            session.MarkConnected();
            return Task.CompletedTask;
        };
        session.InvokeHandler = (request, _) => Task.FromResult(
            request.Capability == "kitx.system.info" ? TestData.SuccessInvoke() : TestData.FailedInvoke());
        session.ListDevicesHandler = _ => Task.FromResult(TestData.DevicesResult(
            TestData.Device("node-other", "Other Device"),
            TestData.Device("node-self", "Laptop", 7, 2, 1)));
        // FakeDashboardSession default: discovery unavailable (discovery_not_enabled).

        var controller = new DashboardController((_, _) => session);
        await using var controllerScope = controller;
        var vm = new DashboardViewModel(controller, nodePath: "fake-node");
        vm.Apply(controller.GetSnapshot());
        await vm.ConnectAsync();

        var snap = controller.GetSnapshot();
        Check(session.ListDiscoveryCalls == 1, "discovery integration: connect calls discovery.list once");
        Check(snap.Discovery is { IsUnavailable: true } && snap.Discovery.UnavailableReason == "discovery_not_enabled",
            "discovery integration: default connect shows unavailable (not error)");
        Check(snap.Devices is { IsAvailable: true } && vm.DeviceItems.Count == 2 && vm.IsDevicesListVisible,
            "discovery integration: unavailable discovery does not block account device rows");
        Check(vm.IsDiscoveryUnavailableVisible && !vm.IsDiscoveryErrorVisible && vm.IsDevicesUnavailableVisible == false,
            "discovery integration: view model shows discovery unavailable hint beside account list");

        // Available + peers: merged rows appear on refresh without disturbing the toolbox.
        session.ListDiscoveryHandler = _ => Task.FromResult(TestData.DiscoveryResult("node-self",
            TestData.Peer("node-other", trust: "discovered", fresh: true, dialable: true),
            TestData.Peer("node-other", trust: "discovered", fresh: true, dialable: true),
            TestData.Peer("node-self", trust: "verified", fresh: true, dialable: true),
            TestData.Peer("peer-extra", trust: "discovered", fresh: false, dialable: true)));
        await vm.RefreshAsync();
        snap = controller.GetSnapshot();
        Check(session.ListDiscoveryCalls == 2, "discovery integration: refresh calls discovery.list once");
        Check(snap.Discovery is { IsAvailable: true, Peers.Count: 4 }, "discovery integration: refresh snapshot carries all peers (including stale)");
        Check(vm.DeviceItems.Count == 3, "discovery integration: duplicate peer nodeId merges into one account row plus one peer-only row");
        Check(vm.DeviceItems[0].HasDiscovery && !vm.DeviceItems[0].IsDiscoveryOnly && vm.DeviceItems[0].DisplayName == "Other Device",
            "discovery integration: matched account row keeps displayName and gains peer clue");
        Check(vm.DeviceItems[2].IsDiscoveryOnly && vm.DeviceItems[2].NodeId == "peer-extra" && !vm.DeviceItems[2].IsSelf,
            "discovery integration: extra peer is a peer-only row");
        Check(!vm.DeviceItems[2].IsDialableCandidate && vm.DeviceItems[0].IsDialableCandidate,
            "discovery integration: stale extra peer is not a dial candidate");
        Check(vm.SelectedCapabilityKey == "kitx.system.info@1" && vm.CanInvokeSelected,
            "discovery integration: toolbox selection remains usable");

        // Post-invoke overview refresh also reads discovery.list.
        var discoveryCallsBeforeInvoke = session.ListDiscoveryCalls;
        await vm.InvokeSelectedAsync();
        Check(controller.GetSnapshot().LastInvokeAttempt == 1 && session.ListDiscoveryCalls == discoveryCallsBeforeInvoke + 1,
            "discovery integration: post-invoke overview refresh re-reads discovery.list");

        // Discovery non-transport error: explicit error state, connection stays, devices intact.
        session.ListDiscoveryHandler = _ => throw new NodeIpcException("protocol.error", "discovery.list payload rejected");
        await vm.RefreshAsync();
        snap = controller.GetSnapshot();
        Check(snap.IsConnected && snap.Discovery is { IsError: true } && snap.Discovery.ErrorCode == "protocol.error",
            "discovery integration: protocol error becomes error state, not disconnect");
        Check(vm.IsDiscoveryErrorVisible && !vm.IsDiscoveryUnavailableVisible && !vm.IsDiscoveryEmptyVisible,
            "discovery integration: view model shows discovery error only");
        Has("discovery integration: error carries code", "protocol.error", vm.DiscoveryErrorText);
        Check(vm.DeviceItems.Count == 2 && vm.IsDevicesListVisible, "discovery integration: discovery error drops no account rows");
        Check(vm.SelectedCapabilityKey == "kitx.system.info@1" && vm.CanInvokeSelected,
            "discovery integration: toolbox remains usable after discovery error");

        // Back to unavailable: normal state, not error.
        session.ListDiscoveryHandler = _ => Task.FromResult(TestData.DiscoveryUnavailableResult());
        await vm.RefreshAsync();
        Check(vm.IsDiscoveryUnavailableVisible && !vm.IsDiscoveryErrorVisible, "discovery integration: unavailable after error is not sticky");
        Check(controller.GetSnapshot().IsConnected && vm.DeviceItems.Count == 2, "discovery integration: connection/account list intact");

        // Device error does not overwrite a good discovery snapshot read in the same refresh.
        session.ListDiscoveryHandler = _ => Task.FromResult(TestData.DiscoveryResult("node-self",
            TestData.Peer("peer-keep", trust: "discovered", fresh: true, dialable: true)));
        session.ListDevicesHandler = _ => throw new NodeIpcException("protocol.error", "devices.list payload rejected");
        await vm.RefreshAsync();
        snap = controller.GetSnapshot();
        Check(snap.IsConnected && snap.Devices is { IsError: true }, "discovery integration: devices error stays explicit error");
        Check(snap.Discovery is { IsAvailable: true, Peers.Count: 1 }, "discovery integration: devices error does not overwrite discovery");
        Check(vm.DeviceItems.Count == 1 && vm.DeviceItems[0].IsDiscoveryOnly && vm.DeviceItems[0].NodeId == "peer-keep",
            "discovery integration: discovery peers still shown when account devices error");
        Eq("discovery integration: devices error count does not say 0 confirmed",
            "设备页 1 行（纯发现 1 行） · 账户设备读取失败 · discovery 表 1 条（原始条目，含已匹配/过期/阻止）", vm.DevicesCountText);

        // Transport failure on discovery read: existing Faulted semantics, both snapshots cleared.
        session.ListDevicesHandler = _ => Task.FromResult(TestData.DevicesResult(TestData.Device("node-self", "Laptop")));
        session.ListDiscoveryHandler = _ => throw new NodeIpcException("transport.closed", "stdin closed");
        await vm.RefreshAsync();
        snap = controller.GetSnapshot();
        Check(!snap.IsConnected && snap.State == NodeConnectionState.Faulted, "discovery integration: transport failure faults the session");
        Check(snap.Discovery is null && snap.Devices is null, "discovery integration: transport failure clears both snapshots");
        Check(vm.DeviceItems.Count == 0 && !vm.IsDevicesListVisible && !vm.IsDiscoveryErrorVisible && !vm.IsDiscoveryUnavailableVisible,
            "discovery integration: fault clears merged rows and discovery state");
        Check(session.DisposeCalls == 1, "discovery integration: transport failure disposes session once");
    }

    private static Task DiscoveryFreshnessElapsedAsync()
    {
        long nowMs = 0;
        var vm = new DashboardViewModel(monotonicMs: () => nowMs);
        var baseNow = TestData.DiscoveryNowUnixMs;
        var peerFresh = TestData.Peer("node-fresh", trust: "discovered", fresh: true, dialable: true,
            lastAnnouncedUnixMs: baseNow - 1000, expiresAtUnixMs: baseNow + 6000);
        var peerReportedStale = TestData.Peer("node-stalereported", trust: "discovered", fresh: false, dialable: true,
            lastAnnouncedUnixMs: baseNow - 8000, expiresAtUnixMs: baseNow - 1000);
        var discovery = TestData.DiscoveryAvailable("node-self", peerFresh, peerReportedStale);
        var snapshot = Snapshot(
            devices: TestData.DevicesAvailable(TestData.Device("node-self", "Laptop")),
            discovery: discovery);

        vm.Apply(snapshot);
        var fresh = vm.DeviceItems[0];
        Check(fresh.NodeId == "node-fresh" && fresh.IsEffectivelyFresh && fresh.IsDialableCandidate,
            "freshness: Node-reported fresh peer is an effective fresh candidate at apply time");
        Eq("freshness: initial fresh wording", "fresh=true · 宣告仍在 TTL 内", fresh.DiscoveryFreshText);
        Eq("freshness: initial dialable wording", "dialable=true · 可拨号候选（仅 fresh && dialable）", fresh.DiscoveryDialableText);
        var reportedStale = vm.DeviceItems[2];
        Check(reportedStale.NodeId == "node-stalereported" && !reportedStale.IsEffectivelyFresh
            && !reportedStale.IsDialableCandidate,
            "freshness: Node-reported fresh=false peer is never an effective fresh candidate");
        Eq("freshness: reported stale wording kept", "fresh=false · 宣告已过期", reportedStale.DiscoveryFreshText);
        Has("freshness: summary says snapshot at nowUnixMs", "快照于 nowUnixMs 1766990000000", vm.DiscoverySummaryText);
        Has("freshness: note explains local expiry degradation", "本地经过时间超过 expiresAtUnixMs", vm.DiscoveryNoteText);

        var notifications = 0;
        vm.PropertyChanged += (_, _) => notifications++;

        // One millisecond before expiresAtUnixMs (6000 ms remaining at apply time) still fresh.
        nowMs = 5999;
        vm.Tick();
        Check(notifications == 0, "freshness: tick before the expiry boundary does not rebuild/notify");
        Check(vm.DeviceItems[0].IsEffectivelyFresh && vm.DeviceItems[0].IsDialableCandidate,
            "freshness: 1 ms before the expiry boundary the peer is still a dial candidate");

        // At elapsed == remaining TTL the strict boundary flips to stale without any Node I/O.
        nowMs = 6000;
        vm.Tick();
        Check(notifications > 0, "freshness: tick at the boundary notifies the UI to re-render");
        fresh = vm.DeviceItems[0];
        Check(fresh.HasDiscovery && !fresh.IsEffectivelyFresh && !fresh.IsDialableCandidate,
            "freshness: elapsed reaching expiresAtUnixMs degrades effective fresh and candidate flag");
        Eq("freshness: degraded fresh wording",
            "fresh=false · 快照后已过期（本地经过时间已超过 expiresAtUnixMs）", fresh.DiscoveryFreshText);
        Eq("freshness: degraded dialable wording",
            "dialable=true · 非可拨号候选（需 fresh && dialable）", fresh.DiscoveryDialableText);
        Eq("freshness: expiry never upgrades trust", "已发现 · 未验证", fresh.DiscoveryBadgeText);
        Check(vm.DeviceItems.Count == 3, "freshness: expired peer stays visible as a stale clue row");

        // Re-applying the same discovery snapshot must not reset the local elapsed anchor.
        nowMs = 7000;
        vm.Apply(snapshot);
        fresh = vm.DeviceItems[0];
        Check(!fresh.IsEffectivelyFresh && !fresh.IsDialableCandidate,
            "freshness: re-applying the same discovery snapshot does not reset the elapsed anchor");
        Eq("freshness: still degraded after same-snapshot re-apply",
            "fresh=false · 快照后已过期（本地经过时间已超过 expiresAtUnixMs）", fresh.DiscoveryFreshText);

        // A genuinely new discovery.list snapshot (refresh) starts a new elapsed window.
        var refreshedNow = baseNow + 7000;
        var refreshedPeer = TestData.Peer("node-fresh", trust: "discovered", fresh: true, dialable: true,
            lastAnnouncedUnixMs: refreshedNow - 1000, expiresAtUnixMs: refreshedNow + 6000);
        var refreshedDiscovery = DashboardDiscoverySnapshot.FromResult(new NodeDiscoveryListResult(true,
            "network_discovery", "node-self", refreshedNow, 7000, new[] { refreshedPeer }, null));
        vm.Apply(Snapshot(devices: TestData.DevicesAvailable(TestData.Device("node-self", "Laptop")),
            discovery: refreshedDiscovery));
        fresh = vm.DeviceItems[0];
        Check(fresh.IsEffectivelyFresh && fresh.IsDialableCandidate,
            "freshness: a new discovery snapshot restarts the local elapsed window");
        Eq("freshness: refreshed fresh wording restored", "fresh=true · 宣告仍在 TTL 内", fresh.DiscoveryFreshText);
        Has("freshness: summary carries refreshed snapshot time", "快照于 nowUnixMs " + refreshedNow, vm.DiscoverySummaryText);
        nowMs = refreshedNow - baseNow + 5999;
        vm.Tick();
        Check(vm.DeviceItems[0].IsDialableCandidate, "freshness: refreshed peer still candidate 1 ms before its boundary");
        nowMs = refreshedNow - baseNow + 6000;
        vm.Tick();
        Check(!vm.DeviceItems[0].IsDialableCandidate, "freshness: refreshed peer expires on its own new boundary");

        Check(DashboardPresentation.IsEffectivelyFresh(refreshedPeer, refreshedNow, 5999)
            && !DashboardPresentation.IsEffectivelyFresh(refreshedPeer, refreshedNow, 6000),
            "freshness: helper uses strict now + elapsed < expiresAtUnixMs boundary");
        Check(!DashboardPresentation.IsEffectivelyFresh(peerReportedStale, baseNow, 0),
            "freshness: helper respects Node-reported fresh=false at zero elapsed");
        return Task.CompletedTask;
    }
}