using System.Collections.ObjectModel;
using System.Text.Json;
using Avalonia.Controls;
using Avalonia.Interactivity;
using Avalonia.Media;
using Avalonia.Threading;
using KitX.Console.Node;

namespace KitX.Console.App;

public partial class MainWindow : Window
{
    private readonly AppCli _cli;
    private readonly ConsoleStartupSession _session = new();
    private readonly ObservableCollection<CapabilityRow> _capabilityRows = new();

    private TextBlock _headerStateText = null!;
    private Border _headerStateBadge = null!;
    private TextBox _nodePathBox = null!;
    private Button _connectButton = null!;
    private Button _disconnectButton = null!;
    private Button _refreshButton = null!;
    private TextBlock _configHintText = null!;
    private Border _testIdentityBanner = null!;
    private TextBlock _testIdentityBannerText = null!;
    private TextBlock _stateValueText = null!;
    private TextBlock _pingText = null!;
    private TextBlock _readyText = null!;
    private TextBlock _sessionErrorText = null!;
    private Button _invokeButton = null!;
    private TextBlock _invokeMetaText = null!;
    private Border _invokeOutputPanel = null!;
    private TextBlock _invokeOutputText = null!;
    private Border _invokeErrorPanel = null!;
    private TextBlock _invokeErrorText = null!;
    private TextBlock _capabilitiesSummaryText = null!;
    private ItemsControl _capabilityList = null!;

    // --- Console local API pages (grants / invocations / audit) ---
    private readonly ObservableCollection<GrantRow> _grantRows = new();
    private readonly ObservableCollection<InvocationRow> _invocationRows = new();
    private readonly ObservableCollection<AuditRow> _auditRows = new();

    private Grid _startupPanel = null!;
    private Grid _grantsPanel = null!;
    private Grid _invocationsPanel = null!;
    private Grid _auditPanel = null!;

    private Button _navStartupButton = null!;
    private Button _navGrantsButton = null!;
    private Button _navInvocationsButton = null!;
    private Button _navAuditButton = null!;

    private Button _grantsRefreshButton = null!;
    private Button _grantsRevokeSelectedButton = null!;
    private Button _confirmRevokeButton = null!;
    private Button _cancelRevokeButton = null!;
    private ListBox _grantsListBox = null!;
    private TextBlock _grantsSummaryText = null!;
    private TextBlock _grantsErrorText = null!;
    private Border _grantConfirmPanel = null!;
    private TextBlock _grantConfirmText = null!;
    private TextBlock _grantsFeedbackText = null!;

    private Button _invocationsRefreshButton = null!;
    private Button _invocationsApplyFilterButton = null!;
    private Button _invocationsClearFilterButton = null!;
    private Button _invocationsPrevButton = null!;
    private Button _invocationsNextButton = null!;
    private TextBox _invStatusFilterBox = null!;
    private TextBox _invCapabilityFilterBox = null!;
    private TextBox _invTraceFilterBox = null!;
    private TextBlock _invocationsSummaryText = null!;
    private TextBlock _invocationsErrorText = null!;
    private TextBlock _invocationsPageText = null!;
    private ListBox _invocationsListBox = null!;

    private Button _auditRefreshButton = null!;
    private TextBlock _auditSummaryText = null!;
    private TextBlock _auditErrorText = null!;
    private ListBox _auditListBox = null!;

    private NodeGrantsResult? _renderedGrants;
    private NodeInvocationsListResult? _renderedInvocations;
    private NodeAuditListResult? _renderedAudit;
    private string? _pendingRevokeGrantId;
    private int _invocationsOffset;

    private const int InvocationsPageSize = 50;

    private bool _busy;
    private bool _opened;
    private bool _closing;
    private bool _closeAllowed;
    private bool _closed;

    public MainWindow() : this(AppCli.Default)
    {
    }

