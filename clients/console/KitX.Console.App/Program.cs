using Avalonia;

namespace KitX.Console.App;

internal static class Program
{
    [STAThread]
    public static int Main(string[] args)
    {
        AppCli cli;
        try
        {
            cli = AppCli.Parse(args);
        }
        catch (ArgumentException exception)
        {
            System.Console.Error.WriteLine("[console] " + exception.Message);
            System.Console.Error.WriteLine();
            System.Console.Error.WriteLine(AppCli.UsageText);
            return 2;
        }

        if (cli.ShowHelp)
        {
            System.Console.WriteLine(AppCli.UsageText);
            return 0;
        }

        AppCli.Current = cli;

        if (cli.Probe)
            return ProbeRunner.RunAsync(cli).GetAwaiter().GetResult();

        if (cli.ProbeApproval)
            return ProbeRunner.RunApprovalProbeAsync(cli).GetAwaiter().GetResult();

        try
        {
            BuildAvaloniaApp().StartWithClassicDesktopLifetime(args);
            return 0;
        }
        catch (Exception exception)
        {
            System.Console.Error.WriteLine("[console] fatal: " + exception);
            return 1;
        }
    }

    public static AppBuilder BuildAvaloniaApp() =>
        AppBuilder.Configure<App>()
            .UsePlatformDetect()
            .WithInterFont()
            .LogToTrace();
}
