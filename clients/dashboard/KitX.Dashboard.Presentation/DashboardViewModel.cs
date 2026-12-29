using System.ComponentModel;
using System.Globalization;
using System.Text.Json;
using KitX.Console.Node;
using KitX.Dashboard.Core;

namespace KitX.Dashboard.Presentation;

/// <summary>
/// BCL-only view model / presenter for the new Dashboard window. It derives every visible text,
/// flag, list and command-availability value from an immutable <see cref="DashboardStateSnapshot"/>,
/// and owns the window-local presentation state (page, search text, selected capability, JSON
/// input and its validation). The controller remains the only owner of connection/session/attempt/
/// cancel/fault semantics: this class only reads snapshots and forwards explicit UI actions to it.
/// </summary>
public sealed class DashboardViewModel : INotifyPropertyChanged
{
    private static readonly JsonElement EmptyObjectInput = JsonDocument.Parse("{}").RootElement.Clone();

    private readonly DashboardController? _controller;
    private readonly string? _devTestIdentity;
    private DashboardStateSnapshot _snapshot = new();
    private IReadOnlyList<ActivityItem> _activityItems;
    private IReadOnlyList<DeviceItem> _allDeviceItems = Array.Empty<DeviceItem>();
    private IReadOnlyList<DeviceItem> _filteredDeviceItems = Array.Empty<DeviceItem>();
    private string _deviceSearchQuery = string.Empty;
    private IReadOnlyList<CapabilityItem> _allCapabilityItems = Array.Empty<CapabilityItem>();
    private IReadOnlyList<CapabilityItem> _filteredCapabilities = Array.Empty<CapabilityItem>();
    private string _searchQuery = string.Empty;
    private string? _selectedCapabilityKey;
    private string? _inputCapabilityKey;
    private string _inputText = string.Empty;
    private string _inputValidationMessage = string.Empty;
    private string _currentPage = "home";
    private string _nodePath = string.Empty;
    private readonly string _accountStatePath;
    private readonly Func<long> _monotonicMs;
    private DashboardDiscoverySnapshot? _timedDiscovery;
    private long _timedDiscoveryAtMs;
    private string _freshnessSignature = string.Empty;

    public DashboardViewModel(DashboardController? controller = null, string? devTestIdentity = null, string? nodePath = null, string? accountStatePath = null, Func<long>? monotonicMs = null)
    {
        _controller = controller;
        _devTestIdentity = devTestIdentity;
        _nodePath = nodePath ?? string.Empty;
        // IsNullOrWhiteSpace only for validation: a non-blank path is displayed/passed verbatim.
        _accountStatePath = string.IsNullOrWhiteSpace(accountStatePath) ? string.Empty : accountStatePath;
        _monotonicMs = monotonicMs ?? (() => Environment.TickCount64);
        _activityItems = DashboardPresentation.BuildActivity(_snapshot);
    }

    public event PropertyChangedEventHandler? PropertyChanged;

