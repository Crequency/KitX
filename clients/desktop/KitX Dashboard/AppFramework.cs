using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Reactive;
using System.Threading;
using System.Threading.Tasks;
using Avalonia.Controls;
using Avalonia.Threading;
using CommandLine;
using Common.BasicHelper.IO;
using Common.BasicHelper.Utils.Extensions;
using KitX.Core.Configuration;
using KitX.Core.Contract.Activity;
using KitX.Core.Contract.Configuration;
using KitX.Core.Contract.Device;
using KitX.Core.Contract.Plugin;
using KitX.Core.Contract.Statistics;
using KitX.Core.Plugin;
using KitX.ToolKit.Contract.View;
using KitX.ToolKit.View.Server;
using KitX.Core.Statistics;
using KitX.Core.Contract.Tasks;
using KitX.Dashboard.Names;
using KitX.Dashboard.Options;
using KitX.Dashboard.Node;
using KitX.Dashboard.Services;
using ReactiveUI;
using Serilog;
using Serilog.Events;
using System.Text.Json;

namespace KitX.Dashboard;

public static class AppFramework
{
    private static readonly Queue<Action> actionsInInitialization = [];

    /// <summary>
    /// Signal event for graceful exit — replaces busy-wait loop in EnsureExit.
    /// </summary>
    private static readonly ManualResetEventSlim _exitCompleteEvent = new(false);

    /// <summary>The View protocol's listener, when one was configured.</summary>
    /// <remarks>
    /// Held here rather than resolved from a container: <see cref="EnsureExit"/> runs at a point
    /// where nothing will dispose the container, and <c>Environment.Exit(0)</c> at the end of it
    /// runs no dispose at all. A field is the only owner reachable at that moment.
    /// </remarks>
    private static ViewServerHost? _viewServerHost;

    public static void ProcessStartupArguments()
    {
        Parser
            .Default.ParseArguments<StartupOptions>(Environment.GetCommandLineArgs())
            .WithParsed(opt =>
            {
                ConstantTable.IsSingleProcessStartMode = !opt.DisableSingleProcessCheck;
                ConstantTable.EnabledConfigFileHotReload = !opt.DisableConfigHotReload;
                ConstantTable.SkipNetworkSystemOnStartup = opt.DisableNetworkSystemOnStartup;

                App.GetService<ITasksService>().RunTask(
                    () =>
                    {
                        if (opt.PluginPath is not null)
                            ImportPlugin(opt.PluginPath);
                    },
                    taskName: $"{nameof(ImportPlugin)}"
                );
            });
    }