    public MainWindow(AppCli cli)
    {
        _cli = cli;
        InitializeComponent();

        _headerStateText = FindRequired<TextBlock>("HeaderStateText");
        _headerStateBadge = FindRequired<Border>("HeaderStateBadge");
        _nodePathBox = FindRequired<TextBox>("NodePathBox");
        _connectButton = FindRequired<Button>("ConnectButton");
        _disconnectButton = FindRequired<Button>("DisconnectButton");
        _refreshButton = FindRequired<Button>("RefreshButton");
        _configHintText = FindRequired<TextBlock>("ConfigHintText");
        _testIdentityBanner = FindRequired<Border>("TestIdentityBanner");
        _testIdentityBannerText = FindRequired<TextBlock>("TestIdentityBannerText");
        _stateValueText = FindRequired<TextBlock>("StateValueText");
        _pingText = FindRequired<TextBlock>("PingText");
        _readyText = FindRequired<TextBlock>("ReadyText");
        _sessionErrorText = FindRequired<TextBlock>("SessionErrorText");
        _invokeButton = FindRequired<Button>("InvokeButton");
        _invokeMetaText = FindRequired<TextBlock>("InvokeMetaText");
        _invokeOutputPanel = FindRequired<Border>("InvokeOutputPanel");
        _invokeOutputText = FindRequired<TextBlock>("InvokeOutputText");
        _invokeErrorPanel = FindRequired<Border>("InvokeErrorPanel");
        _invokeErrorText = FindRequired<TextBlock>("InvokeErrorText");
        _capabilitiesSummaryText = FindRequired<TextBlock>("CapabilitiesSummaryText");
        _capabilityList = FindRequired<ItemsControl>("CapabilityList");

        _capabilityList.ItemsSource = _capabilityRows;

        // Console local API pages.
        _startupPanel = FindRequired<Grid>("StartupPanel");
        _grantsPanel = FindRequired<Grid>("GrantsPanel");
        _invocationsPanel = FindRequired<Grid>("InvocationsPanel");
        _auditPanel = FindRequired<Grid>("AuditPanel");
        _navStartupButton = FindRequired<Button>("NavStartupButton");
        _navGrantsButton = FindRequired<Button>("NavGrantsButton");
        _navInvocationsButton = FindRequired<Button>("NavInvocationsButton");
        _navAuditButton = FindRequired<Button>("NavAuditButton");

        _grantsRefreshButton = FindRequired<Button>("GrantsRefreshButton");
        _grantsRevokeSelectedButton = FindRequired<Button>("GrantsRevokeSelectedButton");
        _confirmRevokeButton = FindRequired<Button>("ConfirmRevokeButton");
        _cancelRevokeButton = FindRequired<Button>("CancelRevokeButton");
        _grantsListBox = FindRequired<ListBox>("GrantsListBox");
        _grantsSummaryText = FindRequired<TextBlock>("GrantsSummaryText");
        _grantsErrorText = FindRequired<TextBlock>("GrantsErrorText");
        _grantConfirmPanel = FindRequired<Border>("GrantConfirmPanel");
        _grantConfirmText = FindRequired<TextBlock>("GrantConfirmText");
        _grantsFeedbackText = FindRequired<TextBlock>("GrantsFeedbackText");

        _invocationsRefreshButton = FindRequired<Button>("InvocationsRefreshButton");
        _invocationsApplyFilterButton = FindRequired<Button>("InvocationsApplyFilterButton");
        _invocationsClearFilterButton = FindRequired<Button>("InvocationsClearFilterButton");
        _invocationsPrevButton = FindRequired<Button>("InvocationsPrevButton");
        _invocationsNextButton = FindRequired<Button>("InvocationsNextButton");
        _invStatusFilterBox = FindRequired<TextBox>("InvStatusFilterBox");
        _invCapabilityFilterBox = FindRequired<TextBox>("InvCapabilityFilterBox");
        _invTraceFilterBox = FindRequired<TextBox>("InvTraceFilterBox");
        _invocationsSummaryText = FindRequired<TextBlock>("InvocationsSummaryText");
        _invocationsErrorText = FindRequired<TextBlock>("InvocationsErrorText");
        _invocationsPageText = FindRequired<TextBlock>("InvocationsPageText");
        _invocationsListBox = FindRequired<ListBox>("InvocationsListBox");

        _auditRefreshButton = FindRequired<Button>("AuditRefreshButton");
        _auditSummaryText = FindRequired<TextBlock>("AuditSummaryText");
        _auditErrorText = FindRequired<TextBlock>("AuditErrorText");
        _auditListBox = FindRequired<ListBox>("AuditListBox");

        _grantsListBox.ItemsSource = _grantRows;
        _invocationsListBox.ItemsSource = _invocationRows;
        _auditListBox.ItemsSource = _auditRows;

        _navStartupButton.Click += OnNavClick;
        _navGrantsButton.Click += OnNavClick;
        _navInvocationsButton.Click += OnNavClick;
        _navAuditButton.Click += OnNavClick;
        _grantsRefreshButton.Click += OnGrantsRefreshClick;
        _grantsRevokeSelectedButton.Click += OnGrantRevokeSelectedClick;
        _confirmRevokeButton.Click += OnConfirmRevokeClick;
        _cancelRevokeButton.Click += OnCancelRevokeClick;
        _grantsListBox.SelectionChanged += OnGrantSelectionChanged;
        _invocationsRefreshButton.Click += OnInvocationsRefreshClick;
        _invocationsApplyFilterButton.Click += OnInvocationsApplyFilterClick;
        _invocationsClearFilterButton.Click += OnInvocationsClearFilterClick;
        _invocationsPrevButton.Click += OnInvocationsPrevClick;
        _invocationsNextButton.Click += OnInvocationsNextClick;
        _auditRefreshButton.Click += OnAuditRefreshClick;

        _connectButton.Click += OnConnectClick;
        _disconnectButton.Click += OnDisconnectClick;
        _refreshButton.Click += OnRefreshClick;
        _invokeButton.Click += OnInvokeClick;
        _session.Changed += OnSessionChanged;

        _nodePathBox.Text = cli.ResolveNodePath() ?? string.Empty;
        _configHintText.Text = cli.UsesDevTestIdentity
            ? "当前以显式 --dev-test-identity 启动：隔离测试身份 + wildcard 测试 Grant，仅用于开发/验证。"
            : "默认身份：local_user u-local（无 --identity，grants=0）→ 发生调用时 Node 会以 permission.denied 拒绝。这是 Node 的安全默认。";

        Render();
    }

