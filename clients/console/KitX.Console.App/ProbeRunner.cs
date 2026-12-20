using KitX.Console.Node;

namespace KitX.Console.App;

/// <summary>
/// --probe: the same ConsoleStartupSession the window uses, printed headless (no Avalonia window).
/// Covers the startup slice plus the Console local API: grants.list / audit.list /
/// invocations.list, and (with an explicit --dev-test-identity) grants.revoke on the throwaway
/// isolated test grant. No grant is created here.
/// </summary>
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

        // --- Console local API (protocol 1 additive) before the invoke ------------------------------
        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is { } grantsBefore)
        {
            System.Console.WriteLine("[probe] grants.list total=" + grantsBefore.Total + " count=" + grantsBefore.Grants.Count
                + " nowUnixMs=" + grantsBefore.NowUnixMs);
            foreach (var grant in grantsBefore.Grants)
            {
                System.Console.WriteLine("  grant grantId=" + grant.GrantId
                    + " revokedAt=" + (grant.RevokedAtUnixMs?.ToString() ?? "null")
                    + " subject=" + (grant.Subject?.Kind ?? "?") + "/" + (grant.Subject?.Id ?? "?")
                    + " capabilities=[" + string.Join(",", grant.Capabilities) + "]"
                    + " resources=" + grant.Resources.Count
                    + " usage.callsUsed=" + grant.Usage.CallsUsed
                    + " remaining.calls=" + (grant.Remaining.Calls?.ToString() ?? "null"));
            }
        }
        else
        {
            System.Console.WriteLine("[probe] grants.list error: " + (session.GrantsErrorText ?? "unknown"));
        }

        await session.RefreshAuditAsync(5, 0, timeout.Token);
        if (session.Audit is { } auditBefore)
            System.Console.WriteLine("[probe] audit.list before invoke: total=" + auditBefore.Total
                + " shown=" + auditBefore.Records.Count + " newestFirst=" + auditBefore.NewestFirst);
        else
            System.Console.WriteLine("[probe] audit.list error: " + (session.AuditErrorText ?? "unknown"));

        await session.RefreshInvocationsAsync(new NodeInvocationListQuery(Limit: 5), timeout.Token);
        if (session.Invocations is { } invocationsBefore)
            System.Console.WriteLine("[probe] invocations.list before invoke: total=" + invocationsBefore.Total
                + " shown=" + invocationsBefore.Invocations.Count + " available=" + invocationsBefore.Available
                + " source=" + (invocationsBefore.Source ?? "-") + " maxRetained=" + invocationsBefore.MaxRetained);
        else
            System.Console.WriteLine("[probe] invocations.list error: " + (session.InvocationsErrorText ?? "unknown"));

        // --- existing startup slice: invoke kitx.system.info@1 ---------------------------------------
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

        // --- the same Console local API after the invoke --------------------------------------------
        await session.RefreshInvocationsAsync(new NodeInvocationListQuery(Limit: 5), timeout.Token);
        if (session.Invocations is { } invocationsAfter)
        {
            System.Console.WriteLine("[probe] invocations.list after invoke: total=" + invocationsAfter.Total
                + " shown=" + invocationsAfter.Invocations.Count + " hasMore=" + invocationsAfter.HasMore);
            foreach (var item in invocationsAfter.Invocations)
            {
                System.Console.WriteLine("  invocation invocationId=" + item.InvocationId
                    + " status=" + item.Status + " capability=" + item.Capability + "@" + item.Major
                    + " traceId=" + (item.TraceId ?? "-") + " principal=" + ConsoleText.Principal(item.Principal));
            }
        }
        else
        {
            System.Console.WriteLine("[probe] invocations.list error: " + (session.InvocationsErrorText ?? "unknown"));
        }

        await session.RefreshAuditAsync(5, 0, timeout.Token);
        if (session.Audit is { } auditAfter)
        {
            System.Console.WriteLine("[probe] audit.list after invoke: total=" + auditAfter.Total
                + " shown=" + auditAfter.Records.Count + " hasMore=" + auditAfter.HasMore);
            foreach (var record in auditAfter.Records)
            {
                System.Console.WriteLine("  audit decision=" + record.Decision
                    + " capability=" + record.Capability + "@" + record.Major
                    + " principal=" + record.Principal.Kind + "/" + record.Principal.Id
                    + " errorCode=" + (record.ErrorCode ?? "-") + " grantId=" + (record.GrantId ?? "-")
                    + " inputDigest=" + (record.InputDigest is null ? "null" : "present")
                    + " traceId=" + (record.TraceId ?? "-"));
            }
        }
        else
        {
            System.Console.WriteLine("[probe] audit.list error: " + (session.AuditErrorText ?? "unknown"));
        }

        // --- grants.revoke: only ever against a throwaway Node's own isolated test grant -------------
        var revocable = session.Grants?.Grants.FirstOrDefault(grant => grant.RevokedAtUnixMs is null);
        if (revocable is not null)
        {
            try
            {
                var revoked = await session.RevokeGrantAsync(revocable.GrantId, timeout.Token);
                System.Console.WriteLine("[probe] grants.revoke grantId=" + revoked.GrantId + " revoked=" + revoked.Revoked
                    + " alreadyRevoked=" + revoked.AlreadyRevoked + " revokedAt=" + revoked.RevokedAtUnixMs);

                await session.RefreshGrantsAsync(timeout.Token);
                var after = session.Grants?.Grants.FirstOrDefault(grant => grant.GrantId == revoked.GrantId);
                System.Console.WriteLine("[probe] grants.list after revoke: revokedAt="
                    + (after?.RevokedAtUnixMs?.ToString() ?? "null") + " total=" + (session.Grants?.Total.ToString() ?? "?"));

                // The grant was revoked, so a second invoke must now be refused.
                var deniedAfterRevoke = await session.InvokeSystemInfoAsync(timeout.Token);
                if (deniedAfterRevoke is not null)
                    System.Console.WriteLine("[probe] invoke after revoke status=" + deniedAfterRevoke.Status
                        + " error.code=" + (deniedAfterRevoke.Error?.Code ?? "-"));
            }
            catch (Exception exception)
            {
                System.Console.WriteLine("[probe] grants.revoke error: " + ConsoleStartupSession.DescribeError(exception));
                await session.DisconnectAsync(timeout.Token);
                return 1;
            }
        }
        else
        {
            // Default u-local has no grant: the write path's error shape is still worth verifying.
            try
            {
                await session.RevokeGrantAsync("probe-missing-grant", timeout.Token);
                System.Console.WriteLine("[probe] grants.revoke missing grant unexpectedly succeeded");
            }
            catch (NodeIpcException exception)
            {
                System.Console.WriteLine("[probe] grants.revoke missing grant error: code=" + exception.Code
                    + " details=" + (exception.Error?.Details?.GetRawText() ?? "null"));
            }
        }

        var allListsLoaded = session.Grants is not null && session.Audit is not null && session.Invocations is not null;
        System.Console.WriteLine("[probe] console-api lists loaded=" + (allListsLoaded ? "true" : "false"));

        await session.DisconnectAsync(timeout.Token);
        return allListsLoaded ? 0 : 1;
    }
}
