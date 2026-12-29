using System.ComponentModel;
using Avalonia.Controls;
using Avalonia.Interactivity;
using Avalonia.Threading;
using KitX.Dashboard.Core;
using KitX.Dashboard.Presentation;

namespace KitX.Dashboard.App;

/// <summary>
/// Thin window shell. All derived texts/flags/command availability live in the BCL-only
/// <see cref="DashboardViewModel"/>; the controller owns connection/session/attempt/fault semantics.
/// This code-behind only wires window lifecycle, the controller's Changed event (marshalled to the
/// UI thread), navigation, list selection and button clicks to the view model.
/// </summary>
public partial class MainWindow : Window
{
    private readonly DashboardCli _cli;
    private readonly DashboardController _controller;
    private readonly DashboardViewModel _viewModel;
    private bool _uiReady;
    private bool _closed;
    private bool _syncingCapabilitySelection;
    private IReadOnlyList<CapabilityItem>? _syncedCapabilities;
    private CapabilityItem? _syncedSelection;
    private DispatcherTimer? _freshnessTimer;

    public MainWindow() : this(DashboardCli.Current ?? DashboardCli.Default)
    {
    }

    public MainWindow(DashboardCli cli)
    {
        _cli = cli;
        var accountStatePath = cli.AccountStatePath;
        var discoveryOptions = cli.BuildDiscoveryOptions();
        _controller = new DashboardController((nodePath, devTestIdentity) =>
            new DashboardSession(nodePath, devTestIdentity, accountStatePath, discoveryOptions));
        _viewModel = new DashboardViewModel(_controller, cli.DevTestIdentity, cli.ResolveNodePath(), accountStatePath);
        InitializeComponent();
        DataContext = _viewModel;
        _viewModel.PropertyChanged += OnViewModelPropertyChanged;
        _uiReady = true;

        _controller.Changed += OnControllerChanged;
        _viewModel.Apply(_controller.GetSnapshot());
        _viewModel.ShowPage("home");
        SyncToolboxSelection();

        Opened += OnWindowOpened;
        Closed += OnWindowClosed;
    }

    private async void OnWindowOpened(object? sender, EventArgs e)
    {
        // Lightweight local clock tick: only re-evaluates discovery freshness in the view model.
        // It performs no Node I/O, does not touch controller busy flags and never blocks the UI.
        _freshnessTimer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(500) };
        _freshnessTimer.Tick += OnFreshnessTimerTick;
        _freshnessTimer.Start();

        if (_cli.AutoCloseMs > 0)
            DispatcherTimer.RunOnce(Close, TimeSpan.FromMilliseconds(_cli.AutoCloseMs));

        if (!string.IsNullOrWhiteSpace(_viewModel.NodePath))
            await _viewModel.ConnectAsync();

        if (_cli.AutoInvokeInfo && _controller.GetSnapshot().IsConnected)
            await _viewModel.InvokeSystemInfoAsync();

        if (_cli.AutoToolboxInfo && _controller.GetSnapshot().IsConnected)
            await _viewModel.ShowToolboxInfoAutomaticallyAsync();
    }

    private async void OnWindowClosed(object? sender, EventArgs e)
    {
        _closed = true;
        if (_freshnessTimer is not null)
        {
            _freshnessTimer.Stop();
            _freshnessTimer.Tick -= OnFreshnessTimerTick;
            _freshnessTimer = null;
        }
        _controller.Changed -= OnControllerChanged;
        _viewModel.PropertyChanged -= OnViewModelPropertyChanged;
        try { await _controller.DisposeAsync(); }
        catch (Exception exception)
        {
            System.Console.WriteLine("[dashboard] close dispose warning: " + DashboardController.DescribeException(exception));
        }
    }

    // ------------------------------------------------------------------ controller / view model notifications

    private void OnFreshnessTimerTick(object? sender, EventArgs e)
    {
        if (_closed || !_uiReady)
            return;
        _viewModel.Tick();
    }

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

    private void ApplySnapshot()
    {
        if (_closed || !_uiReady)
            return;
        _viewModel.Apply(_controller.GetSnapshot());
    }

    private void OnViewModelPropertyChanged(object? sender, PropertyChangedEventArgs e)
    {
        // The view model owns filtering and selection; mirror the resulting list/selection onto
        // the ListBox under a suppression flag so the two-way event cannot feed back into it.
        if (string.IsNullOrEmpty(e.PropertyName)
            || e.PropertyName == nameof(DashboardViewModel.FilteredCapabilities)
            || e.PropertyName == nameof(DashboardViewModel.SelectedCapabilityItem))
        {
            SyncToolboxSelection();
        }
    }

    private void SyncToolboxSelection()
    {
        if (_closed || !_uiReady)
            return;
        var capabilities = _viewModel.FilteredCapabilities;
        var selection = _viewModel.SelectedCapabilityItem;
        if (ReferenceEquals(capabilities, _syncedCapabilities) && ReferenceEquals(selection, _syncedSelection))
            return;

        _syncedCapabilities = capabilities;
        _syncedSelection = selection;
        _syncingCapabilitySelection = true;
        try
        {
            ToolboxCapabilityList.ItemsSource = capabilities;
            ToolboxCapabilityList.SelectedItem = selection;
        }
        finally
        {
            _syncingCapabilitySelection = false;
        }
    }

    // ------------------------------------------------------------------ navigation

    private void OnNavClick(object? sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string page })
        {
            _viewModel.ShowPage(page);
            MainScrollViewer.Offset = new Avalonia.Vector(0, 0);
        }
    }

    // ------------------------------------------------------------------ controller actions via view model

    private async void OnConnectClick(object? sender, RoutedEventArgs e) => await _viewModel.ConnectAsync();
    private async void OnDisconnectClick(object? sender, RoutedEventArgs e) => await _viewModel.DisconnectAsync();
    private async void OnRefreshClick(object? sender, RoutedEventArgs e) => await _viewModel.RefreshAsync();
    private async void OnShowInfoClick(object? sender, RoutedEventArgs e) => await _viewModel.InvokeSystemInfoAsync();
    private async void OnToolboxInvokeClick(object? sender, RoutedEventArgs e) => await _viewModel.InvokeSelectedAsync();

    // ------------------------------------------------------------------ toolbox list selection

    private void OnCapabilitySelectionChanged(object? sender, SelectionChangedEventArgs e)
    {
        if (!_uiReady || _closed || _syncingCapabilitySelection)
            return;
        var key = (ToolboxCapabilityList.SelectedItem as CapabilityItem)?.Key;
        _viewModel.SelectCapability(key);
    }
}