    private T FindRequired<T>(string name) where T : Control =>
        this.FindControl<T>(name) ?? throw new InvalidOperationException("Missing control: " + name);

    protected override async void OnOpened(EventArgs e)
    {
        base.OnOpened(e);
        if (_opened)
            return;
        _opened = true;

        if (_cli.AutoCloseMs is { } milliseconds)
            DispatcherTimer.RunOnce(Close, TimeSpan.FromMilliseconds(milliseconds));

        var path = _cli.ResolveNodePath();
        if (!string.IsNullOrWhiteSpace(path))
            await ConnectAsync(path);
    }

    protected override void OnClosing(WindowClosingEventArgs e)
    {
        base.OnClosing(e);
        if (_closeAllowed)
            return;

        e.Cancel = true;
        if (_closing)
            return;
        _closing = true;
        _ = CloseAfterCleanupAsync();
    }

    protected override void OnClosed(EventArgs e)
    {
        _closed = true;
        base.OnClosed(e);
    }

    private async Task CloseAfterCleanupAsync()
    {
        try
        {
            await _session.DisposeAsync();
        }
        catch (Exception exception)
        {
            System.Console.Error.WriteLine("[app] dispose error: " + exception.Message);
        }

        _closeAllowed = true;
        Close();
    }

    private void OnSessionChanged()
    {
        Dispatcher.UIThread.Post(() =>
        {
            if (!_closed)
                Render();
        });
    }

    private async void OnConnectClick(object? sender, RoutedEventArgs e)
    {
        var path = (_nodePathBox.Text ?? string.Empty).Trim();
        if (path.Length == 0)
        {
            _configHintText.Text = "请填写 kitx-node 可执行文件路径，或用 --node / KITX_NODE_PATH 启动。";
            return;
        }

        await ConnectAsync(path);
    }

    private async void OnDisconnectClick(object? sender, RoutedEventArgs e) => await DisconnectAsync();

    private async void OnRefreshClick(object? sender, RoutedEventArgs e) => await RefreshAsync();

    private async void OnInvokeClick(object? sender, RoutedEventArgs e) => await InvokeSystemInfoAsync();

    private async Task ConnectAsync(string rawPath)
    {
        if (_busy)
            return;

        _busy = true;
        Render();
        try
        {
            var trimmed = rawPath.Trim();
            string fullPath;
            try
            {
                fullPath = Path.GetFullPath(trimmed);
            }
            catch
            {
                fullPath = trimmed;
            }

            _nodePathBox.Text = fullPath;

            if (!File.Exists(fullPath))
            {
                _configHintText.Text = "找不到 Node 可执行文件：" + fullPath + "。请检查 --node / KITX_NODE_PATH / 上方输入。";
                System.Console.WriteLine("[app] connect error: file not found: " + fullPath);
                return;
            }

            var options = _cli.CreateNodeOptions(fullPath);
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
            var connected = await _session.ConnectAsync(options, timeout.Token);

            System.Console.WriteLine(
                "[app] connect ok=" + connected + " state=" + _session.State
                + " error=" + (_session.LastErrorText ?? "-")
            );

            if (connected && _session.ReadyInfo is { } ready)
            {
                System.Console.WriteLine(
                    "[app] ready nodeVersion=" + ready.NodeVersion + " standardVersion=" + ready.StandardVersion
                    + " capabilities=" + ready.CapabilityCount + " principal=" + (ready.Principal?.Id ?? "?")
                    + " grants=" + (ready.GrantCount?.ToString() ?? "?")
                    + " isolatedTestIdentity=" + ready.IsolatedTestIdentity
                );
                System.Console.WriteLine(
                    "[app] capabilities count=" + (_session.Capabilities?.Capabilities.Count ?? 0)
                    + " available=" + (_session.Capabilities?.Capabilities.Count(c => c.Available) ?? 0)
                );
            }
        }
        catch (Exception exception)
        {
            _configHintText.Text = "连接过程中出错：" + exception.Message;
            System.Console.WriteLine("[app] connect exception: " + exception);
        }
        finally
        {
            _busy = false;
            Render();
        }

        if (_cli.AutoInvoke && _session.State == NodeConnectionState.Connected)
            await InvokeSystemInfoAsync();

        if (_cli.AutoPages && _session.State == NodeConnectionState.Connected)
            await RunAutoPagesSmokeAsync();
    }

