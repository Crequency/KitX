namespace KitX.Dashboard.Core;

/// <summary>Command line for the Dashboard. Default identity is always u-local; discovery stays off.
/// Explicit --listen/--discover/identity flags are forwarded verbatim to Node's existing CLI flags.</summary>
public sealed record DashboardCli
{
    public static DashboardCli Default { get; } = new();
    public static DashboardCli Current { get; set; } = Default;

    public string? NodePath { get; init; }
    public string? DevTestIdentity { get; init; }
    /// <summary>Optional explicit account state JSON file, forwarded verbatim to Node as --account-state.</summary>
    public string? AccountStatePath { get; init; }

    // Optional discovery/listen pass-through. Every value is null/false by default so Node starts
    // exactly as before (no UDP bind, no discovery thread; discovery.list returns unavailable).
    public string? Listen { get; init; }
    public bool Discover { get; init; }
    public string? DiscoverBind { get; init; }
    public IReadOnlyList<string> DiscoverPeers { get; init; } = Array.Empty<string>();
    public string? DiscoverGroup { get; init; }
    public long? DiscoverIntervalMs { get; init; }
    public long? DiscoverTtlMs { get; init; }
    public string? IdentityFile { get; init; }
    public string? RevocationsUrl { get; init; }
    public string? RevocationsToken { get; init; }
    public string? TlsCa { get; init; }
    public bool TlsWebpkiRoots { get; init; }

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
        // IsNullOrWhiteSpace only for validation; a non-blank path is returned verbatim.
        return string.IsNullOrWhiteSpace(raw) ? null : raw;
    }

    /// <summary>The explicit Node discovery/listen options; empty means Node's defaults (discovery off).</summary>
    /// <remarks>
    /// Every value is forwarded verbatim (the parser and options never Trim or rewrite token/path
    /// values). --revocations-token is visible in this process argv and the child Node argv; the
    /// help and README warn against using it on sensitive hosts. Node's own flag contract is unchanged.
    /// </remarks>
    public DashboardDiscoveryOptions BuildDiscoveryOptions() => new()
    {
        Listen = Listen,
        Discover = Discover,
        DiscoverBind = DiscoverBind,
        DiscoverPeers = DiscoverPeers,
        DiscoverGroup = DiscoverGroup,
        DiscoverIntervalMs = DiscoverIntervalMs,
        DiscoverTtlMs = DiscoverTtlMs,
        IdentityFile = IdentityFile,
        RevocationsUrl = RevocationsUrl,
        RevocationsToken = RevocationsToken,
        TlsCa = TlsCa,
        TlsWebpkiRoots = TlsWebpkiRoots,
    };

    public static DashboardCli Parse(string[] args)
    {
        string? nodePath = null;
        string? devLabel = null;
        string? accountStatePath = null;
        string? listen = null;
        var discover = false;
        string? discoverBind = null;
        var discoverPeers = new List<string>();
        string? discoverGroup = null;
        long? discoverIntervalMs = null;
        long? discoverTtlMs = null;
        string? identityFile = null;
        string? revocationsUrl = null;
        string? revocationsToken = null;
        string? tlsCa = null;
        var tlsWebpkiRoots = false;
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
                case "--listen":
                    listen = NextValue(args, ref index, "--listen");
                    break;
                case "--discover":
                    discover = true;
                    break;
                case "--discover-bind":
                    discoverBind = NextValue(args, ref index, "--discover-bind");
                    break;
                case "--discover-peer":
                    discoverPeers.Add(NextValue(args, ref index, "--discover-peer"));
                    break;
                case "--discover-group":
                    discoverGroup = NextValue(args, ref index, "--discover-group");
                    break;
                case "--discover-interval-ms":
                    discoverIntervalMs = ParsePositiveLong(NextValue(args, ref index, "--discover-interval-ms"), "--discover-interval-ms");
                    break;
                case "--discover-ttl-ms":
                    discoverTtlMs = ParsePositiveLong(NextValue(args, ref index, "--discover-ttl-ms"), "--discover-ttl-ms");
                    break;
                case "--identity-file":
                    identityFile = NextValue(args, ref index, "--identity-file");
                    break;
                case "--revocations-url":
                    revocationsUrl = NextValue(args, ref index, "--revocations-url");
                    break;
                case "--revocations-token":
                    revocationsToken = NextValue(args, ref index, "--revocations-token");
                    break;
                case "--tls-ca":
                    tlsCa = NextValue(args, ref index, "--tls-ca");
                    break;
                case "--tls-webpki-roots":
                    tlsWebpkiRoots = true;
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

        // Same prerequisite as Node's existing run_node: discovery needs a listener to announce.
        if (discover && string.IsNullOrWhiteSpace(listen))
            throw new ArgumentException("--discover requires --listen <addr> (Node's existing --discover rule).");

        return new DashboardCli
        {
            NodePath = nodePath,
            DevTestIdentity = devLabel,
            AccountStatePath = accountStatePath,
            Listen = listen,
            Discover = discover,
            DiscoverBind = discoverBind,
            DiscoverPeers = discoverPeers,
            DiscoverGroup = discoverGroup,
            DiscoverIntervalMs = discoverIntervalMs,
            DiscoverTtlMs = discoverTtlMs,
            IdentityFile = identityFile,
            RevocationsUrl = revocationsUrl,
            RevocationsToken = revocationsToken,
            TlsCa = tlsCa,
            TlsWebpkiRoots = tlsWebpkiRoots,
            ShowHelp = help,
            ShowVersion = version,
            AutoCloseMs = autoCloseMs,
            AutoInvokeInfo = autoInvokeInfo,
            AutoToolboxInfo = autoToolboxInfo,
        };
    }

    private static long ParsePositiveLong(string raw, string flag)
    {
        if (!long.TryParse(raw, out var value) || value <= 0)
            throw new ArgumentException(flag + " requires a positive integer.");
        return value;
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
        "" + Environment.NewLine +
        "Discovery (all optional and off by default; forwarded verbatim to the existing Node flags):" + Environment.NewLine +
        "  --listen <addr>              Forward --listen <addr> so Node starts its KSH-1 listener." + Environment.NewLine +
        "  --discover                   Forward --discover (requires --listen; starts UDP announce/discovery)." + Environment.NewLine +
        "  --discover-bind <addr>       Forward --discover-bind <addr> (UDP bind address)." + Environment.NewLine +
        "  --discover-peer <addr>       Forward --discover-peer <addr> (repeatable bootstrap peer)." + Environment.NewLine +
        "  --discover-group <ip:port>   Forward --discover-group <ip:port>." + Environment.NewLine +
        "  --discover-interval-ms <ms>  Forward --discover-interval-ms <ms> (positive integer)." + Environment.NewLine +
        "  --discover-ttl-ms <ms>       Forward --discover-ttl-ms <ms> (positive integer)." + Environment.NewLine +
        "  --identity-file <path>       Forward --identity-file <path> (Node requires --revocations-url with it)." + Environment.NewLine +
        "  --revocations-url <url>      Forward --revocations-url <url>." + Environment.NewLine +
        "  --revocations-token <token>  Forward --revocations-token <token>." + Environment.NewLine +
        "                               WARNING: the token appears in this process command line and in the" + Environment.NewLine +
        "                               child Node command line (visible to same-machine process viewers and" + Environment.NewLine +
        "                               crash dumps). Do not pass secrets here in sensitive environments; prefer" + Environment.NewLine +
        "                               omitting the flag (public revocation endpoints normally need none) or" + Environment.NewLine +
        "                               configuring Node directly instead of the Dashboard pass-through." + Environment.NewLine +
        "  --tls-ca <pem>               Forward --tls-ca <pem>." + Environment.NewLine +
        "  --tls-webpki-roots           Forward --tls-webpki-roots." + Environment.NewLine +
        "" + Environment.NewLine +
        "  --auto-close-ms <ms>         LOCAL UI VERIFICATION ONLY: close the window after N ms." + Environment.NewLine +
        "  --auto-invoke-info           LOCAL UI VERIFICATION ONLY: after auto-connect, call kitx.system.info@1 once." + Environment.NewLine +
        "  --auto-toolbox-info          LOCAL UI VERIFICATION ONLY: select kitx.system.info in Toolbox and invoke its prefilled JSON." + Environment.NewLine +
        "  --help, -h                   Show this help." + Environment.NewLine +
        "  --version                    Show version." + Environment.NewLine +
        "" + Environment.NewLine +
        "The dashboard reads only local Node status/capabilities/grants/invocations/audit summaries, devices.list and discovery.list." + Environment.NewLine +
        "Discovery stays off unless you pass the existing Node flags above yourself; no legacy code is referenced.";
}
