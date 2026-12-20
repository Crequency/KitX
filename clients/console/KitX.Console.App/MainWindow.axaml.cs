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

    private static string? ReadString(JsonElement element, string propertyName) =>
        element.TryGetProperty(propertyName, out var property) && property.ValueKind == JsonValueKind.String
            ? property.GetString()
            : null;
}