    /// <summary>--auto-pages (short UI smoke): drive the same page handlers the nav buttons call.</summary>
    private async Task RunAutoPagesSmokeAsync()
    {
        foreach (var page in new[] { "grants", "audit", "invocations", "startup" })
        {
            await ShowPageAsync(page);
            switch (page)
            {
                case "grants":
                    System.Console.WriteLine("[app] auto-page grants: total="
                        + (_session.Grants?.Total.ToString() ?? "null") + " error=" + (_session.GrantsErrorText ?? "-"));
                    break;
                case "audit":
                    System.Console.WriteLine("[app] auto-page audit: total="
                        + (_session.Audit?.Total.ToString() ?? "null") + " error=" + (_session.AuditErrorText ?? "-"));
                    break;
                case "invocations":
                    System.Console.WriteLine("[app] auto-page invocations: total="
                        + (_session.Invocations?.Total.ToString() ?? "null") + " error=" + (_session.InvocationsErrorText ?? "-"));
                    break;
            }
        }
    }

    private async Task DisconnectAsync()
    {
        if (_busy)
            return;

        _busy = true;
        Render();
        try
        {
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
            await _session.DisconnectAsync(timeout.Token);
            System.Console.WriteLine("[app] disconnect state=" + _session.State);
        }
        catch (Exception exception)
        {
            System.Console.WriteLine("[app] disconnect exception: " + exception);
        }
        finally
        {
            _busy = false;
            Render();
        }
    }

    private async Task RefreshAsync()
    {
        if (_busy)
            return;

        _busy = true;
        Render();
        try
        {
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
            var ok = await _session.RefreshAsync(timeout.Token);
            System.Console.WriteLine("[app] refresh ok=" + ok + " error=" + (_session.LastErrorText ?? "-"));
        }
        catch (Exception exception)
        {
            System.Console.WriteLine("[app] refresh exception: " + exception);
        }
        finally
        {
            _busy = false;
            Render();
        }
    }

    private async Task InvokeSystemInfoAsync()
    {
        if (_busy)
            return;

        _busy = true;
        Render();
        try
        {
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
            var result = await _session.InvokeSystemInfoAsync(timeout.Token);
            if (result is null)
            {
                System.Console.WriteLine("[app] invoke exception: " + (_session.LastErrorText ?? "unknown"));
            }
            else
            {
                System.Console.WriteLine(
                    "[app] invoke status=" + result.Status + " error.code=" + (result.Error?.Code ?? "-")
                    + " output=" + (result.Output?.GetRawText() ?? "-")
                );
            }
        }
        catch (Exception exception)
        {
            System.Console.WriteLine("[app] invoke exception: " + exception);
        }
        finally
        {
            _busy = false;
            Render();
        }
    }