    public static void RunFramework()
    {
        if (Design.IsDesignMode)
            return;

        // Step 1: Initialize DI container first
        App.InitializeServiceProvider();

        // Step 2: Read LogLevel directly from config file (before full load,
        // so the logger can capture any deserialization errors during Load).
        var logLevel = LogEventLevel.Information;
        try
        {
            var cfgPath = Path.GetFullPath(Path.Combine("./Config/", "AppConfig.json"));
            if (File.Exists(cfgPath))
            {
                using var doc = JsonDocument.Parse(File.ReadAllText(cfgPath));
                if (doc.RootElement.TryGetProperty("Log", out var log) &&
                    log.TryGetProperty("LogLevel", out var level))
                    logLevel = (LogEventLevel)level.GetInt32();
            }
        }
        catch { }

        // Step 3: Configure logger before Load() so Load errors are visible
        var logdir = "./Log/".GetFullPath();
        if (!Directory.Exists(logdir)) Directory.CreateDirectory(logdir);

        Log.Logger = new LoggerConfiguration()
            .MinimumLevel.Is(logLevel)
            .WriteTo.File(
                $"{logdir}Log_.log",
                outputTemplate: "[{Timestamp:yyyy-MM-dd HH:mm:ss.fff zzz}] [{Level:u3}] {Message:lj}{NewLine}{Exception}",
                rollingInterval: RollingInterval.Hour,
                fileSizeLimitBytes: 10 * 1024 * 1024,
                buffered: true,
                flushToDiskInterval: new(0, 0, 30),
                restrictedToMinimumLevel: logLevel,
                rollOnFileSizeLimit: true,
                retainedFileCountLimit: 50
            )
            .CreateLogger();

        // Step 4: Full config load (with logger now active — errors are visible)
        Log.Information($"[AppFramework] About to call configService.Load(), temp LogLevel={logLevel}");
        var configService = App.GetService<IConfigService>();
        configService.Load();
        var config = configService.AppConfig;
        Log.Information($"[AppFramework] Load complete, LogLevel={config.Log.LogLevel}");

        // Step 5: Reconfigure logger with full settings from loaded config
        LoggerConfigurator.Configure(config.Log, writeToConsole: true);

        Log.Information("KitX Dashboard Started.");

        // If dump file exists, delete it.
        if (File.Exists("./dump.log".GetFullPath()))
            File.Delete("./dump.log".GetFullPath());

        if (File.Exists("restart.lock"))
        {
            var waitCount = 0;

            while (Process.GetProcesses().Count(x => x.ProcessName.StartsWith("KitX.Dashboard")) >= 2)
            {
                if (waitCount > 10)
                    Environment.Exit(ExitCodes.WaitRestartingLockFileTooLong);

                ++waitCount;

                Thread.Sleep(1000);
            }

            File.Delete("restart.lock");
        }

        configService.AppConfig.App.RanTime++;

        ProcessStartupArguments();

        if (ConstantTable.IsSingleProcessStartMode)
            Process
                .GetProcesses()
                .WhenCount(
                    count => count >= 2,
                    item => item.ProcessName.StartsWith("KitX.Dashboard"),
                    _ => Environment.Exit(ExitCodes.MultiProcessesStarted)
                );

        LoadResource();

        #region Initialize global exception catching

        AppDomain.CurrentDomain.UnhandledException += (sender, e) =>
        {
            if (e.ExceptionObject is Exception ex)
                Log.Error(ex, $"Au oh! Fatal: {ex.Message}");
        };

        TaskScheduler.UnobservedTaskException += (sender, e) =>
        {
            Log.Error(e.Exception, $"Au oh! Fatal: {e.Exception.Message}");
        };

        RxApp.DefaultExceptionHandler = Observer.Create<Exception>(ex =>
        {
            Log.Error(ex, $"Au oh! Fatal: {ex.Message}");
        });

        #endregion

        // Database initialization now happens inside the Core ActivityManager constructor:
        // the DI singleton opens the LiteDB file on first IActivityService resolution, so no
        // Dashboard-side init is needed. Record the app start here.
        try
        {
            App.GetService<IActivityService>().RecordAppStart();
        }
        catch (Exception ex)
        {
            Log.Error(ex, $"In {nameof(AppFramework)}.RecordAppStart: {ex.Message}");
        }

        #region Initialize WebManager

        // Network startup is orchestrated by the Core-level INetworkService
        // (startup ordering, DelayStartSeconds, SkipNetworkSystemOnStartup and
        // port configuration all live in KitX.Core).
        var signalTasksManager = App.GetService<Common.BasicHelper.Core.TaskSystem.SignalTasksManager>();
        signalTasksManager.SignalRun(
            nameof(SignalsNames.MainWindowInitSignal),
            () =>
            {
                new Thread(async () =>
                {
                    try
                    {
                        await App.GetService<INetworkService>().StartAsync();
                    }
                    catch (Exception ex)
                    {
                        Log.Error(ex, $"In {nameof(AppFramework)}.NetworkStartup: {ex.Message}");
                    }
                }).Start();
            }
        );

        // The View protocol's listener rides the same signal as the network service, because both
        // exist for a client that is not there yet. It gets its own thread and its own catch: a
        // port that is already taken must not take the network service down with it.
        signalTasksManager.SignalRun(
            nameof(SignalsNames.MainWindowInitSignal),
            () =>
            {
                new Thread(() =>
                {
                    try
                    {
                        var web = App.GetService<IConfigService>().AppConfig.Web;

                        _viewServerHost = new ViewServerHost(
                            App.GetService<Func<IViewChannel>>(),
                            message => Log.Information(message));

                        _viewServerHost.Start(
                            web.UserSpecifiedViewServerPort,
                            networkSystemEnabled: !ConstantTable.SkipNetworkSystemOnStartup);
                    }
                    catch (Exception ex)
                    {
                        Log.Error(ex, $"In {nameof(AppFramework)}.ViewServerStartup: {ex.Message}");
                    }
                }).Start();
            }
        );

        #endregion

        #region Initialize StatisticsManager

        App.GetService<IStatisticsService>().Start();

        #endregion

        #region Initialize persistent windows

        signalTasksManager.SignalRun(
            nameof(SignalsNames.MainWindowInitSignal),
            () =>
            {
                Dispatcher.UIThread.Post(() =>
                {
                    App.GetService<IWindowService>().PluginsLaunchWindow = new();
                });
            }
        );

        #endregion

        actionsInInitialization.ForEach(x => x.Invoke());
    }

