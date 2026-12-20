namespace KitX.Console.Node;

/// <summary>Options for spawning a local Node over stdio (protocol 1).</summary>
public sealed record NodeIpcOptions
{
    public required string ExecutablePath { get; init; }

    public IReadOnlyList<string> Arguments { get; init; } = Array.Empty<string>();

    public string? WorkingDirectory { get; init; }

    public TimeSpan ShutdownGracePeriod { get; init; } = TimeSpan.FromSeconds(3);

    /// <summary>kitx-node --stdio [...extraArguments] (kitx-node accepts the same flags as the node subcommand).</summary>
    public static NodeIpcOptions ForKitxNode(string executablePath, IEnumerable<string>? extraArguments = null)
    {
        var arguments = new List<string> { "--stdio" };
        if (extraArguments is not null)
            arguments.AddRange(extraArguments);
        return new NodeIpcOptions { ExecutablePath = executablePath, Arguments = arguments };
    }

    /// <summary>
    /// M2 development/test only: kitx-node --stdio --identity &lt;label&gt; gets an isolated test
    /// identity (u-kitx-test-&lt;label&gt;) with a wildcard test Grant (ready.isolatedTestIdentity = true).
    /// This is NOT a production identity path.
    /// </summary>
    public static NodeIpcOptions ForKitxNodeWithIsolatedTestIdentity(string executablePath, string label = "console-ui") =>
        ForKitxNode(executablePath, new[] { "--identity", label });
}