    private void Render()
    {
        var state = _session.State;

        var (stateText, badgeBackground, badgeForeground) = state switch
        {
            NodeConnectionState.Connected => ("已连接 · ready", "#14382A", "#7BE3A8"),
            NodeConnectionState.Connecting => ("连接中…", "#3A3016", "#F1C56A"),
            NodeConnectionState.Faulted => ("连接失败", "#3A1E22", "#FF9AA2"),
            _ => ("未连接", "#222A35", "#9FB0C3"),
        };

        _headerStateText.Text = stateText;
        _headerStateBadge.Background = new SolidColorBrush(Color.Parse(badgeBackground));
        _headerStateText.Foreground = new SolidColorBrush(Color.Parse(badgeForeground));
        _stateValueText.Text = stateText;

        var readyInfo = _session.ReadyInfo;
        var isDevIdentity = _cli.UsesDevTestIdentity || (readyInfo?.IsolatedTestIdentity ?? false);
        _testIdentityBanner.IsVisible = isDevIdentity;
        _testIdentityBannerText.Text = isDevIdentity
            ? "DEV/TEST — 隔离测试身份"
                + (_cli.UsesDevTestIdentity ? "（--identity " + _cli.DevTestIdentityLabel + "，wildcard 测试 Grant）" : "（ready.isolatedTestIdentity=true）")
                + "。只用于开发验证，不是生产身份。"
            : string.Empty;

        _connectButton.IsEnabled = !_busy && state != NodeConnectionState.Connected;
        _disconnectButton.IsEnabled = !_busy && _session.HasClient && state != NodeConnectionState.Disconnected;
        _refreshButton.IsEnabled = !_busy && state == NodeConnectionState.Connected;
        _invokeButton.IsEnabled = !_busy && state == NodeConnectionState.Connected;
        _nodePathBox.IsEnabled = !_busy;

        if (readyInfo is { } ready)
        {
            _readyText.Text =
                "nodeVersion      " + ready.NodeVersion + "\n"
                + "standardVersion  " + ready.StandardVersion + "\n"
                + "instanceId       " + ready.InstanceId + "\n"
                + "capabilities     " + ready.CapabilityCount + "\n"
                + "principal        " + (ready.Principal?.Kind ?? "?") + "/" + (ready.Principal?.Id ?? "?") + "\n"
                + "grants           " + (ready.GrantCount?.ToString() ?? "—") + "\n"
                + "isolatedTestIdentity  " + (ready.IsolatedTestIdentity ? "true" : "false");
        }
        else
        {
            _readyText.Text = state == NodeConnectionState.Faulted
                ? "连接失败：未取得 ready 帧。"
                : "尚未取得 ready 帧。";
        }

        _pingText.Text = _session.Ping is { } ping
            ? "ping: pong=" + (ping.Pong ? "true" : "false") + " · state=" + ping.State
                + " · nodeVersion=" + (ping.NodeVersion ?? "—")
            : "ping: —";

        _sessionErrorText.IsVisible = !string.IsNullOrEmpty(_session.LastErrorText);
        _sessionErrorText.Text = _session.LastErrorText ?? string.Empty;

        _capabilityRows.Clear();
        if (_session.Capabilities is { } capabilities)
        {
            foreach (var capability in capabilities.Capabilities)
                _capabilityRows.Add(CapabilityRow.From(capability));

            var available = capabilities.Capabilities.Count(c => c.Available);
            _capabilitiesSummaryText.Text =
                "共 " + capabilities.Capabilities.Count + " 条 · 可用 " + available
                + " · 不可用 " + (capabilities.Capabilities.Count - available)
                + " · nodeVersion " + (capabilities.NodeVersion ?? "—");
        }
        else
        {
            _capabilitiesSummaryText.Text = state == NodeConnectionState.Connected
                ? "尚未刷新技术能力。"
                : "尚未连接。";
        }

        RenderInvoke();
        RenderGrants();
        RenderInvocations();
        RenderAudit();
    }

    private void RenderInvoke()
    {
        var result = _session.LastInvoke;
        if (result is null)
        {
            _invokeMetaText.Text = _session.State == NodeConnectionState.Connected
                ? "尚未调用。点击按钮向当前 Node 发送 kitx.system.info@1（includeProcess=true）。"
                : "尚未调用。";
            _invokeOutputPanel.IsVisible = false;
            _invokeOutputText.Text = string.Empty;

            var exceptionText = _session.State == NodeConnectionState.Connected ? _session.LastErrorText : null;
            _invokeErrorPanel.IsVisible = !string.IsNullOrEmpty(exceptionText);
            _invokeErrorText.Text = exceptionText ?? string.Empty;
            return;
        }

        var meta = "status: " + result.Status
            + "\ninvocationId: " + result.InvocationId
            + "\ntraceId: " + (result.TraceId ?? "—")
            + "\nrequestId: " + result.RequestId
            + " · replayed: " + (result.Replayed ? "true" : "false");

        if (result.Binding is { ValueKind: JsonValueKind.Object } binding)
        {
            var provider = ReadString(binding, "providerId") ?? "—";
            var version = ReadString(binding, "providerVersion") ?? "—";
            meta += "\nbinding: " + provider + " " + version;
        }

        _invokeMetaText.Text = meta;

        if (result.IsSuccess)
        {
            _invokeOutputPanel.IsVisible = result.Output is not null;
            _invokeOutputText.Text = result.Output is { } output
                ? "output:\n" + JsonSerializer.Serialize(output, new JsonSerializerOptions { WriteIndented = true })
                : "（无 output 字段）";
            _invokeErrorPanel.IsVisible = false;
            _invokeErrorText.Text = string.Empty;
            return;
        }

        _invokeOutputPanel.IsVisible = false;
        _invokeOutputText.Text = string.Empty;
        _invokeErrorPanel.IsVisible = true;

        if (result.Error is { } error)
        {
            var text = "error.code: " + error.Code
                + "\nerror.layer: " + error.Layer
                + "\nretryable: " + (error.Retryable ? "true" : "false")
                + "\nmessage: " + error.Message;

            if (error.Details is { } details)
                text += "\ndetails: " + details.GetRawText();

            if (error.Code == "permission.denied")
            {
                text += "\n\n说明：当前主体没有覆盖该调用的 Grant（默认身份 local_user/u-local 的 grants=0），"
                    + "Node 的默认策略是拒绝一切调用（安全默认）。这不是 UI 故障；"
                    + "需要在 Node 侧配置 Grant（本启动页尚未提供授权管理）。";
            }
            else if (error.Code == "capability_unavailable")
            {
                text += "\n\n说明：该能力当前没有注册 Provider（unavailableReason 见右侧 capabilities）。";
            }

            _invokeErrorText.Text = text;
        }
        else
        {
            _invokeErrorText.Text = "status=" + result.Status + "（无 error 对象）";
        }
    }