    private void OnPropertyChanged(string? propertyName) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(propertyName));

    // ------------------------------------------------------------------ snapshot-derived primitives

    private bool Connected => _snapshot.IsConnected;
    private bool IsConnecting => _snapshot.IsConnecting;
    private bool IsFaulted => !Connected && !IsConnecting && _snapshot.State == NodeConnectionState.Faulted;
    private string? ConnectionMessage => _snapshot.ConnectionMessage;
    private string? OperationMessage => _snapshot.OperationMessage;
    private NodeReadyInfo? Ready => _snapshot.ReadyInfo;
    private NodePrincipalInfo? Principal => Ready?.Principal;
    private int? CapabilityCount => Connected ? (_snapshot.Capabilities?.Capabilities.Count ?? Ready?.CapabilityCount) : null;
    private long? GrantTotal => Connected
        ? (_snapshot.Grants?.Total ?? (Ready?.GrantCount is int readyGrants ? readyGrants : null))
        : null;
    private int ActiveGrants => Connected ? _snapshot.ActiveGrantCount : 0;
    private string StatusDotColor => Connected ? "#199269" : IsConnecting ? "#D5912D" : IsFaulted ? "#B4473D" : "#9BA9BC";

    private string? DevLabel => _devTestIdentity ?? _snapshot.DevTestIdentity;
    private bool DevIdentityActive => !string.IsNullOrWhiteSpace(DevLabel) || Ready?.IsolatedTestIdentity == true;

    private bool IsQueryEmpty => _searchQuery.Trim().Length == 0;
    private CapabilityItem? SelectedItem => _selectedCapabilityKey is null
        ? null
        : _filteredCapabilities.FirstOrDefault(item => item.Key == _selectedCapabilityKey);
    private NodeCapabilityInfo? SelectedCapabilityInfo => Connected && _selectedCapabilityKey is not null
        ? FindCapability(_snapshot, _selectedCapabilityKey)
        : null;
    private bool HasSelectionDetail => SelectedItem is not null && SelectedCapabilityInfo is not null;

    /// <summary>
    /// The result card is only shown for the capability currently selected, and only when the
    /// snapshot still carries the result of the latest accepted attempt (attempt fencing guard).
    /// </summary>
    private NodeInvokeResult? SelectedResult => HasSelectionDetail
        && _snapshot.LastInvoke is { } result
        && string.Equals(_snapshot.LastInvokeCapability, _selectedCapabilityKey, StringComparison.Ordinal)
        && _snapshot.LastInvokeAttempt == _snapshot.InvokeAttempt
            ? result
            : null;

    // ------------------------------------------------------------------ window / sidebar / settings

    public string NodePath
    {
        get => _nodePath;
        set
        {
            var next = value ?? string.Empty;
            if (string.Equals(next, _nodePath, StringComparison.Ordinal))
                return;
            _nodePath = next;
            OnPropertyChanged(nameof(NodePath));
        }
    }

    public bool IsDevTestBannerVisible => DevIdentityActive;

    public string DevTestBannerText => DevIdentityActive
        ? "DEV / TEST · 隔离测试身份 " + (DevLabel ?? Ready?.Principal?.Id ?? "unknown") + " · 仅开发验证"
        : "DEV / TEST · 仅开发验证";

    public string ConnectionStatusText => IsConnecting ? "正在连接" : Connected ? "Node 在线" : IsFaulted ? "Node 已掉线" : "Node 未连接";

    public string ConnectionStatusDotColor => StatusDotColor;

    public string ConnectionStatusBadgeBackground => Connected ? "#E9F7F2" : IsConnecting ? "#FFF4DE" : IsFaulted ? "#FDECEA" : "#F1F5FA";

    public string SidebarNodeText => IsConnecting ? "正在连接 Node…" : Connected ? "Node 已连接" : IsFaulted ? "Node 已掉线" : "Node 未连接";

    public string SidebarNodeSubText => Connected
        ? (Principal?.Id ?? "—") + " · " + (CapabilityCount?.ToString() ?? "—") + " 项能力"
        : IsConnecting ? "等待 Node ready…" : ConnectionMessage ?? "在设置中连接本机 Node";

    public string SidebarNodeDotColor => StatusDotColor;

    public bool CanRefresh => Connected && !_snapshot.IsBusy;

    public bool CanDisconnect => _snapshot.HasSession || IsConnecting;

    public bool CanConnect => !IsConnecting;

    public bool IsNodePathEnabled => !IsConnecting;

    public string ConnectButtonText => IsConnecting ? "连接中…" : Connected ? "重新连接" : "连接 Node";

    public string DisconnectButtonText => IsConnecting ? "取消连接" : "断开";

    private string? SettingsMessage
    {
        get
        {
            var message = ConnectionMessage ?? OperationMessage;
            if (message is not null)
                return message;
            return IsConnecting ? "正在连接 Node…"
                : Connected && Ready is not null ? "已连接 · " + Ready.InstanceId + " · protocol " + Ready.Protocol
                : "尚未连接";
        }
    }

    public string SettingsConnectionMessageText => SettingsMessage ?? "尚未连接";

    public string SettingsConnectionMessageColor => ConnectionMessage is not null || OperationMessage is not null ? "#B4473D" : "#66768C";

    public string SettingsIdentityValueText => Connected && Principal is not null
        ? Principal.Id
        : DevIdentityActive ? "DEV/TEST" : "u-local";

    public string SettingsIdentityDetailText => Connected && Ready is not null && Principal is not null
        ? Principal.Kind + (Ready.IsolatedTestIdentity ? " · 隔离测试身份" : " · 本机默认身份")
        : DevIdentityActive
            ? "显式 DEV/TEST 开关（未连接）：仅开发验证，非生产身份"
            : "默认 u-local · grants=0 时不授予调用权限";

    // ------------------------------------------------------------------ pages

    public bool IsHomePage => _currentPage == "home";
    public bool IsDevicesPage => _currentPage == "devices";
    public bool IsToolboxPage => _currentPage == "toolbox";
    public bool IsSettingsPage => _currentPage == "settings";

    public string PageTitle => _currentPage switch
    {
        "devices" => "设备",
        "toolbox" => "工具箱",
        "settings" => "设置",
        _ => "首页",
    };

    public string PageSubtitle => _currentPage switch
    {
        "devices" => "本机 Node 与设备身份",
        "toolbox" => "选择能力、编辑 JSON 输入并调用真实 Node",
        "settings" => "连接、身份与这一片的边界",
        _ => "你的设备、能力与活动，一屏掌握",
    };

    // ------------------------------------------------------------------ home

    public string HeroStatusBadgeText => IsConnecting
        ? "正在连接本机 Node…"
        : Connected ? "本机 Node 在线 · " + (Principal?.Id ?? "—") : IsFaulted ? "Node 已掉线" : "等待连接本机 Node";

    public string HeroSubtitleText => Connected
        ? (CapabilityCount?.ToString() ?? "—") + " 项能力已经就绪。让设备与工具在你的工作台里各就各位。"
        : IsConnecting ? "正在等待本机 Node 的 ready 帧…"
        : ConnectionMessage ?? "连接本机 Node，Dashboard 会在这里展示真实的状态、能力与活动。";

    public string HomeNodeStateText => IsConnecting ? "连接中" : Connected ? "已连接" : IsFaulted ? "已掉线" : "未连接";

    public string HomeNodeDetailText => Connected && Ready is not null
        ? OperationMessage ?? "protocol " + Ready.Protocol + " · Node " + Ready.NodeVersion
        : IsConnecting ? "等待 Node ready…" : ConnectionMessage ?? "在设置中连接本机 Node";

    public string HomeNodeDotColor => StatusDotColor;

    public string HomeIdentityText => Connected ? Principal?.Id ?? "—" : "—";

    public string HomeIdentityDetailText => Connected
        ? (Principal?.Kind ?? "principal") + (Ready?.IsolatedTestIdentity == true ? " · 隔离测试身份" : " · 本机默认身份")
        : "尚未连接";

    public string HomeCapabilityCountText => Connected ? CapabilityCount?.ToString() ?? "—" : "—";

    public string HomeCapabilityDetailText => Connected ? "capabilities.list 返回" : "capabilities.list";

    public string HomeGrantCountText => Connected ? GrantTotal?.ToString() ?? "—" : "—";

    public string HomeGrantDetailText => Connected
        ? "生效 " + ActiveGrants + " / 总 " + (GrantTotal?.ToString() ?? "—")
        : "grants.list";

    public bool IsHomeInvokeResultVisible => _snapshot.LastInvoke is not null || _snapshot.IsInvoking;

    public string HomeInvokeResultTitle => _snapshot.LastInvoke is not null
        ? DashboardPresentation.FormatLastInvokeTitle(_snapshot.LastInvokeCapability)
        : _snapshot.IsInvoking
            ? "正在调用 · " + (_snapshot.LastInvokeCapability ?? "能力")
            : "最近一次调用结果（上次尝试）";

    public string HomeInvokeResultText => _snapshot.LastInvoke is { } lastInvoke
        ? DashboardPresentation.FormatInvokeText(lastInvoke)
        : _snapshot.IsInvoking
            ? "正在调用 " + (_snapshot.LastInvokeCapability ?? "能力") + "…"
            : string.Empty;

    public string HomeDeviceStateText => Connected ? "在线" : IsFaulted ? "已掉线" : "未连接";

    public string HomeDeviceStateColor => Connected ? "#15805E" : IsFaulted ? "#B4473D" : "#66768C";

    public string HomeInstanceIdText => Connected && Ready is not null ? Ready.InstanceId : "—";

    public string HomeDeviceProtocolText => Connected && Ready is not null
        ? Ready.NodeVersion + " · p" + Ready.Protocol
        : "—";

    public string HomeDevicePrincipalText => Connected ? Principal?.Id ?? "—" : "—";

    public IReadOnlyList<ActivityItem> ActivityItems => _activityItems;

    public string ActivitySummaryText => Connected
        ? "invocations " + (_snapshot.Invocations?.Total ?? 0) + " · audit " + (_snapshot.Audit?.Total ?? 0)
        : "等待连接";

    // ------------------------------------------------------------------ devices

    public string DevicesTitleText => Connected ? "本机设备 · " + (Principal?.Id ?? "—") : "等待连接";

    public string DevicesSubtitleText => Connected && Ready is not null
        ? Ready.InstanceId + " · " + Ready.NodeVersion
        : "连接 Node 后，这里显示真实设备身份与就绪信息。";

    public string DevicesStateText => Connected ? "已连接" : IsConnecting ? "连接中" : IsFaulted ? "已掉线" : "未连接";

    public string DevicesStateColor => Connected ? "#15805E" : IsFaulted ? "#B4473D" : "#66768C";

    public string DevicesInstanceIdText => Connected && Ready is not null ? Ready.InstanceId : "—";

    public string DevicesNodeVersionText => Connected && Ready is not null ? Ready.NodeVersion : "—";

    public string DevicesStandardVersionText => Connected && Ready is not null ? Ready.StandardVersion : "—";

    public string DevicesProtocolText => Connected && Ready is not null ? Ready.Protocol.ToString() : "—";

    public string DevicesPrincipalText => Connected ? Principal?.Id ?? "—" : "—";

    public string DevicesPrincipalKindText => Connected ? Principal?.Kind ?? "—" : "—";

    public string DevicesAccountText => Connected && Principal is not null
        ? (Principal.AccountId ?? "未报告") + " / " + (Principal.DeviceId ?? "未报告")
        : "—";

    public string DevicesIdentityText => Connected && Ready is not null
        ? (Ready.IsolatedTestIdentity ? "隔离测试身份（DEV/TEST）" : "u-local 本机默认身份")
        : "—";

    public string DevicesCountsText => Connected
        ? (CapabilityCount?.ToString() ?? "—") + " 项能力 · " + (GrantTotal?.ToString() ?? "—")
          + " 个 grant（生效 " + ActiveGrants + "）"
        : "—";

    // ------------------------------------------------------------------ devices · account device list (devices.list)

    private DashboardDevicesSnapshot? DevicesSnapshot => Connected ? _snapshot.Devices : null;

    private DashboardDiscoverySnapshot? DiscoverySnapshot => Connected ? _snapshot.Discovery : null;

    public string AccountStatePath => _accountStatePath;

    public string SettingsAccountStateText => string.IsNullOrWhiteSpace(_accountStatePath)
        ? "未指定（Node 未加载 Account state；devices.list 返回 available=false · account_state_not_configured）"
        : _accountStatePath;

    public string SettingsAccountStateHintText =>
        "--account-state <file> 原样透传给 Node；未指定时保持默认，不读取 KITX_ACCOUNT_STATE，也不自动扫描文件。";

    public IReadOnlyList<DeviceItem> DeviceItems => _filteredDeviceItems;

    private bool IsDeviceQueryEmpty => _deviceSearchQuery.Trim().Length == 0;

    public string DeviceSearchQuery
    {
        get => _deviceSearchQuery;
        set
        {
            var next = value ?? string.Empty;
            if (string.Equals(next, _deviceSearchQuery, StringComparison.Ordinal))
                return;
            _deviceSearchQuery = next;
            ApplyDeviceFilter();
            OnPropertyChanged(string.Empty);
        }
    }

    // The list is merged (devices.list + discovery.list). Rows exist when either snapshot is
    // Available, so discovery Unavailable/Error never hides account rows and discovery-only peers
    // still show when account state is Unavailable. Nothing is fabricated for unavailable/error.
    public bool IsDevicesToolbarVisible => _allDeviceItems.Count > 0;

    public bool IsDeviceSearchEnabled => IsDevicesToolbarVisible;

    public bool IsDevicesListVisible => _filteredDeviceItems.Count > 0;

    public bool IsDevicesEmptyVisible => DevicesSnapshot is { IsAvailable: true } && _allDeviceItems.Count == 0;

    public bool IsDevicesFilterEmptyVisible => _allDeviceItems.Count > 0 && _filteredDeviceItems.Count == 0;

    public bool IsDevicesUnavailableVisible => DevicesSnapshot is { IsUnavailable: true };

    public bool IsDevicesErrorVisible => DevicesSnapshot is { IsError: true };

    public bool IsDevicesHintVisible => DevicesSnapshot is null
        || (!DevicesSnapshot.IsAvailable && !DevicesSnapshot.IsUnavailable && !DevicesSnapshot.IsError);

    public string DevicesHintText => IsConnecting
        ? "正在连接 Node，连接完成后读取 devices.list…"
        : Connected
            ? "当前快照还没有 devices.list 结果，点击刷新重新读取。"
            : "连接 Node 后，这里显示 devices.list 返回的已确认账户设备。";

    public string DevicesListBadgeText => DevicesSnapshot switch
    {
        null => IsConnecting ? "等待连接" : Connected ? "未读取" : "未连接",
        { IsAvailable: true } => "已加载",
        { IsUnavailable: true } => "未配置账户",
        _ => "读取失败",
    };

    public string DevicesListBadgeColor => DevicesSnapshot switch
    {
        { IsAvailable: true } => "#15805E",
        { IsUnavailable: true } => "#A35B17",
        { IsError: true } => "#B4473D",
        _ => "#66768C",
    };

    public string DevicesListSummaryText
    {
        get
        {
            var devices = DevicesSnapshot;
            if (devices is null)
                return IsConnecting ? "正在等待 Node 连接…" : Connected ? "尚未读取 devices.list。" : "devices.list · 等待连接";
            if (devices.IsAvailable)
                return "revision " + (devices.Revision?.ToString(CultureInfo.InvariantCulture) ?? "—")
                    + " · source " + (devices.Source ?? "—")
                    + " · scope " + (devices.IssuerId ?? "—") + " / " + (devices.AccountId ?? "—")
                    + " · selfNodeId " + (devices.SelfNodeId ?? "—");
            if (devices.IsUnavailable)
                return "available=false · unavailableReason=" + (devices.UnavailableReason ?? "—")
                    + " · source " + (devices.Source ?? "—");
            return "devices.list 调用失败 · " + (devices.ErrorCode ?? "unknown") + ": " + (devices.ErrorMessage ?? "未返回错误说明");
        }
    }

    public string DevicesCountText
    {
        get
        {
            var discovery = DiscoverySnapshot;
            var hasDiscovery = discovery is { IsAvailable: true };
            if (DevicesSnapshot is not { IsAvailable: true } && !hasDiscovery)
                return string.Empty;
            string baseText;
            if (hasDiscovery)
            {
                string accountPart;
                if (DevicesSnapshot is { IsAvailable: true } devices)
                    accountPart = "账户已确认 " + devices.Devices.Count + " 台";
                else if (DevicesSnapshot is { IsUnavailable: true })
                    accountPart = "账户未配置";
                else if (DevicesSnapshot is { IsError: true })
                    accountPart = "账户设备读取失败";
                else
                    accountPart = "账户设备未读取";
                // Two counts are deliberately named differently: the page row count is the merged
                // result (account devices + unmatched peer-only rows, unique by nodeId), while the
                // discovery table count is the raw discovery.list table (may include matched peers,
                // expired peers, blocked/revoked peers and duplicate rows). Never call the raw table
                // count "已发现对端" as if it were the number of additional devices on this page.
                var discoveryOnlyRows = _allDeviceItems.Count(item => item.IsDiscoveryOnly);
                baseText = "设备页 " + _allDeviceItems.Count + " 行（纯发现 " + discoveryOnlyRows + " 行） · "
                    + accountPart + " · discovery 表 " + discovery!.Peers.Count
                    + " 条（原始条目，含已匹配/过期/阻止）";
            }
            else if (_allDeviceItems.Count == 0)
            {
                return "共 0 台已确认设备";
            }
            else
            {
                baseText = "共 " + _allDeviceItems.Count + " 台已确认设备";
            }
            return IsDeviceQueryEmpty ? baseText : baseText + " · 匹配 " + _filteredDeviceItems.Count;
        }
    }

    public string DevicesEmptyText =>
        "Account state 已加载，但确认快照中没有设备（available=true, devices=[]）。这不是错误。";

    public string DevicesFilterEmptyText => "没有匹配的设备，试试清空筛选。";

    public string DevicesUnavailableTitleText => "Account state 未配置（不是错误）";

    public string DevicesUnavailableReasonText
    {
        get
        {
            var devices = DevicesSnapshot;
            return devices is { IsUnavailable: true }
                ? "available=false · unavailableReason=" + (devices.UnavailableReason ?? "—")
                : string.Empty;
        }
    }

    public string DevicesUnavailableText =>
        "Node 没有注入 AccountResolver：devices.list 正常返回 available=false。这不是调用失败，也不是空设备列表。";

    public string DevicesUnavailableHintText =>
        "配置方式：Node 启动时显式传入 --account-state <file>（如 kitx node --stdio --account-state <file> 或 kitx-node --stdio --account-state <file>），再重新连接或刷新；Dashboard 的 --account-state <file> 会原样透传。Node 只读取启动时加载的 confirmed snapshot，不会自动读 KITX_ACCOUNT_STATE。";

    public string DevicesErrorTitleText => "读取设备列表失败";

    public string DevicesErrorText
    {
        get
        {
            var devices = DevicesSnapshot;
            if (devices is not { IsError: true })
                return string.Empty;
            return "devices.list 调用失败：" + (devices.ErrorCode ?? "unknown") + ": " + (devices.ErrorMessage ?? "未返回错误说明")
                + "。这不是空设备列表，也不代表账户没有设备；请检查 Node 连接/协议版本后重试刷新。";
        }
    }

    // ------------------------------------------------------------------ devices · discovery snapshot (discovery.list)

    public bool IsDiscoveryHintVisible => DiscoverySnapshot is null
        || (!DiscoverySnapshot.IsAvailable && !DiscoverySnapshot.IsUnavailable && !DiscoverySnapshot.IsError);

    public string DiscoveryHintText => IsConnecting
        ? "正在连接 Node，连接完成后读取 discovery.list…"
        : Connected
            ? "当前快照还没有 discovery.list 结果，点击刷新重新读取。"
            : "连接 Node 后，这里显示 discovery.list 的只读发现表快照。";

    public string DiscoveryBadgeText => DiscoverySnapshot switch
    {
        null => IsConnecting ? "等待连接" : Connected ? "未读取" : "未连接",
        { IsAvailable: true } => "已启用",
        { IsUnavailable: true } => "未启用",
        _ => "读取失败",
    };

    public string DiscoveryBadgeColor => DiscoverySnapshot switch
    {
        { IsAvailable: true } => "#15805E",
        { IsUnavailable: true } => "#A35B17",
        { IsError: true } => "#B4473D",
        _ => "#66768C",
    };

    public string DiscoverySummaryText
    {
        get
        {
            var discovery = DiscoverySnapshot;
            if (discovery is null)
                return IsConnecting ? "正在等待 Node 连接…" : Connected ? "尚未读取 discovery.list。" : "discovery.list · 等待连接";
            if (discovery.IsAvailable)
                return "source " + (discovery.Source ?? "—")
                    + " · selfNodeId " + (discovery.SelfNodeId ?? "—")
                    + " · 快照于 nowUnixMs " + discovery.NowUnixMs.ToString(CultureInfo.InvariantCulture)
                    + " · tableTtlMs " + (discovery.TableTtlMs?.ToString(CultureInfo.InvariantCulture) ?? "—")
                    + " · peers " + discovery.Peers.Count.ToString(CultureInfo.InvariantCulture);
            if (discovery.IsUnavailable)
                return "available=false · unavailableReason=" + (discovery.UnavailableReason ?? "—")
                    + " · source " + (discovery.Source ?? "—");
            return "discovery.list 调用失败 · " + (discovery.ErrorCode ?? "unknown") + ": " + (discovery.ErrorMessage ?? "未返回错误说明");
        }
    }

    public bool IsDiscoveryUnavailableVisible => DiscoverySnapshot is { IsUnavailable: true };

    public string DiscoveryUnavailableTitleText => "在线发现未启用（不是错误）";

    public string DiscoveryUnavailableReasonText
    {
        get
        {
            var discovery = DiscoverySnapshot;
            return discovery is { IsUnavailable: true }
                ? "available=false · unavailableReason=" + (discovery.UnavailableReason ?? "—")
                : string.Empty;
        }
    }

    public string DiscoveryUnavailableText =>
        "Node 没有注入 discovery source：discovery.list 正常返回 available=false。这不是调用失败，也不是「尚未发现」的已启用空发现表；不会阻塞上面的账户设备清单。";

    public string DiscoveryUnavailableHintText =>
        "启用方式：启动 Node 时显式传入 --listen <addr> --discover（可加 --discover-peer <udp> 等）；Dashboard 对应的 CLI 参数会原样透传给 Node。非 loopback 或真实身份还需 --identity-file <file> 与 --revocations-url <url>；默认不启用。";

    public bool IsDiscoveryEmptyVisible => DiscoverySnapshot is { IsAvailable: true } && DiscoverySnapshot.Peers.Count == 0;

    public string DiscoveryEmptyText =>
        "尚未发现：在线发现已启用（available=true, peers=[]），当前发现表里还没有签名公告。";

    public bool IsDiscoveryErrorVisible => DiscoverySnapshot is { IsError: true };

    public string DiscoveryErrorTitleText => "读取发现快照失败";

    public string DiscoveryErrorText
    {
        get
        {
            var discovery = DiscoverySnapshot;
            if (discovery is not { IsError: true })
                return string.Empty;
            return "discovery.list 调用失败：" + (discovery.ErrorCode ?? "unknown") + ": " + (discovery.ErrorMessage ?? "未返回错误说明")
                + "。这不是空发现表，也不代表在线发现未启用；请检查 Node 连接/协议版本后重试刷新。";
        }
    }

    public string DiscoveryNoteText =>
        "discovery.list 只读显示最近收到的签名公告线索：trust=discovered 是已发现（未验证），不等于已验证身份、已配对或账户已确认，也不是在线状态。fresh 以快照 nowUnixMs 计；快照放置后本地经过时间超过 expiresAtUnixMs 时，界面会降级为过期、不再是拨号候选。只有当前有效 fresh && dialable 才是可拨号候选，仍不代表已连接。";

    public bool IsDiscoveryIdentityMismatchVisible => DevicesSnapshot is { IsAvailable: true } devices
        && DiscoverySnapshot is { IsAvailable: true } discovery
        && !string.IsNullOrEmpty(devices.SelfNodeId)
        && !string.IsNullOrEmpty(discovery.SelfNodeId)
        && !string.Equals(devices.SelfNodeId, discovery.SelfNodeId, StringComparison.Ordinal);

    public string DiscoveryIdentityMismatchText => IsDiscoveryIdentityMismatchVisible
        ? "身份不一致：devices.list selfNodeId " + (DevicesSnapshot?.SelfNodeId ?? "—")
            + " ≠ discovery.list selfNodeId " + (DiscoverySnapshot?.SelfNodeId ?? "—")
            + "。本机徽标仍只来自 devices.list；不会把发现对端标为本机。"
        : string.Empty;

    // ------------------------------------------------------------------ toolbox catalogue

    public string SearchQuery
    {
        get => _searchQuery;
        set
        {
            var next = value ?? string.Empty;
            if (string.Equals(next, _searchQuery, StringComparison.Ordinal))
                return;
            _searchQuery = next;
            if (Connected)
                RefreshCapabilitiesFromSnapshot();
            OnPropertyChanged(string.Empty);
        }
    }

    public bool IsToolboxSearchEnabled => Connected;

    public IReadOnlyList<CapabilityItem> FilteredCapabilities => _filteredCapabilities;

    public CapabilityItem? SelectedCapabilityItem => SelectedItem;

    public string? SelectedCapabilityKey => _selectedCapabilityKey;

    public string ToolboxCountText
    {
        get
        {
            if (!Connected)
                return IsConnecting ? "正在连接 Node…" : "尚未连接 Node";
            return IsQueryEmpty
                ? "共 " + _allCapabilityItems.Count + " 项能力"
                : "共 " + _allCapabilityItems.Count + " 项能力 · 匹配 " + _filteredCapabilities.Count;
        }
    }

    public bool IsToolboxEmptyPanelVisible => !Connected || _filteredCapabilities.Count == 0;

    public string ToolboxEmptyText
    {
        get
        {
            if (!Connected)
                return IsConnecting ? "正在读取能力目录…" : "连接 Node 后加载能力目录。";
            if (IsQueryEmpty)
                return _allCapabilityItems.Count == 0 ? "Node 没有返回能力。" : string.Empty;
            return _filteredCapabilities.Count == 0 ? "没有匹配的能力，试试清空搜索。" : string.Empty;
        }
    }

    public bool IsToolboxDetailPlaceholderVisible => !HasSelectionDetail;

    public string ToolboxDetailPlaceholderText => !Connected
        ? "连接 Node 后从左侧选择能力，查看详情并试调用。"
        : HasSelectionDetail ? string.Empty : "从左侧选择一个能力，查看详情并试调用。";

    public bool IsToolboxDetailPanelVisible => HasSelectionDetail;

    public string ToolboxDetailTitleText => SelectedItem?.Title ?? string.Empty;

    public string ToolboxDetailSummaryText => SelectedItem?.Summary ?? string.Empty;

    public string ToolboxDetailBadgeText => SelectedItem?.BadgeText ?? string.Empty;

    public string ToolboxDetailBadgeForeground => SelectedItem?.BadgeForeground ?? "#2454A6";

    public string ToolboxDetailEffectsText
    {
        get
        {
            var capability = SelectedCapabilityInfo;
            if (capability is null)
                return string.Empty;
            return string.IsNullOrWhiteSpace(capability.Effects) ? "未返回" : capability.Effects!;
        }
    }

    public string ToolboxDetailApprovalText
    {
        get
        {
            var capability = SelectedCapabilityInfo;
            if (capability is null)
                return string.Empty;
            return (string.IsNullOrWhiteSpace(capability.Approval) ? "未返回" : capability.Approval!)
                + (DashboardController.RequiresApproval(capability) ? " · Dashboard 不执行审批流" : string.Empty);
        }
    }

    public string ToolboxDetailProviderText
    {
        get
        {
            var capability = SelectedCapabilityInfo;
            if (capability is null)
                return string.Empty;
            return (string.IsNullOrWhiteSpace(capability.ProviderId) ? "未返回" : capability.ProviderId!)
                + (string.IsNullOrWhiteSpace(capability.ProviderVersion) ? string.Empty : " · version " + capability.ProviderVersion)
                + (string.IsNullOrWhiteSpace(capability.ContractDigest) ? string.Empty : " · digest " + capability.ContractDigest);
        }
    }

    public string ToolboxDetailPermissionsText
    {
        get
        {
            var capability = SelectedCapabilityInfo;
            if (capability is null)
                return string.Empty;
            return capability.Permissions.Count == 0
                ? "无（permissions=[]）"
                : string.Join("\n", capability.Permissions.Select(permission =>
                    "• " + permission.Scope + (string.IsNullOrWhiteSpace(permission.Resource) ? string.Empty : " → " + permission.Resource)));
        }
    }

    public string ToolboxDetailFlagsText
    {
        get
        {
            var capability = SelectedCapabilityInfo;
            if (capability is null)
                return string.Empty;
            var flags = new List<string> { "available=" + (capability.Available ? "true" : "false") };
            if (capability.TestOnly) flags.Add("testOnly=true");
            if (capability.Deprecated) flags.Add("deprecated=true");
            if (capability.Experimental) flags.Add("experimental=true");
            if (!string.IsNullOrWhiteSpace(capability.UnavailableReason)) flags.Add("unavailableReason=" + capability.UnavailableReason);
            return string.Join(" · ", flags);
        }
    }

    private string? GateNotice
    {
        get
        {
            var capability = SelectedCapabilityInfo;
            if (capability is null)
                return null;
            string? notice = null;
            if (!capability.Available)
                notice = "该能力当前不可用：" + (string.IsNullOrWhiteSpace(capability.UnavailableReason) ? "available=false" : capability.UnavailableReason);
            else if (DashboardController.RequiresApproval(capability))
                notice = "该能力声明 approval=required；Dashboard 不提供审批/授权流程，请到 Console 中处理。";
            if (notice is null && OperationMessage is not null)
                notice = OperationMessage;
            return notice;
        }
    }

    public string ToolboxGateNoticeText => HasSelectionDetail ? GateNotice ?? string.Empty : string.Empty;

    public bool IsToolboxGateNoticeVisible => HasSelectionDetail && !string.IsNullOrWhiteSpace(GateNotice);

    public bool CanInvokeSelected => HasSelectionDetail
        && SelectedCapabilityInfo is { Available: true } capability
        && !DashboardController.RequiresApproval(capability)
        && !_snapshot.IsBusy;

    public string ToolboxBusyText => !HasSelectionDetail ? string.Empty
        : _snapshot.IsInvoking ? "正在调用能力…"
        : _snapshot.IsRefreshing ? "正在刷新概览…"
        : _snapshot.IsConnecting ? "正在连接 Node…" : string.Empty;

    public bool IsToolboxResultVisible => SelectedResult is not null;

    public string ToolboxResultTitleText => SelectedResult is not null
        ? DashboardPresentation.FormatLastInvokeTitle(_snapshot.LastInvokeCapability)
        : string.Empty;

    public string ToolboxResultStatusText => SelectedResult?.Status ?? string.Empty;

    public string ToolboxResultStatusColor => SelectedResult is { IsSuccess: false } ? "#B4473D" : "#15805E";

    public string ToolboxResultMetaText => SelectedResult is { } result ? DashboardPresentation.FormatResultMeta(result) : string.Empty;

    public string ToolboxResultBodyText => SelectedResult is { } result ? DashboardPresentation.FormatResultBody(result) : string.Empty;

    // ------------------------------------------------------------------ toolbox JSON input

    public string InputText
    {
        get => _inputText;
        set
        {
            var next = value ?? string.Empty;
            if (string.Equals(next, _inputText, StringComparison.Ordinal))
                return;
            _inputText = next;
            if (_selectedCapabilityKey is not null)
                ValidateInputText();
            OnPropertyChanged(nameof(InputText));
        }
    }

    public string InputValidationMessage => _inputValidationMessage;

    /// <summary>
    /// Validate the editor text against the same rules as before: a simple JSON object root.
    /// On success the parsed root is cloned and returned; the validation text is cleared.
    /// </summary>
    public bool TryParseInput(out JsonElement input)
    {
        input = default;
        var text = _inputText ?? string.Empty;
        if (string.IsNullOrWhiteSpace(text))
        {
            SetValidationMessage("请输入 JSON object，例如 {}。");
            return false;
        }
        try
        {
            using var document = JsonDocument.Parse(text);
            if (document.RootElement.ValueKind != JsonValueKind.Object)
            {
                SetValidationMessage("JSON 输入必须是一个 object（{ ... }）。");
                return false;
            }
            input = document.RootElement.Clone();
            SetValidationMessage(string.Empty);
            return true;
        }
        catch (JsonException exception)
        {
            SetValidationMessage("JSON 解析失败：" + exception.Message);
            return false;
        }
    }

    private void ValidateInputText() => TryParseInput(out _);

    private void SetValidationMessage(string message)
    {
        if (string.Equals(_inputValidationMessage, message, StringComparison.Ordinal))
            return;
        _inputValidationMessage = message;
        OnPropertyChanged(nameof(InputValidationMessage));
    }

    public static string DefaultInputFor(NodeCapabilityInfo capability) =>
        capability.Capability == "kitx.system.info" && capability.Major == 1
            ? "{\n  \"includeProcess\": false\n}"
            : "{}";

    // ------------------------------------------------------------------ state transitions / presentation actions

    /// <summary>Replace the snapshot and recompute every derived value. The only state input from Core.</summary>
    public void Apply(DashboardStateSnapshot snapshot)
    {
        _snapshot = snapshot;
        _activityItems = DashboardPresentation.BuildActivity(snapshot);
        // Freshness is anchored to the moment this discovery snapshot was applied locally. Re-applying
        // the same discovery snapshot (for example an unrelated controller Changed event) keeps the
        // original anchor; a new discovery snapshot from a refresh starts a new local elapsed window.
        var discovery = snapshot.IsConnected ? snapshot.Discovery : null;
        var timedDiscovery = discovery is { IsAvailable: true } ? discovery : null;
        if (!ReferenceEquals(_timedDiscovery, timedDiscovery))
        {
            _timedDiscovery = timedDiscovery;
            _timedDiscoveryAtMs = timedDiscovery is null ? 0 : _monotonicMs();
        }
        _allDeviceItems = DashboardPresentation.BuildDevices(
            snapshot.IsConnected ? snapshot.Devices : null,
            snapshot.IsConnected ? snapshot.Discovery : null,
            CurrentDiscoveryElapsedMs());
        _freshnessSignature = CurrentFreshnessSignature();
        ApplyDeviceFilter();
        if (Connected)
            RefreshCapabilitiesFromSnapshot();
        else
            ResetToolboxForDisconnected();
        OnPropertyChanged(string.Empty);
    }

    /// <summary>
    /// Re-evaluate the time-dependent discovery freshness (called by a lightweight UI timer). It
    /// performs no I/O, never touches controller busy flags and only rebuilds/notifies when an
    /// effective fresh flag actually crossed its expiresAtUnixMs boundary. Safe to call at any time.
    /// </summary>
    public void Tick()
    {
        var discovery = DiscoverySnapshot;
        if (discovery is not { IsAvailable: true } || discovery.Peers.Count == 0)
            return;
        var elapsedMs = CurrentDiscoveryElapsedMs();
        var signature = BuildFreshnessSignature(discovery, elapsedMs);
        if (string.Equals(signature, _freshnessSignature, StringComparison.Ordinal))
            return;
        _freshnessSignature = signature;
        _allDeviceItems = DashboardPresentation.BuildDevices(
            _snapshot.IsConnected ? _snapshot.Devices : null,
            _snapshot.IsConnected ? _snapshot.Discovery : null,
            elapsedMs);
        ApplyDeviceFilter();
        OnPropertyChanged(string.Empty);
    }

    private long CurrentDiscoveryElapsedMs()
    {
        var discovery = DiscoverySnapshot;
        if (discovery is not { IsAvailable: true } || !ReferenceEquals(discovery, _timedDiscovery))
            return 0;
        var elapsed = _monotonicMs() - _timedDiscoveryAtMs;
        return elapsed > 0 ? elapsed : 0;
    }

    private string CurrentFreshnessSignature()
    {
        var discovery = DiscoverySnapshot;
        if (discovery is not { IsAvailable: true } || discovery.Peers.Count == 0)
            return string.Empty;
        return BuildFreshnessSignature(discovery, CurrentDiscoveryElapsedMs());
    }

    private static string BuildFreshnessSignature(DashboardDiscoverySnapshot discovery, long elapsedMs) =>
        string.Join("|", discovery.Peers.Select(peer =>
            DashboardPresentation.IsEffectivelyFresh(peer, discovery.NowUnixMs, elapsedMs) ? "1" : "0"));

    private void ApplyDeviceFilter()
    {
        var query = _deviceSearchQuery.Trim();
        _filteredDeviceItems = query.Length == 0
            ? _allDeviceItems.ToList()
            : _allDeviceItems.Where(item => item.SearchText.Contains(query, StringComparison.OrdinalIgnoreCase)).ToList();
    }

    private void RefreshCapabilitiesFromSnapshot()
    {
        _allCapabilityItems = DashboardPresentation.BuildCapabilities(_snapshot.Capabilities);
        if (_selectedCapabilityKey is not null && !_allCapabilityItems.Any(item => item.Key == _selectedCapabilityKey))
            _selectedCapabilityKey = null;
        if (_selectedCapabilityKey is null && _allCapabilityItems.Count > 0)
        {
            var preferred = _allCapabilityItems.FirstOrDefault(item => item.Key == "kitx.system.info@1")
                            ?? _allCapabilityItems.FirstOrDefault(item => item.BadgeText == "可用")
                            ?? _allCapabilityItems[0];
            _selectedCapabilityKey = preferred.Key;
        }

        ApplyCapabilityFilter();
        EnsureInputForSelection();
    }

    private void ApplyCapabilityFilter()
    {
        var query = _searchQuery.Trim();
        _filteredCapabilities = query.Length == 0
            ? _allCapabilityItems.ToList()
            : _allCapabilityItems.Where(item => item.SearchText.Contains(query, StringComparison.OrdinalIgnoreCase)).ToList();

        if (_selectedCapabilityKey is not null && _filteredCapabilities.All(item => item.Key != _selectedCapabilityKey))
        {
            _selectedCapabilityKey = null;
            _inputCapabilityKey = null;
        }
    }

    private void ResetToolboxForDisconnected()
    {
        _allCapabilityItems = Array.Empty<CapabilityItem>();
        _filteredCapabilities = Array.Empty<CapabilityItem>();
        _selectedCapabilityKey = null;
        _inputCapabilityKey = null;
        _inputText = string.Empty;
        _inputValidationMessage = string.Empty;
    }

    private void EnsureInputForSelection()
    {
        if (_selectedCapabilityKey is null || _inputCapabilityKey == _selectedCapabilityKey)
            return;
        var capability = FindCapability(_snapshot, _selectedCapabilityKey);
        if (capability is null)
            return;

        _inputCapabilityKey = _selectedCapabilityKey;
        _inputText = DefaultInputFor(capability);
        _inputValidationMessage = string.Empty;
    }

    /// <summary>Select the capability whose Key (capability@major) was chosen in the Toolbox list.</summary>
    public void SelectCapability(string? key)
    {
        if (string.Equals(key, _selectedCapabilityKey, StringComparison.Ordinal))
            return;
        _selectedCapabilityKey = key;
        if (key is null)
            _inputCapabilityKey = null;
        EnsureInputForSelection();
        OnPropertyChanged(string.Empty);
    }

    public void ShowPage(string page)
    {
        _currentPage = page;
        OnPropertyChanged(string.Empty);
    }

    // ------------------------------------------------------------------ controller actions (thin forwarding)

    public async Task ConnectAsync()
    {
        if (_controller is null)
            return;
        var ok = await _controller.ConnectAsync(NodePath ?? string.Empty, _devTestIdentity);
        var snapshot = _controller.GetSnapshot();
        if (ok)
        {
            var ready = snapshot.ReadyInfo;
            System.Console.WriteLine("[dashboard] connected instanceId=" + (ready?.InstanceId ?? "—")
                + " principal=" + (ready?.Principal?.Id ?? "—")
                + " capabilities=" + (snapshot.Capabilities?.Capabilities.Count.ToString() ?? "—")
                + " grants=" + (snapshot.Grants?.Total.ToString() ?? "—")
                + " isolated=" + (ready?.IsolatedTestIdentity == true ? "true" : "false")
                + " devices=" + DescribeDevicesForLog(snapshot.Devices)
                + " discovery=" + DescribeDiscoveryForLog(snapshot.Discovery));
        }
        else if (snapshot.ConnectionMessage is not null)
        {
            System.Console.WriteLine("[dashboard] connect failed: " + snapshot.ConnectionMessage);
        }
        Apply(snapshot);
    }

    public async Task DisconnectAsync()
    {
        if (_controller is null)
            return;
        await _controller.DisconnectAsync();
        System.Console.WriteLine("[dashboard] disconnected");
        Apply(_controller.GetSnapshot());
    }

    public async Task RefreshAsync()
    {
        if (_controller is null)
            return;
        var ok = await _controller.RefreshAsync();
        var snapshot = _controller.GetSnapshot();
        if (ok)
        {
            System.Console.WriteLine("[dashboard] refreshed capabilities=" + (snapshot.Capabilities?.Capabilities.Count.ToString() ?? "—")
                + " grants=" + (snapshot.Grants?.Total.ToString() ?? "—")
                + " invocations=" + (snapshot.Invocations?.Total.ToString() ?? "—")
                + " audit=" + (snapshot.Audit?.Total.ToString() ?? "—")
                + " devices=" + DescribeDevicesForLog(snapshot.Devices)
                + " discovery=" + DescribeDiscoveryForLog(snapshot.Discovery));
        }
        else if (snapshot.OperationMessage is not null)
        {
            System.Console.WriteLine("[dashboard] refresh: " + snapshot.OperationMessage);
        }
        Apply(snapshot);
    }

    public async Task InvokeSystemInfoAsync()
    {
        if (_controller is null)
            return;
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
        Apply(snapshot);
    }

    /// <summary>Local UI verification only: select kitx.system.info in the Toolbox list,
    /// use its prefilled JSON example, and invoke through the same gate path as the button.</summary>
    public async Task ShowToolboxInfoAutomaticallyAsync()
    {
        ShowPage("toolbox");
        if (_controller is not null)
            Apply(_controller.GetSnapshot());
        var item = _allCapabilityItems.FirstOrDefault(row => row.Key == "kitx.system.info@1");
        if (item is null)
        {
            System.Console.WriteLine("[dashboard] auto-toolbox-info failed: kitx.system.info@1 not in list");
            return;
        }

        SelectCapability(item.Key);
        System.Console.WriteLine("[dashboard] auto-toolbox-info selected=" + (_selectedCapabilityKey ?? "—")
            + " prefill=" + (InputText ?? string.Empty).Replace("\n", " "));
        await InvokeSelectedAsync();
    }

    public async Task InvokeSelectedAsync()
    {
        if (_controller is null)
            return;
        var snapshot = _controller.GetSnapshot();
        if (!snapshot.IsConnected || _selectedCapabilityKey is null)
            return;

        var capability = FindCapability(snapshot, _selectedCapabilityKey);
        if (capability is null || !capability.Available || DashboardController.RequiresApproval(capability))
        {
            Apply(snapshot);
            return;
        }
        if (!TryParseInput(out var input))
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
        Apply(after);
    }

    private static string DescribeDevicesForLog(DashboardDevicesSnapshot? devices)
    {
        if (devices is null)
            return "none";
        if (devices.IsAvailable)
            return devices.Devices.Count.ToString(CultureInfo.InvariantCulture);
        if (devices.IsUnavailable)
            return "unavailable(" + (devices.UnavailableReason ?? "—") + ")";
        return "error(" + (devices.ErrorCode ?? "unknown") + ")";
    }

    private static string DescribeDiscoveryForLog(DashboardDiscoverySnapshot? discovery)
    {
        if (discovery is null)
            return "none";
        if (discovery.IsAvailable)
            return "peers=" + discovery.Peers.Count.ToString(CultureInfo.InvariantCulture);
        if (discovery.IsUnavailable)
            return "unavailable(" + (discovery.UnavailableReason ?? "—") + ")";
        return "error(" + (discovery.ErrorCode ?? "unknown") + ")";
    }

    private static NodeCapabilityInfo? FindCapability(DashboardStateSnapshot snapshot, string key) =>
        snapshot.Capabilities?.Capabilities.FirstOrDefault(capability => KeyOf(capability) == key);

    private static string KeyOf(NodeCapabilityInfo capability) => capability.Capability + "@" + capability.Major;
}
