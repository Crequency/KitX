using Avalonia;
using KitX.Dashboard.Core;

namespace KitX.Dashboard.App;

internal static class Program
{
    [STAThread]
    public static int Main(string[] args)
    {
        DashboardCli cli;
        try
        {
            cli = DashboardCli.Parse(args);
        }
        catch (ArgumentException exception)
        {
            System.Console.Error.WriteLine("[dashboard] " + exception.Message);
            System.Console.Error.WriteLine();
            System.Console.Error.WriteLine(DashboardCli.UsageText);
            return 2;
        }

        if (cli.ShowHelp)
        {
            System.Console.WriteLine(DashboardCli.UsageText);
            return 0;
        }

        if (cli.ShowVersion)
        {
            System.Console.WriteLine("KitX Dashboard 0.1.0-preview (Avalonia 12.2.2, net10.0)");
            return 0;
        }

        DashboardCli.Current = cli;
        try
        {
            return BuildAvaloniaApp().StartWithClassicDesktopLifetime(args);
        }
        catch (Exception exception)
        {
            System.Console.Error.WriteLine("[dashboard] fatal: " + exception);
            return 1;
        }
    }

    public static AppBuilder BuildAvaloniaApp() =>
        AppBuilder.Configure<App>()
            .UsePlatformDetect()
            .WithInterFont()
            .LogToTrace();
}