    // ------------------------------------------------------------------ navigation / local API pages

    private async void OnNavClick(object? sender, RoutedEventArgs e)
    {
        if (sender is not Control control || control.Tag is not string page)
            return;
        await ShowPageAsync(page);
    }

    private async Task ShowPageAsync(string page)
    {
        _startupPanel.IsVisible = page == "startup";
        _grantsPanel.IsVisible = page == "grants";
        _invocationsPanel.IsVisible = page == "invocations";
        _auditPanel.IsVisible = page == "audit";

        SetNavActive(_navStartupButton, page == "startup");
        SetNavActive(_navGrantsButton, page == "grants");
        SetNavActive(_navInvocationsButton, page == "invocations");
        SetNavActive(_navAuditButton, page == "audit");

        Render();

        if (_session.State != NodeConnectionState.Connected)
            return;

        switch (page)
        {
            case "grants":
                await RefreshGrantsAsync();
                break;
            case "invocations":
                await RefreshInvocationsAsync(resetOffset: false);
                break;
            case "audit":
                await RefreshAuditAsync();
                break;
        }
    }

    private static void SetNavActive(Button button, bool active)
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

    private async Task RefreshGrantsAsync()
    {
        if (_session.State != NodeConnectionState.Connected)
        {
            Render();
            return;
        }

        await _session.RefreshGrantsAsync();
        Render();
    }

    private async Task RefreshInvocationsAsync(bool resetOffset)
    {
        if (resetOffset)
            _invocationsOffset = 0;

        if (_session.State != NodeConnectionState.Connected)
        {
            Render();
            return;
        }

        var query = new NodeInvocationListQuery(
            Limit: InvocationsPageSize,
            Offset: _invocationsOffset,
            Status: BlankToNull(_invStatusFilterBox.Text),
            Capability: BlankToNull(_invCapabilityFilterBox.Text),
            TraceId: BlankToNull(_invTraceFilterBox.Text)
        );
        await _session.RefreshInvocationsAsync(query);
        if (_session.Invocations is { } result)
            _invocationsOffset = result.Offset;
        Render();
    }

    private async Task RefreshAuditAsync()
    {
        if (_session.State != NodeConnectionState.Connected)
        {
            Render();
            return;
        }

        // limit 200 is the Node's page maximum; audit.list is newest first.
        await _session.RefreshAuditAsync(200, 0);
        Render();
    }

    private static string? BlankToNull(string? value) =>
        string.IsNullOrWhiteSpace(value) ? null : value.Trim();

    private async void OnGrantsRefreshClick(object? sender, RoutedEventArgs e) => await RefreshGrantsAsync();

    private async void OnInvocationsRefreshClick(object? sender, RoutedEventArgs e) => await RefreshInvocationsAsync(resetOffset: false);

    private async void OnInvocationsApplyFilterClick(object? sender, RoutedEventArgs e) => await RefreshInvocationsAsync(resetOffset: true);

    private async void OnInvocationsClearFilterClick(object? sender, RoutedEventArgs e)
    {
        _invStatusFilterBox.Text = string.Empty;
        _invCapabilityFilterBox.Text = string.Empty;
        _invTraceFilterBox.Text = string.Empty;
        await RefreshInvocationsAsync(resetOffset: true);
    }

    private async void OnInvocationsPrevClick(object? sender, RoutedEventArgs e)
    {
        _invocationsOffset = Math.Max(0, _invocationsOffset - InvocationsPageSize);
        await RefreshInvocationsAsync(resetOffset: false);
    }

    private async void OnInvocationsNextClick(object? sender, RoutedEventArgs e)
    {
        if (_session.Invocations?.HasMore != true)
            return;
        _invocationsOffset += InvocationsPageSize;
        await RefreshInvocationsAsync(resetOffset: false);
    }

    private async void OnAuditRefreshClick(object? sender, RoutedEventArgs e) => await RefreshAuditAsync();

    // ------------------------------------------------------------------ grants: selection + revoke confirmation

    private void OnGrantSelectionChanged(object? sender, SelectionChangedEventArgs e)
    {
        if (_pendingRevokeGrantId is not null)
        {
            var selected = _grantsListBox.SelectedItem as GrantRow;
            if (selected is null || selected.GrantId != _pendingRevokeGrantId)
            {
                _pendingRevokeGrantId = null;
                _grantConfirmPanel.IsVisible = false;
            }
        }

        RenderGrantsSelection();
    }

