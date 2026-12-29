namespace KitX.Dashboard.App;

/// <summary>Command line for the first Dashboard slice. Default identity is always u-local.</summary>
public sealed record DashboardCli
{
    public static DashboardCli Default { get; } = new();
    public static DashboardCli Current { get; set; } = Default;

    public string? NodePath { get; init; }
    public string? DevTestIdentity { get; init; }
    /// <summary>Optional explicit account state JSON file, forwarded verbatim to Node as --account-state.</summary>
    public string? AccountStatePath { get; init; }
    public bool ShowHelp { get; init; }
    public bool ShowVersion { get; init; }
    public int AutoCloseMs { get; init; }
    public bool AutoInvokeInfo { get; init; }
    public bool AutoToolboxInfo { get; init; }

    public string? ResolveNodePath()
    {
        var raw = string.IsNullOrWhiteSpace(NodePath)
            ? Environment.GetEnvironmentVariable("KITX_NODE_PATH")
            : NodePath;
        return string.IsNullOrWhiteSpace(raw) ? null : raw.Trim();
    }

    public static DashboardCli Parse(string[] args)
    {
        string? nodePath = null;
        string? devLabel = null;
        string? accountStatePath = null;
        var help = false;
        var version = false;
        var autoCloseMs = 0;
        var autoInvokeInfo = false;
        var autoToolboxInfo = false;

        for (var index = 0; index < args.Length; index++)
        {
            switch (args[index])
            {
                case "--help":
                case "-h":
                    help = true;
                    break;
                case "--version":
                    version = true;
                    break;
                case "--node":
                    nodePath = NextValue(args, ref index, "--node");
                    break;
                case "--dev-test-identity":
                    devLabel = NextValue(args, ref index, "--dev-test-identity");
                    break;
                case "--account-state":
                    accountStatePath = NextValue(args, ref index, "--account-state");
                    break;
                case "--auto-close-ms":
                    var rawMs = NextValue(args, ref index, "--auto-close-ms");
                    if (!int.TryParse(rawMs, out autoCloseMs) || autoCloseMs < 1 || autoCloseMs > 600000)
                        throw new ArgumentException("--auto-close-ms requires an integer between 1 and 600000.");
                    break;
                case "--auto-invoke-info":
                    autoInvokeInfo = true;
                    break;
                case "--auto-toolbox-info":
                    autoToolboxInfo = true;
                    break;
                default:
                    throw new ArgumentException("Unknown argument: " + args[index]);
            }
        }

        if (devLabel is not null && string.IsNullOrWhiteSpace(devLabel))
            throw new ArgumentException("--dev-test-identity requires a non-empty label (dev/test only).");

        if (accountStatePath is not null && string.IsNullOrWhiteSpace(accountStatePath))
            throw new ArgumentException("--account-state requires a non-empty file path.");

        return new DashboardCli
        {
            NodePath = nodePath,
            DevTestIdentity = devLabel,
            AccountStatePath = accountStatePath,
            ShowHelp = help,
            ShowVersion = version,
            AutoCloseMs = autoCloseMs,
            AutoInvokeInfo = autoInvokeInfo,
            AutoToolboxInfo = autoToolboxInfo,
        };
    }

    private static string NextValue(string[] args, ref int index, string flag)
    {
        if (index + 1 >= args.Length || args[index + 1].StartsWith("--", StringComparison.Ordinal))
            throw new ArgumentException(flag + " requires a value.");
        return args[++index];
    }

    public static string UsageText =>
        "KitX Dashboard - first product-layer desktop slice (0.1.0-preview)" + Environment.NewLine +
        "" + Environment.NewLine +
        "Usage:" + Environment.NewLine +
        "  KitX.Dashboard.App [options]" + Environment.NewLine +
        "" + Environment.NewLine +
        "Options:" + Environment.NewLine +
        "  --node <path>                kitx-node(.exe) path; otherwise KITX_NODE_PATH, otherwise fill it in Settings." + Environment.NewLine +
        "  --dev-test-identity <label>  DEV/TEST ONLY: start Node with isolated test identity (wildcard test Grant)." + Environment.NewLine +
        "                               Omit for the default u-local identity (grants=0)." + Environment.NewLine +
        "  --account-state <file>       Optional: forward explicitly to Node as --account-state <file> so" + Environment.NewLine +
        "                               devices.list reads a confirmed AccountReplica snapshot. Not set by" + Environment.NewLine +
        "                               default; KITX_ACCOUNT_STATE is never read automatically." + Environment.NewLine +
        "  --auto-close-ms <ms>         LOCAL UI VERIFICATION ONLY: close the window after N ms." + Environment.NewLine +
        "  --auto-invoke-info           LOCAL UI VERIFICATION ONLY: after auto-connect, call kitx.system.info@1 once." + Environment.NewLine +
        "  --auto-toolbox-info          LOCAL UI VERIFICATION ONLY: select kitx.system.info in Toolbox and invoke its prefilled JSON." + Environment.NewLine +
        "  --help, -h                   Show this help." + Environment.NewLine +
        "  --version                    Show version." + Environment.NewLine +
        "" + Environment.NewLine +
        "The dashboard reads only local Node status/capabilities/grants/invocations/audit summaries and devices.list." + Environment.NewLine +
        "No legacy clients/desktop code or legacy workflow engines are referenced.";
}
