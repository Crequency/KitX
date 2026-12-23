using Avalonia;

namespace KitX.Console.App;

internal static class Program
{
    /// <summary>Window auto-smoke hard-assertion failure flag; folded into the process exit code.</summary>
    internal static int SmokeExitCode { get; set; }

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

        if (cli.ProbeApprovalApprove)
            return ProbeRunner.RunApprovalApproveProbeAsync(cli).GetAwaiter().GetResult();

        if (cli.ProbeApprovalAuthorize)
            return ProbeRunner.RunApprovalAuthorizeProbeAsync(cli).GetAwaiter().GetResult();

        if (cli.ProbeWorkflow)
            return ProbeRunner.RunWorkflowProbeAsync(cli).GetAwaiter().GetResult();

        if (cli.ProbeWorkflowApproval)
            return ProbeRunner.RunWorkflowApprovalProbeAsync(cli).GetAwaiter().GetResult();

        if (cli.ProbeWorkflowCancel)
            return ProbeRunner.RunWorkflowCancelProbeAsync(cli).GetAwaiter().GetResult();

        if (cli.ProbeWorkflowPlan)
            return ProbeRunner.RunWorkflowPlanProbeAsync(cli).GetAwaiter().GetResult();

        if (cli.ProbeWorkflowPlanApproval)
            return ProbeRunner.RunWorkflowPlanApprovalProbeAsync(cli).GetAwaiter().GetResult();

        if (cli.ProbeWorkflowWrongDigest)
            return ProbeRunner.RunWorkflowWrongDigestProbeAsync(cli).GetAwaiter().GetResult();

        try
        {
            var lifetimeExitCode = BuildAvaloniaApp().StartWithClassicDesktopLifetime(args);
            return SmokeExitCode != 0 ? SmokeExitCode : lifetimeExitCode;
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