    private void OnGrantRevokeSelectedClick(object? sender, RoutedEventArgs e)
    {
        if (_grantsListBox.SelectedItem is not GrantRow row || !row.CanRevoke)
            return;

        _pendingRevokeGrantId = row.GrantId;
        _grantConfirmText.Text = "确认撤销 Grant " + row.GrantId + " 吗？\n"
            + "Node 的 grants.revoke 立即生效且不可恢复（记录保留为已撤销、不能复活）；撤销后该主体的后续调用会被拒绝。\n"
            + "再次点击「确认撤销」才会真正发送请求。";
        _grantConfirmPanel.IsVisible = true;
        _grantsFeedbackText.IsVisible = false;
        RenderGrantsSelection();
    }

    private void OnCancelRevokeClick(object? sender, RoutedEventArgs e)
    {
        _pendingRevokeGrantId = null;
        _grantConfirmPanel.IsVisible = false;
        _grantsFeedbackText.IsVisible = true;
        _grantsFeedbackText.Foreground = new SolidColorBrush(Color.Parse("#9FB0C3"));
        _grantsFeedbackText.Text = "已取消：未发送 grants.revoke。";
        RenderGrantsSelection();
    }

    private async void OnConfirmRevokeClick(object? sender, RoutedEventArgs e)
    {
        var grantId = _pendingRevokeGrantId;
        if (grantId is null)
            return;

        _confirmRevokeButton.IsEnabled = false;
        try
        {
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
            var result = await _session.RevokeGrantAsync(grantId, timeout.Token);
            System.Console.WriteLine(
                "[app] grants.revoke grantId=" + result.GrantId + " revoked=" + result.Revoked
                + " alreadyRevoked=" + result.AlreadyRevoked + " revokedAt=" + result.RevokedAtUnixMs
            );

            _pendingRevokeGrantId = null;
            _grantConfirmPanel.IsVisible = false;
            _grantsFeedbackText.IsVisible = true;
            _grantsFeedbackText.Foreground = new SolidColorBrush(Color.Parse("#BFE3C9"));
            _grantsFeedbackText.Text = "已撤销：" + result.GrantId
                + "（revoked=" + (result.Revoked ? "true" : "false")
                + " · alreadyRevoked=" + (result.AlreadyRevoked ? "true" : "false")
                + " · revokedAt=" + ConsoleText.Time(result.RevokedAtUnixMs) + "）";

            await _session.RefreshGrantsAsync(timeout.Token);
        }
        catch (Exception exception)
        {
            _pendingRevokeGrantId = null;
            _grantConfirmPanel.IsVisible = false;
            _grantsFeedbackText.IsVisible = true;
            _grantsFeedbackText.Foreground = new SolidColorBrush(Color.Parse("#FF9AA2"));
            _grantsFeedbackText.Text = "撤销失败：" + DescribeRevokeError(exception);
            System.Console.WriteLine("[app] grants.revoke failed: " + ConsoleStartupSession.DescribeError(exception));
        }
        finally
        {
            _confirmRevokeButton.IsEnabled = true;
            Render();
        }
    }

    private static string DescribeRevokeError(Exception exception)
    {
        var text = ConsoleStartupSession.DescribeError(exception);
        if (exception is NodeIpcException { Error: { } error })
        {
            text += " · error.code=" + error.Code + " · layer=" + error.Layer
                + " · retryable=" + (error.Retryable ? "true" : "false");
            if (error.Details is { } details)
                text += " · details=" + details.GetRawText();
        }
        return text;
    }

    // ------------------------------------------------------------------ page renderers

    private void RenderGrantsSelection()
    {
        var selected = _grantsListBox.SelectedItem as GrantRow;
        _grantsRevokeSelectedButton.IsEnabled = _session.State == NodeConnectionState.Connected
            && _pendingRevokeGrantId is null
            && selected is { CanRevoke: true };
    }

