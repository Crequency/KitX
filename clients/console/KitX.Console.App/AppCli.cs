using KitX.Console.Node;

namespace KitX.Console.App;

/// <summary>Command line of the Console startup page. No machine-specific path is compiled in.</summary>
public sealed record AppCli
{
    public static AppCli Default { get; } = new();

    public static AppCli? Current { get; set; }

    /// <summary>Explicit --node value (may be relative to the current directory).</summary>
    public string? NodePath { get; init; }

    /// <summary>Set only by the explicit --dev-test-identity flag; null means the default u-local identity.</summary>
    public string? DevTestIdentityLabel { get; init; }

    /// <summary>Headless startup flow (no window) for automated smoke.</summary>
    public bool Probe { get; init; }

    /// <summary>Close the window after this many milliseconds (short UI smoke only).</summary>
    public int? AutoCloseMs { get; init; }

    /// <summary>After a successful connect, invoke kitx.system.info@1 once (UI smoke convenience).</summary>
    public bool AutoInvoke { get; init; }

    /// <summary>Short UI smoke: after connect, visit grants / approvals / agentrun / audit / invocations pages via the UI path.</summary>
    public bool AutoPages { get; init; }

    public bool ShowHelp { get; init; }

    public bool UsesDevTestIdentity => !string.IsNullOrWhiteSpace(DevTestIdentityLabel);

    /// <summary>--node wins over KITX_NODE_PATH; relative values resolve against the process working directory.</summary>
    public string? ResolveNodePath()
    {
        var raw = NodePath;
        if (string.IsNullOrWhiteSpace(raw))
            raw = Environment.GetEnvironmentVariable("KITX_NODE_PATH");
        if (string.IsNullOrWhiteSpace(raw))
            return null;

        try
        {
            return Path.GetFullPath(raw.Trim());
        }
        catch
        {
            return raw.Trim();
        }
    }

    public NodeIpcOptions CreateNodeOptions(string executablePath) =>
        UsesDevTestIdentity
            ? NodeIpcOptions.ForKitxNodeWithIsolatedTestIdentity(executablePath, DevTestIdentityLabel!)
            : NodeIpcOptions.ForKitxNode(executablePath);

    public static AppCli Parse(string[] args)
    {
        string? nodePath = null;
        string? devLabel = null;
        var probe = false;
        int? autoCloseMs = null;
        var autoInvoke = false;
        var autoPages = false;
        var help = false;

        for (var index = 0; index < args.Length; index++)
        {
            switch (args[index])
            {
                case "--node":
                    nodePath = NextValue(args, ref index, "--node");
                    break;
                case "--dev-test-identity":
                    devLabel = NextValue(args, ref index, "--dev-test-identity");
                    break;
                case "--probe":
                    probe = true;
                    break;
                case "--auto-invoke":
                    autoInvoke = true;
                    break;
                case "--auto-pages":
                    autoPages = true;
                    break;
                case "--auto-close-ms":
                    var value = NextValue(args, ref index, "--auto-close-ms");
                    if (!int.TryParse(value, out var milliseconds) || milliseconds < 100)
                        throw new ArgumentException("--auto-close-ms must be an integer >= 100.");
                    autoCloseMs = milliseconds;
                    break;
                case "--help":
                case "-h":
                    help = true;
                    break;
                default:
                    throw new ArgumentException("Unknown argument: " + args[index]);
            }
        }

        return new AppCli
        {
            NodePath = nodePath,
            DevTestIdentityLabel = devLabel,
            Probe = probe,
            AutoCloseMs = autoCloseMs,
            AutoInvoke = autoInvoke,
            AutoPages = autoPages,
            ShowHelp = help,
        };
    }

    private static string NextValue(string[] args, ref int index, string flag)
    {
        if (index + 1 >= args.Length)
            throw new ArgumentException(flag + " needs a value.");
        index++;
        return args[index];
    }

    public static string UsageText =>
        """
        KitX Console - startup page (Avalonia + relaunch Node protocol 1 stdio)

        Usage:
          KitX.Console.App [--node <path-to-kitx-node(.exe)>] [options]

        Node path:
          --node <path>             explicitly choose kitx-node (.exe). Relative paths resolve
                                    against the current directory. Without --node the app reads
                                    KITX_NODE_PATH. If neither is set, type the path in the page.

        Options:
          --dev-test-identity <label>
                                    DEV/TEST ONLY: start the child with --identity <label>.
                                    The Node gives an isolated test identity plus a wildcard
                                    test Grant (isolatedTestIdentity=true) and the page shows a
                                    permanent DEV/TEST banner. Not a production identity.
          --probe                   Run the same startup flow headless (no window), print the
                                    ready / capabilities / system.info result, then exit.
          --help                    Show this help.

        TEST / SMOKE-ONLY flags (automation convenience, not needed for normal use):
          --auto-close-ms <ms>      Short UI smoke: close the window after <ms> milliseconds.
          --auto-invoke             Short UI smoke: after connect, invoke kitx.system.info@1 once.
          --auto-pages              Short UI smoke: after connect, visit the grants / approvals /
                                    agentrun / audit / invocations pages (same handlers as the
                                    nav buttons) and print their totals. Combine with --auto-close-ms.
          --probe                   Headless flow; with --dev-test-identity it also revokes the
                                    isolated test grant of the throwaway Node it spawned. Also
                                    checks approvals.list and a finish-only run.start/status/cancel.
        These flags stay available (no gate); they are documented as test/smoke only.

        Default identity is the plain u-local principal (grants:0): every invoke is expected to
        be refused with permission.denied. That is the Node's secure default, not a UI error.
        """;
}