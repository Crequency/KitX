using System;
using System.Threading.Tasks;
using KitX.Dashboard.Node;

namespace KitX.Dashboard.Node.Smoke;

/// <summary>
/// Minimal, dependency-free M0 desktop-to-Node verification entry point.
/// It links only KitX Dashboard/Node/*.cs (no KitX.Core/Workflow/Standard, no Avalonia),
/// so it can be built and run while the legacy Dashboard project still has 9 unresolved
/// ProjectReferences.
///
/// Usage:
///   KitX.Dashboard.Node.Smoke --node &lt;path-to-kitx-node(.exe)&gt; [--case &lt;substring&gt;]
///   KitX.Dashboard.Node.Smoke --self-check [--case &lt;substring&gt;]
///   (or set KITX_NODE_PATH instead of --node)
/// Exit codes: 0 = all cases passed; 1 = at least one failed; 2 = usage error.
/// </summary>
internal static class Program
{
    private static async Task<int> Main(string[] args)
    {
        string? nodePath = null;
        string? filter = null;
        var selfCheck = false;

        for (var index = 0; index < args.Length; index++)
        {
            switch (args[index])
            {
                case "--node":
                    if (index + 1 >= args.Length)
                        return Usage("--node needs a value");
                    nodePath = args[++index];
                    break;
                case "--case":
                case "--filter":
                    if (index + 1 >= args.Length)
                        return Usage("--case needs a value");
                    filter = args[++index];
                    break;
                case "--self-check":
                    selfCheck = true;
                    break;
                case "--help":
                case "-h":
                    PrintUsage();
                    return 0;
                default:
                    return Usage("unknown argument: " + args[index]);
            }
        }

        try
        {
            if (selfCheck)
                return await SmokeRunner.RunSelfCheckAsync(filter);

            nodePath ??= Environment.GetEnvironmentVariable(NodeClientOptions.ExecutablePathVariable);

            if (string.IsNullOrWhiteSpace(nodePath))
                return Usage("no node path: pass --node <path> or set KITX_NODE_PATH");

            Console.WriteLine("[smoke] kitx-node: " + nodePath);

            return await SmokeRunner.RunAsync(new NodeClientOptions(nodePath), filter);
        }
        catch (Exception exception)
        {
            Console.Error.WriteLine("[smoke] fatal: " + exception);
            return 1;
        }
    }

    private static int Usage(string message)
    {
        Console.Error.WriteLine("[smoke] " + message);
        PrintUsage();
        return 2;
    }

    private static void PrintUsage()
    {
        Console.WriteLine("Usage:");
        Console.WriteLine("  KitX.Dashboard.Node.Smoke --node <path-to-kitx-node> [--case <substring>]");
        Console.WriteLine("  KitX.Dashboard.Node.Smoke --self-check [--case <substring>]");
        Console.WriteLine("  KITX_NODE_PATH=<path> KitX.Dashboard.Node.Smoke");
        Console.WriteLine("Exit codes: 0 = all passed, 1 = failed, 2 = usage / no node path.");
    }
}