    private static async void LoadResource()
    {
        const string location = $"{nameof(AppFramework)}.{nameof(LoadResource)}";

        try
        {
            ConstantTable.KitXIconBase64 = await FileHelper.ReadAllAsync(
                $"{ConstantTable.AssetsPath}{ConstantTable.IconBase64FileName}".GetFullPath()
            );
        }
        catch (Exception ex)
        {
            Log.Error(ex, $"In {location}: {ex.Message}");
        }
    }

    public static void AfterInitialization(Action action) => actionsInInitialization.Enqueue(action);

    private static async void ImportPlugin(string kxpPath)
    {
        const string location = $"{nameof(AppFramework)}.{nameof(ImportPlugin)}";

        try
        {
            if (!File.Exists(kxpPath))
            {
                Console.WriteLine($"No this file: {kxpPath}");

                throw new Exception("Plugins Package Doesn't Exist.");
            }
            else
            {
                await App.GetService<IPluginService>().ImportPluginAsync(kxpPath);
            }
        }
        catch (Exception ex)
        {
            Log.Error(ex, $"In {location}: {ex.Message}");
        }
    }

    public static void EnsureExit()
    {
        if (Design.IsDesignMode)
            return;

        const string location = $"{nameof(AppFramework)}.{nameof(EnsureExit)}";

        ConstantTable.EnsureExiting = true;
        _exitCompleteEvent.Reset();

        new Thread(async () =>
        {
            try
            {
                App.GetService<IActivityService>().RecordAppExit();

                App.GetService<KitX.Core.Contract.FileWatcher.IFileWatcherService>()?.Clear();

                App.GetService<IConfigService>().SaveAll();

                // Before the log is closed, and synchronously: `Environment.Exit(0)` at the end of
                // this method runs no dispose at all, so anything left to a container or a
                // finaliser simply never happens. Stopped before `INetworkService.StopAsync()` so
                // that this stop's own log line is still written -- the plugins server's is not,
                // because it stops one line later.
                _viewServerHost?.Dispose();
                _viewServerHost = null;

                // M0: close the Rust Node connection so a child kitx-node sees stdin EOF,
                // cancels in-flight calls and exits (runtime shutdown grace: 2s).
                try
                {
                    await App.GetService<INodeClient>().DisconnectAsync().WaitAsync(TimeSpan.FromSeconds(4));
                }
                catch (Exception ex)
                {
                    Log.Warning(ex, $"In {location}: failed to disconnect Node: {ex.Message}");
                }

                Log.CloseAndFlush();

                // Network shutdown is orchestrated by the Core-level INetworkService.
                await App.GetService<INetworkService>().StopAsync();

                ConstantTable.Running = false;

                if (ConstantTable.Restarting)
                {
                    File.WriteAllText("restart.lock", "Program is restarting, please stand by ...");

                    var path = Process.GetCurrentProcess().MainModule?.FileName;

                    if (path is not null)
                        Process.Start(path);
                }

                Thread.Sleep(App.GetService<IConfigService>().AppConfig.App.LastBreakAfterExit);

                ConstantTable.EnsureExiting = false;
                _exitCompleteEvent.Set();
            }
            catch (Exception ex)
            {
                Log.Error(ex, $"In {location}: {ex.Message}");
                _exitCompleteEvent.Set();
            }
        }).Start();

        _exitCompleteEvent.Wait();

        Environment.Exit(0);
    }
}
