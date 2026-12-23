using System;
using System.Collections.Generic;

namespace KitX.Dashboard.Node;

/// <summary>
/// Desktop-side configuration for the stdio Node client (m0-runtime receipt 2026-12-17):
/// kitx-node is started directly, without required arguments; KITX_NODE_PATH points at it.
/// </summary>
public sealed record NodeClientOptions(
    string ExecutablePath,
    IReadOnlyList<string>? Arguments = null,
    string? WorkingDirectory = null
)
{
    /// <summary>Environment variable that points at the kitx-node executable.</summary>
    public const string ExecutablePathVariable = "KITX_NODE_PATH";

    public static NodeClientOptions? FromEnvironment()
    {
        var path = Environment.GetEnvironmentVariable(ExecutablePathVariable);
        return string.IsNullOrWhiteSpace(path) ? null : new NodeClientOptions(path.Trim());
    }
}
