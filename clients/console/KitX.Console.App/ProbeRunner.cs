using System.Text.Json;
using KitX.Console.Node;

namespace KitX.Console.App;

/// <summary>--probe: the same ConsoleStartupSession the window uses, printed headless (no Avalonia window).</summary>
internal static class ProbeRunner
{
    public static async Task<int> RunAsync(AppCli cli)
    {
        var nodePath = cli.ResolveNodePath();
        if (string.IsNullOrWhiteSpace(nodePath))
        {
            System.Console.Error.WriteLine("[probe] no node path: pass --node <path> or set KITX_NODE_PATH.");
            return 2;
        }

        System.Console.WriteLine("[probe] node=" + nodePath);
        System.Console.WriteLine("[probe] identity=" + (cli.UsesDevTestIdentity
            ? "DEV/TEST isolated test identity via --identity " + cli.DevTestIdentityLabel
            : "default u-local (no --identity, grants:0 expected)"));

        await using var session = new ConsoleStartupSession();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));

        var connected = await session.ConnectAsync(cli.CreateNodeOptions(nodePath), timeout.Token);
        if (!connected)
        {
            System.Console.Error.WriteLine("[probe] connect failed: " + (session.LastErrorText ?? "unknown"));
            return 1;
        }

        var ready = session.ReadyInfo ?? throw new InvalidOperationException("ready info missing after connect");
        System.Console.WriteLine(
            "[probe] ready protocol=" + ready.Protocol + " standardVersion=" + ready.StandardVersion
            + " nodeVersion=" + ready.NodeVersion + " instanceId=" + ready.InstanceId
            + " capabilities=" + ready.CapabilityCount + " principal=" + (ready.Principal?.Kind ?? "?")
            + "/" + (ready.Principal?.Id ?? "?") + " grants=" + (ready.GrantCount?.ToString() ?? "?")
            + " isolatedTestIdentity=" + ready.IsolatedTestIdentity
        );

        if (session.Ping is { } ping)
            System.Console.WriteLine("[probe] ping pong=" + ping.Pong + " state=" + ping.State);

        var capabilities = session.Capabilities;
        if (capabilities is not null)
        {
            var available = capabilities.Capabilities.Count(c => c.Available);
            System.Console.WriteLine(
                "[probe] capabilities count=" + capabilities.Capabilities.Count + " available=" + available
            );
            foreach (var item in capabilities.Capabilities)
                System.Console.WriteLine("  " + item.Id + " available=" + item.Available
                    + (item.UnavailableReason is null ? "" : " reason=" + item.UnavailableReason));
        }

        var result = await session.InvokeSystemInfoAsync(timeout.Token);
        if (result is null)
        {
            System.Console.WriteLine("[probe] invoke exception: " + (session.LastErrorText ?? "unknown"));
            await session.DisconnectAsync(timeout.Token);
            return 1;
        }

        System.Console.WriteLine(
            "[probe] invoke status=" + result.Status + " invocationId=" + result.InvocationId
            + " error.code=" + (result.Error?.Code ?? "-")
        );
        if (result.Output is { } output)
            System.Console.WriteLine("[probe] output=" + output.GetRawText());
        if (result.Error is { } error)
            System.Console.WriteLine("[probe] error=" + error.Code + " layer=" + error.Layer + " message=" + error.Message
                + " details=" + (error.Details?.GetRawText() ?? "null"));

        await session.DisconnectAsync(timeout.Token);
        return 0;
    }
}
