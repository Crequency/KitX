using System.Collections.ObjectModel;
using System.Text;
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
    private TextBox _invAgentRunFilterBox = null!;
    private TextBlock _invocationsSummaryText = null!;
    private TextBlock _invocationsErrorText = null!;
    private TextBlock _invocationsPageText = null!;
    private ListBox _invocationsListBox = null!;

    private Button _auditRefreshButton = null!;
    private TextBlock _auditSummaryText = null!;
    private TextBlock _auditErrorText = null!;
    private ListBox _auditListBox = null!;

    // --- approvals（PROTOCOL §3.7）：卡片是脱敏投影，UI 不展示任何 raw input 字段 ---
    private readonly ObservableCollection<ApprovalRow> _approvalRows = new();
    private Grid _approvalsPanel = null!;
    private Button _navApprovalsButton = null!;
    private Button _approvalsRefreshButton = null!;
    private CheckBox _approvalsIncludeResolvedCheckBox = null!;
    private ListBox _approvalsListBox = null!;
    private TextBlock _approvalsSummaryText = null!;
    private TextBlock _approvalsErrorText = null!;
    private Button _approvalApproveSelectedButton = null!;
    private Button _approvalApproveOnlySelectedButton = null!;
    private Button _approvalDenySelectedButton = null!;
    private TextBox _approvalReasonBox = null!;
    private Border _approvalConfirmPanel = null!;
    private TextBlock _approvalConfirmText = null!;
    private Button _confirmApprovalButton = null!;
    private Button _cancelApprovalButton = null!;
    private TextBlock _approvalsFeedbackText = null!;
    private NodeApprovalsListResult? _renderedApprovals;
    private string? _pendingApprovalId;
    private string? _pendingApprovalDecision;
    private string? _pendingApprovalCardDigest;
    private string? _pendingApprovalRunId;
    private bool _approvalBusy;
    private TextBox _approvalsRunIdFilterBox = null!;
    private TextBox _approvalsSourceFilterBox = null!;
    private Button _approvalsApplyFilterButton = null!;
    private Button _approvalsClearFilterButton = null!;
    private Button _approvalsPrevButton = null!;
    private Button _approvalsNextButton = null!;
    private TextBlock _approvalsPageText = null!;
    private int _approvalsOffset;
    private string? _appliedApprovalsRunId;
    private string? _appliedApprovalsSource;
    private const int ApprovalsPageSize = 50;

    // --- Agent 运行（run.start / run.status / run.cancel）：只存最近一次 start 的 run ---
    private Grid _agentRunPanel = null!;
    private Button _navAgentRunButton = null!;
    private TextBox _agentGoalBox = null!;
    private TextBox _agentScriptBox = null!;
    private Button _agentStartButton = null!;
    private Button _agentRefreshStatusButton = null!;
    private Button _agentCancelButton = null!;
    private TextBlock _agentRunErrorText = null!;
    private TextBlock _agentRunFeedbackText = null!;
    private TextBlock _agentRunSummaryText = null!;
    private TextBlock _agentRunStatusDetailsText = null!;
    private bool _agentBusy;

    // Lightweight UI-thread auto-refresh: 2s approvals (always while connected on page) / agentrun (non-terminal).
    private readonly DispatcherTimer _autoRefreshTimer = new() { Interval = TimeSpan.FromSeconds(2) };
    private bool _autoRefreshBusy;
    private int _autoRefreshTickCount;
    private string _currentPage = "startup";

    private static readonly string DefaultAgentScript = string.Join("\n", new[]
    {
        "[",
        "  {\"kind\":\"finish\",\"summary\":\"console agent run finished\",\"result\":{\"ok\":true}}",
        "]",
    });

    private static readonly string ApprovalProbeScript = string.Join("\n", new[]
    {
        "[",
        "  {\"kind\":\"search_capabilities\",\"query\":\"system info\",\"reason\":\"console approval probe\"},",
        "  {\"kind\":\"call_tool\",\"capability\":\"kitx.system.info\",\"major\":1,\"input\":{\"includeProcess\":true},\"reason\":\"console approval probe call\"},",
        "  {\"kind\":\"finish\",\"summary\":\"console approval probe denied path\",\"result\":{\"ok\":true}}",
        "]",
    });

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
        _invAgentRunFilterBox = FindRequired<TextBox>("InvAgentRunFilterBox");
        _invocationsSummaryText = FindRequired<TextBlock>("InvocationsSummaryText");
        _invocationsErrorText = FindRequired<TextBlock>("InvocationsErrorText");
        _invocationsPageText = FindRequired<TextBlock>("InvocationsPageText");
        _invocationsListBox = FindRequired<ListBox>("InvocationsListBox");

        _auditRefreshButton = FindRequired<Button>("AuditRefreshButton");
        _auditSummaryText = FindRequired<TextBlock>("AuditSummaryText");
        _auditErrorText = FindRequired<TextBlock>("AuditErrorText");
        _auditListBox = FindRequired<ListBox>("AuditListBox");

        _approvalsPanel = FindRequired<Grid>("ApprovalsPanel");
        _navApprovalsButton = FindRequired<Button>("NavApprovalsButton");
        _approvalsRefreshButton = FindRequired<Button>("ApprovalsRefreshButton");
        _approvalsIncludeResolvedCheckBox = FindRequired<CheckBox>("ApprovalsIncludeResolvedCheckBox");
        _approvalsListBox = FindRequired<ListBox>("ApprovalsListBox");
        _approvalsSummaryText = FindRequired<TextBlock>("ApprovalsSummaryText");
        _approvalsErrorText = FindRequired<TextBlock>("ApprovalsErrorText");
        _approvalApproveSelectedButton = FindRequired<Button>("ApprovalApproveSelectedButton");
        _approvalApproveOnlySelectedButton = FindRequired<Button>("ApprovalApproveOnlySelectedButton");
        _approvalDenySelectedButton = FindRequired<Button>("ApprovalDenySelectedButton");
        _approvalReasonBox = FindRequired<TextBox>("ApprovalReasonBox");
        _approvalConfirmPanel = FindRequired<Border>("ApprovalConfirmPanel");
        _approvalConfirmText = FindRequired<TextBlock>("ApprovalConfirmText");
        _confirmApprovalButton = FindRequired<Button>("ConfirmApprovalButton");
        _cancelApprovalButton = FindRequired<Button>("CancelApprovalButton");
        _approvalsFeedbackText = FindRequired<TextBlock>("ApprovalsFeedbackText");
        _approvalsRunIdFilterBox = FindRequired<TextBox>("ApprovalsRunIdFilterBox");
        _approvalsSourceFilterBox = FindRequired<TextBox>("ApprovalsSourceFilterBox");
        _approvalsApplyFilterButton = FindRequired<Button>("ApprovalsApplyFilterButton");
        _approvalsClearFilterButton = FindRequired<Button>("ApprovalsClearFilterButton");
        _approvalsPrevButton = FindRequired<Button>("ApprovalsPrevButton");
        _approvalsNextButton = FindRequired<Button>("ApprovalsNextButton");
        _approvalsPageText = FindRequired<TextBlock>("ApprovalsPageText");

        _agentRunPanel = FindRequired<Grid>("AgentRunPanel");
        _navAgentRunButton = FindRequired<Button>("NavAgentRunButton");
        _agentGoalBox = FindRequired<TextBox>("AgentGoalBox");
        _agentScriptBox = FindRequired<TextBox>("AgentScriptBox");
        _agentStartButton = FindRequired<Button>("AgentStartButton");
        _agentRefreshStatusButton = FindRequired<Button>("AgentRefreshStatusButton");
        _agentCancelButton = FindRequired<Button>("AgentCancelButton");
        _agentRunErrorText = FindRequired<TextBlock>("AgentRunErrorText");
        _agentRunFeedbackText = FindRequired<TextBlock>("AgentRunFeedbackText");
        _agentRunSummaryText = FindRequired<TextBlock>("AgentRunSummaryText");
        _agentRunStatusDetailsText = FindRequired<TextBlock>("AgentRunStatusDetailsText");

        _grantsListBox.ItemsSource = _grantRows;
        _invocationsListBox.ItemsSource = _invocationRows;
        _auditListBox.ItemsSource = _auditRows;
        _approvalsListBox.ItemsSource = _approvalRows;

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
        _navApprovalsButton.Click += OnNavClick;
        _navAgentRunButton.Click += OnNavClick;
        _approvalsRefreshButton.Click += OnApprovalsRefreshClick;
        _approvalsIncludeResolvedCheckBox.IsCheckedChanged += OnApprovalsIncludeResolvedChanged;
        _approvalsListBox.SelectionChanged += OnApprovalSelectionChanged;
        _approvalApproveSelectedButton.Click += OnApprovalApproveSelectedClick;
        _approvalApproveOnlySelectedButton.Click += OnApprovalApproveOnlySelectedClick;
        _approvalDenySelectedButton.Click += OnApprovalDenySelectedClick;
        _confirmApprovalButton.Click += OnConfirmApprovalClick;
        _cancelApprovalButton.Click += OnCancelApprovalClick;
        _approvalsApplyFilterButton.Click += OnApprovalsApplyFilterClick;
        _approvalsClearFilterButton.Click += OnApprovalsClearFilterClick;
        _approvalsPrevButton.Click += OnApprovalsPrevClick;
        _approvalsNextButton.Click += OnApprovalsNextClick;
        _autoRefreshTimer.Tick += OnAutoRefreshTimerTick;
        _agentStartButton.Click += OnAgentStartClick;
        _agentRefreshStatusButton.Click += OnAgentRefreshStatusClick;
        _agentCancelButton.Click += OnAgentCancelClick;

        _connectButton.Click += OnConnectClick;
        _disconnectButton.Click += OnDisconnectClick;
        _refreshButton.Click += OnRefreshClick;
        _invokeButton.Click += OnInvokeClick;
        _session.Changed += OnSessionChanged;

        _nodePathBox.Text = cli.ResolveNodePath() ?? string.Empty;
        _agentGoalBox.Text = "console agent run: finish only";
        _agentScriptBox.Text = DefaultAgentScript;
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
        // Stop polling before any close/dispose work starts (OnClosed is too late).
        var autoRefreshWasEnabled = _autoRefreshTimer.IsEnabled;
        _autoRefreshTimer.Stop();
        System.Console.WriteLine("[app] OnClosing: auto-refresh timer stopped (wasEnabled="
            + (autoRefreshWasEnabled ? "true" : "false") + ") page=" + _currentPage);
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
        _autoRefreshTimer.Stop();
        base.OnClosed(e);
    }

    private async Task CloseAfterCleanupAsync()
    {
        _autoRefreshTimer.Stop();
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
            if (!_closed && !_closing)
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

        if (_cli.AutoAgent && _session.State == NodeConnectionState.Connected)
            await RunAutoAgentRunSmokeAsync();

        if (_cli.AutoApproval && _session.State == NodeConnectionState.Connected)
            await RunAutoApprovalSmokeAsync();

        if (_cli.AutoApprovalAuthorize && _session.State == NodeConnectionState.Connected)
            await RunAutoApprovalAuthorizeSmokeAsync();
    }

    /// <summary>--auto-pages (short UI smoke): drive the same page handlers the nav buttons call.</summary>
    private async Task RunAutoPagesSmokeAsync()
    {
        foreach (var page in new[] { "grants", "approvals", "agentrun", "audit", "invocations", "startup" })
        {
            if (_closing || _closed)
                break;
            await ShowPageAsync(page);
            switch (page)
            {
                case "grants":
                    System.Console.WriteLine("[app] auto-page grants: total="
                        + (_session.Grants?.Total.ToString() ?? "null") + " error=" + (_session.GrantsErrorText ?? "-"));
                    break;
                case "approvals":
                    System.Console.WriteLine("[app] auto-page approvals: total="
                        + (_session.Approvals?.Total.ToString() ?? "null") + " pending="
                        + (_session.Approvals?.Pending.ToString() ?? "null") + " error=" + (_session.ApprovalsErrorText ?? "-"));
                    // Let one 2s timer tick fire while still on the approvals page (always-poll policy).
                    // Wait for the tick counter up to 4s instead of a fixed sleep so list layout jitter
                    // cannot make the smoke flaky.
                    var tickCountBefore = _autoRefreshTickCount;
                    var tickDeadline = DateTime.UtcNow.AddSeconds(4);
                    while (_autoRefreshTickCount == tickCountBefore && DateTime.UtcNow < tickDeadline
                        && !_closing && !_closed)
                        await Task.Delay(100);
                    System.Console.WriteLine("[app] auto-page approvals after wait: tickObserved="
                        + (_autoRefreshTickCount > tickCountBefore ? "true" : "false") + " total="
                        + (_session.Approvals?.Total.ToString() ?? "null") + " pending="
                        + (_session.Approvals?.Pending.ToString() ?? "null") + " error=" + (_session.ApprovalsErrorText ?? "-"));
                    if (_closing || _closed)
                        return;
                    await RunPopulatedApprovalsSmokeAsync();
                    break;
                case "agentrun":
                    System.Console.WriteLine("[app] auto-page agentrun: started=" + (_session.AgentRunStarted?.RunId ?? "null")
                        + " error=" + (_session.AgentRunErrorText ?? "-"));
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

    /// <summary>
    /// --auto-pages extra coverage when the connected host returns a populated approvals dataset
    /// (e.g. the Smoke exe as fake Node, scenario approvals-many): timer tick, next page, runId
    /// and source filters, clear. It does nothing for the real empty Node.
    /// </summary>
    private async Task RunPopulatedApprovalsSmokeAsync()
    {
        if (_session.Approvals is not { Total: > ApprovalsPageSize, HasMore: true } firstPage)
        {
            System.Console.WriteLine("[app] approvals populated smoke: skipped (total="
                + (_session.Approvals?.Total.ToString() ?? "null") + ")");
            return;
        }

        System.Console.WriteLine("[app] approvals populated smoke: first page total=" + firstPage.Total
            + " pending=" + firstPage.Pending + " shown=" + firstPage.Approvals.Count
            + " hasMore=" + firstPage.HasMore);
        System.Console.WriteLine("[app] approvals populated smoke: pageTextJson=" + JsonSerializer.Serialize(_approvalsPageText.Text));

        _approvalsOffset += ApprovalsPageSize;
        await RefreshApprovalsAsync();
        var nextPage = _session.Approvals;
        System.Console.WriteLine("[app] approvals populated smoke next: offset=" + _approvalsOffset
            + " shown=" + (nextPage?.Approvals.Count.ToString() ?? "null")
            + " total=" + (nextPage?.Total.ToString() ?? "null")
            + " hasMore=" + (nextPage?.HasMore.ToString() ?? "null")
            + " first=" + (nextPage?.Approvals.FirstOrDefault()?.ApprovalId ?? "null"));
        if (nextPage is not null && nextPage.Approvals.Count > 0)
            System.Console.WriteLine("[app] approvals populated smoke next page ok="
                + (_approvalsOffset == ApprovalsPageSize && nextPage.Approvals.Count == ApprovalsPageSize
                    && nextPage.Approvals[0].ApprovalId != firstPage.Approvals[0].ApprovalId ? "true" : "false"));

        var filterRunId = firstPage.Approvals.Count > 0 ? firstPage.Approvals[0].RunId : null;
        if (!string.IsNullOrEmpty(filterRunId))
        {
            _approvalsRunIdFilterBox.Text = filterRunId;
            ApplyApprovalFiltersFromBoxes();
            await RefreshApprovalsAsync(resetOffset: true);
            if (_session.Approvals is { } filtered)
            {
                var allMatch = filtered.Approvals.All(a => a.RunId == filterRunId);
                System.Console.WriteLine("[app] approvals populated smoke filter runId=" + filterRunId
                    + ": total=" + filtered.Total + " shown=" + filtered.Approvals.Count
                    + " allMatch=" + (allMatch ? "true" : "false") + " offset=" + _approvalsOffset);
            }
        }

        var filterSource = firstPage.Approvals.Count > 0 ? firstPage.Approvals[0].Source : null;
        if (!string.IsNullOrEmpty(filterSource))
        {
            _approvalsRunIdFilterBox.Text = string.Empty;
            _approvalsSourceFilterBox.Text = filterSource;
            ApplyApprovalFiltersFromBoxes();
            await RefreshApprovalsAsync(resetOffset: true);
            if (_session.Approvals is { } filteredSource)
            {
                var allSourceMatch = filteredSource.Approvals.All(a => a.Source == filterSource);
                System.Console.WriteLine("[app] approvals populated smoke filter source=" + filterSource
                    + ": total=" + filteredSource.Total + " shown=" + filteredSource.Approvals.Count
                    + " allSourceMatch=" + (allSourceMatch ? "true" : "false"));
            }
        }

        _approvalsRunIdFilterBox.Text = string.Empty;
        _approvalsSourceFilterBox.Text = string.Empty;
        _appliedApprovalsRunId = null;
        _appliedApprovalsSource = null;
        await RefreshApprovalsAsync(resetOffset: true);
        System.Console.WriteLine("[app] approvals populated smoke cleared: total="
            + (_session.Approvals?.Total.ToString() ?? "null") + " offset=" + _approvalsOffset
            + " shown=" + (_session.Approvals?.Approvals.Count.ToString() ?? "null"));
    }

    /// <summary>
    /// --auto-agent (gated smoke): open the Agent run page, invoke the real Start button
    /// handler with the default goal + finish-only script, then let the 2s timer poll a
    /// nonterminal fake host run.status until terminal (fake scenario: agentrun-polls).
    /// </summary>
    private async Task RunAutoAgentRunSmokeAsync()
    {
        await ShowPageAsync("agentrun");
        if (_session.State != NodeConnectionState.Connected)
            return;

        _agentGoalBox.Text = "console auto agent run";
        _agentScriptBox.Text = DefaultAgentScript;
        System.Console.WriteLine("[app] auto-agent: start via OnAgentStartClick handler");
        OnAgentStartClick(this, null!);

        var startDeadline = DateTime.UtcNow.AddSeconds(10);
        while (DateTime.UtcNow < startDeadline && (_agentBusy || _session.AgentRunStarted is null))
            await Task.Delay(50);

        if (_session.AgentRunStarted is null)
        {
            System.Console.WriteLine("[app] auto-agent: run.start failed: " + (_session.AgentRunErrorText ?? "-"));
            return;
        }

        System.Console.WriteLine("[app] auto-agent: started runId=" + _session.AgentRunStarted.RunId
            + " status=" + (_session.AgentRunStatus?.Status ?? "-")
            + " timer=" + (_autoRefreshTimer.IsEnabled ? "ON" : "OFF")
            + " ticks=" + _autoRefreshTickCount);

        var terminalDeadline = DateTime.UtcNow.AddSeconds(12);
        while (DateTime.UtcNow < terminalDeadline && !IsTerminalAgentRunStatus(_session.AgentRunStatus?.Status))
            await Task.Delay(100);

        System.Console.WriteLine("[app] auto-agent: final status=" + (_session.AgentRunStatus?.Status ?? "null")
            + " exitCode=" + (_session.AgentRunStatus?.ExitCode?.ToString() ?? "-")
            + " ticks=" + _autoRefreshTickCount
            + " timer=" + (_autoRefreshTimer.IsEnabled ? "ON" : "OFF"));
    }

    /// <summary>
    /// --auto-approval (gated smoke, real Node default u-local): starts the approval probe
    /// script through the Agent run UI handler, waits for the real pending card on the
    /// approvals page, selects the row and presses Deny via the existing two-step UI handlers,
    /// then hard-asserts the denied/run/audit/invocation evidence. Any mismatch sets
    /// Program.SmokeExitCode=1 (process exit 1 after the window closes). Nothing auto-approves.
    /// </summary>
    private async Task RunAutoApprovalSmokeAsync()
    {
        void Fail(string message)
        {
            Program.SmokeExitCode = 1;
            System.Console.WriteLine("[app] auto-approval: FAIL " + message);
        }

        await ShowPageAsync("agentrun");
        if (_session.State != NodeConnectionState.Connected)
        {
            Fail("not connected");
            return;
        }

        _agentGoalBox.Text = "console auto approval run";
        _agentScriptBox.Text = ApprovalProbeScript;
        System.Console.WriteLine("[app] auto-approval: start via OnAgentStartClick handler (search -> call_tool system.info -> finish)");
        OnAgentStartClick(this, null!);

        var deadline = DateTime.UtcNow.AddSeconds(10);
        while (DateTime.UtcNow < deadline && (_agentBusy || _session.AgentRunStarted is null))
            await Task.Delay(50);
        if (_session.AgentRunStarted is null)
        {
            Fail("run.start failed: " + (_session.AgentRunErrorText ?? "-"));
            return;
        }

        deadline = DateTime.UtcNow.AddSeconds(10);
        while (DateTime.UtcNow < deadline
               && (_session.AgentRunStatus?.PendingApprovals ?? 0) == 0
               && !IsTerminalAgentRunStatus(_session.AgentRunStatus?.Status))
            await Task.Delay(100);

        System.Console.WriteLine("[app] auto-approval: after run.start status=" + (_session.AgentRunStatus?.Status ?? "-")
            + " pendingApprovals=" + (_session.AgentRunStatus?.PendingApprovals.ToString() ?? "-")
            + " exitCode=" + (_session.AgentRunStatus?.ExitCode?.ToString() ?? "-"));

        if (_session.AgentRunStatus?.PendingApprovals != 1)
        {
            Fail("expected pendingApprovals=1 after run.start, actual="
                + (_session.AgentRunStatus?.PendingApprovals.ToString() ?? "null"));
            return;
        }

        await ShowPageAsync("approvals");
        var card = _session.Approvals?.Approvals.FirstOrDefault(a =>
            a.RunId == _session.AgentRunStarted.RunId && a.Status == "pending");
        if (card is null)
        {
            Fail("approvals page has no pending card for the run");
            return;
        }

        var cardJson = JsonSerializer.Serialize(card);
        var dtoHasNoInputField = !cardJson.Contains("input", StringComparison.OrdinalIgnoreCase);
        System.Console.WriteLine("[app] auto-approval: approvals page card approvalId=" + card.ApprovalId
            + " kind=" + card.Kind + " capability=" + (card.Capability ?? "-")
            + " summaryJson=" + JsonSerializer.Serialize(card.Summary)
            + " effects=" + (card.Effects ?? "-") + " permissions=" + card.Permissions.Count
            + " requiresApproval=" + (card.RequiresApproval ? "true" : "false")
            + " cardDigest=" + card.CardDigest
            + " dtoHasNoInputField=" + (dtoHasNoInputField ? "true" : "false"));
        if (!dtoHasNoInputField)
        {
            Fail("approval DTO contains an input field");
            return;
        }
        if (string.IsNullOrEmpty(card.CardDigest) || string.IsNullOrEmpty(card.Capability))
        {
            Fail("approval card is missing cardDigest or capability");
            return;
        }

        var approvalRow = _approvalRows.FirstOrDefault(r => r.ApprovalId == card.ApprovalId && r.CanResolve);
        if (approvalRow is null)
        {
            Fail("ApprovalRow missing / not pending in the approvals ListBox");
            return;
        }
        System.Console.WriteLine("[app] auto-approval: selected ApprovalRow rows=" + _approvalRows.Count
            + " card=" + approvalRow.ApprovalId);

        _approvalsListBox.SelectedItem = approvalRow;
        BeginApprovalConfirmation("deny");
        var rowStillPending = _session.Approvals?.Approvals.FirstOrDefault(a => a.ApprovalId == card.ApprovalId)?.Status;
        var digestMatches = _pendingApprovalCardDigest == card.CardDigest;
        System.Console.WriteLine("[app] auto-approval: after Deny click confirmPanel=" + _approvalConfirmPanel.IsVisible
            + " pendingDecision=" + (_pendingApprovalDecision ?? "-")
            + " digestMatches=" + (digestMatches ? "true" : "false")
            + " rowStillPending=" + (rowStillPending ?? "missing"));
        if (!_approvalConfirmPanel.IsVisible || _pendingApprovalDecision != "deny" || !digestMatches
            || rowStillPending != "pending")
        {
            Fail("deny confirmation state is invalid before confirm (panel/decision/digest/pending)");
            return;
        }

        OnConfirmApprovalClick(this, null!);
        deadline = DateTime.UtcNow.AddSeconds(10);
        while (DateTime.UtcNow < deadline && (_approvalBusy || _session.LastApprovalResolution is null))
            await Task.Delay(50);

        var resolution = _session.LastApprovalResolution;
        System.Console.WriteLine("[app] auto-approval: after confirm resolution="
            + (resolution is null ? "null"
                : "status=" + resolution.Status + " decision=" + (resolution.Decision ?? "-")
                  + " alreadyResolved=" + (resolution.AlreadyResolved ? "true" : "false")
                  + " resolvedBy=" + resolution.ResolvedBy));
        if (resolution is null || resolution.Status != "denied" || resolution.Decision != "deny"
            || resolution.AlreadyResolved)
        {
            Fail("approvals.resolve did not return a fresh denied/deny resolution");
            return;
        }

        deadline = DateTime.UtcNow.AddSeconds(10);
        while (DateTime.UtcNow < deadline && !IsTerminalAgentRunStatus(_session.AgentRunStatus?.Status))
            await Task.Delay(100);

        System.Console.WriteLine("[app] auto-approval: run after deny status=" + (_session.AgentRunStatus?.Status ?? "null")
            + " exitCode=" + (_session.AgentRunStatus?.ExitCode?.ToString() ?? "-")
            + " pendingApprovals=" + (_session.AgentRunStatus?.PendingApprovals.ToString() ?? "-")
            + " error=" + (_session.AgentRunStatus?.Error ?? "-"));

        if (!IsTerminalAgentRunStatus(_session.AgentRunStatus?.Status) || _session.AgentRunStatus?.PendingApprovals != 0)
        {
            Fail("run did not reach terminal/pendingApprovals=0 after deny (status="
                + (_session.AgentRunStatus?.Status ?? "null") + ")");
            return;
        }

        await _session.RefreshAuditAsync(200, 0);
        await _session.RefreshInvocationsAsync(new NodeInvocationListQuery(Limit: 20));
        System.Console.WriteLine("[app] auto-approval: after deny audit.total="
            + (_session.Audit?.Total.ToString() ?? "null") + " invocations.total="
            + (_session.Invocations?.Total.ToString() ?? "null")
            + " (zero = system.info not executed; exitCode 0 alone is not tool success)");
        if (_session.Audit is null || _session.Invocations is null)
        {
            Fail("audit/invocations list failed to load");
            return;
        }
        if (_session.Audit.Total != 0 || _session.Invocations.Total != 0)
        {
            Fail("deny path produced audit/invocation records: audit=" + _session.Audit.Total
                + " invocations=" + _session.Invocations.Total);
            return;
        }

        System.Console.WriteLine("[app] auto-approval: PASS denied=true terminal=true auditTotal=0 invocationsTotal=0");
        await ShowPageAsync("startup");
    }

    /// <summary>
    /// --auto-approval-authorize (gated smoke, real Node default u-local): starts the approval probe
    /// script through the Agent run UI handler, waits for the real pending card and its server-derived
    /// authorizationScope hint, selects the ApprovalRow, opens the two-step confirmation with the
    /// primary action (authorize_approve), verifies nothing was authorized before confirm, invokes the
    /// existing confirm handler (run.authorize then approvals.resolve approve), then hard-asserts the
    /// narrow grant / Allow / usage=1 / revoked / completed exitCode 0 evidence. Failures set
    /// Program.SmokeExitCode=1 (process exit1). No scope client override and no auto authorization.
    /// </summary>
    private async Task RunAutoApprovalAuthorizeSmokeAsync()
    {
        void Fail(string message)
        {
            Program.SmokeExitCode = 1;
            System.Console.WriteLine("[app] auto-approval-authorize: FAIL " + message);
        }

        await ShowPageAsync("agentrun");
        if (_session.State != NodeConnectionState.Connected)
        {
            Fail("not connected");
            return;
        }

        _agentGoalBox.Text = "console auto authorization run";
        _agentScriptBox.Text = ApprovalProbeScript;
        System.Console.WriteLine("[app] auto-approval-authorize: start via OnAgentStartClick handler (search -> call_tool system.info -> finish)");
        OnAgentStartClick(this, null!);

        var deadline = DateTime.UtcNow.AddSeconds(10);
        while (DateTime.UtcNow < deadline && (_agentBusy || _session.AgentRunStarted is null))
            await Task.Delay(50);
        if (_session.AgentRunStarted is null)
        {
            Fail("run.start failed: " + (_session.AgentRunErrorText ?? "-"));
            return;
        }

        deadline = DateTime.UtcNow.AddSeconds(10);
        while (DateTime.UtcNow < deadline
               && (_session.AgentRunStatus?.PendingApprovals ?? 0) == 0
               && !IsTerminalAgentRunStatus(_session.AgentRunStatus?.Status))
            await Task.Delay(100);
        System.Console.WriteLine("[app] auto-approval-authorize: after run.start status=" + (_session.AgentRunStatus?.Status ?? "-")
            + " pendingApprovals=" + (_session.AgentRunStatus?.PendingApprovals.ToString() ?? "-")
            + " exitCode=" + (_session.AgentRunStatus?.ExitCode?.ToString() ?? "-"));
        if (_session.AgentRunStatus?.PendingApprovals != 1)
        {
            Fail("expected pendingApprovals=1 after run.start, actual=" + (_session.AgentRunStatus?.PendingApprovals.ToString() ?? "null"));
            return;
        }

        await ShowPageAsync("approvals");
        var card = _session.Approvals?.Approvals.FirstOrDefault(a =>
            a.RunId == _session.AgentRunStarted.RunId && a.Status == "pending");
        if (card is null)
        {
            Fail("approvals page has no pending card for the run");
            return;
        }

        var scope = card.AuthorizationScope;
        if (scope is null || !scope.Eligible || scope.Capabilities.Count != 1
            || scope.Capabilities[0] != "kitx.system.info@1" || scope.Resources.Count != 0
            || scope.MaxCalls != 1 || scope.ExpiresAtMs != card.ExpiresAtMs
            || scope.Subject is null || scope.Subject.Kind != "agent_session" || scope.Subject.Id != _session.AgentRunStarted.RunId)
        {
            Fail("pending card authorizationScope hint is missing/ineligible/unexpected");
            return;
        }
        if (JsonSerializer.Serialize(card).Contains("input", StringComparison.OrdinalIgnoreCase))
        {
            Fail("approval DTO contains an input field");
            return;
        }
        System.Console.WriteLine("[app] auto-approval-authorize: pending card id=" + card.ApprovalId
            + " scope.eligible=true scope.capabilities=" + string.Join(",", scope.Capabilities)
            + " scope.resources=" + scope.Resources.Count + " scope.maxCalls=" + scope.MaxCalls
            + " scope.expiresAtMs=" + scope.ExpiresAtMs
            + " scope.subject=" + ApprovalRow.DescribePrincipal(scope.Subject)
            + " dtoHasNoInputField=true");

        var approvalRow = _approvalRows.FirstOrDefault(r => r.ApprovalId == card.ApprovalId && r.CanResolve);
        if (approvalRow is null || !approvalRow.IsAuthorizationEligible)
        {
            Fail("ApprovalRow missing / not pending / authorizationScope not eligible in the approvals ListBox");
            return;
        }

        _approvalsListBox.SelectedItem = approvalRow;
        BeginApprovalConfirmation("authorize_approve");
        var confirmText = _approvalConfirmText.Text ?? string.Empty;
        var confirmHasScope = confirmText.Contains("authorizationScope", StringComparison.Ordinal)
            && confirmText.Contains("run.authorize", StringComparison.Ordinal)
            && confirmText.Contains("expectedCardDigest", StringComparison.Ordinal)
            && confirmText.Contains(scope.ExpiresAtMs.ToString(), StringComparison.Ordinal);
        System.Console.WriteLine("[app] auto-approval-authorize: after primary action click confirmPanel=" + _approvalConfirmPanel.IsVisible
            + " pendingDecision=" + (_pendingApprovalDecision ?? "-")
            + " pendingRunIdMatches=" + (_pendingApprovalRunId == card.RunId ? "true" : "false")
            + " digestMatches=" + (_pendingApprovalCardDigest == card.CardDigest ? "true" : "false")
            + " rowStillPending=" + (_session.Approvals?.Approvals.FirstOrDefault(a => a.ApprovalId == card.ApprovalId)?.Status ?? "missing")
            + " confirmHasScopeAndOrder=" + (confirmHasScope ? "true" : "false"));
        if (!_approvalConfirmPanel.IsVisible || _pendingApprovalDecision != "authorize_approve"
            || _pendingApprovalRunId != card.RunId || _pendingApprovalCardDigest != card.CardDigest
            || !confirmHasScope)
        {
            Fail("authorize-approve confirmation state is invalid before confirm");
            return;
        }
        var stillPending = _session.Approvals?.Approvals.FirstOrDefault(a => a.ApprovalId == card.ApprovalId)?.Status;
        if (stillPending != "pending")
        {
            Fail("card is no longer pending before confirm");
            return;
        }

        // Opening the confirmation panel must not call run.authorize: grants still total 0.
        await _session.RefreshGrantsAsync();
        if (_session.Grants is null || _session.Grants.Total != 0)
        {
            Fail("opening the confirm panel already created grants (no auto-authorize allowed)");
            return;
        }
        System.Console.WriteLine("[app] auto-approval-authorize: before confirm grants.total=0 (no auto-authorize, no scope override)");

        OnConfirmApprovalClick(this, null!);
        deadline = DateTime.UtcNow.AddSeconds(12);
        while (DateTime.UtcNow < deadline
               && (_approvalBusy || _session.LastRunAuthorization is null || _session.LastApprovalResolution is null))
            await Task.Delay(50);

        var authorization = _session.LastRunAuthorization;
        var resolution = _session.LastApprovalResolution;
        System.Console.WriteLine("[app] auto-approval-authorize: after confirm authorization="
            + (authorization is null ? "null"
                : "grantId=" + authorization.GrantId + " reused=" + (authorization.Reused ? "true" : "false")
                  + " issuer=" + ApprovalRow.DescribePrincipal(authorization.Issuer)
                  + " subject=" + ApprovalRow.DescribePrincipal(authorization.Subject)
                  + " capabilities=" + string.Join(",", authorization.Capabilities)
                  + " maxCalls=" + authorization.Constraints.MaxCalls
                  + " expiresAtMs=" + authorization.Constraints.ExpiresAtMs
                  + " requireApproval=" + (authorization.Constraints.RequireApproval ? "true" : "false"))
            + " resolution=" + (resolution is null ? "null" : resolution.Status + "/" + (resolution.Decision ?? "-")));
        if (authorization is null || authorization.RunId != card.RunId || authorization.ApprovalId != card.ApprovalId
            || string.IsNullOrEmpty(authorization.GrantId) || authorization.Reused
            || authorization.Capabilities.Count != 1 || authorization.Capabilities[0] != "kitx.system.info@1"
            || authorization.Resources.Count != 0
            || authorization.Constraints.MaxCalls != 1 || !authorization.Constraints.RequireApproval
            || authorization.Constraints.ExpiresAtMs != card.ExpiresAtMs
            || authorization.Subject is null || authorization.Subject.Kind != "agent_session"
            || authorization.Subject.Id != card.RunId)
        {
            Fail("run.authorize result from the real confirm handler is missing or not narrow");
            return;
        }
        if (resolution is null || resolution.Status != "approved" || resolution.Decision != "approve"
            || resolution.AlreadyResolved)
        {
            Fail("approvals.resolve approve result from the confirm handler is missing/invalid");
            return;
        }

        var feedbackAfterConfirm = _approvalsFeedbackText.Text ?? string.Empty;
        System.Console.WriteLine("[app] auto-approval-authorize: feedback has grantId="
            + (feedbackAfterConfirm.Contains(authorization.GrantId, StringComparison.Ordinal) ? "true" : "false")
            + " issuer=" + (feedbackAfterConfirm.Contains("issuer=", StringComparison.Ordinal) ? "true" : "false")
            + " constraints=" + (feedbackAfterConfirm.Contains("maxCalls=", StringComparison.Ordinal) ? "true" : "false"));
        if (!feedbackAfterConfirm.Contains(authorization.GrantId, StringComparison.Ordinal)
            || !feedbackAfterConfirm.Contains("issuer=", StringComparison.Ordinal)
            || !feedbackAfterConfirm.Contains("maxCalls=", StringComparison.Ordinal))
        {
            Fail("success feedback does not show grantId/issuer/constraints");
            return;
        }

        deadline = DateTime.UtcNow.AddSeconds(10);
        while (DateTime.UtcNow < deadline && !IsTerminalAgentRunStatus(_session.AgentRunStatus?.Status))
            await Task.Delay(100);
        System.Console.WriteLine("[app] auto-approval-authorize: run after authorize+approve status="
            + (_session.AgentRunStatus?.Status ?? "null")
            + " exitCode=" + (_session.AgentRunStatus?.ExitCode?.ToString() ?? "-")
            + " pendingApprovals=" + (_session.AgentRunStatus?.PendingApprovals.ToString() ?? "-")
            + " error=" + (_session.AgentRunStatus?.Error ?? "-"));
        if (!IsTerminalAgentRunStatus(_session.AgentRunStatus?.Status) || _session.AgentRunStatus?.PendingApprovals != 0
            || _session.AgentRunStatus?.Status != "completed" || _session.AgentRunStatus?.ExitCode != 0)
        {
            Fail("run did not reach completed exitCode=0 pendingApprovals=0 after authorize+approve");
            return;
        }

        await _session.RefreshAuditAsync(200, 0);
        await _session.RefreshInvocationsAsync(new NodeInvocationListQuery(Limit: 20));
        await _session.RefreshGrantsAsync();
        if (_session.Audit is null || _session.Invocations is null || _session.Grants is null)
        {
            Fail("audit/invocations/grants list failed to load after terminal");
            return;
        }
        var allowRecords = _session.Audit.Records.Where(r => r.Decision == "allow").ToList();
        var grantAfter = _session.Grants.Grants.FirstOrDefault(g => g.GrantId == authorization.GrantId);
        System.Console.WriteLine("[app] auto-approval-authorize: after terminal audit.total=" + _session.Audit.Total
            + " allowCount=" + allowRecords.Count + " invocations.total=" + _session.Invocations.Total
            + " grants.total=" + _session.Grants.Total
            + " usage.callsUsed=" + (grantAfter?.Usage.CallsUsed.ToString() ?? "null")
            + " revokedAtMs=" + (grantAfter?.RevokedAtUnixMs?.ToString() ?? "-"));
        foreach (var record in _session.Audit.Records)
            System.Console.WriteLine("  audit decision=" + record.Decision + " errorCode=" + (record.ErrorCode ?? "-")
                + " capability=" + record.Capability + "@" + record.Major + " grantId=" + (record.GrantId ?? "-"));

        if (allowRecords.Count != 1)
        {
            Fail("expected exactly 1 audit Allow record after authorize+approve, actual=" + allowRecords.Count);
            return;
        }
        var allow = allowRecords[0];
        if (allow.ErrorCode is not null || allow.Capability != "kitx.system.info" || allow.Major != 1
            || allow.GrantId != authorization.GrantId)
        {
            Fail("audit Allow is not for kitx.system.info@1 with the authorized grantId");
            return;
        }
        if (grantAfter is null || grantAfter.Usage.CallsUsed != 1 || grantAfter.RevokedAtUnixMs is null)
        {
            Fail("narrow grant after terminal must have usage.callsUsed=1 and revokedAt non-null");
            return;
        }
        if (_session.Grants.Total != 1 || _session.Grants.Grants.Any(g => g.Capabilities.Contains("*")))
        {
            Fail("grants after terminal must be exactly the one narrow grant with no wildcard");
            return;
        }

        System.Console.WriteLine("[app] auto-approval-authorize: PASS grantId=" + authorization.GrantId
            + " reused=false issuer=" + ApprovalRow.DescribePrincipal(authorization.Issuer)
            + " maxCalls=" + authorization.Constraints.MaxCalls
            + " approve=approved terminal=completed exitCode=0 allowCount=1 usage.callsUsed=1 revokedAt=non-null");
        await ShowPageAsync("startup");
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
        RenderApprovals();
        RenderAgentRun();
        UpdateAutoRefreshTimer();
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
        _currentPage = page;
        _startupPanel.IsVisible = page == "startup";
        _grantsPanel.IsVisible = page == "grants";
        _approvalsPanel.IsVisible = page == "approvals";
        _agentRunPanel.IsVisible = page == "agentrun";
        _invocationsPanel.IsVisible = page == "invocations";
        _auditPanel.IsVisible = page == "audit";

        SetNavActive(_navStartupButton, page == "startup");
        SetNavActive(_navGrantsButton, page == "grants");
        SetNavActive(_navApprovalsButton, page == "approvals");
        SetNavActive(_navAgentRunButton, page == "agentrun");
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
            case "approvals":
                await RefreshApprovalsAsync();
                break;
            case "agentrun":
                if (_session.AgentRunStarted is not null)
                    await RefreshAgentRunStatusAsync();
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
            TraceId: BlankToNull(_invTraceFilterBox.Text),
            AgentRunId: BlankToNull(_invAgentRunFilterBox.Text)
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
        _invAgentRunFilterBox.Text = string.Empty;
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

    // ------------------------------------------------------------------ approvals page

    private NodeApprovalsListQuery BuildApprovalsQuery()
    {
        var includeResolved = _approvalsIncludeResolvedCheckBox.IsChecked == true;
        return new NodeApprovalsListQuery(
            Status: includeResolved ? "all" : "pending",
            RunId: _appliedApprovalsRunId,
            Source: _appliedApprovalsSource,
            IncludeResolved: includeResolved ? true : null,
            Limit: ApprovalsPageSize,
            Offset: _approvalsOffset
        );
    }

    private async Task RefreshApprovalsAsync(bool resetOffset = false)
    {
        if (resetOffset)
            _approvalsOffset = 0;

        if (_session.State != NodeConnectionState.Connected)
        {
            Render();
            return;
        }

        await _session.RefreshApprovalsAsync(BuildApprovalsQuery());
        if (_session.Approvals is { Total: > 0, Approvals.Count: 0 } && _approvalsOffset > 0)
        {
            _approvalsOffset = 0;
            await _session.RefreshApprovalsAsync(BuildApprovalsQuery());
        }
        Render();
        UpdateAutoRefreshTimer();
    }

    private async void OnApprovalsRefreshClick(object? sender, RoutedEventArgs e) => await RefreshApprovalsAsync();

    private async void OnApprovalsIncludeResolvedChanged(object? sender, RoutedEventArgs e)
    {
        if (_session.State == NodeConnectionState.Connected)
            await RefreshApprovalsAsync(resetOffset: true);
        else
            Render();
    }

    private void ApplyApprovalFiltersFromBoxes()
    {
        _appliedApprovalsRunId = BlankToNull(_approvalsRunIdFilterBox.Text);
        _appliedApprovalsSource = BlankToNull(_approvalsSourceFilterBox.Text);
    }

    private async void OnApprovalsApplyFilterClick(object? sender, RoutedEventArgs e)
    {
        ApplyApprovalFiltersFromBoxes();
        await RefreshApprovalsAsync(resetOffset: true);
    }

    private async void OnApprovalsClearFilterClick(object? sender, RoutedEventArgs e)
    {
        _approvalsRunIdFilterBox.Text = string.Empty;
        _approvalsSourceFilterBox.Text = string.Empty;
        _appliedApprovalsRunId = null;
        _appliedApprovalsSource = null;
        await RefreshApprovalsAsync(resetOffset: true);
    }

    private async void OnApprovalsPrevClick(object? sender, RoutedEventArgs e)
    {
        if (_approvalsOffset <= 0)
            return;
        _approvalsOffset = Math.Max(0, _approvalsOffset - ApprovalsPageSize);
        await RefreshApprovalsAsync();
    }

    private async void OnApprovalsNextClick(object? sender, RoutedEventArgs e)
    {
        if (_session.Approvals?.HasMore != true)
            return;
        _approvalsOffset += ApprovalsPageSize;
        await RefreshApprovalsAsync();
    }

    // ------------------------------------------------------------------ light auto-refresh (UI thread)

    private static bool IsTerminalAgentRunStatus(string? status) =>
        status is "completed" or "failed" or "cancelled" or "blocked";

    private bool IsAutoRefreshWanted()
    {
        if (_closed || _closing || _session.State != NodeConnectionState.Connected)
            return false;

        if (_currentPage == "approvals")
        {
            // Policy: poll approvals on its page regardless of Pending count (2s), so new pending
            // cards appear without a manual action. Null = not loaded yet; ErrorText stops polling
            // until a manual refresh succeeds. Selection / confirmation pauses the tick handler.
            return !_approvalBusy
                && _pendingApprovalId is null
                && string.IsNullOrEmpty(_session.ApprovalsErrorText)
                && _session.Approvals is not null;
        }

        if (_currentPage == "agentrun")
        {
            if (_agentBusy || _session.AgentRunStarted is null)
                return false;
            var status = _session.AgentRunStatus?.Status ?? _session.AgentRunStarted.Status;
            return !IsTerminalAgentRunStatus(status) && string.IsNullOrEmpty(_session.AgentRunErrorText);
        }

        return false;
    }

    private void UpdateAutoRefreshTimer()
    {
        var wasEnabled = _autoRefreshTimer.IsEnabled;
        var wanted = IsAutoRefreshWanted();
        if (wanted)
        {
            if (!_autoRefreshTimer.IsEnabled)
                _autoRefreshTimer.Start();
        }
        else if (_autoRefreshTimer.IsEnabled)
        {
            _autoRefreshTimer.Stop();
        }

        if (wasEnabled != _autoRefreshTimer.IsEnabled)
            System.Console.WriteLine("[app] auto-refresh timer " + (_autoRefreshTimer.IsEnabled ? "ON" : "OFF")
                + " page=" + _currentPage);
    }

    private async void OnAutoRefreshTimerTick(object? sender, EventArgs e)
    {
        if (_autoRefreshBusy)
            return;
        if (_closed || _closing)
        {
            _autoRefreshTimer.Stop();
            return;
        }

        if (_session.State != NodeConnectionState.Connected)
        {
            _autoRefreshTimer.Stop();
            return;
        }

        // Do not move the user's selection / pending confirmation out from under them.
        if (_currentPage == "approvals"
            && (_pendingApprovalId is not null || _approvalBusy || _approvalsListBox.SelectedItem is not null))
        {
            return;
        }

        if (!IsAutoRefreshWanted())
        {
            UpdateAutoRefreshTimer();
            return;
        }

        _autoRefreshBusy = true;
        try
        {
            if (_currentPage == "approvals")
            {
                await _session.RefreshApprovalsAsync(BuildApprovalsQuery(), CancellationToken.None);
                if (_closed || _closing)
                    return;
                if (_session.Approvals is { Total: > 0, Approvals.Count: 0 } && _approvalsOffset > 0)
                {
                    _approvalsOffset = 0;
                    await _session.RefreshApprovalsAsync(BuildApprovalsQuery(), CancellationToken.None);
                    if (_closed || _closing)
                        return;
                }
                _autoRefreshTickCount++;
                if (_session.Approvals is { } autoApprovals)
                    System.Console.WriteLine("[app] auto-refresh approvals: total=" + autoApprovals.Total
                        + " pending=" + autoApprovals.Pending + " shown=" + autoApprovals.Approvals.Count
                        + " offset=" + _approvalsOffset + " error=" + (_session.ApprovalsErrorText ?? "-"));
            }
            else if (_currentPage == "agentrun")
            {
                await _session.RefreshAgentRunStatusAsync(CancellationToken.None);
                if (_closed || _closing)
                    return;
                _autoRefreshTickCount++;
                if (_session.AgentRunStatus is { } autoRunStatus)
                    System.Console.WriteLine("[app] auto-refresh agentrun: status=" + autoRunStatus.Status
                        + " runId=" + autoRunStatus.RunId);
            }
        }
        catch (Exception exception)
        {
            // No dialogs for background refresh: stop and keep the manual buttons usable.
            _autoRefreshTimer.Stop();
            System.Console.WriteLine("[app] auto-refresh error: " + exception.Message);
        }
        finally
        {
            _autoRefreshBusy = false;
            if (_closed || _closing)
            {
                // A close can land while a tick awaits. Do not Render (Render also calls
                // UpdateAutoRefreshTimer) or re-arm after the window is closing/closed.
                _autoRefreshTimer.Stop();
                System.Console.WriteLine("[app] auto-refresh tick: window closing/closed; skip Render");
            }
            else
            {
                Render();
            }
        }
    }

    private void OnApprovalSelectionChanged(object? sender, SelectionChangedEventArgs e)
    {
        if (_pendingApprovalId is not null)
        {
            var selected = _approvalsListBox.SelectedItem as ApprovalRow;
            if (selected is null || selected.ApprovalId != _pendingApprovalId)
            {
                _pendingApprovalId = null;
                _pendingApprovalDecision = null;
                _pendingApprovalCardDigest = null;
                _pendingApprovalRunId = null;
                _approvalConfirmPanel.IsVisible = false;
            }
        }

        RenderApprovalsSelection();
    }

    private void OnApprovalApproveSelectedClick(object? sender, RoutedEventArgs e) => BeginApprovalConfirmation("authorize_approve");

    private void OnApprovalApproveOnlySelectedClick(object? sender, RoutedEventArgs e) => BeginApprovalConfirmation("approve");

    private void OnApprovalDenySelectedClick(object? sender, RoutedEventArgs e) => BeginApprovalConfirmation("deny");

    private void BeginApprovalConfirmation(string decision)
    {
        if (_approvalsListBox.SelectedItem is not ApprovalRow row || !row.CanResolve)
            return;

        if (decision == "authorize_approve" && !row.IsAuthorizationEligible)
        {
            _approvalsFeedbackText.IsVisible = true;
            _approvalsFeedbackText.Foreground = new SolidColorBrush(Color.Parse("#FF9AA2"));
            _approvalsFeedbackText.Text = "该 pending 卡没有 eligible 的 authorizationScope（server-derived hint 不可用）；不能走「授权本次运行并批准」。可改用「仅批准（不授权）」（无匹配 grant 时 governance 会 permission.denied）或 Deny。";
            return;
        }

        _pendingApprovalId = row.ApprovalId;
        _pendingApprovalDecision = decision;
        _pendingApprovalCardDigest = row.CardDigest;
        _pendingApprovalRunId = row.RunId;

        if (decision == "authorize_approve")
        {
            _approvalConfirmText.Text =
                "确认「授权本次运行并批准」审批卡 " + row.ApprovalId + " 吗？\n"
                + "runId: " + row.RunId + "\n"
                + "kind: " + row.TitleText + "\n"
                + "expectedCardDigest: " + row.CardDigest + "\n"
                + ApprovalRow.DescribeAuthorizationScope(row.AuthorizationScope) + "\n"
                + "点击「确认」后顺序：1) run.authorize(runId, approvalId, expectedCardDigest) → 2) approvals.resolve approve（同一 expectedCardDigest）。\n"
                + "authorizationScope 只是 server-derived 提示：确认时只发送 runId / approvalId / expectedCardDigest，scope 由 Node 重新派生；客户端不会也不能用该 hint 覆盖 scope。\n"
                + "run.authorize 只签发本 run、一次（maxCalls=1）、到期自动 revoke 的窄 agent_session grant；成功后还要 approvals.resolve approve；两者都成功后才可能执行工具。";
        }
        else if (decision == "approve")
        {
            _approvalConfirmText.Text =
                "确认「仅批准（不授权）」审批卡 " + row.ApprovalId + " 吗？\n"
                + "kind: " + row.TitleText + "\n"
                + "expectedCardDigest: " + row.CardDigest + "\n"
                + "仅调用 approvals.resolve approve，不调用 run.authorize（不签发本轮窄 grant）。没有匹配 grant 时 governance 仍会 permission.denied：run 可能 terminal 但 exitCode 非 0、无 Allow audit / invocation。\n"
                + "这是高级/负例路径；scope=once，决定不可更改。";
        }
        else
        {
            _approvalConfirmText.Text =
                "确认 Deny（拒绝，一次性）审批卡 " + row.ApprovalId + " 吗？\n"
                + "kind: " + row.TitleText + "\n"
                + "expectedCardDigest: " + row.CardDigest + "\n"
                + "点击「确认」后只会调用 approvals.resolve deny（携带 expectedCardDigest 与上面的 reason）；scope=once，决定不可更改；只落定审批状态。";
        }

        _approvalConfirmPanel.IsVisible = true;
        _approvalsFeedbackText.IsVisible = false;
        RenderApprovalsSelection();
    }

    private void OnCancelApprovalClick(object? sender, RoutedEventArgs e)
    {
        _pendingApprovalId = null;
        _pendingApprovalDecision = null;
        _pendingApprovalCardDigest = null;
        _pendingApprovalRunId = null;
        _approvalConfirmPanel.IsVisible = false;
        _approvalsFeedbackText.IsVisible = true;
        _approvalsFeedbackText.Foreground = new SolidColorBrush(Color.Parse("#9FB0C3"));
        _approvalsFeedbackText.Text = "已取消：未发送 approvals.resolve。";
        RenderApprovalsSelection();
    }

    private async void OnConfirmApprovalClick(object? sender, RoutedEventArgs e)
    {
        var approvalId = _pendingApprovalId;
        var decision = _pendingApprovalDecision;
        var digest = _pendingApprovalCardDigest;
        var runId = _pendingApprovalRunId;
        if (approvalId is null || decision is null)
            return;

        var authorizing = decision == "authorize_approve";
        var resolveDecision = decision == "deny" ? "deny" : "approve";
        var stage = authorizing ? "run.authorize" : "approvals.resolve";

        _approvalBusy = true;
        _confirmApprovalButton.IsEnabled = false;
        try
        {
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
            var reason = BlankToNull(_approvalReasonBox.Text);
            NodeRunAuthorizeResult? authorization = null;

            if (authorizing)
            {
                if (string.IsNullOrEmpty(runId) || string.IsNullOrEmpty(digest))
                    throw new InvalidOperationException("authorize flow requires runId and expectedCardDigest from the selected pending card.");

                authorization = await _session.AuthorizeRunAsync(runId!, approvalId, digest!, timeout.Token);
                System.Console.WriteLine(
                    "[app] run.authorize runId=" + authorization.RunId + " approvalId=" + authorization.ApprovalId
                    + " grantId=" + authorization.GrantId + " reused=" + (authorization.Reused ? "true" : "false")
                    + " issuer=" + ApprovalRow.DescribePrincipal(authorization.Issuer)
                    + " subject=" + ApprovalRow.DescribePrincipal(authorization.Subject)
                    + " capabilities=" + string.Join(",", authorization.Capabilities)
                    + " resources=" + authorization.Resources.Count
                    + " maxCalls=" + authorization.Constraints.MaxCalls
                    + " expiresAtMs=" + authorization.Constraints.ExpiresAtMs
                    + " requireApproval=" + (authorization.Constraints.RequireApproval ? "true" : "false"));
                if (string.IsNullOrEmpty(authorization.GrantId))
                    throw new InvalidOperationException("run.authorize returned no grantId; refusing to approve.");

                stage = "approvals.resolve";
            }

            var result = await _session.ResolveApprovalAsync(approvalId, resolveDecision, reason, digest, timeout.Token);
            System.Console.WriteLine(
                "[app] approvals.resolve approvalId=" + result.ApprovalId + " decision=" + resolveDecision
                + " status=" + result.Status + " alreadyResolved=" + result.AlreadyResolved
                + " resolvedBy=" + result.ResolvedBy
            );

            _pendingApprovalId = null;
            _pendingApprovalDecision = null;
            _pendingApprovalCardDigest = null;
            _pendingApprovalRunId = null;
            _approvalConfirmPanel.IsVisible = false;
            _approvalsFeedbackText.IsVisible = true;
            _approvalsFeedbackText.Foreground = new SolidColorBrush(Color.Parse(result.AlreadyResolved ? "#F1C56A" : "#BFE3C9"));
            var prefix = result.AlreadyResolved ? "该审批此前已处理（幂等重复）：" : "已落定：";
            var feedback = prefix
                + result.ApprovalId + " · status=" + result.Status
                + " · decision=" + (result.Decision ?? "—")
                + " · scope=" + result.Scope
                + " · resolvedBy=" + ConsoleText.Optional(result.ResolvedBy)
                + " · alreadyResolved=" + (result.AlreadyResolved ? "true" : "false")
                + " · resolvedAt=" + ConsoleText.Time(result.ResolvedAtMs)
                + (string.IsNullOrEmpty(result.Reason) ? "" : " · reason=" + result.Reason);

            if (authorization is not null)
                feedback += "\n授权本次运行：grantId=" + authorization.GrantId
                    + " · reused=" + (authorization.Reused ? "true" : "false")
                    + " · issuer=" + ApprovalRow.DescribePrincipal(authorization.Issuer)
                    + " · subject=" + ApprovalRow.DescribePrincipal(authorization.Subject)
                    + " · capabilities=" + string.Join(", ", authorization.Capabilities)
                    + " · resources=" + authorization.Resources.Count
                    + " · maxCalls=" + authorization.Constraints.MaxCalls
                    + " · expiresAtMs=" + authorization.Constraints.ExpiresAtMs
                    + " · requireApproval=" + (authorization.Constraints.RequireApproval ? "true" : "false");
            else if (decision == "approve")
                feedback += "\n注意：仅批准（不授权）— 未调用 run.authorize；没有匹配 grant 时 governance 会 permission.denied（无 Allow audit / invocation）。";
            else
                feedback += "\n未调用 run.authorize（Deny）。";

            _approvalsFeedbackText.Text = feedback;

            _approvalsOffset = 0;
            await _session.RefreshApprovalsAsync(BuildApprovalsQuery(), timeout.Token);
            if (_session.AgentRunStarted is not null)
            {
                await _session.RefreshAgentRunStatusAsync(timeout.Token);
                _approvalsFeedbackText.Text = feedback + "\nrun: " + DescribeRunStatusForFeedback(_session.AgentRunStatus);
            }
        }
        catch (Exception exception)
        {
            _pendingApprovalId = null;
            _pendingApprovalDecision = null;
            _pendingApprovalCardDigest = null;
            _pendingApprovalRunId = null;
            _approvalConfirmPanel.IsVisible = false;
            _approvalsFeedbackText.IsVisible = true;
            _approvalsFeedbackText.Foreground = new SolidColorBrush(Color.Parse("#FF9AA2"));
            _approvalsFeedbackText.Text = stage + " 失败：" + DescribeApprovalError(exception);
            System.Console.WriteLine("[app] " + stage + " failed: " + ConsoleStartupSession.DescribeError(exception));

            try
            {
                using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
                _approvalsOffset = 0;
                await _session.RefreshApprovalsAsync(BuildApprovalsQuery(), timeout.Token);
                if (_session.AgentRunStarted is not null)
                    await _session.RefreshAgentRunStatusAsync(timeout.Token);
            }
            catch
            {
                // Refresh errors are captured by the session's ApprovalsErrorText.
            }
        }
        finally
        {
            _approvalBusy = false;
            _confirmApprovalButton.IsEnabled = true;
            Render();
            UpdateAutoRefreshTimer();
        }
    }

    private static string DescribeRunStatusForFeedback(NodeAgentRunStatus? status)
    {
        if (status is null)
            return "status=—";
        return "status=" + status.Status
            + " · exitCode=" + (status.ExitCode?.ToString() ?? "—")
            + " · pendingApprovals=" + status.PendingApprovals
            + " · cancelRequested=" + (status.CancelRequested ? "true" : "false")
            + " · error=" + (status.Error ?? "—");
    }

    private static string DescribeApprovalError(Exception exception)
    {
        var text = ConsoleStartupSession.DescribeError(exception);
        if (exception is not NodeIpcException { Error: { } error })
            return text;

        text += " · error.code=" + error.Code + " · layer=" + error.Layer
            + " · retryable=" + (error.Retryable ? "true" : "false");
        if (error.Details is { } details)
            text += " · details=" + details.GetRawText();

        string? status = null;
        string? reasonCode = null;
        if (error.Details is { ValueKind: JsonValueKind.Object } detailsObject)
        {
            if (detailsObject.TryGetProperty("status", out var statusProperty)
                && statusProperty.ValueKind == JsonValueKind.String)
                status = statusProperty.GetString();
            if (detailsObject.TryGetProperty("reason", out var reasonProperty)
                && reasonProperty.ValueKind == JsonValueKind.String)
                reasonCode = reasonProperty.GetString();
        }

        if (reasonCode is not null && error.Code == "invalid_argument")
            text += "\n说明：参数或授权资格错误 details.reason=" + reasonCode
                + "（例如 run.authorize_not_eligible / contract_missing / resource_invalid；不满足时不会签发 grant）。";

        switch (error.Code)
        {
            case "run.authorize.run_not_running":
                text += "\n说明：run 已不是 running，不能再授权（run.authorize 不会复用已 terminal 的卡）。";
                break;
            case "run.not_found":
                text += "\n说明：run 不存在或已清理，无法授权。";
                break;
            case "approval.already_resolved":
                text += "\n说明：该审批已经有结论（可能已批准 / 已拒绝 / 已过期 / 已取消）；不同决定会 conflict。"
                    + (status is null ? "" : " details.status=" + status) + " 已刷新列表。";
                break;
            case "approval.not_pending":
                text += "\n说明：该审批已不在 pending 状态（可能刚被另一处处理、过期或取消）。"
                    + (status is null ? "" : " details.status=" + status) + " 已刷新列表。";
                break;
            case "approval.stale":
                text += "\n说明：卡片已变化，expectedCardDigest 与当前卡片不一致；请刷新后重新选择，不要用旧摘要重试。";
                break;
            case "approval.expired":
                text += "\n说明：审批已过期（expired），不能再 approve / deny。";
                break;
            case "approval.not_found":
                text += "\n说明：找不到该审批卡（可能已被清理或 id 不对）。";
                break;
            case "approval.ambiguous_request_id":
                text += "\n说明：requestId 匹配到多个审批；请用唯一 approvalId。";
                break;
            case "approval.limit_exceeded":
                text += "\n说明：Node 审批 pending 限额已满。";
                break;
            case "approval.invalid":
                text += "\n说明：审批请求参数无效。";
                break;
        }

        return text;
    }

    private void RenderApprovalsSelection()
    {
        var connected = _session.State == NodeConnectionState.Connected;
        var selected = _approvalsListBox.SelectedItem as ApprovalRow;
        var canAct = connected && !_approvalBusy && _pendingApprovalId is null && selected is { CanResolve: true };
        _approvalApproveSelectedButton.IsEnabled = canAct && selected is { IsAuthorizationEligible: true };
        _approvalApproveOnlySelectedButton.IsEnabled = canAct;
        _approvalDenySelectedButton.IsEnabled = canAct;
    }

    private void RenderApprovals()
    {
        var result = _session.Approvals;
        if (!ReferenceEquals(_renderedApprovals, result))
        {
            _renderedApprovals = result;
            _approvalRows.Clear();
            if (result is not null)
            {
                foreach (var item in result.Approvals)
                    _approvalRows.Add(ApprovalRow.From(item));
            }

            _pendingApprovalId = null;
            _pendingApprovalDecision = null;
            _pendingApprovalCardDigest = null;
        _pendingApprovalRunId = null;
            _approvalConfirmPanel.IsVisible = false;
        }

        _approvalsErrorText.IsVisible = !string.IsNullOrEmpty(_session.ApprovalsErrorText);
        _approvalsErrorText.Text = _session.ApprovalsErrorText ?? string.Empty;
        var connected = _session.State == NodeConnectionState.Connected;
        _approvalsRefreshButton.IsEnabled = connected;
        _approvalsIncludeResolvedCheckBox.IsEnabled = connected;
        _approvalsApplyFilterButton.IsEnabled = connected;
        _approvalsClearFilterButton.IsEnabled = connected;

        if (result is null)
        {
            _approvalsSummaryText.Text = connected
                ? "尚未加载 approvals：点击「刷新 approvals」。"
                : "尚未连接 Node：请先在「启动」页连接。";
            _approvalsPageText.Text = string.Empty;
            _approvalsPrevButton.IsEnabled = false;
            _approvalsNextButton.IsEnabled = false;
            RenderApprovalsSelection();
            return;
        }

        var first = result.Approvals.Count == 0 ? 0 : _approvalsOffset + 1;
        var last = _approvalsOffset + result.Approvals.Count;
        _approvalsPageText.Text = "显示 " + first + "–" + last + " / 共 " + result.Total + " 条"
            + " · offset=" + _approvalsOffset + " · limit=" + ApprovalsPageSize
            + " · hasMore=" + (result.HasMore ? "true" : "false")
            + (result.HasMore ? " · 还有下一页" : " · 已到末页");
        _approvalsPrevButton.IsEnabled = connected && _approvalsOffset > 0;
        _approvalsNextButton.IsEnabled = connected && result.HasMore;

        _approvalsSummaryText.Text = "共 " + result.Total + " 条（过滤后） · pending " + result.Pending
            + " · 本页 " + result.Approvals.Count + " 条"
            + " · limit=" + ApprovalsPageSize + " · offset=" + _approvalsOffset
            + " · hasMore=" + (result.HasMore ? "true" : "false")
            + " · nowUnixMs=" + result.NowUnixMs
            + " · retention: terminal=" + result.Retention.Terminal + " / maxPending=" + result.Retention.MaxPending
            + "\n当前列表：" + (_approvalsIncludeResolvedCheckBox.IsChecked == true ? "all（含已处理）" : "pending only")
            + (string.IsNullOrEmpty(_appliedApprovalsRunId) ? "" : " · runId=" + _appliedApprovalsRunId)
            + (string.IsNullOrEmpty(_appliedApprovalsSource) ? "" : " · source=" + _appliedApprovalsSource)
            + " · 卡片不含 input 原文"
            + (result.Approvals.Count == 0 ? " · 当前没有符合条件的审批卡。" : "")
            + (_approvalsListBox.SelectedItem is not null
                ? " · 自动刷新暂停（已选中卡）"
                : " · 自动刷新：每 2 秒（审批页）");

        RenderApprovalsSelection();
    }

    // ------------------------------------------------------------------ Agent run page

    private async Task RefreshAgentRunStatusAsync()
    {
        if (_session.State != NodeConnectionState.Connected || _session.AgentRunStarted is null)
        {
            Render();
            return;
        }

        await _session.RefreshAgentRunStatusAsync();
        Render();
        UpdateAutoRefreshTimer();
    }

    private void SetAgentRunFeedback(string text, string color)
    {
        _agentRunFeedbackText.IsVisible = true;
        _agentRunFeedbackText.Foreground = new SolidColorBrush(Color.Parse(color));
        _agentRunFeedbackText.Text = text;
    }

    private async void OnAgentStartClick(object? sender, RoutedEventArgs e)
    {
        if (_session.State != NodeConnectionState.Connected)
            return;

        var goal = (_agentGoalBox.Text ?? string.Empty).Trim();
        if (goal.Length == 0)
        {
            SetAgentRunFeedback("本地校验失败：goal 不能为空。", "#FF9AA2");
            return;
        }

        JsonElement script;
        try
        {
            using var document = JsonDocument.Parse(_agentScriptBox.Text ?? string.Empty);
            if (document.RootElement.ValueKind != JsonValueKind.Array)
            {
                SetAgentRunFeedback("本地校验失败：script 必须是 JSON 数组（例如 [{\"kind\":\"finish\", ...}]）。", "#FF9AA2");
                return;
            }
            script = document.RootElement.Clone();
        }
        catch (JsonException exception)
        {
            SetAgentRunFeedback("本地校验失败：script 不是合法 JSON —— " + exception.Message, "#FF9AA2");
            return;
        }

        _agentBusy = true;
        _agentRunFeedbackText.IsVisible = false;
        Render();
        try
        {
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
            var started = await _session.StartAgentRunAsync(new NodeAgentRunStartRequest(goal, script), timeout.Token);
            if (started is null)
                return;

            System.Console.WriteLine("[app] run.start runId=" + started.RunId + " traceId=" + started.TraceId + " status=" + started.Status);
            SetAgentRunFeedback("run.start 已受理：runId=" + started.RunId + " · traceId=" + started.TraceId
                + " · status=" + started.Status + "（worker 异步推进；请手动「刷新状态」）。", "#BFE3C9");
            await _session.RefreshAgentRunStatusAsync(timeout.Token);
        }
        finally
        {
            _agentBusy = false;
            Render();
            // Explicit re-arm: run.start / run.cancel just ended a busy section.
            UpdateAutoRefreshTimer();
        }
    }

    private async void OnAgentRefreshStatusClick(object? sender, RoutedEventArgs e) => await RefreshAgentRunStatusAsync();

    private async void OnAgentCancelClick(object? sender, RoutedEventArgs e)
    {
        if (_session.State != NodeConnectionState.Connected || _session.AgentRunStarted is null)
            return;

        _agentBusy = true;
        Render();
        try
        {
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
            var result = await _session.CancelAgentRunAsync(timeout.Token);
            if (result is null)
                return;

            System.Console.WriteLine("[app] run.cancel runId=" + result.RunId + " cancelled=" + result.Cancelled
                + " cancelRequested=" + result.CancelRequested + " pendingApprovalsCancelled=" + result.PendingApprovalsCancelled
                + " status=" + result.Status);
            SetAgentRunFeedback("run.cancel：runId=" + result.RunId
                + " · cancelled=" + (result.Cancelled ? "true" : "false")
                + " · cancelRequested=" + (result.CancelRequested ? "true" : "false")
                + " · pendingApprovalsCancelled=" + result.PendingApprovalsCancelled
                + " · status=" + result.Status
                + (string.IsNullOrEmpty(result.Note) ? "" : " · note=" + result.Note)
                + "。只取消该 run 的 pending approval 并置 cancelRequested，不保证正在执行的模型/工具被强制中断。", "#BFE3C9");
            await _session.RefreshAgentRunStatusAsync(timeout.Token);
        }
        finally
        {
            _agentBusy = false;
            Render();
            // Explicit re-arm: run.start / run.cancel just ended a busy section.
            UpdateAutoRefreshTimer();
        }
    }

    private void RenderAgentRun()
    {
        var connected = _session.State == NodeConnectionState.Connected;
        _agentRunErrorText.IsVisible = !string.IsNullOrEmpty(_session.AgentRunErrorText);
        _agentRunErrorText.Text = _session.AgentRunErrorText ?? string.Empty;

        _agentStartButton.IsEnabled = connected && !_agentBusy;
        _agentRefreshStatusButton.IsEnabled = connected && !_agentBusy && _session.AgentRunStarted is not null;
        _agentCancelButton.IsEnabled = connected && !_agentBusy && _session.AgentRunStarted is not null;

        if (_session.AgentRunStarted is not { } started)
        {
            _agentRunSummaryText.Text = connected
                ? "尚未启动任何 Agent run。填 goal + script，点「启动 Agent run」；runId 会在本 Console 会话内存中保留（重启清空）。"
                : "尚未连接 Node：请先在「启动」页连接。";
            _agentRunStatusDetailsText.Text = _session.State == NodeConnectionState.Connected
                ? "run.start 只接受 kind=agent；Console 不提供 principal / policy / grant 覆盖。默认无 Grant 时部分调用会被 governance 拒绝（run 可能 failed），本页只显示真实状态，不伪造成功。"
                : string.Empty;
            return;
        }

        var status = _session.AgentRunStatus;
        var state = status?.Status ?? started.Status;
        _agentRunSummaryText.Text = "最近 start 的 run: " + started.RunId + " · state=" + state
            + (status is null ? "（尚未取得 run.status — 点击「刷新状态」）"
                : " · exitCode=" + (status.ExitCode?.ToString() ?? "—")
                    + " · pendingApprovals=" + status.PendingApprovals
                    + " · cancelRequested=" + (status.CancelRequested ? "true" : "false")
                    + " · error=" + (string.IsNullOrEmpty(status.Error) ? "—" : status.Error));

        var builder = new StringBuilder();
        builder.Append("runId: ").Append(started.RunId).Append('\n');
        builder.Append("traceId: ").Append(started.TraceId).Append('\n');
        builder.Append("run.start 响应 status: ").Append(started.Status).Append('\n');
        if (status is null)
        {
            builder.Append("run.status: 尚未刷新。点击「刷新状态」调用 run.status（摘要，无 input/output 原文）。");
        }
        else
        {
            builder.Append("runId: ").Append(status.RunId).Append('\n');
            builder.Append("traceId: ").Append(status.TraceId).Append('\n');
            builder.Append("status: ").Append(status.Status).Append('\n');
            builder.Append("startedAt: ").Append(ConsoleText.Time(status.StartedAtMs))
                .Append(" · endedAt: ").Append(status.EndedAtMs is { } ended ? ConsoleText.Time(ended) : "—").Append('\n');
            builder.Append("exitCode: ").Append(status.ExitCode?.ToString() ?? "—").Append('\n');
            builder.Append("pendingApprovals: ").Append(status.PendingApprovals)
                .Append(" · cancelRequested: ").Append(status.CancelRequested ? "true" : "false").Append('\n');
            builder.Append("error: ").Append(string.IsNullOrEmpty(status.Error) ? "—" : status.Error).Append('\n');
            builder.Append("（run.status 只是摘要：无 input / output 原文。）");
        }

        if (_session.AgentRunCancel is { } cancel)
        {
            builder.Append("\nrun.cancel 响应: cancelled=").Append(cancel.Cancelled ? "true" : "false")
                .Append(" · cancelRequested=").Append(cancel.CancelRequested ? "true" : "false")
                .Append(" · pendingApprovalsCancelled=").Append(cancel.PendingApprovalsCancelled)
                .Append(" · status=").Append(cancel.Status)
                .Append(" · note=").Append(string.IsNullOrEmpty(cancel.Note) ? "—" : cancel.Note);
        }

        _agentRunStatusDetailsText.Text = builder.ToString();
    }

    private static string? ReadString(JsonElement element, string propertyName) =>
        element.TryGetProperty(propertyName, out var property) && property.ValueKind == JsonValueKind.String
            ? property.GetString()
            : null;
}