    private void RenderGrants()
    {
        if (!ReferenceEquals(_renderedGrants, _session.Grants))
        {
            _renderedGrants = _session.Grants;
            _grantRows.Clear();
            if (_session.Grants is not null)
            {
                foreach (var grant in _session.Grants.Grants)
                    _grantRows.Add(GrantRow.From(grant));
            }

            _pendingRevokeGrantId = null;
            _grantConfirmPanel.IsVisible = false;
        }

        _grantsErrorText.IsVisible = !string.IsNullOrEmpty(_session.GrantsErrorText);
        _grantsErrorText.Text = _session.GrantsErrorText ?? string.Empty;
        _grantsRefreshButton.IsEnabled = _session.State == NodeConnectionState.Connected;

        if (_session.Grants is not { } result)
        {
            _grantsSummaryText.Text = _session.State == NodeConnectionState.Connected
                ? "尚未加载 grants：点击「刷新 grants」。"
                : "尚未连接 Node：请先在「启动」页连接。";
        }
        else if (result.Grants.Count == 0)
        {
            _grantsSummaryText.Text = "共 " + result.Total + " 条 — 当前没有任何 Grant（本地 grant store 为空）。"
                + "默认 u-local 没有授权，invoke 会被 Node 以 permission.denied 拒绝；这里也没有 grants.create（不能造 Grant）。"
                + " · nowUnixMs=" + result.NowUnixMs;
        }
        else
        {
            _grantsSummaryText.Text = "共 " + result.Total + " 条 · revoked "
                + result.Grants.Count(g => g.RevokedAtUnixMs is not null)
                + " · nowUnixMs=" + result.NowUnixMs
                + " · 选中一条后点击「撤销所选的 Grant…」→ 还需二次确认。grants.revoke 立即生效且不可恢复。";
        }

        RenderGrantsSelection();
    }

    private void RenderInvocations()
    {
        var result = _session.Invocations;
        if (!ReferenceEquals(_renderedInvocations, result))
        {
            _renderedInvocations = result;
            _invocationRows.Clear();
            if (result is not null)
            {
                foreach (var item in result.Invocations)
                    _invocationRows.Add(InvocationRow.From(item));
            }
        }

        _invocationsErrorText.IsVisible = !string.IsNullOrEmpty(_session.InvocationsErrorText);
        _invocationsErrorText.Text = _session.InvocationsErrorText ?? string.Empty;

        var connected = _session.State == NodeConnectionState.Connected;
        _invocationsRefreshButton.IsEnabled = connected;
        _invocationsApplyFilterButton.IsEnabled = connected;
        _invocationsClearFilterButton.IsEnabled = connected;

        if (result is null)
        {
            _invocationsSummaryText.Text = connected
                ? "尚未加载 invocations：点击「刷新 invocations」或「应用筛选」。"
                : "尚未连接 Node：请先在「启动」页连接。";
            _invocationsPageText.Text = string.Empty;
            _invocationsPrevButton.IsEnabled = false;
            _invocationsNextButton.IsEnabled = false;
            return;
        }

        _invocationsSummaryText.Text = "共 " + result.Total + " 条（过滤后） · 本页 " + result.Invocations.Count
            + " 条 · limit=" + result.Limit + " · offset=" + result.Offset
            + " · hasMore=" + (result.HasMore ? "true" : "false")
            + " · source=" + ConsoleText.Optional(result.Source)
            + " · maxRetained=" + result.MaxRetained
            + (result.Available ? "" : " · available=false")
            + "\nretention: " + ConsoleText.Optional(result.Retention);

        _invocationsPageText.Text = "offset " + result.Offset + " · 每页 " + result.Limit + " 条"
            + (result.HasMore ? " · 还有下一页" : " · 已到末页");
        _invocationsPrevButton.IsEnabled = result.Offset > 0;
        _invocationsNextButton.IsEnabled = result.HasMore;
    }

    private void RenderAudit()
    {
        var result = _session.Audit;
        if (!ReferenceEquals(_renderedAudit, result))
        {
            _renderedAudit = result;
            _auditRows.Clear();
            if (result is not null)
            {
                foreach (var record in result.Records)
                    _auditRows.Add(AuditRow.From(record));
            }
        }

        _auditErrorText.IsVisible = !string.IsNullOrEmpty(_session.AuditErrorText);
        _auditErrorText.Text = _session.AuditErrorText ?? string.Empty;
        _auditRefreshButton.IsEnabled = _session.State == NodeConnectionState.Connected;

        if (result is null)
        {
            _auditSummaryText.Text = _session.State == NodeConnectionState.Connected
                ? "尚未加载 audit：点击「刷新 audit」。"
                : "尚未连接 Node：请先在「启动」页连接。";
            return;
        }

        _auditSummaryText.Text = "共 " + result.Total + " 条（audit 环形缓冲，最多 1024） · 本页 " + result.Records.Count
            + " 条 · limit=" + result.Limit + " · offset=" + result.Offset
            + " · hasMore=" + (result.HasMore ? "true" : "false")
            + " · newestFirst=" + (result.NewestFirst ? "true" : "false")
            + "\n只显示摘要：无 input / output 原文（inputDigest 仅为摘要）。"
            + (result.Records.Count == 0 ? " 当前没有审计记录。" : "");
    }

    private static string? ReadString(JsonElement element, string propertyName) =>
        element.TryGetProperty(propertyName, out var property) && property.ValueKind == JsonValueKind.String
            ? property.GetString()
            : null;
}