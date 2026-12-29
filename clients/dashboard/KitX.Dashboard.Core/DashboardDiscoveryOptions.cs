namespace KitX.Dashboard.Core;

/// <summary>
/// Explicit, opt-in Node CLI options the Dashboard forwards to the existing
/// `kitx node --listen ... --discover ...` flags (no new Node semantics). Everything is null/false
/// by default: discovery stays off and Node behaves exactly like the plain `--stdio` start.
/// </summary>
public sealed record DashboardDiscoveryOptions
{
    /// <summary>Forwarded verbatim as `--listen &lt;addr&gt;` (required by Node for discovery).</summary>
    public string? Listen { get; init; }
    /// <summary>Adds `--discover`. Default false; Node still requires --listen when set.</summary>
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

    public bool IsEmpty => Listen is null && !Discover && DiscoverBind is null
        && DiscoverPeers.Count == 0 && DiscoverGroup is null && DiscoverIntervalMs is null
        && DiscoverTtlMs is null && IdentityFile is null && RevocationsUrl is null
        && RevocationsToken is null && TlsCa is null && !TlsWebpkiRoots;

    /// <summary>
    /// Node arguments for the existing CLI flags, in the same spelling Node accepts. Returned as a
    /// list (never a shell string), so each value is passed to the child process as one argv item.
    /// </summary>
    public IReadOnlyList<string> BuildNodeArguments()
    {
        var args = new List<string>();
        AddValue(args, "--listen", Listen);
        AddValue(args, "--identity-file", IdentityFile);
        AddValue(args, "--revocations-url", RevocationsUrl);
        AddValue(args, "--revocations-token", RevocationsToken);
        AddValue(args, "--tls-ca", TlsCa);
        if (TlsWebpkiRoots)
            args.Add("--tls-webpki-roots");
        if (Discover)
            args.Add("--discover");
        AddValue(args, "--discover-bind", DiscoverBind);
        foreach (var peer in DiscoverPeers)
            AddValue(args, "--discover-peer", peer);
        AddValue(args, "--discover-group", DiscoverGroup);
        if (DiscoverIntervalMs is { } interval)
        {
            args.Add("--discover-interval-ms");
            args.Add(interval.ToString(System.Globalization.CultureInfo.InvariantCulture));
        }
        if (DiscoverTtlMs is { } ttl)
        {
            args.Add("--discover-ttl-ms");
            args.Add(ttl.ToString(System.Globalization.CultureInfo.InvariantCulture));
        }
        return args;
    }

    private static void AddValue(List<string> args, string flag, string? value)
    {
        if (string.IsNullOrWhiteSpace(value))
            return;
        args.Add(flag);
        args.Add(value.Trim());
    }
}
