using System.Text.Json;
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

        var invokeOutcome = result.IsSuccess
            ? "succeeded"
            : result.Error?.Code == "permission.denied"
                ? "denied"
                : "error:" + (result.Error?.Code ?? result.Status);
        System.Console.WriteLine("[probe] invoke outcome=" + invokeOutcome
            + " identity=" + (cli.UsesDevTestIdentity ? "dev-test" : "default-u-local"));
        if (cli.ProbeExpect is { } expectedOutcome)
        {
            var expectationMatched = expectedOutcome == invokeOutcome;
            System.Console.WriteLine("[probe] probe-expect expected=" + expectedOutcome + " actual=" + invokeOutcome
                + " " + (expectationMatched ? "PASS" : "FAIL"));
            if (!expectationMatched)
            {
                await session.DisconnectAsync(timeout.Token);
                return 1;
            }
        }
        else
        {
            System.Console.WriteLine("[probe] probe-expect unset (no outcome assertion; exit 0 only means all probe checks ran)");
        }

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
        async Task<int> FailProbeAsync(string message)
        {
            System.Console.WriteLine("[probe][FAIL] " + message);
            await session.DisconnectAsync(timeout.Token);
            return 1;
        }

        var revokeAssertionState = "n/a (no grant to revoke)";
        var revocable = session.Grants?.Grants.FirstOrDefault(grant => grant.RevokedAtUnixMs is null);
        if (revocable is not null)
        {
            try
            {
                var revoked = await session.RevokeGrantAsync(revocable.GrantId, timeout.Token);
                System.Console.WriteLine("[probe] grants.revoke grantId=" + revoked.GrantId + " revoked=" + revoked.Revoked
                    + " alreadyRevoked=" + revoked.AlreadyRevoked + " revokedAt=" + revoked.RevokedAtUnixMs);
                if (!revoked.Revoked || revoked.AlreadyRevoked)
                    return await FailProbeAsync("first grants.revoke must return revoked=true, alreadyRevoked=false");

                await session.RefreshGrantsAsync(timeout.Token);
                var after = session.Grants?.Grants.FirstOrDefault(grant => grant.GrantId == revoked.GrantId);
                System.Console.WriteLine("[probe] grants.list after revoke: revokedAt="
                    + (after?.RevokedAtUnixMs?.ToString() ?? "null") + " total=" + (session.Grants?.Total.ToString() ?? "?"));
                if (after?.RevokedAtUnixMs != revoked.RevokedAtUnixMs)
                    return await FailProbeAsync("grants.list did not retain the revoke timestamp");

                // da8de74a: the first successful revoke also writes an operator audit row with decision=revoked.
                await session.RefreshAuditAsync(200, 0, timeout.Token);
                var revokedRecord = session.Audit?.Records.FirstOrDefault(record => record.Decision == "revoked");
                if (revokedRecord is null)
                    return await FailProbeAsync("no audit record with decision=revoked after grants.revoke");

                var revokedRow = AuditRow.From(revokedRecord);
                var labelHasChinese = revokedRow.DecisionText.Contains("Grant 已撤销", StringComparison.Ordinal);
                var labelHasEnglish = revokedRow.DecisionText.Contains("revoked", StringComparison.Ordinal);
                System.Console.WriteLine("[probe] audit revoked decision present: decision=" + revokedRecord.Decision
                    + " labelJson=" + JsonSerializer.Serialize(revokedRow.DecisionText)
                    + " labelHasChinese=" + (labelHasChinese ? "true" : "false")
                    + " labelHasEnglish=" + (labelHasEnglish ? "true" : "false")
                    + " grantId=" + (revokedRecord.GrantId ?? "-")
                    + " reason=" + (revokedRecord.Reason ?? "-"));
                if (!labelHasChinese || !labelHasEnglish)
                    return await FailProbeAsync("AuditRow.DecisionText must contain both Grant 已撤销 and revoked");
                if (revokedRecord.GrantId != revoked.GrantId)
                    return await FailProbeAsync("revoked audit record grantId mismatch");

                var revokedCountBeforeRepeat = session.Audit?.Records.Count(record => record.Decision == "revoked") ?? 0;
                System.Console.WriteLine("[probe] audit revoked rows after first revoke=" + revokedCountBeforeRepeat);
                if (revokedCountBeforeRepeat != 1)
                    return await FailProbeAsync("expected exactly one revoked audit record after the first revoke");

                // da8de74a: repeating grants.revoke is idempotent and must not append another revoked audit row.
                var repeat = await session.RevokeGrantAsync(revocable.GrantId, timeout.Token);
                System.Console.WriteLine("[probe] grants.revoke repeat grantId=" + repeat.GrantId + " revoked=" + repeat.Revoked
                    + " alreadyRevoked=" + repeat.AlreadyRevoked + " revokedAt=" + repeat.RevokedAtUnixMs);
                if (!repeat.Revoked || !repeat.AlreadyRevoked)
                    return await FailProbeAsync("second grants.revoke must return alreadyRevoked=true (and revoked=true)");
                if (repeat.RevokedAtUnixMs != revoked.RevokedAtUnixMs)
                    return await FailProbeAsync("second grants.revoke changed revokedAt");

                await session.RefreshAuditAsync(200, 0, timeout.Token);
                var revokedCountAfterRepeat = session.Audit?.Records.Count(record => record.Decision == "revoked") ?? 0;
                System.Console.WriteLine("[probe] audit revoked rows after repeat revoke=" + revokedCountAfterRepeat);
                if (revokedCountAfterRepeat != 1)
                    return await FailProbeAsync("idempotent repeat revoke must not add another revoked audit record");

                // The grant was revoked, so the next invoke must be refused with permission.revoked.
                var deniedAfterRevoke = await session.InvokeSystemInfoAsync(timeout.Token);
                System.Console.WriteLine("[probe] invoke after revoke status=" + (deniedAfterRevoke?.Status ?? "null")
                    + " error.code=" + (deniedAfterRevoke?.Error?.Code ?? "-"));
                if (deniedAfterRevoke is null || deniedAfterRevoke.IsSuccess
                    || deniedAfterRevoke.Error?.Code != "permission.revoked")
                    return await FailProbeAsync("invoke after revoke must fail with error.code=permission.revoked");

                revokeAssertionState = "PASS (revoked audit label + idempotent revoke + permission.revoked)";
                System.Console.WriteLine("[probe] revoke assertions: PASS");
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
                System.Console.WriteLine("[probe][FAIL] grants.revoke missing grant unexpectedly succeeded");
                await session.DisconnectAsync(timeout.Token);
                return 1;
            }
            catch (NodeIpcException exception)
            {
                System.Console.WriteLine("[probe] grants.revoke missing grant error: code=" + exception.Code
                    + " details=" + (exception.Error?.Details?.GetRawText() ?? "null"));
                if (exception.Code != "invalid_argument")
                {
                    System.Console.WriteLine("[probe][FAIL] missing grant revoke must use invalid_argument");
                    await session.DisconnectAsync(timeout.Token);
                    return 1;
                }
            }
        }

        // --- approvals.list + Agent run (finish-only) — real Node smoke -----------------------------
        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Limit: 20), timeout.Token);
        if (session.Approvals is { } approvals)
        {
            System.Console.WriteLine("[probe] approvals.list total=" + approvals.Total + " pending=" + approvals.Pending
                + " shown=" + approvals.Approvals.Count + " hasMore=" + approvals.HasMore
                + " retention=" + approvals.Retention.Terminal + "/" + approvals.Retention.MaxPending);
        }
        else
        {
            return await FailProbeAsync("approvals.list failed: " + (session.ApprovalsErrorText ?? "unknown"));
        }

        using var scriptDocument = JsonDocument.Parse(
            "[{\"kind\":\"finish\",\"summary\":\"console probe finish only\",\"result\":{\"ok\":true}}]");
        var runStarted = await session.StartAgentRunAsync(
            new NodeAgentRunStartRequest("console probe finish only", scriptDocument.RootElement.Clone()),
            timeout.Token);
        if (runStarted is null)
        {
            System.Console.WriteLine("[probe] run.start error: " + (session.AgentRunErrorText ?? "unknown"));
            return await FailProbeAsync("run.start finish-only was rejected");
        }
        System.Console.WriteLine("[probe] run.start runId=" + runStarted.RunId + " traceId=" + runStarted.TraceId
            + " status=" + runStarted.Status);

        NodeAgentRunStatus? terminalStatus = null;
        for (var attempt = 0; attempt < 80; attempt++)
        {
            await Task.Delay(100, timeout.Token);
            if (!await session.RefreshAgentRunStatusAsync(timeout.Token))
            {
                System.Console.WriteLine("[probe] run.status error: " + (session.AgentRunErrorText ?? "unknown"));
                return await FailProbeAsync("run.status failed");
            }
            var status = session.AgentRunStatus;
            if (status is null)
                continue;
            if (status.Status is "completed" or "failed" or "cancelled" or "blocked")
            {
                terminalStatus = status;
                break;
            }
        }
        if (terminalStatus is null)
            return await FailProbeAsync("run.status did not reach a terminal state within 8s");

        System.Console.WriteLine("[probe] run.status status=" + terminalStatus.Status
            + " exitCode=" + (terminalStatus.ExitCode?.ToString() ?? "-")
            + " pendingApprovals=" + terminalStatus.PendingApprovals
            + " cancelRequested=" + (terminalStatus.CancelRequested ? "true" : "false")
            + " error=" + (terminalStatus.Error ?? "-")
            + " startedAtMs=" + terminalStatus.StartedAtMs
            + " endedAtMs=" + (terminalStatus.EndedAtMs?.ToString() ?? "-"));
        if (terminalStatus.Status != "completed" || terminalStatus.ExitCode != 0 || terminalStatus.Error is not null)
            return await FailProbeAsync("run.start finish-only must reach completed/exitCode=0");
        if (terminalStatus.RunId != runStarted.RunId || terminalStatus.TraceId != runStarted.TraceId)
            return await FailProbeAsync("run.status ids do not match run.start");

        var cancelled = await session.CancelAgentRunAsync(timeout.Token);
        if (cancelled is null)
        {
            System.Console.WriteLine("[probe] run.cancel error: " + (session.AgentRunErrorText ?? "unknown"));
            return await FailProbeAsync("run.cancel failed");
        }
        System.Console.WriteLine("[probe] run.cancel cancelled=" + (cancelled.Cancelled ? "true" : "false")
            + " cancelRequested=" + (cancelled.CancelRequested ? "true" : "false")
            + " pendingApprovalsCancelled=" + cancelled.PendingApprovalsCancelled
            + " status=" + cancelled.Status
            + " note=" + JsonSerializer.Serialize(cancelled.Note));
        if (!cancelled.CancelRequested || cancelled.RunId != runStarted.RunId)
            return await FailProbeAsync("run.cancel response did not match the started run");
        if (cancelled.Cancelled)
            return await FailProbeAsync("completed run should not report cancelled=true");
        if (!cancelled.Note.Contains("no pending approval", StringComparison.Ordinal))
            return await FailProbeAsync("run.cancel note mismatch: " + cancelled.Note);

        await session.RefreshAgentRunStatusAsync(timeout.Token);
        var afterCancel = session.AgentRunStatus;
        if (afterCancel is null || !afterCancel.CancelRequested || afterCancel.Status != "completed")
            return await FailProbeAsync("run.status after cancel must keep completed + cancelRequested=true");
        System.Console.WriteLine("[probe] run.status after cancel: status=" + afterCancel.Status
            + " cancelRequested=" + (afterCancel.CancelRequested ? "true" : "false"));

        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Limit: 20), timeout.Token);
        System.Console.WriteLine("[probe] approvals.list after run: total=" + (session.Approvals?.Total.ToString() ?? "null")
            + " pending=" + (session.Approvals?.Pending.ToString() ?? "null"));
        System.Console.WriteLine("[probe] approvals/run assertions: PASS");

        var allListsLoaded = session.Grants is not null && session.Audit is not null && session.Invocations is not null
            && session.Approvals is not null;
        System.Console.WriteLine("[probe] console-api lists loaded=" + (allListsLoaded ? "true" : "false"));
        System.Console.WriteLine("[probe] revoke assertions: " + revokeAssertionState);
        System.Console.WriteLine("[probe] outcome summary: invoke=" + invokeOutcome
            + " probe-expect=" + (cli.ProbeExpect ?? "unset"));

        await session.DisconnectAsync(timeout.Token);
        return allListsLoaded ? 0 : 1;
    }

    // ------------------------------------------------------------------ --probe-approval (real default u-local approval flow)

    /// <summary>
    /// --probe-approval (requires KITX_CONSOLE_SMOKE=1): on a real Node, default u-local, start an agent
    /// run whose script calls kitx.system.info@1 after a search. With grants:0 the agent's Ask policy
    /// produces a REAL pending approval card before governance denies the tool. Assert the sanitized
    /// card has no input field, do not auto-approve, deny once, then verify denied + run terminal.
    /// A deny must not execute the tool: invocations.total and audit.total stay 0 even if the script's
    /// trailing finish makes run.status=completed/exitCode=0. ExitCode=0 is NOT tool success.
    /// </summary>
    public static async Task<int> RunApprovalProbeAsync(AppCli cli)
    {
        var nodePath = cli.ResolveNodePath();
        if (string.IsNullOrWhiteSpace(nodePath))
        {
            System.Console.Error.WriteLine("[probe-approval] no node path: pass --node <path> or set KITX_NODE_PATH.");
            return 2;
        }

        System.Console.WriteLine("[probe-approval] node=" + nodePath);
        System.Console.WriteLine("[probe-approval] identity=" + (cli.UsesDevTestIdentity
            ? "DEV/TEST isolated test identity via --identity " + cli.DevTestIdentityLabel
            : "default u-local (no --identity, grants:0)"));

        await using var session = new ConsoleStartupSession();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(40));

        if (!await session.ConnectAsync(cli.CreateNodeOptions(nodePath), timeout.Token))
        {
            System.Console.Error.WriteLine("[probe-approval] connect failed: " + (session.LastErrorText ?? "unknown"));
            return 1;
        }

        var ready = session.ReadyInfo;
        System.Console.WriteLine("[probe-approval] ready principal=" + (ready?.Principal?.Kind ?? "?") + "/" + (ready?.Principal?.Id ?? "?")
            + " grants=" + (ready?.GrantCount?.ToString() ?? "?")
            + " isolatedTestIdentity=" + (ready?.IsolatedTestIdentity ?? false));

        async Task<int> FailAsync(string message)
        {
            System.Console.WriteLine("[probe-approval][FAIL] " + message);
            await session.DisconnectAsync(timeout.Token);
            return 1;
        }

        // A fresh throwaway Node must start without any pending approval.
        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "pending", Limit: 20), timeout.Token);
        if (session.Approvals is null)
            return await FailAsync("approvals.list failed: " + (session.ApprovalsErrorText ?? "unknown"));
        System.Console.WriteLine("[probe-approval] approvals.list before run: total=" + session.Approvals.Total
            + " pending=" + session.Approvals.Pending + " error=" + (session.ApprovalsErrorText ?? "-"));
        if (session.Approvals.Pending != 0)
            return await FailAsync("expected no pending approval before starting the run");

        using var scriptDocument = JsonDocument.Parse(string.Join("\n", new[]
        {
            "[",
            "  {\"kind\":\"search_capabilities\",\"query\":\"system info\",\"reason\":\"console approval probe\"},",
            "  {\"kind\":\"call_tool\",\"capability\":\"kitx.system.info\",\"major\":1,\"input\":{\"includeProcess\":true},\"reason\":\"console approval probe call\"},",
            "  {\"kind\":\"finish\",\"summary\":\"console approval probe denied path\",\"result\":{\"ok\":true}}",
            "]",
        }));
        var started = await session.StartAgentRunAsync(
            new NodeAgentRunStartRequest("console approval probe (search -> system.info -> finish)", scriptDocument.RootElement.Clone()),
            timeout.Token);
        if (started is null)
            return await FailAsync("run.start failed: " + (session.AgentRunErrorText ?? "unknown"));
        System.Console.WriteLine("[probe-approval] run.start runId=" + started.RunId + " traceId=" + started.TraceId
            + " status=" + started.Status);

        NodeAgentRunStatus? pendingStatus = null;
        for (var attempt = 0; attempt < 100; attempt++)
        {
            await Task.Delay(100, timeout.Token);
            if (!await session.RefreshAgentRunStatusAsync(timeout.Token))
                return await FailAsync("run.status failed before approval: " + (session.AgentRunErrorText ?? "unknown"));
            var status = session.AgentRunStatus;
            if (status is null)
                continue;
            if (status.PendingApprovals > 0)
            {
                pendingStatus = status;
                break;
            }
            if (status.Status is "completed" or "failed" or "cancelled" or "blocked")
                break;
        }

        if (pendingStatus is null)
        {
            var current = session.AgentRunStatus;
            System.Console.WriteLine("[probe-approval] run.status before any pending approval: " + (current is null ? "null"
                : "status=" + current.Status + " exitCode=" + (current.ExitCode?.ToString() ?? "-")
                  + " pendingApprovals=" + current.PendingApprovals + " error=" + (current.Error ?? "-")));
            return await FailAsync("no pending approval was observed; did the run finish without asking?");
        }

        System.Console.WriteLine("[probe-approval] run.status pendingApprovals=" + pendingStatus.PendingApprovals
            + " status=" + pendingStatus.Status + " exitCode=" + (pendingStatus.ExitCode?.ToString() ?? "-"));

        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "pending", Limit: 20), timeout.Token);
        if (session.Approvals is null)
            return await FailAsync("approvals.list failed after pending: " + (session.ApprovalsErrorText ?? "unknown"));

        var card = session.Approvals.Approvals.FirstOrDefault(a => a.RunId == started.RunId && a.Status == "pending");
        if (card is null)
            return await FailAsync("approvals.list did not return a pending card for the started run");
        if (session.Approvals.Total < 1 || session.Approvals.Pending < 1)
            return await FailAsync("approvals page metadata did not count the pending card");

        var cardJson = JsonSerializer.Serialize(card);
        var hasNoInputField = !cardJson.Contains("input", StringComparison.OrdinalIgnoreCase);
        System.Console.WriteLine("[probe-approval] pending card: approvalId=" + card.ApprovalId
            + " kind=" + card.Kind + " status=" + card.Status
            + " runId=" + card.RunId
            + " capability=" + (card.Capability ?? "-")
            + " summaryJson=" + JsonSerializer.Serialize(card.Summary)
            + " reasonJson=" + JsonSerializer.Serialize(card.Reason)
            + " effects=" + (card.Effects ?? "-")
            + " permissions=" + card.Permissions.Count
            + " requiresApproval=" + (card.RequiresApproval ? "true" : "false")
            + " cardDigest=" + card.CardDigest
            + " dtoHasNoInputField=" + (hasNoInputField ? "true" : "false"));
        if (!hasNoInputField)
            return await FailAsync("serialized approval DTO unexpectedly contains an input field");
        if (string.IsNullOrEmpty(card.CardDigest) || card.CreatedAtMs <= 0 || card.ExpiresAtMs <= 0)
            return await FailAsync("pending card metadata missing (digest/createdAt/expiresAt)");

        // Do NOT approve automatically. Prove the card is still pending and the run is still waiting.
        await Task.Delay(500, timeout.Token);
        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "pending", Limit: 20), timeout.Token);
        await session.RefreshAgentRunStatusAsync(timeout.Token);
        var stillPending = session.Approvals?.Approvals.FirstOrDefault(a => a.ApprovalId == card.ApprovalId);
        System.Console.WriteLine("[probe-approval] after 500ms without a decision: cardStatus=" + (stillPending?.Status ?? "missing")
            + " runStatus=" + (session.AgentRunStatus?.Status ?? "null")
            + " pendingApprovals=" + (session.AgentRunStatus?.PendingApprovals.ToString() ?? "null"));
        if (stillPending?.Status != "pending" || session.AgentRunStatus?.PendingApprovals != 1)
            return await FailAsync("pending card changed without any Console decision (must not auto approve)");

        var denied = await session.ResolveApprovalAsync(card.ApprovalId, "deny", "console approval probe deny", card.CardDigest, timeout.Token);
        System.Console.WriteLine("[probe-approval] approvals.resolve decision=deny approvalId=" + denied.ApprovalId
            + " status=" + denied.Status + " decision=" + (denied.Decision ?? "-")
            + " scope=" + denied.Scope + " resolvedBy=" + denied.ResolvedBy
            + " reasonJson=" + JsonSerializer.Serialize(denied.Reason ?? "")
            + " alreadyResolved=" + (denied.AlreadyResolved ? "true" : "false"));
        if (denied.Status != "denied" || denied.Decision != "deny" || denied.AlreadyResolved)
            return await FailAsync("approvals.resolve deny result was not denied/alreadyResolved=false");

        NodeAgentRunStatus? terminal = null;
        for (var attempt = 0; attempt < 100; attempt++)
        {
            await Task.Delay(100, timeout.Token);
            if (!await session.RefreshAgentRunStatusAsync(timeout.Token))
                return await FailAsync("run.status failed after deny: " + (session.AgentRunErrorText ?? "unknown"));
            var status = session.AgentRunStatus;
            if (status is null)
                continue;
            if (status.Status is "completed" or "failed" or "cancelled" or "blocked")
            {
                terminal = status;
                break;
            }
        }
        if (terminal is null)
            return await FailAsync("run did not reach a terminal state after deny");

        System.Console.WriteLine("[probe-approval] run after deny: status=" + terminal.Status
            + " exitCode=" + (terminal.ExitCode?.ToString() ?? "-")
            + " pendingApprovals=" + terminal.PendingApprovals
            + " cancelRequested=" + (terminal.CancelRequested ? "true" : "false")
            + " error=" + (terminal.Error ?? "-"));
        if (terminal.PendingApprovals != 0)
            return await FailAsync("run.status pendingApprovals is not 0 after deny");

        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "all", Limit: 20), timeout.Token);
        var resolved = session.Approvals?.Approvals.FirstOrDefault(a => a.ApprovalId == card.ApprovalId);
        if (resolved is null || resolved.Status != "denied" || resolved.Resolution is null)
            return await FailAsync("approvals.list(all) did not show the denied card with resolution");
        System.Console.WriteLine("[probe-approval] approvals.list(all): status=" + resolved.Status
            + " resolutionDecision=" + (resolved.Resolution.Decision ?? "-")
            + " resolvedBy=" + resolved.Resolution.ResolvedBy
            + " scope=" + resolved.Resolution.Scope);

        await session.RefreshAuditAsync(200, 0, timeout.Token);
        await session.RefreshInvocationsAsync(new NodeInvocationListQuery(Limit: 20), timeout.Token);
        System.Console.WriteLine("[probe-approval] after deny: audit.total=" + (session.Audit?.Total.ToString() ?? "null")
            + " invocations.total=" + (session.Invocations?.Total.ToString() ?? "null")
            + " (zero = system.info was NOT executed; run exitCode alone is not proof of tool success)");
        if (session.Audit is null || session.Invocations is null)
            return await FailAsync("audit/invocations list failed after deny");
        if (session.Audit.Total != 0 || session.Invocations.Total != 0)
        {
            foreach (var record in session.Audit.Records)
                System.Console.WriteLine("  audit decision=" + record.Decision + " errorCode=" + (record.ErrorCode ?? "-")
                    + " capability=" + record.Capability + "@" + record.Major);
            foreach (var invocation in session.Invocations.Invocations)
                System.Console.WriteLine("  invocation " + invocation.InvocationId + " status=" + invocation.Status
                    + " capability=" + invocation.Capability + "@" + invocation.Major);
            return await FailAsync("deny path produced audit/invocation records (expected none: tool must not execute)");
        }

        System.Console.WriteLine("[probe-approval] PASS: real pending card (no input field) stayed pending until deny; denied + run terminal; audit=0 invocations=0 (tool not executed).");
        await session.DisconnectAsync(timeout.Token);
        return 0;
    }


    // ------------------------------------------------------------------ --probe-approval-approve (dev-test identity, real Node)

    /// <summary>
    /// --probe-approval-approve (requires KITX_CONSOLE_SMOKE=1 + --dev-test-identity): same real
    /// pending script as --probe-approval, but resolve APPROVE with expectedCardDigest and report
    /// the actual outcome. Known current blocker: the isolated wildcard grant is for local_user
    /// u-kitx-test-..., while the agent invokes as agent_session:run-... onBehalfOf local_user;
    /// after approval governance returns permission.denied (audit deny 1, invocations 0, grant
    /// usage unchanged) and run ends completed/exitCode=8. If an allow audit + invocation appears
    /// this prints outcome=success. Anything else is exit1.
    /// </summary>
    public static async Task<int> RunApprovalApproveProbeAsync(AppCli cli)
    {
        var nodePath = cli.ResolveNodePath();
        if (string.IsNullOrWhiteSpace(nodePath))
        {
            System.Console.Error.WriteLine("[probe-approval-approve] no node path: pass --node <path> or set KITX_NODE_PATH.");
            return 2;
        }

        System.Console.WriteLine("[probe-approval-approve] node=" + nodePath);
        System.Console.WriteLine("[probe-approval-approve] identity=DEV/TEST isolated test identity via --identity "
            + (cli.DevTestIdentityLabel ?? "?"));

        await using var session = new ConsoleStartupSession();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(40));
        if (!await session.ConnectAsync(cli.CreateNodeOptions(nodePath), timeout.Token))
        {
            System.Console.Error.WriteLine("[probe-approval-approve] connect failed: " + (session.LastErrorText ?? "unknown"));
            return 1;
        }

        var ready = session.ReadyInfo;
        System.Console.WriteLine("[probe-approval-approve] ready principal=" + (ready?.Principal?.Kind ?? "?") + "/" + (ready?.Principal?.Id ?? "?")
            + " grants=" + (ready?.GrantCount?.ToString() ?? "?")
            + " isolatedTestIdentity=" + (ready?.IsolatedTestIdentity ?? false));

        async Task<int> FailAsync(string message)
        {
            System.Console.WriteLine("[probe-approval-approve][FAIL] " + message);
            await session.DisconnectAsync(timeout.Token);
            return 1;
        }

        await session.RefreshGrantsAsync(timeout.Token);
        var grantsBefore = session.Grants?.Grants.Sum(g => g.Usage.CallsUsed) ?? -1;
        System.Console.WriteLine("[probe-approval-approve] grants before: total=" + (session.Grants?.Total.ToString() ?? "null")
            + " callsUsed=" + grantsBefore);

        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "pending", Limit: 20), timeout.Token);
        if (session.Approvals is null)
            return await FailAsync("initial approvals.list failed: " + (session.ApprovalsErrorText ?? "unknown"));
        System.Console.WriteLine("[probe-approval-approve] approvals.list before run: total=" + session.Approvals.Total
            + " pending=" + session.Approvals.Pending);
        if (session.Approvals.Pending != 0)
            return await FailAsync("expected no pending approval before starting the run");

        using var scriptDocument = JsonDocument.Parse(string.Join("\n", new[]
        {
            "[",
            "  {\"kind\":\"search_capabilities\",\"query\":\"system info\",\"reason\":\"console approval approve probe\"},",
            "  {\"kind\":\"call_tool\",\"capability\":\"kitx.system.info\",\"major\":1,\"input\":{\"includeProcess\":true},\"reason\":\"console approval approve probe call\"},",
            "  {\"kind\":\"finish\",\"summary\":\"console approval approve probe finish\",\"result\":{\"ok\":true}}",
            "]",
        }));
        var started = await session.StartAgentRunAsync(
            new NodeAgentRunStartRequest("console approval approve probe (search -> system.info -> finish)", scriptDocument.RootElement.Clone()),
            timeout.Token);
        if (started is null)
            return await FailAsync("run.start failed: " + (session.AgentRunErrorText ?? "unknown"));
        System.Console.WriteLine("[probe-approval-approve] run.start runId=" + started.RunId + " traceId=" + started.TraceId
            + " status=" + started.Status);

        NodeAgentRunStatus? pendingStatus = null;
        for (var attempt = 0; attempt < 100; attempt++)
        {
            await Task.Delay(100, timeout.Token);
            if (!await session.RefreshAgentRunStatusAsync(timeout.Token))
                return await FailAsync("run.status failed before approval: " + (session.AgentRunErrorText ?? "unknown"));
            var status = session.AgentRunStatus;
            if (status is null)
                continue;
            if (status.PendingApprovals > 0)
            {
                pendingStatus = status;
                break;
            }
            if (status.Status is "completed" or "failed" or "cancelled" or "blocked")
                break;
        }
        if (pendingStatus is null)
            return await FailAsync("dev-test identity run did not produce a pending approval (no pending to approve)");
        System.Console.WriteLine("[probe-approval-approve] run.status pendingApprovals=" + pendingStatus.PendingApprovals
            + " status=" + pendingStatus.Status + " exitCode=" + (pendingStatus.ExitCode?.ToString() ?? "-"));

        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "pending", Limit: 20), timeout.Token);
        var card = session.Approvals?.Approvals.FirstOrDefault(a => a.RunId == started.RunId && a.Status == "pending");
        if (card is null)
            return await FailAsync("approvals.list pending has no card for the started run");
        var cardJson = JsonSerializer.Serialize(card);
        System.Console.WriteLine("[probe-approval-approve] pending card: approvalId=" + card.ApprovalId
            + " status=" + card.Status + " capability=" + (card.Capability ?? "-")
            + " cardDigest=" + card.CardDigest
            + " dtoHasNoInputField=" + (!cardJson.Contains("input", StringComparison.OrdinalIgnoreCase) ? "true" : "false"));
        if (cardJson.Contains("input", StringComparison.OrdinalIgnoreCase))
            return await FailAsync("approval DTO unexpectedly contains an input field");

        await Task.Delay(500, timeout.Token);
        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "pending", Limit: 20), timeout.Token);
        await session.RefreshAgentRunStatusAsync(timeout.Token);
        var stillPending = session.Approvals?.Approvals.FirstOrDefault(a => a.ApprovalId == card.ApprovalId);
        System.Console.WriteLine("[probe-approval-approve] after 500ms without a decision: cardStatus="
            + (stillPending?.Status ?? "missing") + " runStatus=" + (session.AgentRunStatus?.Status ?? "null")
            + " pendingApprovals=" + (session.AgentRunStatus?.PendingApprovals.ToString() ?? "null"));
        if (stillPending?.Status != "pending" || session.AgentRunStatus?.PendingApprovals != 1)
            return await FailAsync("pending card changed without any Console decision");

        var approved = await session.ResolveApprovalAsync(card.ApprovalId, "approve", "console approval probe approve", card.CardDigest, timeout.Token);
        System.Console.WriteLine("[probe-approval-approve] approvals.resolve decision=approve approvalId=" + approved.ApprovalId
            + " status=" + approved.Status + " decision=" + (approved.Decision ?? "-")
            + " scope=" + approved.Scope + " resolvedBy=" + approved.ResolvedBy
            + " alreadyResolved=" + (approved.AlreadyResolved ? "true" : "false"));
        if (approved.Status != "approved" || approved.Decision != "approve" || approved.AlreadyResolved)
            return await FailAsync("approvals.resolve approve result was not approved/alreadyResolved=false");

        NodeAgentRunStatus? terminal = null;
        for (var attempt = 0; attempt < 100; attempt++)
        {
            await Task.Delay(100, timeout.Token);
            if (!await session.RefreshAgentRunStatusAsync(timeout.Token))
                return await FailAsync("run.status failed after approve: " + (session.AgentRunErrorText ?? "unknown"));
            var status = session.AgentRunStatus;
            if (status is null)
                continue;
            if (status.Status is "completed" or "failed" or "cancelled" or "blocked")
            {
                terminal = status;
                break;
            }
        }
        if (terminal is null)
            return await FailAsync("run did not reach a terminal state after approve");

        System.Console.WriteLine("[probe-approval-approve] run after approve: status=" + terminal.Status
            + " exitCode=" + (terminal.ExitCode?.ToString() ?? "-")
            + " pendingApprovals=" + terminal.PendingApprovals
            + " cancelRequested=" + (terminal.CancelRequested ? "true" : "false")
            + " error=" + (terminal.Error ?? "-"));

        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "all", Limit: 20), timeout.Token);
        var resolved = session.Approvals?.Approvals.FirstOrDefault(a => a.ApprovalId == card.ApprovalId);
        if (resolved is null || resolved.Status != "approved" || resolved.Resolution is null)
            return await FailAsync("approvals.list(all) did not show the approved card with resolution");
        System.Console.WriteLine("[probe-approval-approve] approvals.list(all): status=" + resolved.Status
            + " resolutionDecision=" + (resolved.Resolution.Decision ?? "-")
            + " resolvedBy=" + resolved.Resolution.ResolvedBy
            + " scope=" + resolved.Resolution.Scope);

        await session.RefreshAuditAsync(200, 0, timeout.Token);
        await session.RefreshInvocationsAsync(new NodeInvocationListQuery(Limit: 20), timeout.Token);
        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Audit is null || session.Invocations is null)
            return await FailAsync("audit/invocations list failed after approve");

        var grantsAfter = session.Grants?.Grants.Sum(g => g.Usage.CallsUsed) ?? -1;
        System.Console.WriteLine("[probe-approval-approve] after approve: audit.total=" + session.Audit.Total
            + " invocations.total=" + session.Invocations.Total
            + " grantUsage.callsUsed before=" + grantsBefore + " after=" + grantsAfter);

        foreach (var record in session.Audit.Records)
        {
            System.Console.WriteLine("  audit decision=" + record.Decision
                + " errorCode=" + (record.ErrorCode ?? "-")
                + " capability=" + record.Capability + "@" + record.Major
                + " grantId=" + (record.GrantId ?? "-")
                + " missing=[" + string.Join(",", record.Missing) + "]"
                + " principal=" + record.Principal.Kind + "/" + record.Principal.Id
                + " onBehalfOf=[" + string.Join(",", record.Principal.OnBehalfOf) + "]");
        }
        foreach (var invocation in session.Invocations.Invocations)
            System.Console.WriteLine("  invocation " + invocation.InvocationId + " status=" + invocation.Status
                + " capability=" + invocation.Capability + "@" + invocation.Major);

        var allowAudit = session.Audit.Records.Any(r => r.Decision == "allow" && r.Capability == "kitx.system.info");
        var denyAudit = session.Audit.Total == 1 && session.Audit.Records.Count == 1
            && session.Audit.Records[0].Decision == "deny"
            && session.Audit.Records[0].ErrorCode == "permission.denied"
            && session.Audit.Records[0].Missing.Contains("kitx.system.info@1");

        if (terminal.Status == "completed" && terminal.ExitCode == 0 && allowAudit && session.Invocations.Total >= 1)
        {
            System.Console.WriteLine("[probe-approval-approve] outcome=success: approved then governance allowed; audit Allow + invocation present");
            await session.DisconnectAsync(timeout.Token);
            return 0;
        }

        if (denyAudit && session.Invocations.Total == 0 && grantsAfter == grantsBefore)
        {
            System.Console.WriteLine("[probe-approval-approve] outcome=governance_denied: card was approved but the agent_session principal is still permission.denied;");
            System.Console.WriteLine("[probe-approval-approve] BLOCKER CONFIRMED: audit total=1 decision=deny(errorCode=permission.denied missing=kitx.system.info@1), invocations=0, wildcard grantUsage unchanged ("
                + grantsBefore + "->" + grantsAfter + "), run terminal status=" + terminal.Status + " exitCode=" + (terminal.ExitCode?.ToString() ?? "-"));
            await session.DisconnectAsync(timeout.Token);
            return 0;
        }

        System.Console.WriteLine("[probe-approval-approve][FAIL] unexpected outcome after approve: terminal.exitCode="
            + (terminal.ExitCode?.ToString() ?? "-") + " audit.total=" + session.Audit.Total
            + " invocations.total=" + session.Invocations.Total + " allowAudit=" + (allowAudit ? "true" : "false")
            + " grantsBefore=" + grantsBefore + " grantsAfter=" + grantsAfter);
        await session.DisconnectAsync(timeout.Token);
        return 1;
    }

    // ------------------------------------------------------------------ --probe-approval-authorize (real u-local success path)

    /// <summary>
    /// --probe-approval-authorize (requires KITX_CONSOLE_SMOKE=1; default u-local only, not combinable
    /// with the other probes): real Node run.start search -> call_tool system.info -> finish, then
    /// run.authorize -> approvals.resolve approve. Asserts the pending authorizationScope hint,
    /// stale-digest refusal (no grant), the run-bound narrow agent_session grant in grants.list
    /// (no wildcard), then the real outcome: live grant usage callsUsed=1 and revoked after terminal,
    /// audit Allow exactly 1 with that grantId, invocation present, run completed exitCode 0.
    /// </summary>
    public static async Task<int> RunApprovalAuthorizeProbeAsync(AppCli cli)
    {
        var nodePath = cli.ResolveNodePath();
        if (string.IsNullOrWhiteSpace(nodePath))
        {
            System.Console.Error.WriteLine("[probe-approval-authorize] no node path: pass --node <path> or set KITX_NODE_PATH.");
            return 2;
        }

        System.Console.WriteLine("[probe-approval-authorize] node=" + nodePath);
        System.Console.WriteLine("[probe-approval-authorize] identity=default u-local (no --identity, expects grants:0)");

        await using var session = new ConsoleStartupSession();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(45));
        if (!await session.ConnectAsync(cli.CreateNodeOptions(nodePath), timeout.Token))
        {
            System.Console.Error.WriteLine("[probe-approval-authorize] connect failed: " + (session.LastErrorText ?? "unknown"));
            return 1;
        }

        var ready = session.ReadyInfo;
        System.Console.WriteLine("[probe-approval-authorize] ready principal=" + (ready?.Principal?.Kind ?? "?") + "/" + (ready?.Principal?.Id ?? "?")
            + " grants=" + (ready?.GrantCount?.ToString() ?? "?")
            + " isolatedTestIdentity=" + (ready?.IsolatedTestIdentity ?? false));

        async Task<int> FailAsync(string message)
        {
            System.Console.WriteLine("[probe-approval-authorize][FAIL] " + message);
            await session.DisconnectAsync(timeout.Token);
            return 1;
        }

        if (ready?.GrantCount != 0 || ready?.IsolatedTestIdentity != false)
            return await FailAsync("expected default u-local with grants:0 and isolatedTestIdentity=false (no wildcard inheritance)");

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null)
            return await FailAsync("initial grants.list failed: " + (session.GrantsErrorText ?? "unknown"));
        System.Console.WriteLine("[probe-approval-authorize] grants before: total=" + session.Grants.Total
            + " (expect 0 = no wildcard grant)");
        if (session.Grants.Total != 0)
            return await FailAsync("expected zero grants before run.authorize (default u-local)");

        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "pending", Limit: 20), timeout.Token);
        if (session.Approvals is null)
            return await FailAsync("initial approvals.list failed: " + (session.ApprovalsErrorText ?? "unknown"));
        System.Console.WriteLine("[probe-approval-authorize] approvals.list before run: total=" + session.Approvals.Total
            + " pending=" + session.Approvals.Pending);
        if (session.Approvals.Pending != 0)
            return await FailAsync("expected no pending approval before starting the run");

        using var scriptDocument = JsonDocument.Parse(string.Join("\n", new[]
        {
            "[",
            "  {\"kind\":\"search_capabilities\",\"query\":\"system info\",\"reason\":\"console approval authorize probe\"},",
            "  {\"kind\":\"call_tool\",\"capability\":\"kitx.system.info\",\"major\":1,\"input\":{\"includeProcess\":true},\"reason\":\"console approval authorize probe call\"},",
            "  {\"kind\":\"finish\",\"summary\":\"console approval authorize probe finish\",\"result\":{\"ok\":true}}",
            "]",
        }));
        var started = await session.StartAgentRunAsync(
            new NodeAgentRunStartRequest("console approval authorize probe (search -> system.info -> finish)", scriptDocument.RootElement.Clone()),
            timeout.Token);
        if (started is null)
            return await FailAsync("run.start failed: " + (session.AgentRunErrorText ?? "unknown"));
        System.Console.WriteLine("[probe-approval-authorize] run.start runId=" + started.RunId + " traceId=" + started.TraceId
            + " status=" + started.Status);

        NodeAgentRunStatus? pendingStatus = null;
        for (var attempt = 0; attempt < 100; attempt++)
        {
            await Task.Delay(100, timeout.Token);
            if (!await session.RefreshAgentRunStatusAsync(timeout.Token))
                return await FailAsync("run.status failed before approval: " + (session.AgentRunErrorText ?? "unknown"));
            var status = session.AgentRunStatus;
            if (status is null)
                continue;
            if (status.PendingApprovals > 0)
            {
                pendingStatus = status;
                break;
            }
            if (status.Status is "completed" or "failed" or "cancelled" or "blocked")
                break;
        }
        if (pendingStatus is null)
            return await FailAsync("no pending approval was observed");
        System.Console.WriteLine("[probe-approval-authorize] run.status pendingApprovals=" + pendingStatus.PendingApprovals
            + " status=" + pendingStatus.Status + " exitCode=" + (pendingStatus.ExitCode?.ToString() ?? "-"));

        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "pending", Limit: 20), timeout.Token);
        var card = session.Approvals?.Approvals.FirstOrDefault(a => a.RunId == started.RunId && a.Status == "pending");
        if (card is null)
            return await FailAsync("approvals.list pending has no card for the started run");
        if (JsonSerializer.Serialize(card).Contains("input", StringComparison.OrdinalIgnoreCase))
            return await FailAsync("approval DTO unexpectedly contains an input field");

        var scope = card.AuthorizationScope;
        if (scope is null)
            return await FailAsync("pending card has no authorizationScope hint");
        System.Console.WriteLine("[probe-approval-authorize] authorizationScope: eligible=" + (scope.Eligible ? "true" : "false")
            + " reason=" + (scope.Reason ?? "-")
            + " subject=" + DescribePrincipalForProbe(scope.Subject)
            + " capabilities=[" + string.Join(",", scope.Capabilities) + "]"
            + " resources=[" + DescribeResourcesForProbe(scope.Resources) + "]"
            + " maxCalls=" + scope.MaxCalls + " expiresAtMs=" + scope.ExpiresAtMs);

        if (!scope.Eligible)
            return await FailAsync("authorizationScope.eligible is false");
        if (scope.Capabilities.Count != 1 || scope.Capabilities[0] != "kitx.system.info@1")
            return await FailAsync("authorizationScope.capabilities must be exactly [kitx.system.info@1]");
        if (scope.Resources.Count != 0)
            return await FailAsync("authorizationScope.resources must be empty for system.info");
        if (scope.MaxCalls != 1)
            return await FailAsync("authorizationScope.maxCalls must be 1");
        if (scope.ExpiresAtMs != card.ExpiresAtMs)
            return await FailAsync("authorizationScope.expiresAtMs must equal card.expiresAtMs");
        if (scope.Subject is null || scope.Subject.Kind != "agent_session" || scope.Subject.Id != started.RunId
            || scope.Subject.OnBehalfOf is null || scope.Subject.OnBehalfOf.Kind != "local_user"
            || scope.Subject.OnBehalfOf.Id != (ready?.Principal?.Id ?? string.Empty))
            return await FailAsync("authorizationScope.subject must be agent_session(runId).onBehalfOf(local_user " + (ready?.Principal?.Id ?? "?") + ")");

        // Stale digest must NOT request authorization and must NOT create a grant.
        NodeIpcException? staleError = null;
        try
        {
            await session.AuthorizeRunAsync(started.RunId, card.ApprovalId, "sha256:definitely-not-the-card-digest", timeout.Token);
        }
        catch (NodeIpcException exception)
        {
            staleError = exception;
        }
        if (staleError is null || staleError.Code != "approval.stale")
            return await FailAsync("wrong-digest run.authorize must fail with approval.stale, got " + (staleError?.Code ?? "no error"));
        System.Console.WriteLine("[probe-approval-authorize] stale digest: run.authorize failed code=" + staleError.Code + " -> no grant, card untouched");

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null)
            return await FailAsync("grants.list failed after stale attempt");
        if (session.Grants.Total != 0)
            return await FailAsync("stale digest attempt must not create any grant (total=" + session.Grants.Total + ")");
        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "pending", Limit: 20), timeout.Token);
        var stillPending = session.Approvals?.Approvals.FirstOrDefault(a => a.ApprovalId == card.ApprovalId);
        if (stillPending?.Status != "pending")
            return await FailAsync("stale digest attempt must not resolve the approval card");
        System.Console.WriteLine("[probe-approval-authorize] after stale attempt: grants.total=0, card still pending");

        var authorization = await session.AuthorizeRunAsync(started.RunId, card.ApprovalId, card.CardDigest, timeout.Token);
        System.Console.WriteLine("[probe-approval-authorize] run.authorize: runId=" + authorization.RunId + " approvalId=" + authorization.ApprovalId
            + " grantId=" + authorization.GrantId + " reused=" + (authorization.Reused ? "true" : "false")
            + " issuer=" + DescribePrincipalForProbe(authorization.Issuer)
            + " subject=" + DescribePrincipalForProbe(authorization.Subject)
            + " capabilities=[" + string.Join(",", authorization.Capabilities) + "]"
            + " resources=[" + DescribeResourcesForProbe(authorization.Resources) + "]"
            + " maxCalls=" + authorization.Constraints.MaxCalls
            + " expiresAtMs=" + authorization.Constraints.ExpiresAtMs
            + " requireApproval=" + (authorization.Constraints.RequireApproval ? "true" : "false"));

        if (authorization.RunId != started.RunId || authorization.ApprovalId != card.ApprovalId)
            return await FailAsync("run.authorize response runId/approvalId mismatch");
        if (string.IsNullOrEmpty(authorization.GrantId) || authorization.Reused)
            return await FailAsync("first run.authorize must return a fresh non-empty grantId");
        if (authorization.Issuer is null || authorization.Issuer.Kind != "local_user" || authorization.Issuer.Id != (ready?.Principal?.Id ?? string.Empty))
            return await FailAsync("run.authorize issuer must be local_user/" + (ready?.Principal?.Id ?? "?"));
        if (authorization.Subject is null || authorization.Subject.Kind != "agent_session" || authorization.Subject.Id != started.RunId
            || authorization.Subject.OnBehalfOf is null || authorization.Subject.OnBehalfOf.Kind != "local_user"
            || authorization.Subject.OnBehalfOf.Id != (ready?.Principal?.Id ?? string.Empty))
            return await FailAsync("run.authorize subject must be agent_session(runId).onBehalfOf(local_user)");
        if (authorization.Capabilities.Count != 1 || authorization.Capabilities[0] != "kitx.system.info@1")
            return await FailAsync("run.authorize capabilities must be exactly [kitx.system.info@1]");
        if (authorization.Resources.Count != 0)
            return await FailAsync("run.authorize resources must be empty for system.info");
        if (authorization.Constraints.MaxCalls != 1 || !authorization.Constraints.RequireApproval
            || authorization.Constraints.ExpiresAtMs != card.ExpiresAtMs)
            return await FailAsync("run.authorize constraints must be maxCalls=1 requireApproval=true expiresAtMs=card.expiresAtMs");

        var again = await session.AuthorizeRunAsync(started.RunId, card.ApprovalId, card.CardDigest, timeout.Token);
        System.Console.WriteLine("[probe-approval-authorize] repeat run.authorize: reused=" + (again.Reused ? "true" : "false")
            + " grantId=" + again.GrantId + " sameGrant=" + (again.GrantId == authorization.GrantId ? "true" : "false"));
        if (!again.Reused || again.GrantId != authorization.GrantId)
            return await FailAsync("repeat run.authorize for the same pending card must return the same grantId with reused=true");

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null)
            return await FailAsync("grants.list failed after run.authorize");
        System.Console.WriteLine("[probe-approval-authorize] grants.list after authorize: total=" + session.Grants.Total
            + " nowUnixMs=" + session.Grants.NowUnixMs);
        var grant = session.Grants.Grants.FirstOrDefault(g => g.GrantId == authorization.GrantId);
        if (grant is null)
            return await FailAsync("grants.list does not contain the grantId returned by run.authorize");
        System.Console.WriteLine("[probe-approval-authorize] narrow grant: grantId=" + grant.GrantId
            + " issuer=" + DescribePrincipalForProbe(grant.Issuer)
            + " subject=" + DescribePrincipalForProbe(grant.Subject)
            + " capabilities=[" + string.Join(",", grant.Capabilities) + "]"
            + " resources=" + grant.Resources.Count
            + " maxCalls=" + (grant.Constraints.MaxCalls?.ToString() ?? "-")
            + " expiresAtMs=" + (grant.Constraints.ExpiresAtUnixMs?.ToString() ?? "-")
            + " requireApproval=" + (grant.Constraints.RequireApproval ? "true" : "false")
            + " delegable=" + (grant.Delegable ? "true" : "false")
            + " revokedAtMs=" + (grant.RevokedAtUnixMs?.ToString() ?? "-")
            + " callsUsed=" + grant.Usage.CallsUsed);

        if (session.Grants.Total != 1)
            return await FailAsync("after run.authorize grants.list must have exactly 1 narrow grant (no wildcard)");
        if (grant.Capabilities.Count != 1 || grant.Capabilities[0] != "kitx.system.info@1")
            return await FailAsync("narrow grant capabilities must be exactly [kitx.system.info@1] (no wildcard)");
        if (grant.Constraints.MaxCalls != 1 || !grant.Constraints.RequireApproval)
            return await FailAsync("narrow grant constraints must have maxCalls=1 requireApproval=true");
        if (grant.Delegable || grant.RevokedAtUnixMs is not null || grant.Usage.CallsUsed != 0)
            return await FailAsync("narrow grant before approval must be non-delegable, unrevoked and unused");
        if (grant.Subject is null || grant.Subject.Kind != "agent_session" || grant.Subject.Id != started.RunId)
            return await FailAsync("grants.list grant subject must be agent_session(runId)");
        if (grant.Subject.OnBehalfOf is null || grant.Subject.OnBehalfOf.Kind != "local_user"
            || grant.Subject.OnBehalfOf.Id != (ready?.Principal?.Id ?? string.Empty))
            return await FailAsync("grants.list grant subject onBehalfOf must be the local_user principal");
        if (session.Grants.Grants.Any(g => g.Capabilities.Contains("*")))
            return await FailAsync("wildcard capability grant unexpectedly exists after run.authorize");

        var approved = await session.ResolveApprovalAsync(card.ApprovalId, "approve", "console approval authorize probe", card.CardDigest, timeout.Token);
        System.Console.WriteLine("[probe-approval-authorize] approvals.resolve: approvalId=" + approved.ApprovalId
            + " status=" + approved.Status + " decision=" + (approved.Decision ?? "-")
            + " scope=" + approved.Scope + " resolvedBy=" + approved.ResolvedBy
            + " alreadyResolved=" + (approved.AlreadyResolved ? "true" : "false"));
        if (approved.Status != "approved" || approved.Decision != "approve" || approved.AlreadyResolved)
            return await FailAsync("approvals.resolve approve did not return approved/approve/alreadyResolved=false");

        NodeAgentRunStatus? terminal = null;
        for (var attempt = 0; attempt < 100; attempt++)
        {
            await Task.Delay(100, timeout.Token);
            if (!await session.RefreshAgentRunStatusAsync(timeout.Token))
                return await FailAsync("run.status failed after approve: " + (session.AgentRunErrorText ?? "unknown"));
            var status = session.AgentRunStatus;
            if (status is null)
                continue;
            if (status.Status is "completed" or "failed" or "cancelled" or "blocked")
            {
                terminal = status;
                break;
            }
        }
        if (terminal is null)
            return await FailAsync("run did not reach terminal after authorize+approve");
        System.Console.WriteLine("[probe-approval-authorize] run terminal: status=" + terminal.Status
            + " exitCode=" + (terminal.ExitCode?.ToString() ?? "-")
            + " pendingApprovals=" + terminal.PendingApprovals
            + " cancelRequested=" + (terminal.CancelRequested ? "true" : "false")
            + " error=" + (terminal.Error ?? "-"));
        if (terminal.Status != "completed" || terminal.ExitCode != 0 || terminal.PendingApprovals != 0)
            return await FailAsync("run after authorize+approve must be completed/exitCode=0/pendingApprovals=0");

        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "all", Limit: 20), timeout.Token);
        var resolved = session.Approvals?.Approvals.FirstOrDefault(a => a.ApprovalId == card.ApprovalId);
        if (resolved is null || resolved.Status != "approved" || resolved.Resolution is null
            || resolved.Resolution.Decision != "approve")
            return await FailAsync("approvals.list(all) did not show approved + resolution approve");

        await session.RefreshAuditAsync(200, 0, timeout.Token);
        await session.RefreshInvocationsAsync(new NodeInvocationListQuery(Limit: 20), timeout.Token);
        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Audit is null || session.Invocations is null || session.Grants is null)
            return await FailAsync("audit/invocations/grants list failed after terminal");

        System.Console.WriteLine("[probe-approval-authorize] after terminal: audit.total=" + session.Audit.Total
            + " invocations.total=" + session.Invocations.Total + " grants.total=" + session.Grants.Total);
        foreach (var record in session.Audit.Records)
        {
            System.Console.WriteLine("  audit decision=" + record.Decision
                + " errorCode=" + (record.ErrorCode ?? "-")
                + " capability=" + record.Capability + "@" + record.Major
                + " grantId=" + (record.GrantId ?? "-")
                + " inputDigest=" + (record.InputDigest ?? "-")
                + " principal=" + record.Principal.Kind + "/" + record.Principal.Id);
        }
        foreach (var invocation in session.Invocations.Invocations)
            System.Console.WriteLine("  invocation " + invocation.InvocationId + " status=" + invocation.Status
                + " capability=" + invocation.Capability + "@" + invocation.Major
                + " traceId=" + (invocation.TraceId ?? "-")
                + " agentRunId=" + (invocation.AgentRunId ?? "-"));

        var agentInvocations = session.Invocations.Invocations.Where(i => i.AgentRunId == started.RunId).ToList();
        if (session.Invocations.Total != 1 || agentInvocations.Count != 1
            || agentInvocations[0].Status != "succeeded" || agentInvocations[0].Capability != "kitx.system.info")
            return await FailAsync("expected exactly 1 succeeded kitx.system.info invocation with agentRunId=" + started.RunId
                + " after authorized agent run, total=" + session.Invocations.Total
                + " agentRunMatches=" + agentInvocations.Count);
        System.Console.WriteLine("[probe-approval-authorize] invocation history: total=1 agentRunId=" + agentInvocations[0].AgentRunId
            + " status=" + agentInvocations[0].Status + " (agent path is recorded in the shared invocations ring)");

        var allowRecords = session.Audit.Records.Where(r => r.Decision == "allow").ToList();
        if (allowRecords.Count != 1)
            return await FailAsync("expected exactly 1 audit Allow record after authorize+approve, allowCount=" + allowRecords.Count + " total=" + session.Audit.Total);
        var allowRecord = allowRecords[0];
        if (allowRecord.ErrorCode is not null
            || allowRecord.Capability != "kitx.system.info" || allowRecord.Major != 1
            || allowRecord.GrantId != authorization.GrantId)
            return await FailAsync("audit Allow record is not for kitx.system.info@1 with the authorized grantId");
        System.Console.WriteLine("[probe-approval-authorize] audit Allow records exactly=1 (other records: " + (session.Audit.Total - allowRecords.Count)
            + " e.g. waiting_for_approval); invocations.total=" + session.Invocations.Total
            + " (agent invocation has agentRunId; evidence also includes the Allow record + usage)");

        await session.RefreshGrantsAsync(timeout.Token);
        var usedGrant = session.Grants?.Grants.FirstOrDefault(g => g.GrantId == authorization.GrantId);
        if (usedGrant is null)
            return await FailAsync("grant disappeared from grants.list after terminal");
        System.Console.WriteLine("[probe-approval-authorize] grant after terminal: grantId=" + usedGrant.GrantId
            + " callsUsed=" + usedGrant.Usage.CallsUsed
            + " revokedAtMs=" + (usedGrant.RevokedAtUnixMs?.ToString() ?? "-")
            + " remaining.calls=" + (usedGrant.Remaining.Calls?.ToString() ?? "-"));
        if (usedGrant.Usage.CallsUsed != 1)
            return await FailAsync("expected grant usage.callsUsed=1 after authorized execution, actual=" + usedGrant.Usage.CallsUsed);
        if (usedGrant.RevokedAtUnixMs is null)
            return await FailAsync("expected run-bound grant revokedAt non-null after run terminal");

        System.Console.WriteLine("[probe-approval-authorize] PASS: pending scope eligible (system.info@1, maxCalls=1) -> stale digest no grant -> run.authorize narrow agent_session grant -> approve -> completed exitCode=0 -> audit Allow=1 grantId matches -> callsUsed=1 -> revokedAt non-null -> invocation agentRunId=" + started.RunId);
        await session.DisconnectAsync(timeout.Token);
        return 0;
    }

    private static string DescribePrincipalForProbe(NodePrincipalInfo? principal)
    {
        if (principal is null)
            return "—";
        return principal.Kind + "/" + principal.Id
            + (principal.OnBehalfOf is null ? "" : " onBehalfOf " + DescribePrincipalForProbe(principal.OnBehalfOf));
    }

    private static string DescribeResourcesForProbe(IReadOnlyList<NodeGrantResource> resources)
    {
        if (resources.Count == 0)
            return string.Empty;
        return string.Join("; ", resources.Select(r => r.Kind + ":" + r.Pattern + (string.IsNullOrEmpty(r.Spec) ? "" : " spec=" + r.Spec)));
    }

    // ------------------------------------------------------------------ --probe-workflow (real Node, system-info fixture)

    /// <summary>
    /// --probe-workflow (requires KITX_CONSOLE_SMOKE=1): real Node workflow.validate -> run.start
    /// kind=workflow -> run.status -> succeeded/steps -> run.trace (sanitized, paged). With
    /// --dev-test-identity the isolated wildcard grant allows the system-info fixture to succeed;
    /// without it (default u-local) the expected outcome is a permission failure.
    /// </summary>
    public static async Task<int> RunWorkflowProbeAsync(AppCli cli)
    {
        var nodePath = cli.ResolveNodePath();
        if (string.IsNullOrWhiteSpace(nodePath))
        {
            System.Console.Error.WriteLine("[probe-workflow] no node path: pass --node <path> or set KITX_NODE_PATH.");
            return 2;
        }

        System.Console.WriteLine("[probe-workflow] node=" + nodePath);
        System.Console.WriteLine("[probe-workflow] identity=" + (cli.UsesDevTestIdentity
            ? "DEV/TEST isolated test identity via --identity " + cli.DevTestIdentityLabel + " (expects workflow success)"
            : "default u-local (expects permission failure)"));

        await using var session = new ConsoleStartupSession();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(60));
        if (!await session.ConnectAsync(cli.CreateNodeOptions(nodePath), timeout.Token))
        {
            System.Console.Error.WriteLine("[probe-workflow] connect failed: " + (session.LastErrorText ?? "unknown"));
            return 1;
        }

        var ready = session.ReadyInfo;
        System.Console.WriteLine("[probe-workflow] ready principal=" + (ready?.Principal?.Kind ?? "?") + "/" + (ready?.Principal?.Id ?? "?")
            + " grants=" + (ready?.GrantCount?.ToString() ?? "?")
            + " isolatedTestIdentity=" + (ready?.IsolatedTestIdentity ?? false));

        async Task<int> FailAsync(string message)
        {
            System.Console.WriteLine("[probe-workflow][FAIL] " + message);
            await session.DisconnectAsync(timeout.Token);
            return 1;
        }

        using var definitionDocument = JsonDocument.Parse(WorkflowExamples.SystemInfoJson);
        var definition = definitionDocument.RootElement.Clone();

        NodeWorkflowValidateResult validation;
        try
        {
            validation = await session.ValidateWorkflowAsync(definition, timeout.Token);
        }
        catch (Exception exception)
        {
            return await FailAsync("workflow.validate failed: " + ConsoleStartupSession.DescribeError(exception));
        }
        System.Console.WriteLine("[probe-workflow] validate: workflowId=" + validation.WorkflowId
            + " workflowRevision=" + validation.WorkflowRevision + " valid=" + (validation.Valid ? "true" : "false")
            + " runnable=" + (validation.Runnable ? "true" : "false") + " errorCount=" + validation.ErrorCount
            + " warningCount=" + validation.WarningCount + " normalizedEdges=" + validation.NormalizedEdges
            + " issues=" + validation.Issues.Count + " order=[" + string.Join(",", validation.Order) + "]");
        System.Console.WriteLine("[probe-workflow] requirements capabilities=[" + string.Join(",", validation.Requirements.Capabilities)
            + "] permissions=[" + string.Join(",", validation.Requirements.Permissions)
            + "] effects=[" + string.Join(",", validation.Requirements.Effects)
            + "] resources=[" + string.Join(",", validation.Requirements.Resources)
            + "] approvals=[" + string.Join(",", validation.Requirements.Approvals)
            + "] contractApproval=[" + string.Join(",", validation.Requirements.ContractApproval)
            + "] unresolved=[" + string.Join(",", validation.Requirements.Unresolved) + "]");
        foreach (var availability in validation.Availability)
            System.Console.WriteLine("[probe-workflow] availability " + availability.Capability
                + " available=" + (availability.Available ? "true" : "false")
                + " testOnly=" + (availability.TestOnly ? "true" : "false")
                + " reason=" + (availability.Reason ?? "-"));
        foreach (var issue in validation.Issues)
            System.Console.WriteLine("[probe-workflow] issue [" + issue.Severity + "] " + issue.Code + ": " + issue.Message);

        if (validation.WorkflowId != "wf-cli-system-info" || validation.WorkflowRevision != 1)
            return await FailAsync("validate returned unexpected workflowId/workflowRevision");
        if (!validation.Valid || !validation.Runnable || validation.ErrorCount != 0)
            return await FailAsync("system-info fixture must validate as valid/runnable with errorCount=0");
        if (validation.Order.Count == 0 || !validation.Order.Contains("info"))
            return await FailAsync("validate order missing info node");
        if (!validation.Requirements.Capabilities.Contains("kitx.system.info@1"))
            return await FailAsync("requirements.capabilities missing kitx.system.info@1");
        if (!validation.Availability.Any(a => a.Capability == "kitx.system.info@1" && a.Available))
            return await FailAsync("availability missing available kitx.system.info@1");
        var authorizationPlan = validation.AuthorizationPlan;
        if (authorizationPlan is null)
            return await FailAsync("validate returned no authorizationPlan: " + (validation.AuthorizationPlanError ?? "(no error)"));
        System.Console.WriteLine("[probe-workflow] authorizationPlan schema=" + authorizationPlan.Schema + " planDigest=" + authorizationPlan.PlanDigest
            + " workflowId=" + authorizationPlan.WorkflowId + " workflowRevision=" + authorizationPlan.WorkflowRevision
            + " empty=" + authorizationPlan.Empty + " entries=" + authorizationPlan.Entries.Count + " gated=[" + string.Join(",", authorizationPlan.Gated) + "]");
        foreach (var entry in authorizationPlan.Entries)
            System.Console.WriteLine("[probe-workflow] plan entry " + entry.Capability + " resources=[" + string.Join(",", entry.Resources)
                + "] maxCalls=" + entry.MaxCalls + " requireApproval=" + entry.RequireApproval);
        if (authorizationPlan.Schema != "kitx.workflow-authorization-plan/1" || authorizationPlan.WorkflowId != validation.WorkflowId
            || authorizationPlan.WorkflowRevision != validation.WorkflowRevision || authorizationPlan.Empty
            || authorizationPlan.Entries.Count != 1 || authorizationPlan.Entries[0].Capability != "kitx.system.info@1"
            || authorizationPlan.Entries[0].MaxCalls != 2 || authorizationPlan.Entries[0].RequireApproval
            || authorizationPlan.Gated.Count != 0 || string.IsNullOrEmpty(authorizationPlan.PlanDigest))
            return await FailAsync("system-info authorizationPlan shape unexpected");

        using var inputsDocument = JsonDocument.Parse(WorkflowExamples.SystemInfoInputsJson);
        NodeWorkflowRunStartResult? started = null;
        NodeIpcException? startError = null;
        try
        {
            started = await session.StartWorkflowRunAsync(
                new NodeWorkflowRunStartRequest(definition, inputsDocument.RootElement.Clone(),
                    AuthorizationPlanDigest: cli.UsesDevTestIdentity ? authorizationPlan.PlanDigest : null), timeout.Token);
        }
        catch (NodeIpcException exception)
        {
            startError = exception;
        }
        catch (Exception exception)
        {
            return await FailAsync("run.start(kind=workflow) unexpected failure: " + ConsoleStartupSession.DescribeError(exception));
        }

        if (!cli.UsesDevTestIdentity)
        {
            var startErrorText = startError is null
                ? ""
                : startError.Code + " " + startError.Message + " " + (startError.Error?.Details?.GetRawText() ?? string.Empty);
            if (startError is not null)
            {
                System.Console.WriteLine("[probe-workflow] u-local expected error: run.start failed code=" + startError.Code
                    + " message=" + startError.Message + " details=" + (startError.Error?.Details?.GetRawText() ?? "-"));
                if (!startErrorText.Contains("permission", StringComparison.OrdinalIgnoreCase)
                    && !startErrorText.Contains("denied", StringComparison.OrdinalIgnoreCase))
                    return await FailAsync("u-local run.start failed but not with a permission error: " + startErrorText);
                System.Console.WriteLine("[probe-workflow] PASS (u-local expected permission failure; no workflow execution)");
                await session.DisconnectAsync(timeout.Token);
                return 0;
            }
            if (started is null)
                return await FailAsync("u-local run.start returned neither result nor error");

            NodeAgentRunStatus? deniedTerminal = null;
            for (var attempt = 0; attempt < 150; attempt++)
            {
                await Task.Delay(100, timeout.Token);
                try
                {
                    var s = await session.GetWorkflowRunStatusAsync(started.RunId, timeout.Token);
                    if (IsTerminalWorkflowStatus(s.Status)) { deniedTerminal = s; break; }
                }
                catch (Exception exception)
                {
                    return await FailAsync("u-local run.status failed: " + ConsoleStartupSession.DescribeError(exception));
                }
            }
            if (deniedTerminal is null)
                return await FailAsync("u-local workflow did not reach a terminal state");
            var deniedText = (deniedTerminal.Error ?? "") + " " + (deniedTerminal.ErrorDetail?.GetRawText() ?? "");
            System.Console.WriteLine("[probe-workflow] u-local run.status: status=" + deniedTerminal.Status
                + " exitCode=" + (deniedTerminal.ExitCode?.ToString() ?? "-") + " error=" + deniedText);
            if (deniedTerminal.Status == "succeeded" || deniedTerminal.ExitCode == 0)
                return await FailAsync("u-local workflow unexpectedly succeeded");
            if (!deniedText.Contains("permission", StringComparison.OrdinalIgnoreCase)
                && !deniedText.Contains("denied", StringComparison.OrdinalIgnoreCase))
                return await FailAsync("u-local workflow failed without a permission error: " + deniedText);
            System.Console.WriteLine("[probe-workflow] PASS (u-local expected permission failure)");
            await session.DisconnectAsync(timeout.Token);
            return 0;
        }

        if (startError is not null)
            return await FailAsync("dev-test run.start(kind=workflow) failed: " + ConsoleStartupSession.DescribeError(startError));
        if (started is null)
            return await FailAsync("run.start(kind=workflow) returned null");
        System.Console.WriteLine("[probe-workflow] run.start: runId=" + started.RunId + " traceId=" + started.TraceId
            + " status=" + started.Status + " workflowId=" + (started.WorkflowId ?? "-")
            + " workflowRevision=" + (started.WorkflowRevision?.ToString() ?? "-")
            + " authorizationPlanDigest=" + (started.AuthorizationPlanDigest ?? "-")
            + " authorizationGrants=" + started.AuthorizationGrants);
        if (started.WorkflowId != validation.WorkflowId || started.WorkflowRevision != validation.WorkflowRevision)
            return await FailAsync("run.start workflowId/workflowRevision mismatch");
        if (started.AuthorizationPlanDigest != authorizationPlan.PlanDigest || started.AuthorizationGrants <= 0
            || started.AuthorizationGrants != authorizationPlan.Entries.Count)
            return await FailAsync("dev-test run.start must consent with planDigest and install authorizationGrants == entries count");

        NodeAgentRunStatus? terminal = null;
        for (var attempt = 0; attempt < 200; attempt++)
        {
            await Task.Delay(100, timeout.Token);
            try
            {
                var status = await session.GetWorkflowRunStatusAsync(started.RunId, timeout.Token);
                if (IsTerminalWorkflowStatus(status.Status))
                {
                    terminal = status;
                    break;
                }
            }
            catch (Exception exception)
            {
                return await FailAsync("run.status failed: " + ConsoleStartupSession.DescribeError(exception));
            }
        }
        if (terminal is null)
            return await FailAsync("workflow did not reach a terminal state");
        System.Console.WriteLine("[probe-workflow] run.status: kind=" + (terminal.Kind ?? "-")
            + " status=" + terminal.Status + " exitCode=" + (terminal.ExitCode?.ToString() ?? "-")
            + " pendingApprovals=" + terminal.PendingApprovals + " stepCount=" + (terminal.StepCount?.ToString() ?? "-")
            + " steps=" + (terminal.Steps?.Count.ToString() ?? "-") + " error=" + (terminal.Error ?? terminal.ErrorDetail?.GetRawText() ?? "-"));
        if (terminal.Kind != "workflow" || terminal.Status != "succeeded" || terminal.ExitCode != 0)
            return await FailAsync("dev-test workflow must end kind=workflow status=succeeded exitCode=0");
        if (terminal.Steps is null || terminal.Steps.Count == 0)
            return await FailAsync("run.status has no steps");
        if (terminal.StepCount is not null && terminal.StepCount != terminal.Steps.Count)
            return await FailAsync("stepCount does not match steps.length");
        foreach (var step in terminal.Steps)
            System.Console.WriteLine("[probe-workflow] step " + step.NodeId + " status=" + step.Status
                + " durationMs=" + (step.DurationMs?.ToString() ?? "-")
                + " errorCode=" + (step.ErrorCode ?? "-") + " capability=" + (step.Capability ?? "-")
                + " skippedReason=" + (step.SkippedReason ?? "-"));
        if (!terminal.Steps.Any(s => s.NodeId == "info" && s.Status == "succeeded"))
            return await FailAsync("steps missing succeeded info node");

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null)
            return await FailAsync("grants.list failed after terminal");
        var planGrantsAfter = session.Grants.Grants.Where(g => g.GrantId.StartsWith("grant-workflow-plan-", StringComparison.Ordinal)).ToList();
        System.Console.WriteLine("[probe-workflow] plan grants after terminal: " + planGrantsAfter.Count + " revoked="
            + planGrantsAfter.Count(g => g.RevokedAtUnixMs is not null) + "/" + planGrantsAfter.Count);
        if (planGrantsAfter.Count != started.AuthorizationGrants || planGrantsAfter.Any(g => g.RevokedAtUnixMs is null))
            return await FailAsync("dev-test plan grants must all be revoked after terminal");

        NodeWorkflowTraceResult trace;
        try
        {
            trace = await session.GetWorkflowTraceAsync(started.RunId, null, 50, timeout.Token);
        }
        catch (Exception exception)
        {
            return await FailAsync("run.trace failed: " + ConsoleStartupSession.DescribeError(exception));
        }
        System.Console.WriteLine("[probe-workflow] run.trace: available=" + (trace.Available ? "true" : "false")
            + " reason=" + (trace.Reason ?? "-") + " total=" + trace.Total + " returned=" + trace.Returned
            + " truncated=" + (trace.Truncated ? "true" : "false") + " afterSeq=" + (trace.AfterSeq?.ToString() ?? "-")
            + " events=" + trace.Events.Count + " redactionPolicy=" + (trace.RedactionInfo?.Policy ?? "-")
            + " redactionFields=" + (trace.RedactionInfo?.Fields.Count.ToString() ?? "-"));
        if (!trace.Available || trace.Events.Count == 0)
            return await FailAsync("run.trace must be available with events after succeeded workflow");
        if (trace.Redaction is null)
            return await FailAsync("run.trace available but no redaction report");
        if (trace.Events.Any(e => e.Seq <= 0))
            return await FailAsync("trace event seq must be positive");
        for (var i = 1; i < trace.Events.Count; i++)
            if (trace.Events[i].Seq <= trace.Events[i - 1].Seq)
                return await FailAsync("trace events are not strictly increasing by seq");

        foreach (var evt in trace.Events.Take(8))
            System.Console.WriteLine("[probe-workflow] trace seq=" + evt.Seq + " kind=" + evt.Kind
                + " nodeId=" + (evt.NodeId ?? "-") + " capability=" + (evt.Capability ?? "-")
                + " detailDigest=" + (evt.DetailDigest ?? "-")
                + " detailLen=" + (evt.Detail?.GetRawText().Length.ToString() ?? "-"));

        // Verify afterSeq paging: a small first page must not include the next page's events.
        var firstPage = await session.GetWorkflowTraceAsync(started.RunId, null, 2, timeout.Token);
        if (!firstPage.Available || firstPage.Events.Count == 0 || firstPage.Returned > 2)
            return await FailAsync("trace afterSeq paging: invalid first small page");
        if (firstPage.Total > firstPage.Events.Count && !firstPage.Truncated)
            return await FailAsync("trace first page with more remaining must be truncated=true");
        if (firstPage.Total > firstPage.Events.Count)
        {
            var nextPage = await session.GetWorkflowTraceAsync(started.RunId, firstPage.Events[^1].Seq, 2, timeout.Token);
            System.Console.WriteLine("[probe-workflow] trace afterSeq=" + firstPage.Events[^1].Seq
                + " -> returned=" + nextPage.Returned + " total=" + nextPage.Total
                + " truncated=" + (nextPage.Truncated ? "true" : "false")
                + " firstSeq=" + (nextPage.Events.Count > 0 ? nextPage.Events[0].Seq.ToString() : "-"));
            if (nextPage.Available && nextPage.Events.Count > 0 && nextPage.Events[0].Seq <= firstPage.Events[^1].Seq)
                return await FailAsync("trace afterSeq did not advance past the previous page");
        }

        System.Console.WriteLine("[probe-workflow] PASS: validate -> run.start kind=workflow -> succeeded exitCode=0 -> steps -> trace available/redaction -> afterSeq paging");
        await session.DisconnectAsync(timeout.Token);
        return 0;
    }

    private static bool IsTerminalWorkflowStatus(string? status) =>
        status is "succeeded" or "partial_failure" or "failed" or "cancelled" or "deadline_exceeded" or "budget_exceeded" or "invalid";

    // ------------------------------------------------------------------ --probe-workflow-approval (real scenario-wallpaper approval)

    /// <summary>
    /// --probe-workflow-approval (requires KITX_CONSOLE_SMOKE=1 + --dev-test-identity +
    /// --dev-test-scenarios): real dev-test scenario-wallpaper workflow after round27/28.
    /// Validate authorizationPlan -> run.start with planDigest (authorizationGrants=2) ->
    /// pending workflow approval card with eligible authorizationScope -> run.authorize gated
    /// grant -> approvals.resolve approve -> terminal succeeded exit0, steps approve/wallpaper
    /// succeeded, trace approval.decided + node.succeeded(wallpaper) + run.finished, audit
    /// Allow exactly 1, plan+card grants revoked. Then a second run (also planDigest) is denied:
    /// failed workflow.approval_denied, no new Allow.
    /// </summary>
    public static async Task<int> RunWorkflowApprovalProbeAsync(AppCli cli)
    {
        var nodePath = cli.ResolveNodePath();
        if (string.IsNullOrWhiteSpace(nodePath))
        {
            System.Console.Error.WriteLine("[probe-workflow-approval] no node path: pass --node <path> or set KITX_NODE_PATH.");
            return 2;
        }

        System.Console.WriteLine("[probe-workflow-approval] node=" + nodePath);
        System.Console.WriteLine("[probe-workflow-approval] identity=DEV/TEST via --identity " + (cli.DevTestIdentityLabel ?? "?")
            + " · scenarios=DEV/TEST opt-in (" + (cli.DevTestScenarios ? "with-scenario-providers + grant-resource media:image/*" : "OFF") + ")");

        await using var session = new ConsoleStartupSession();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(60));
        if (!await session.ConnectAsync(cli.CreateNodeOptions(nodePath), timeout.Token))
        {
            System.Console.Error.WriteLine("[probe-workflow-approval] connect failed: " + (session.LastErrorText ?? "unknown"));
            return 1;
        }

        var ready = session.ReadyInfo;
        System.Console.WriteLine("[probe-workflow-approval] ready principal=" + (ready?.Principal?.Kind ?? "?") + "/" + (ready?.Principal?.Id ?? "?")
            + " grants=" + (ready?.GrantCount?.ToString() ?? "?")
            + " isolatedTestIdentity=" + (ready?.IsolatedTestIdentity ?? false));

        async Task<int> FailAsync(string message)
        {
            System.Console.WriteLine("[probe-workflow-approval][FAIL] " + message);
            await session.DisconnectAsync(timeout.Token);
            return 1;
        }

        async Task<NodeApprovalView?> WaitForPendingCardAsync(string runId)
        {
            for (var attempt = 0; attempt < 200; attempt++)
            {
                await Task.Delay(100, timeout.Token);
                var status = await session.GetWorkflowRunStatusAsync(runId, timeout.Token);
                if (status.PendingApprovals > 0)
                {
                    await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "pending", RunId: runId, Limit: 20), timeout.Token);
                    return session.Approvals?.Approvals.FirstOrDefault(a => a.RunId == runId && a.Status == "pending");
                }
                if (IsTerminalWorkflowStatus(status.Status))
                    return null;
            }
            return null;
        }

        async Task<NodeAgentRunStatus?> WaitForTerminalAsync(string runId)
        {
            for (var attempt = 0; attempt < 200; attempt++)
            {
                await Task.Delay(100, timeout.Token);
                var status = await session.GetWorkflowRunStatusAsync(runId, timeout.Token);
                if (IsTerminalWorkflowStatus(status.Status))
                    return status;
            }
            return null;
        }

        async Task<List<NodeWorkflowTraceEvent>> LoadAllTraceAsync(string runId)
        {
            var events = new List<NodeWorkflowTraceEvent>();
            NodeWorkflowTraceResult? page = null;
            long? afterSeq = null;
            for (var pageIndex = 0; pageIndex < 50; pageIndex++)
            {
                page = await session.GetWorkflowTraceAsync(runId, afterSeq, 200, timeout.Token);
                if (!page.Available)
                    break;
                events.AddRange(page.Events);
                if (page.Total <= events.Count || page.Events.Count == 0)
                    break;
                afterSeq = page.Events[^1].Seq;
            }
            System.Console.WriteLine("[probe-workflow-approval] trace load runId=" + runId + " pages up to 50 -> events=" + events.Count
                + " lastAvailable=" + (page?.Available ?? false) + " truncated=" + (page?.Truncated ?? false)
                + " total=" + (page?.Total ?? 0) + " redaction=" + (page?.Redaction is not null ? "present" : "missing"));
            return events;
        }

        if (!cli.UsesDevTestIdentity || !cli.DevTestScenarios)
            return await FailAsync("probe-workflow-approval requires --dev-test-identity <label> and --dev-test-scenarios");
        if (ready?.IsolatedTestIdentity != true || (ready.GrantCount ?? 0) < 1)
            return await FailAsync("expected isolated test identity ready (isolatedTestIdentity=true, grants>=1)");

        using var definitionDocument = JsonDocument.Parse(WorkflowExamples.ScenarioWallpaperJson);
        var definition = definitionDocument.RootElement.Clone();

        NodeWorkflowValidateResult validation;
        try
        {
            validation = await session.ValidateWorkflowAsync(definition, timeout.Token);
        }
        catch (Exception exception)
        {
            return await FailAsync("workflow.validate failed: " + ConsoleStartupSession.DescribeError(exception));
        }
        System.Console.WriteLine("[probe-workflow-approval] validate workflowId=" + validation.WorkflowId
            + " workflowRevision=" + validation.WorkflowRevision + " valid=" + (validation.Valid ? "true" : "false")
            + " runnable=" + (validation.Runnable ? "true" : "false") + " errorCount=" + validation.ErrorCount
            + " warningCount=" + validation.WarningCount + " issues=" + validation.Issues.Count
            + " order=[" + string.Join(",", validation.Order) + "]");
        foreach (var availability in validation.Availability)
            System.Console.WriteLine("[probe-workflow-approval] availability " + availability.Capability
                + " available=" + (availability.Available ? "true" : "false")
                + " testOnly=" + (availability.TestOnly ? "true" : "false")
                + " reason=" + (availability.Reason ?? "-"));
        foreach (var issue in validation.Issues)
            System.Console.WriteLine("[probe-workflow-approval] issue [" + issue.Severity + "] " + issue.Code + ": " + issue.Message);

        if (validation.WorkflowId != "wf-cli-scenario-wallpaper" || validation.WorkflowRevision != 1
            || !validation.Valid || !validation.Runnable || validation.ErrorCount != 0)
            return await FailAsync("scenario-wallpaper validate expected wf-cli-scenario-wallpaper rev1 valid/runnable/errorCount0");
        if (!validation.Requirements.Capabilities.Any(c => c.Contains("set-wallpaper", StringComparison.Ordinal)))
            return await FailAsync("validation requirements missing set-wallpaper capability");
        if (!validation.Availability.Any(a => a.Capability.Contains("set-wallpaper", StringComparison.Ordinal) && a.Available))
            return await FailAsync("validation availability did not expose an available set-wallpaper provider (scenario opt-in missing?)");
        var authorizationPlan = validation.AuthorizationPlan;
        if (authorizationPlan is null)
            return await FailAsync("scenario-wallpaper validate returned no authorizationPlan: " + (validation.AuthorizationPlanError ?? "(no error)"));
        System.Console.WriteLine("[probe-workflow-approval] authorizationPlan planDigest=" + authorizationPlan.PlanDigest
            + " empty=" + authorizationPlan.Empty + " entries=[" + string.Join(",", authorizationPlan.Entries.Select(e => e.Capability))
            + "] gated=[" + string.Join(",", authorizationPlan.Gated) + "]");
        if (authorizationPlan.Entries.Count != 2
            || !authorizationPlan.Entries.Select(e => e.Capability).OrderBy(c => c, StringComparer.Ordinal)
                .SequenceEqual(new[] { "kitx.gallery.latest-image@1", "kitx.image.style-transfer@1" })
            || !authorizationPlan.Gated.SequenceEqual(new[] { "kitx.desktop.set-wallpaper@1" })
            || string.IsNullOrEmpty(authorizationPlan.PlanDigest))
            return await FailAsync("scenario authorizationPlan entries/gated/digest mismatch");

        var started = await session.StartWorkflowRunAsync(new NodeWorkflowRunStartRequest(
            definition, AuthorizationPlanDigest: authorizationPlan.PlanDigest), timeout.Token);
        System.Console.WriteLine("[probe-workflow-approval] run.start(approve) runId=" + started.RunId + " traceId=" + started.TraceId
            + " status=" + started.Status + " workflowId=" + (started.WorkflowId ?? "-")
            + " workflowRevision=" + (started.WorkflowRevision?.ToString() ?? "-")
            + " authorizationPlanDigest=" + (started.AuthorizationPlanDigest ?? "-")
            + " authorizationGrants=" + started.AuthorizationGrants);
        if (started.AuthorizationPlanDigest != authorizationPlan.PlanDigest || started.AuthorizationGrants <= 0
            || started.AuthorizationGrants != authorizationPlan.Entries.Count)
            return await FailAsync("dev-test approval run.start must use planDigest and install authorizationGrants == entries count");

        var approveCard = await WaitForPendingCardAsync(started.RunId);
        if (approveCard is null)
            return await FailAsync("no pending workflow approval card for the approve run");
        var material = approveCard.Workflow;
        if (material is null)
            return await FailAsync("workflow approval card has no sanitized workflow material");
        System.Console.WriteLine("[probe-workflow-approval] approve card: approvalId=" + approveCard.ApprovalId
            + " source=" + approveCard.Source + " kind=" + approveCard.Kind + " nodeId=" + (approveCard.NodeId ?? "-")
            + " capability=" + (approveCard.Capability ?? "-") + " authorizationScope=" + (approveCard.AuthorizationScope is null ? "null" : "non-null")
            + " requiresApproval=" + (approveCard.RequiresApproval ? "true" : "false")
            + " materialDigest=" + (material.MaterialDigest ?? "-")
            + " gates=[" + string.Join(",", material.Gates) + "] permissions=[" + string.Join(",", material.Permissions)
            + "] effects=[" + string.Join(",", material.Effects) + "] inputs=" + material.Inputs.Count
            + " resources=" + material.Resources.Count + " promptLen=" + (material.Prompt?.Length ?? 0));
        if (approveCard.Source != "workflow" || approveCard.Kind != "workflow_approval" || approveCard.Status != "pending")
            return await FailAsync("pending workflow approval card source/kind/status mismatch");
        if (approveCard.Capability != "kitx.desktop.set-wallpaper@1" || approveCard.NodeId != "approve")
            return await FailAsync("workflow approval card capability/nodeId mismatch");
        if (approveCard.AuthorizationScope is not { Eligible: true } workflowScope
            || !workflowScope.Capabilities.SequenceEqual(new[] { "kitx.desktop.set-wallpaper@1" })
            || workflowScope.MaxCalls != 1 || workflowScope.Resources.Count != 1
            || workflowScope.Resources[0].Spec != "media:image/*")
            return await FailAsync("workflow approval card must expose eligible gated authorizationScope (set-wallpaper, maxCalls=1)");
        if (string.IsNullOrEmpty(approveCard.CardDigest) || string.IsNullOrEmpty(material.Prompt)
            || string.IsNullOrEmpty(material.MaterialDigest) || material.Gates.Count == 0
            || material.Permissions.Count == 0 || material.Effects.Count == 0
            || material.Inputs.Count == 0 || material.Resources.Count == 0)
            return await FailAsync("workflow approval material incomplete (prompt/gates/permissions/effects/inputs/resources/materialDigest)");

        // round27 workflow authorization: eligible card -> run.authorize gated narrow grant,
        // then approvals.resolve approve (two keys). This is not the old approve-only path.
        var authorization = await session.AuthorizeRunAsync(started.RunId, approveCard.ApprovalId, approveCard.CardDigest, timeout.Token);
        System.Console.WriteLine("[probe-workflow-approval] run.authorize: grantId=" + authorization.GrantId + " reused=" + authorization.Reused
            + " capabilities=[" + string.Join(",", authorization.Capabilities) + "] requireApproval=" + authorization.Constraints.RequireApproval
            + " maxCalls=" + authorization.Constraints.MaxCalls + " subject=" + (authorization.Subject?.Kind ?? "-") + "/" + (authorization.Subject?.Id ?? "-"));
        if (!authorization.GrantId.StartsWith("grant-workflow-", StringComparison.Ordinal)
            || authorization.GrantId.StartsWith("grant-workflow-plan-", StringComparison.Ordinal) || authorization.Reused
            || !authorization.Capabilities.SequenceEqual(new[] { "kitx.desktop.set-wallpaper@1" })
            || !authorization.Constraints.RequireApproval || authorization.Constraints.MaxCalls != 1
            || authorization.Resources.Count != 1 || authorization.Resources[0].Spec != "media:image/*"
            || authorization.Subject?.Kind != "local_user" || authorization.Subject?.Id != ready?.Principal?.Id)
            return await FailAsync("workflow run.authorize gated grant shape mismatch");
        var approved = await session.ResolveApprovalAsync(
            approveCard.ApprovalId, "approve", "console workflow approval probe approve", approveCard.CardDigest, timeout.Token);
        System.Console.WriteLine("[probe-workflow-approval] approve resolve: status=" + approved.Status
            + " decision=" + (approved.Decision ?? "-") + " scope=" + approved.Scope
            + " resolvedBy=" + approved.ResolvedBy + " alreadyResolved=" + (approved.AlreadyResolved ? "true" : "false"));
        if (approved.Status != "approved" || approved.Decision != "approve" || approved.AlreadyResolved)
            return await FailAsync("approvals.resolve approve did not return approved/approve/alreadyResolved=false");

        var approvedTerminal = await WaitForTerminalAsync(started.RunId);
        if (approvedTerminal is null)
            return await FailAsync("approved scenario workflow did not reach terminal");
        System.Console.WriteLine("[probe-workflow-approval] approve terminal: kind=" + (approvedTerminal.Kind ?? "-")
            + " status=" + approvedTerminal.Status + " exitCode=" + (approvedTerminal.ExitCode?.ToString() ?? "-")
            + " pendingApprovals=" + approvedTerminal.PendingApprovals + " steps=" + (approvedTerminal.Steps?.Count.ToString() ?? "-")
            + " error=" + (approvedTerminal.Error ?? approvedTerminal.ErrorDetail?.GetRawText() ?? "-"));
        if (approvedTerminal.Kind != "workflow" || approvedTerminal.Status != "succeeded" || approvedTerminal.ExitCode != 0
            || approvedTerminal.PendingApprovals != 0)
            return await FailAsync("approved scenario workflow must be kind=workflow succeeded exitCode=0 pendingApprovals=0");
        if (approvedTerminal.Steps is null || approvedTerminal.Steps.Count == 0)
            return await FailAsync("approved workflow has no steps");
        foreach (var step in approvedTerminal.Steps)
            System.Console.WriteLine("[probe-workflow-approval] approved step " + step.NodeId + " status=" + step.Status
                + " durationMs=" + (step.DurationMs?.ToString() ?? "-") + " errorCode=" + (step.ErrorCode ?? "-")
                + " capability=" + (step.Capability ?? "-") + " skippedReason=" + (step.SkippedReason ?? "-"));
        var approveStep = approvedTerminal.Steps.FirstOrDefault(s => s.NodeId == "approve");
        var wallpaperStep = approvedTerminal.Steps.FirstOrDefault(s => s.NodeId == "wallpaper");
        if (approveStep?.Status != "succeeded")
            return await FailAsync("approved workflow steps.approve must be succeeded");
        if (wallpaperStep?.Status != "succeeded" || wallpaperStep.Capability != "kitx.desktop.set-wallpaper@1")
            return await FailAsync("approved workflow steps.wallpaper must be succeeded with kitx.desktop.set-wallpaper@1");

        await session.RefreshAuditAsync(200, 0, timeout.Token);
        if (session.Audit is null)
            return await FailAsync("audit.list failed after approved workflow");
        var approvedAllows = session.Audit.Records.Where(r =>
            r.Decision == "allow" && r.Capability == "kitx.desktop.set-wallpaper").ToList();
        System.Console.WriteLine("[probe-workflow-approval] approved audit.total=" + session.Audit.Total
            + " setWallpaperAllows=" + approvedAllows.Count);
        foreach (var record in approvedAllows)
            System.Console.WriteLine("  audit allow atMs=" + record.AtUnixMs + " capability=" + record.Capability + "@" + record.Major
                + " grantId=" + (record.GrantId ?? "-") + " traceId=" + (record.TraceId ?? "-") + " runId=" + (record.RunId ?? "-")
                + " principal=" + record.Principal.Kind + "/" + record.Principal.Id);
        if (approvedAllows.Count != 1)
            return await FailAsync("expected exactly 1 governance Allow for kitx.desktop.set-wallpaper after approved run, actual=" + approvedAllows.Count);

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null)
            return await FailAsync("grants.list failed after approved terminal");
        var workflowGrantsAfter = session.Grants.Grants.Where(g => g.GrantId.StartsWith("grant-workflow-", StringComparison.Ordinal)).ToList();
        System.Console.WriteLine("[probe-workflow-approval] workflow grants after terminal: " + workflowGrantsAfter.Count + " revoked="
            + workflowGrantsAfter.Count(g => g.RevokedAtUnixMs is not null) + "/" + workflowGrantsAfter.Count
            + " includesCardGrant=" + workflowGrantsAfter.Any(g => g.GrantId == authorization.GrantId));
        if (workflowGrantsAfter.Count != authorizationPlan.Entries.Count + 1
            || workflowGrantsAfter.Any(g => g.RevokedAtUnixMs is null)
            || !workflowGrantsAfter.Any(g => g.GrantId == authorization.GrantId))
            return await FailAsync("approved dev-test workflow must have all plan+card grants revoked after terminal");

        var approvedEvents = await LoadAllTraceAsync(started.RunId);
        if (!approvedEvents.Any(e => e.Kind == "approval.decided"))
            return await FailAsync("approved trace missing approval.decided");
        if (!approvedEvents.Any(e => e.Kind == "node.succeeded" && e.NodeId == "wallpaper"))
            return await FailAsync("approved trace missing node.succeeded for wallpaper");
        if (!approvedEvents.Any(e => e.Kind == "run.finished"))
            return await FailAsync("approved trace missing run.finished");
        System.Console.WriteLine("[probe-workflow-approval] approved trace: events=" + approvedEvents.Count
            + " kinds=[" + string.Join(",", approvedEvents.Select(e => e.Kind).Distinct()) + "]");

        // -------------------- second run: deny path --------------------
        var deniedRun = await session.StartWorkflowRunAsync(new NodeWorkflowRunStartRequest(
            definition, AuthorizationPlanDigest: authorizationPlan.PlanDigest), timeout.Token);
        System.Console.WriteLine("[probe-workflow-approval] run.start(deny) runId=" + deniedRun.RunId + " traceId=" + deniedRun.TraceId
            + " authorizationGrants=" + deniedRun.AuthorizationGrants);
        if (deniedRun.RunId == started.RunId)
            return await FailAsync("second scenario run unexpectedly reused the first runId");
        var denyCard = await WaitForPendingCardAsync(deniedRun.RunId);
        if (denyCard is null)
            return await FailAsync("no pending workflow approval card for the deny run");
        if (denyCard.Workflow is null || denyCard.AuthorizationScope is { Eligible: false })
            return await FailAsync("deny-run workflow card must present workflow material and an eligible (or absent) authorizationScope hint");
        var denied = await session.ResolveApprovalAsync(
            denyCard.ApprovalId, "deny", "console workflow approval probe deny", denyCard.CardDigest, timeout.Token);
        System.Console.WriteLine("[probe-workflow-approval] deny resolve: status=" + denied.Status
            + " decision=" + (denied.Decision ?? "-") + " alreadyResolved=" + (denied.AlreadyResolved ? "true" : "false"));
        if (denied.Status != "denied" || denied.Decision != "deny" || denied.AlreadyResolved)
            return await FailAsync("approvals.resolve deny did not return denied/deny/alreadyResolved=false");

        var deniedTerminal = await WaitForTerminalAsync(deniedRun.RunId);
        if (deniedTerminal is null)
            return await FailAsync("denied scenario workflow did not reach terminal");
        var deniedErrorCode = deniedTerminal.ErrorDetail is { ValueKind: JsonValueKind.Object } deniedError
            && deniedError.TryGetProperty("code", out var deniedErrorCodeProperty)
            && deniedErrorCodeProperty.ValueKind == JsonValueKind.String
            ? deniedErrorCodeProperty.GetString() : null;
        System.Console.WriteLine("[probe-workflow-approval] denied terminal: kind=" + (deniedTerminal.Kind ?? "-")
            + " status=" + deniedTerminal.Status + " exitCode=" + (deniedTerminal.ExitCode?.ToString() ?? "-")
            + " pendingApprovals=" + deniedTerminal.PendingApprovals + " errorCode=" + (deniedErrorCode ?? "-")
            + " error=" + (deniedTerminal.ErrorDetail?.GetRawText() ?? deniedTerminal.Error ?? "-"));
        if (deniedTerminal.Status != "failed" || deniedTerminal.ExitCode == 0
            || deniedTerminal.PendingApprovals != 0 || deniedErrorCode != "workflow.approval_denied")
            return await FailAsync("denied workflow must be failed, exitCode != 0, pending0, error.code=workflow.approval_denied");
        if (deniedTerminal.Steps is null)
            return await FailAsync("denied workflow has no steps");
        foreach (var step in deniedTerminal.Steps)
            System.Console.WriteLine("[probe-workflow-approval] denied step " + step.NodeId + " status=" + step.Status
                + " durationMs=" + (step.DurationMs?.ToString() ?? "-") + " errorCode=" + (step.ErrorCode ?? "-")
                + " capability=" + (step.Capability ?? "-") + " skippedReason=" + (step.SkippedReason ?? "-"));
        var deniedApproveStep = deniedTerminal.Steps.FirstOrDefault(s => s.NodeId == "approve");
        var deniedWallpaperStep = deniedTerminal.Steps.FirstOrDefault(s => s.NodeId == "wallpaper");
        if (deniedApproveStep?.Status != "failed")
            return await FailAsync("denied workflow steps.approve must be failed");
        if (deniedWallpaperStep?.Status == "succeeded")
            return await FailAsync("denied workflow must not have steps.wallpaper succeeded");

        await session.RefreshAuditAsync(200, 0, timeout.Token);
        if (session.Audit is null)
            return await FailAsync("audit.list failed after denied workflow");
        var deniedAllows = session.Audit.Records.Where(r =>
            r.Decision == "allow" && r.Capability == "kitx.desktop.set-wallpaper").ToList();
        System.Console.WriteLine("[probe-workflow-approval] denied audit.total=" + session.Audit.Total
            + " setWallpaperAllows=" + deniedAllows.Count + " (before deny=" + approvedAllows.Count + ")");
        if (deniedAllows.Count != approvedAllows.Count)
            return await FailAsync("denied workflow produced a new kitx.desktop.set-wallpaper Allow");

        var deniedEvents = await LoadAllTraceAsync(deniedRun.RunId);
        if (!deniedEvents.Any(e => e.Kind == "approval.decided"))
            return await FailAsync("denied trace missing approval.decided");
        if (deniedEvents.Any(e => e.Kind == "node.succeeded" && e.NodeId == "wallpaper"))
            return await FailAsync("denied trace must not contain node.succeeded for wallpaper");
        System.Console.WriteLine("[probe-workflow-approval] denied trace: events=" + deniedEvents.Count
            + " no wallpaper node.succeeded; kinds=[" + string.Join(",", deniedEvents.Select(e => e.Kind).Distinct()) + "]");

        System.Console.WriteLine("[probe-workflow-approval] PASS: real dev-test scenario-wallpaper validate plan -> run.start planDigest/authorizationGrants -> pending eligible authorizationScope -> run.authorize gated -> approvals.resolve approve -> succeeded exit0, wallpaper succeeded, audit Allow exactly 1, trace wallpaper node.succeeded/run.finished, plan+card grants revoked; deny -> failed exit!=0 workflow.approval_denied, no new Allow");
        await session.DisconnectAsync(timeout.Token);
        return 0;
    }

    // ------------------------------------------------------------------ --probe-workflow-cancel (real scenario-wallpaper pending cancel)

    /// <summary>
    /// --probe-workflow-cancel (requires KITX_CONSOLE_SMOKE=1 + --dev-test-identity +
    /// --dev-test-scenarios): real Node scenario-wallpaper workflow pending-cancel. Validate
    /// (testOnly providers available) -> run.start kind=workflow -> pending workflow approval card
    /// -> run.cancel (NOT approvals.resolve) -> assert cancel result kind=workflow / cancelled /
    /// cancelRequested / pendingApprovalsCancelled>=1 -> terminal kind=workflow cancelled
    /// exitCode=6 pendingApprovals=0 cancelRequested=true -> approval card status=cancelled ->
    /// steps has no wallpaper success -> zero governance Allow for set-wallpaper -> trace
    /// (redacted) has cancel/failure semantics and no wallpaper node.succeeded. Failure exit1.
    /// </summary>
    public static async Task<int> RunWorkflowCancelProbeAsync(AppCli cli)
    {
        var nodePath = cli.ResolveNodePath();
        if (string.IsNullOrWhiteSpace(nodePath))
        {
            System.Console.Error.WriteLine("[probe-workflow-cancel] no node path: pass --node <path> or set KITX_NODE_PATH.");
            return 2;
        }

        System.Console.WriteLine("[probe-workflow-cancel] node=" + nodePath);
        System.Console.WriteLine("[probe-workflow-cancel] identity=DEV/TEST via --identity " + (cli.DevTestIdentityLabel ?? "?")
            + " · scenarios=DEV/TEST opt-in (" + (cli.DevTestScenarios ? "with-scenario-providers + grant-resource media:image/*" : "OFF") + ")");

        await using var session = new ConsoleStartupSession();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(60));
        if (!await session.ConnectAsync(cli.CreateNodeOptions(nodePath), timeout.Token))
        {
            System.Console.Error.WriteLine("[probe-workflow-cancel] connect failed: " + (session.LastErrorText ?? "unknown"));
            return 1;
        }

        var ready = session.ReadyInfo;
        System.Console.WriteLine("[probe-workflow-cancel] ready principal=" + (ready?.Principal?.Kind ?? "?") + "/" + (ready?.Principal?.Id ?? "?")
            + " grants=" + (ready?.GrantCount?.ToString() ?? "?")
            + " isolatedTestIdentity=" + (ready?.IsolatedTestIdentity ?? false));

        async Task<int> FailAsync(string message)
        {
            System.Console.WriteLine("[probe-workflow-cancel][FAIL] " + message);
            await session.DisconnectAsync(timeout.Token);
            return 1;
        }

        async Task<NodeApprovalView?> WaitForPendingCardAsync(string runId)
        {
            for (var attempt = 0; attempt < 200; attempt++)
            {
                await Task.Delay(100, timeout.Token);
                var status = await session.GetWorkflowRunStatusAsync(runId, timeout.Token);
                if (status.PendingApprovals > 0)
                {
                    await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "pending", RunId: runId, Limit: 20), timeout.Token);
                    return session.Approvals?.Approvals.FirstOrDefault(a => a.RunId == runId && a.Status == "pending");
                }
                if (IsTerminalWorkflowStatus(status.Status))
                    return null;
            }
            return null;
        }

        async Task<NodeAgentRunStatus?> WaitForTerminalAsync(string runId)
        {
            for (var attempt = 0; attempt < 200; attempt++)
            {
                await Task.Delay(100, timeout.Token);
                var status = await session.GetWorkflowRunStatusAsync(runId, timeout.Token);
                if (IsTerminalWorkflowStatus(status.Status))
                    return status;
            }
            return null;
        }

        async Task<(List<NodeWorkflowTraceEvent> Events, NodeWorkflowTraceResult? Page)> LoadAllTraceAsync(string runId)
        {
            var events = new List<NodeWorkflowTraceEvent>();
            NodeWorkflowTraceResult? page = null;
            long? afterSeq = null;
            for (var pageIndex = 0; pageIndex < 50; pageIndex++)
            {
                page = await session.GetWorkflowTraceAsync(runId, afterSeq, 200, timeout.Token);
                if (!page.Available)
                    break;
                events.AddRange(page.Events);
                if (page.Total <= events.Count || page.Events.Count == 0)
                    break;
                afterSeq = page.Events[^1].Seq;
            }
            System.Console.WriteLine("[probe-workflow-cancel] trace load runId=" + runId + " pages up to 50 -> events=" + events.Count
                + " lastAvailable=" + (page?.Available ?? false) + " truncated=" + (page?.Truncated ?? false)
                + " total=" + (page?.Total ?? 0) + " redaction=" + (page?.Redaction is not null ? "present" : "missing"));
            return (events, page);
        }

        if (!cli.UsesDevTestIdentity || !cli.DevTestScenarios)
            return await FailAsync("probe-workflow-cancel requires --dev-test-identity <label> and --dev-test-scenarios");
        if (ready?.IsolatedTestIdentity != true || (ready.GrantCount ?? 0) < 1)
            return await FailAsync("expected isolated test identity ready (isolatedTestIdentity=true, grants>=1)");

        using var definitionDocument = JsonDocument.Parse(WorkflowExamples.ScenarioWallpaperJson);
        var definition = definitionDocument.RootElement.Clone();

        NodeWorkflowValidateResult validation;
        try
        {
            validation = await session.ValidateWorkflowAsync(definition, timeout.Token);
        }
        catch (Exception exception)
        {
            return await FailAsync("workflow.validate failed: " + ConsoleStartupSession.DescribeError(exception));
        }
        System.Console.WriteLine("[probe-workflow-cancel] validate workflowId=" + validation.WorkflowId
            + " workflowRevision=" + validation.WorkflowRevision + " valid=" + (validation.Valid ? "true" : "false")
            + " runnable=" + (validation.Runnable ? "true" : "false") + " errorCount=" + validation.ErrorCount
            + " warningCount=" + validation.WarningCount + " issues=" + validation.Issues.Count
            + " order=[" + string.Join(",", validation.Order) + "]");
        foreach (var availability in validation.Availability)
            System.Console.WriteLine("[probe-workflow-cancel] availability " + availability.Capability
                + " available=" + (availability.Available ? "true" : "false")
                + " testOnly=" + (availability.TestOnly ? "true" : "false")
                + " reason=" + (availability.Reason ?? "-"));

        if (validation.WorkflowId != "wf-cli-scenario-wallpaper" || validation.WorkflowRevision != 1
            || !validation.Valid || !validation.Runnable || validation.ErrorCount != 0)
            return await FailAsync("scenario-wallpaper validate expected wf-cli-scenario-wallpaper rev1 valid/runnable/errorCount0");
        if (!validation.Availability.Any(a => a.Capability == "kitx.desktop.set-wallpaper@1" && a.Available))
            return await FailAsync("validation availability did not expose an available set-wallpaper provider (scenario opt-in missing?)");

        var started = await session.StartWorkflowRunAsync(new NodeWorkflowRunStartRequest(definition), timeout.Token);
        System.Console.WriteLine("[probe-workflow-cancel] run.start runId=" + started.RunId + " traceId=" + started.TraceId
            + " status=" + started.Status + " workflowId=" + (started.WorkflowId ?? "-")
            + " workflowRevision=" + (started.WorkflowRevision?.ToString() ?? "-"));

        var card = await WaitForPendingCardAsync(started.RunId);
        if (card is null)
            return await FailAsync("no pending workflow approval card before cancel");
        System.Console.WriteLine("[probe-workflow-cancel] pending card: approvalId=" + card.ApprovalId
            + " source=" + card.Source + " kind=" + card.Kind + " nodeId=" + (card.NodeId ?? "-")
            + " capability=" + (card.Capability ?? "-")
            + " authorizationScope=" + (card.AuthorizationScope is null ? "null" : "non-null")
            + " status=" + card.Status + " materialDigest=" + (card.Workflow?.MaterialDigest ?? "-"));
        if (card.Source != "workflow" || card.Kind != "workflow_approval" || card.Status != "pending"
            || card.NodeId != "approve" || card.Capability != "kitx.desktop.set-wallpaper@1"
            || card.Workflow is null)
            return await FailAsync("pending workflow approval card preconditions mismatch");

        var pendingStatus = await session.GetWorkflowRunStatusAsync(started.RunId, timeout.Token);
        System.Console.WriteLine("[probe-workflow-cancel] pending run.status: kind=" + (pendingStatus.Kind ?? "-")
            + " status=" + pendingStatus.Status + " pendingApprovals=" + pendingStatus.PendingApprovals
            + " exitCode=" + (pendingStatus.ExitCode?.ToString() ?? "-"));
        if (pendingStatus.PendingApprovals < 1 || IsTerminalWorkflowStatus(pendingStatus.Status))
            return await FailAsync("workflow was not pending when cancel was requested");
        if (session.LastApprovalResolution is not null)
            return await FailAsync("probe expected no earlier approvals.resolve before run.cancel");

        // Pending workflow cancel path: call run.cancel only. Do NOT call approvals.resolve and do
        // not call run.authorize (round27 workflow card may expose an eligible authorizationScope
        // hint, but cancel-while-pending must not authorize it).
        var cancelled = await session.CancelWorkflowRunAsync(started.RunId, timeout.Token);
        System.Console.WriteLine("[probe-workflow-cancel] run.cancel response: kind=" + (cancelled.Kind ?? "-")
            + " runId=" + cancelled.RunId + " cancelled=" + (cancelled.Cancelled ? "true" : "false")
            + " cancelRequested=" + (cancelled.CancelRequested ? "true" : "false")
            + " pendingApprovalsCancelled=" + cancelled.PendingApprovalsCancelled
            + " status=" + cancelled.Status + " note=" + cancelled.Note);
        if (cancelled.RunId != started.RunId || cancelled.Kind != "workflow"
            || !cancelled.Cancelled || !cancelled.CancelRequested
            || cancelled.PendingApprovalsCancelled < 1)
            return await FailAsync("run.cancel response expected kind=workflow, cancelled=true, cancelRequested=true, pendingApprovalsCancelled>=1");
        if (session.LastApprovalResolution is not null)
            return await FailAsync("run.cancel path unexpectedly invoked approvals.resolve");

        var terminal = await WaitForTerminalAsync(started.RunId);
        if (terminal is null)
            return await FailAsync("cancelled workflow did not reach terminal");
        var terminalError = terminal.Error ?? terminal.ErrorDetail?.GetRawText();
        System.Console.WriteLine("[probe-workflow-cancel] cancelled terminal: kind=" + (terminal.Kind ?? "-")
            + " status=" + terminal.Status + " exitCode=" + (terminal.ExitCode?.ToString() ?? "-")
            + " pendingApprovals=" + terminal.PendingApprovals + " cancelRequested=" + (terminal.CancelRequested ? "true" : "false")
            + " steps=" + (terminal.Steps?.Count.ToString() ?? "-") + " error=" + (terminalError ?? "-"));
        if (terminal.Kind != "workflow" || terminal.Status != "cancelled" || terminal.ExitCode != 6
            || terminal.PendingApprovals != 0 || !terminal.CancelRequested)
            return await FailAsync("cancelled workflow terminal must be kind=workflow status=cancelled exitCode=6 pendingApprovals=0 cancelRequested=true");
        if (terminal.Steps is null || terminal.Steps.Count == 0)
            return await FailAsync("cancelled workflow has no steps");
        foreach (var step in terminal.Steps)
            System.Console.WriteLine("[probe-workflow-cancel] cancelled step " + step.NodeId + " status=" + step.Status
                + " durationMs=" + (step.DurationMs?.ToString() ?? "-") + " errorCode=" + (step.ErrorCode ?? "-")
                + " capability=" + (step.Capability ?? "-") + " skippedReason=" + (step.SkippedReason ?? "-"));
        var wallpaperStep = terminal.Steps.FirstOrDefault(s => s.NodeId == "wallpaper");
        if (wallpaperStep is null)
            return await FailAsync("cancelled workflow steps missing wallpaper step summary");
        if (wallpaperStep.Status == "succeeded"
            || terminal.Steps.Any(s => s.Status == "succeeded" && s.Capability == "kitx.desktop.set-wallpaper@1"))
            return await FailAsync("cancelled workflow must not have wallpaper succeeded");

        await session.RefreshAuditAsync(200, 0, timeout.Token);
        if (session.Audit is null)
            return await FailAsync("audit.list failed after cancelled workflow");
        var setWallpaperAudits = session.Audit.Records.Where(r => r.Capability == "kitx.desktop.set-wallpaper").ToList();
        var setWallpaperAllows = setWallpaperAudits.Where(r => r.Decision == "allow").ToList();
        System.Console.WriteLine("[probe-workflow-cancel] cancelled audit.total=" + session.Audit.Total
            + " setWallpaperAudits=" + setWallpaperAudits.Count + " setWallpaperAllows=" + setWallpaperAllows.Count);
        foreach (var record in setWallpaperAudits)
            System.Console.WriteLine("  audit " + record.Decision + " capability=" + record.Capability + "@" + record.Major
                + " grantId=" + (record.GrantId ?? "-") + " traceId=" + (record.TraceId ?? "-"));
        if (setWallpaperAllows.Count != 0)
            return await FailAsync("cancelled workflow produced a set-wallpaper Allow audit");

        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "all", RunId: started.RunId, Limit: 20), timeout.Token);
        var cancelledCard = session.Approvals?.Approvals.FirstOrDefault(a => a.ApprovalId == card.ApprovalId);
        System.Console.WriteLine("[probe-workflow-cancel] approval after cancel: status=" + (cancelledCard?.Status ?? "(missing)")
            + " resolutionDecision=" + (cancelledCard?.Resolution?.Decision ?? "-")
            + " resolvedBy=" + (cancelledCard?.Resolution?.ResolvedBy ?? "-")
            + " resolutionReason=" + (cancelledCard?.Resolution?.Reason ?? "-"));
        if (cancelledCard is null || cancelledCard.Status != "cancelled")
            return await FailAsync("pending workflow approval card status should be cancelled after run.cancel");
        await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "pending", RunId: started.RunId, Limit: 20), timeout.Token);
        if (session.Approvals is null || session.Approvals.Approvals.Count != 0)
            return await FailAsync("pending approvals should be empty after run.cancel");

        var (events, tracePage) = await LoadAllTraceAsync(started.RunId);
        if (tracePage is null || !tracePage.Available || events.Count == 0)
            return await FailAsync("cancelled workflow trace unavailable/empty");
        if (tracePage.Redaction is null)
            return await FailAsync("cancelled workflow trace missing redaction");
        if (events.Any(e => e.Kind == "node.succeeded" && e.NodeId == "wallpaper")
            || events.Any(e => e.Kind == "node.succeeded" && e.Capability == "kitx.desktop.set-wallpaper"))
            return await FailAsync("cancelled trace must not contain wallpaper node.succeeded");
        var cancelSemantics = events.Where(e => e.Kind is "node.cancelled" or "node.failed"
            || e.Kind.Contains("cancel", StringComparison.OrdinalIgnoreCase)).ToList();
        if (cancelSemantics.Count == 0)
            return await FailAsync("cancelled trace lacks cancel/failed semantics");
        var cancelEvidence = string.Join("\n", events.Select(e => e.Kind + " " + (e.Detail?.GetRawText() ?? string.Empty)));
        if (!cancelEvidence.Contains("workflow.approval_denied", StringComparison.Ordinal)
            && !cancelEvidence.Contains("cancel", StringComparison.OrdinalIgnoreCase))
            return await FailAsync("cancelled trace has node.cancelled/node.failed but no cancel or workflow.approval_denied evidence");
        if (!events.Any(e => e.Kind == "approval.decided"))
            return await FailAsync("cancelled trace missing approval.decided");
        if (!events.Any(e => e.Kind == "run.finished"))
            return await FailAsync("cancelled trace missing run.finished");
        System.Console.WriteLine("[probe-workflow-cancel] cancelled trace kinds=[" + string.Join(",", events.Select(e => e.Kind).Distinct()) + "]");
        foreach (var evt in cancelSemantics)
            System.Console.WriteLine("  trace " + evt.Kind + " nodeId=" + (evt.NodeId ?? "-") + " detail=" + (evt.Detail?.GetRawText() ?? "-"));

        System.Console.WriteLine("[probe-workflow-cancel] PASS: real scenario-wallpaper run.cancel while pending -> kind=workflow cancelled exitCode=6 pending0, approval=cancelled, no wallpaper executed, zero set-wallpaper Allow audit, trace cancel/failed semantics + redaction, no wallpaper success");
        await session.DisconnectAsync(timeout.Token);
        return 0;
    }

    // ------------------------------------------------------------------ --probe-workflow-plan (default u-local plan consent, system-info)

    /// <summary>
    /// --probe-workflow-plan (requires KITX_CONSOLE_SMOKE=1; default u-local, grants=0, no
    /// dev-test identity): real Node system-info workflow. validate returns the server-derived
    /// authorizationPlan -> the probe's explicit consent is the validated planDigest passed as
    /// run.start authorizationPlanDigest -> plan grants install (authorizationGrants>0) ->
    /// terminal succeeded exit0 steps -> governance Allow -> plan grants expired/revoked at
    /// terminal -> trace. Fail closed: no run.authorize is used; gated scope is not involved.
    /// </summary>
    public static async Task<int> RunWorkflowPlanProbeAsync(AppCli cli)
    {
        var nodePath = cli.ResolveNodePath();
        if (string.IsNullOrWhiteSpace(nodePath))
        {
            System.Console.Error.WriteLine("[probe-workflow-plan] no node path: pass --node <path> or set KITX_NODE_PATH.");
            return 2;
        }
        System.Console.WriteLine("[probe-workflow-plan] node=" + nodePath);
        System.Console.WriteLine("[probe-workflow-plan] identity=default u-local (no dev-test identity; production plan consent path)");

        await using var session = new ConsoleStartupSession();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(60));
        if (!await session.ConnectAsync(cli.CreateNodeOptions(nodePath), timeout.Token))
        {
            System.Console.Error.WriteLine("[probe-workflow-plan] connect failed: " + (session.LastErrorText ?? "unknown"));
            return 1;
        }
        var ready = session.ReadyInfo;
        System.Console.WriteLine("[probe-workflow-plan] ready principal=" + (ready?.Principal?.Kind ?? "?") + "/" + (ready?.Principal?.Id ?? "?")
            + " grants=" + (ready?.GrantCount?.ToString() ?? "?") + " isolatedTestIdentity=" + (ready?.IsolatedTestIdentity ?? false));

        async Task<int> FailAsync(string message)
        {
            System.Console.WriteLine("[probe-workflow-plan][FAIL] " + message);
            await session.DisconnectAsync(timeout.Token);
            return 1;
        }

        if (cli.UsesDevTestIdentity)
            return await FailAsync("probe-workflow-plan requires default u-local identity (do not pass --dev-test-identity)");
        if (ready?.Principal?.Id != "u-local" || ready.IsolatedTestIdentity == true || (ready.GrantCount ?? 0) != 0)
            return await FailAsync("expected default u-local with grants=0 and isolatedTestIdentity=false");

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null)
            return await FailAsync("grants.list failed before plan run");
        if (session.Grants.Grants.Count != 0 || session.Grants.Total != 0)
            return await FailAsync("production baseline must have zero Grants before plan consent");

        using var definitionDocument = JsonDocument.Parse(WorkflowExamples.SystemInfoJson);
        var definition = definitionDocument.RootElement.Clone();
        NodeWorkflowValidateResult validation;
        try
        {
            validation = await session.ValidateWorkflowAsync(definition, timeout.Token);
        }
        catch (Exception exception)
        {
            return await FailAsync("workflow.validate failed: " + ConsoleStartupSession.DescribeError(exception));
        }
        System.Console.WriteLine("[probe-workflow-plan] validate workflowId=" + validation.WorkflowId + " revision=" + validation.WorkflowRevision
            + " valid=" + validation.Valid + " runnable=" + validation.Runnable + " errorCount=" + validation.ErrorCount
            + " warningCount=" + validation.WarningCount + " issues=" + validation.Issues.Count);
        if (!validation.Valid || !validation.Runnable || validation.ErrorCount != 0
            || validation.WorkflowId != "wf-cli-system-info" || validation.WorkflowRevision != 1)
            return await FailAsync("system-info validate must be valid/runnable wf-cli-system-info rev1 errorCount0");
        if (!validation.Availability.Any(a => a.Capability == "kitx.system.info@1" && a.Available))
            return await FailAsync("availability missing available kitx.system.info@1");

        var plan = validation.AuthorizationPlan;
        if (plan is null)
            return await FailAsync("system-info validate returned no authorizationPlan: " + (validation.AuthorizationPlanError ?? "(no error)"));
        System.Console.WriteLine("[probe-workflow-plan] authorizationPlan schema=" + plan.Schema + " planDigest=" + plan.PlanDigest
            + " workflowId=" + plan.WorkflowId + " workflowRevision=" + plan.WorkflowRevision
            + " empty=" + (plan.Empty ? "true" : "false") + " entries=" + plan.Entries.Count + " gated=[" + string.Join(",", plan.Gated) + "]");
        foreach (var entry in plan.Entries)
            System.Console.WriteLine("[probe-workflow-plan] plan entry " + entry.Capability + " resources=[" + string.Join(",", entry.Resources)
                + "] maxCalls=" + entry.MaxCalls + " requireApproval=" + (entry.RequireApproval ? "true" : "false"));

        if (plan.Schema != "kitx.workflow-authorization-plan/1" || plan.WorkflowId != validation.WorkflowId
            || plan.WorkflowRevision != validation.WorkflowRevision || plan.Empty || plan.Entries.Count != 1
            || plan.Entries[0].Capability != "kitx.system.info@1" || plan.Entries[0].Resources.Count != 0
            || plan.Entries[0].MaxCalls != 2 || plan.Entries[0].RequireApproval || plan.Gated.Count != 0)
            return await FailAsync("system-info authorizationPlan shape mismatch (need one ungated kitx.system.info@1 entry maxCalls=2 requireApproval=false, gated=[])");
        if (string.IsNullOrEmpty(plan.PlanDigest) || !plan.PlanDigest.StartsWith("sha256:", StringComparison.Ordinal) || plan.PlanDigest.Length != 71)
            return await FailAsync("planDigest must be sha256:<64 hex>");

        System.Console.WriteLine("[probe-workflow-plan] consent: explicit planDigest (server-derived) -> run.start authorizationPlanDigest");
        using var inputsDocument = JsonDocument.Parse(WorkflowExamples.SystemInfoInputsJson);
        var started = await session.StartWorkflowRunAsync(new NodeWorkflowRunStartRequest(
            definition, inputsDocument.RootElement.Clone(), AuthorizationPlanDigest: plan.PlanDigest), timeout.Token);
        System.Console.WriteLine("[probe-workflow-plan] run.start runId=" + started.RunId + " traceId=" + started.TraceId
            + " status=" + started.Status + " workflowId=" + (started.WorkflowId ?? "-")
            + " authorizationPlanDigest=" + (started.AuthorizationPlanDigest ?? "-") + " authorizationGrants=" + started.AuthorizationGrants);
        if (started.AuthorizationPlanDigest != plan.PlanDigest || started.AuthorizationGrants <= 0
            || started.AuthorizationGrants != plan.Entries.Count || started.Status != "running")
            return await FailAsync("run.start with planDigest must echo the digest, report authorizationGrants>0 == entries, status=running");

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null)
            return await FailAsync("grants.list failed after plan start");
        var planGrantsBefore = session.Grants.Grants.Where(g => g.GrantId.StartsWith("grant-workflow-plan-", StringComparison.Ordinal)).ToList();
        System.Console.WriteLine("[probe-workflow-plan] grants after start: total=" + session.Grants.Total + " plan=" + planGrantsBefore.Count + " planIds=[" + string.Join(",", planGrantsBefore.Select(g => g.GrantId)) + "]");
        if (planGrantsBefore.Count != started.AuthorizationGrants)
            return await FailAsync("grants.list plan grant count != start.authorizationGrants");
        foreach (var grant in planGrantsBefore)
        {
            System.Console.WriteLine("[probe-workflow-plan] plan grant " + grant.GrantId + " caps=[" + string.Join(",", grant.Capabilities)
                + "] subject=" + (grant.Subject?.Kind ?? "-") + "/" + (grant.Subject?.Id ?? "-")
                + " resources=" + grant.Resources.Count + " requireApproval=" + (grant.Constraints.RequireApproval ? "true" : "false")
                + " maxCalls=" + (grant.Constraints.MaxCalls?.ToString() ?? "-") + " revokedAt=" + (grant.RevokedAtUnixMs?.ToString() ?? "null"));
            if (!grant.Capabilities.SequenceEqual(new[] { "kitx.system.info@1" }) || grant.Delegable
                || grant.Subject?.Kind != "local_user" || grant.Subject?.Id != "u-local"
                || grant.Constraints.RequireApproval || grant.Constraints.MaxCalls != 2
                || grant.RevokedAtUnixMs is not null)
                return await FailAsync("plan grant shape invalid: " + grant.GrantId);
        }

        NodeAgentRunStatus? terminal = null;
        for (var attempt = 0; attempt < 200; attempt++)
        {
            await Task.Delay(100, timeout.Token);
            var status = await session.GetWorkflowRunStatusAsync(started.RunId, timeout.Token);
            if (IsTerminalWorkflowStatus(status.Status)) { terminal = status; break; }
        }
        if (terminal is null) return await FailAsync("plan workflow did not reach terminal");
        System.Console.WriteLine("[probe-workflow-plan] terminal: kind=" + (terminal.Kind ?? "-") + " status=" + terminal.Status
            + " exitCode=" + (terminal.ExitCode?.ToString() ?? "-") + " pendingApprovals=" + terminal.PendingApprovals
            + " steps=" + (terminal.Steps?.Count.ToString() ?? "-") + " usage=" + (terminal.Usage?.GetRawText() ?? "-"));
        if (terminal.Kind != "workflow" || terminal.Status != "succeeded" || terminal.ExitCode != 0
            || terminal.PendingApprovals != 0 || terminal.Steps is null || terminal.Steps.Count == 0)
            return await FailAsync("plan workflow must end kind=workflow succeeded exitCode=0 with steps");
        foreach (var step in terminal.Steps)
            System.Console.WriteLine("[probe-workflow-plan] step " + step.NodeId + " status=" + step.Status + " capability=" + (step.Capability ?? "-"));
        if (!terminal.Steps.Any(s => s.NodeId == "info" && s.Status == "succeeded")
            || !terminal.Steps.Any(s => s.NodeId == "info_again" && s.Status == "succeeded"))
            return await FailAsync("plan workflow steps must include succeeded info and info_again");

        await session.RefreshAuditAsync(200, 0, timeout.Token);
        if (session.Audit is null) return await FailAsync("audit.list failed after plan workflow");
        var allows = session.Audit.Records.Where(r => r.Decision == "allow" && r.Capability == "kitx.system.info").ToList();
        System.Console.WriteLine("[probe-workflow-plan] audit.total=" + session.Audit.Total + " systemInfoAllows=" + allows.Count);
        foreach (var record in allows)
            System.Console.WriteLine("[probe-workflow-plan] audit allow capability=" + record.Capability + "@" + record.Major
                + " grantId=" + (record.GrantId ?? "-") + " traceId=" + (record.TraceId ?? "-") + " runId=" + (record.RunId ?? "-"));
        if (allows.Count == 0) return await FailAsync("expected at least one governance Allow after plan workflow");

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null) return await FailAsync("grants.list failed after terminal");
        var planGrantsAfter = session.Grants.Grants.Where(g => g.GrantId.StartsWith("grant-workflow-plan-", StringComparison.Ordinal)).ToList();
        System.Console.WriteLine("[probe-workflow-plan] grants after terminal: total=" + session.Grants.Total + " plan=" + planGrantsAfter.Count
            + " revoked=[" + string.Join(",", planGrantsAfter.Select(g => (g.RevokedAtUnixMs?.ToString() ?? "null"))) + "] usage=[" + string.Join(",", planGrantsAfter.Select(g => g.Usage.CallsUsed)) + "]");
        if (planGrantsAfter.Count != planGrantsBefore.Count
            || planGrantsAfter.Any(g => g.RevokedAtUnixMs is null || g.Usage.CallsUsed != 2))
            return await FailAsync("plan grants must all be revoked after terminal with callsUsed=2 (system.info used twice)");

        NodeWorkflowTraceResult trace;
        try { trace = await session.GetWorkflowTraceAsync(started.RunId, null, 200, timeout.Token); }
        catch (Exception exception) { return await FailAsync("run.trace failed: " + ConsoleStartupSession.DescribeError(exception)); }
        System.Console.WriteLine("[probe-workflow-plan] trace available=" + trace.Available + " events=" + trace.Events.Count
            + " total=" + trace.Total + " redaction=" + (trace.Redaction is not null ? "present" : "missing"));
        if (!trace.Available || trace.Events.Count == 0 || trace.Redaction is null
            || !trace.Events.Any(e => e.Kind == "run.finished")
            || !trace.Events.Any(e => e.Kind == "node.succeeded" && e.NodeId == "info_again"))
            return await FailAsync("plan workflow trace missing events/redaction/run.finished/info_again success");

        System.Console.WriteLine("[probe-workflow-plan] PASS: default u-local grants0 -> validate authorizationPlan -> explicit planDigest -> authorizationGrants=" + started.AuthorizationGrants
            + " -> succeeded exit0 -> " + allows.Count + " system.info Allow(s) -> plan grants revoked; no dev-test identity, no wildcard");
        await session.DisconnectAsync(timeout.Token);
        return 0;
    }

    // ------------------------------------------------------------------ --probe-workflow-plan-approval (production u-local plan + gated authorize)

    /// <summary>
    /// --probe-workflow-plan-approval (requires KITX_CONSOLE_SMOKE=1 + --with-test-scenarios;
    /// default u-local, grants=0, NO dev-test identity): real scenario-wallpaper production
    /// path. validate -> server-derived authorizationPlan (entries gallery/style only, gated
    /// set-wallpaper) -> explicit consent via run.start authorizationPlanDigest -> plan grants
    /// (authorizationGrants=2) -> pending workflow card with eligible authorizationScope ->
    /// run.authorize gated (grant-workflow-* local_user, requireApproval=true) -> approvals.resolve
    /// approve -> succeeded exit0 with usage -> audit Allow set-wallpaper -> all grants revoked.
    /// </summary>
    public static async Task<int> RunWorkflowPlanApprovalProbeAsync(AppCli cli)
    {
        var nodePath = cli.ResolveNodePath();
        if (string.IsNullOrWhiteSpace(nodePath))
        {
            System.Console.Error.WriteLine("[probe-workflow-plan-approval] no node path: pass --node <path> or set KITX_NODE_PATH.");
            return 2;
        }
        System.Console.WriteLine("[probe-workflow-plan-approval] node=" + nodePath);
        System.Console.WriteLine("[probe-workflow-plan-approval] identity=default u-local (no dev-test identity, grants=0; production plan consent path)"
            + " · with-test-scenarios=" + (cli.WithTestScenarios ? "true (env-gated, no test grant)" : "false"));

        await using var session = new ConsoleStartupSession();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(60));
        if (!await session.ConnectAsync(cli.CreateNodeOptions(nodePath), timeout.Token))
        {
            System.Console.Error.WriteLine("[probe-workflow-plan-approval] connect failed: " + (session.LastErrorText ?? "unknown"));
            return 1;
        }
        var ready = session.ReadyInfo;
        System.Console.WriteLine("[probe-workflow-plan-approval] ready principal=" + (ready?.Principal?.Kind ?? "?") + "/" + (ready?.Principal?.Id ?? "?")
            + " grants=" + (ready?.GrantCount?.ToString() ?? "?") + " isolatedTestIdentity=" + (ready?.IsolatedTestIdentity ?? false));

        async Task<int> FailAsync(string message)
        {
            System.Console.WriteLine("[probe-workflow-plan-approval][FAIL] " + message);
            await session.DisconnectAsync(timeout.Token);
            return 1;
        }

        async Task<NodeApprovalView?> WaitForPendingCardAsync(string runId)
        {
            for (var attempt = 0; attempt < 200; attempt++)
            {
                await Task.Delay(100, timeout.Token);
                var status = await session.GetWorkflowRunStatusAsync(runId, timeout.Token);
                if (status.PendingApprovals > 0)
                {
                    await session.RefreshApprovalsAsync(new NodeApprovalsListQuery(Status: "pending", RunId: runId, Limit: 20), timeout.Token);
                    return session.Approvals?.Approvals.FirstOrDefault(a => a.RunId == runId && a.Status == "pending");
                }
                if (IsTerminalWorkflowStatus(status.Status))
                    return null;
            }
            return null;
        }

        async Task<NodeAgentRunStatus?> WaitForTerminalAsync(string runId)
        {
            for (var attempt = 0; attempt < 200; attempt++)
            {
                await Task.Delay(100, timeout.Token);
                var status = await session.GetWorkflowRunStatusAsync(runId, timeout.Token);
                if (IsTerminalWorkflowStatus(status.Status))
                    return status;
            }
            return null;
        }

        async Task<(List<NodeWorkflowTraceEvent> Events, NodeWorkflowTraceResult? Page)> LoadAllTraceAsync(string runId)
        {
            var events = new List<NodeWorkflowTraceEvent>();
            NodeWorkflowTraceResult? page = null;
            long? afterSeq = null;
            for (var pageIndex = 0; pageIndex < 50; pageIndex++)
            {
                page = await session.GetWorkflowTraceAsync(runId, afterSeq, 200, timeout.Token);
                if (!page.Available) break;
                events.AddRange(page.Events);
                if (page.Total <= events.Count || page.Events.Count == 0) break;
                afterSeq = page.Events[^1].Seq;
            }
            System.Console.WriteLine("[probe-workflow-plan-approval] trace load events=" + events.Count
                + " available=" + (page?.Available ?? false) + " total=" + (page?.Total ?? 0)
                + " redaction=" + (page?.Redaction is not null ? "present" : "missing"));
            return (events, page);
        }

        if (cli.UsesDevTestIdentity)
            return await FailAsync("probe-workflow-plan-approval requires default u-local identity (do not pass --dev-test-identity)");
        if (!cli.WithTestScenarios)
            return await FailAsync("probe-workflow-plan-approval requires --with-test-scenarios (env-gated testOnly providers)");
        if (ready?.Principal?.Id != "u-local" || ready.IsolatedTestIdentity == true || (ready.GrantCount ?? 0) != 0)
            return await FailAsync("expected default u-local with grants=0 and isolatedTestIdentity=false");

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null) return await FailAsync("grants.list failed before plan run");
        if (session.Grants.Grants.Count != 0 || session.Grants.Total != 0)
            return await FailAsync("production baseline must have zero Grants (no wildcard/test grant)");

        using var definitionDocument = JsonDocument.Parse(WorkflowExamples.ScenarioWallpaperJson);
        var definition = definitionDocument.RootElement.Clone();
        NodeWorkflowValidateResult validation;
        try { validation = await session.ValidateWorkflowAsync(definition, timeout.Token); }
        catch (Exception exception) { return await FailAsync("workflow.validate failed: " + ConsoleStartupSession.DescribeError(exception)); }
        System.Console.WriteLine("[probe-workflow-plan-approval] validate workflowId=" + validation.WorkflowId
            + " workflowRevision=" + validation.WorkflowRevision + " valid=" + validation.Valid + " runnable=" + validation.Runnable
            + " errorCount=" + validation.ErrorCount + " warningCount=" + validation.WarningCount
            + " order=[" + string.Join(",", validation.Order) + "]");
        foreach (var availability in validation.Availability)
            System.Console.WriteLine("[probe-workflow-plan-approval] availability " + availability.Capability
                + " available=" + availability.Available + " testOnly=" + availability.TestOnly + " reason=" + (availability.Reason ?? "-"));
        if (!validation.Valid || !validation.Runnable || validation.ErrorCount != 0
            || validation.WorkflowId != "wf-cli-scenario-wallpaper" || validation.WorkflowRevision != 1)
            return await FailAsync("scenario-wallpaper validate must be valid/runnable wf-cli-scenario-wallpaper rev1 errorCount0");
        if (!validation.Availability.Any(a => a.Capability == "kitx.desktop.set-wallpaper@1" && a.Available && a.TestOnly))
            return await FailAsync("testOnly set-wallpaper provider not available (with-test-scenarios missing?)");

        var plan = validation.AuthorizationPlan;
        if (plan is null)
            return await FailAsync("scenario-wallpaper validate returned no authorizationPlan: " + (validation.AuthorizationPlanError ?? "(no error)"));
        System.Console.WriteLine("[probe-workflow-plan-approval] authorizationPlan schema=" + plan.Schema + " planDigest=" + plan.PlanDigest
            + " workflowId=" + plan.WorkflowId + " workflowRevision=" + plan.WorkflowRevision + " empty=" + plan.Empty
            + " entries=" + plan.Entries.Count + " gated=[" + string.Join(",", plan.Gated) + "]");
        foreach (var entry in plan.Entries)
            System.Console.WriteLine("[probe-workflow-plan-approval] plan entry " + entry.Capability + " resources=[" + string.Join(",", entry.Resources)
                + "] maxCalls=" + entry.MaxCalls + " requireApproval=" + entry.RequireApproval);

        var planCaps = plan.Entries.Select(e => e.Capability).OrderBy(c => c, StringComparer.Ordinal).ToArray();
        var expectedPlanCaps = new[] { "kitx.gallery.latest-image@1", "kitx.image.style-transfer@1" };
        if (plan.Schema != "kitx.workflow-authorization-plan/1" || plan.WorkflowId != validation.WorkflowId
            || plan.WorkflowRevision != validation.WorkflowRevision || plan.Empty || plan.Entries.Count != 2
            || !planCaps.SequenceEqual(expectedPlanCaps)
            || !plan.Gated.SequenceEqual(new[] { "kitx.desktop.set-wallpaper@1" }))
            return await FailAsync("scenario authorizationPlan must have gallery/style entries and gated=[set-wallpaper], empty=false");
        foreach (var entry in plan.Entries)
        {
            if (!entry.Resources.SequenceEqual(new[] { "media:image/*" }) || entry.MaxCalls != 1 || entry.RequireApproval)
                return await FailAsync("scenario plan entry shape invalid: " + entry.Capability);
        }
        if (string.IsNullOrEmpty(plan.PlanDigest) || !plan.PlanDigest.StartsWith("sha256:", StringComparison.Ordinal) || plan.PlanDigest.Length != 71)
            return await FailAsync("planDigest must be sha256:<64 hex>");

        System.Console.WriteLine("[probe-workflow-plan-approval] consent: explicit planDigest -> run.start authorizationPlanDigest (installs ungated plan grants only)");
        var started = await session.StartWorkflowRunAsync(new NodeWorkflowRunStartRequest(
            definition, AuthorizationPlanDigest: plan.PlanDigest), timeout.Token);
        System.Console.WriteLine("[probe-workflow-plan-approval] run.start runId=" + started.RunId + " traceId=" + started.TraceId
            + " status=" + started.Status + " workflowId=" + (started.WorkflowId ?? "-")
            + " authorizationPlanDigest=" + (started.AuthorizationPlanDigest ?? "-") + " authorizationGrants=" + started.AuthorizationGrants);
        if (started.AuthorizationPlanDigest != plan.PlanDigest || started.AuthorizationGrants <= 0
            || started.AuthorizationGrants != plan.Entries.Count || started.Status != "running")
            return await FailAsync("run.start with planDigest must echo planDigest and install authorizationGrants == entries count");

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null) return await FailAsync("grants.list failed after plan start");
        var planGrantsBefore = session.Grants.Grants.Where(g => g.GrantId.StartsWith("grant-workflow-plan-", StringComparison.Ordinal)).ToList();
        System.Console.WriteLine("[probe-workflow-plan-approval] plan grants after start: totalGrants=" + session.Grants.Total
            + " planGrants=" + planGrantsBefore.Count + " ids=[" + string.Join(",", planGrantsBefore.Select(g => g.GrantId)) + "]");
        if (planGrantsBefore.Count != started.AuthorizationGrants)
            return await FailAsync("grants.list plan grant count != start.authorizationGrants");
        foreach (var grant in planGrantsBefore)
        {
            if (grant.Capabilities.Count != 1 || grant.Delegable || grant.Subject?.Kind != "local_user" || grant.Subject?.Id != "u-local"
                || grant.Constraints.RequireApproval || grant.Constraints.MaxCalls != 1
                || grant.RevokedAtUnixMs is not null || grant.Resources.Count != 1 || grant.Resources[0].Spec != "media:image/*")
                return await FailAsync("plan grant shape invalid: " + grant.GrantId);
            System.Console.WriteLine("[probe-workflow-plan-approval] plan grant " + grant.GrantId + " caps=[" + string.Join(",", grant.Capabilities) + "]");
        }

        var card = await WaitForPendingCardAsync(started.RunId);
        if (card is null) return await FailAsync("no pending workflow approval card after plan consent");
        System.Console.WriteLine("[probe-workflow-plan-approval] pending card: approvalId=" + card.ApprovalId
            + " source=" + card.Source + " kind=" + card.Kind + " nodeId=" + (card.NodeId ?? "-")
            + " capability=" + (card.Capability ?? "-") + " authorizationScope=" + (card.AuthorizationScope is null ? "null" : "non-null")
            + " materialDigest=" + (card.Workflow?.MaterialDigest ?? "-"));
        if (card.Source != "workflow" || card.Kind != "workflow_approval" || card.Status != "pending"
            || card.NodeId != "approve" || card.Capability != "kitx.desktop.set-wallpaper@1" || card.Workflow is null)
            return await FailAsync("pending workflow approval card preconditions mismatch");
        var scope = card.AuthorizationScope;
        if (scope is null || !scope.Eligible)
            return await FailAsync("production workflow card must have an eligible authorizationScope hint for run.authorize");
        System.Console.WriteLine("[probe-workflow-plan-approval] authorizationScope: eligible=" + scope.Eligible
            + " subject=" + (scope.Subject?.Kind ?? "-") + "/" + (scope.Subject?.Id ?? "-")
            + " capabilities=[" + string.Join(",", scope.Capabilities) + "] resources=" + scope.Resources.Count
            + " maxCalls=" + scope.MaxCalls + " expiresAtMs=" + scope.ExpiresAtMs);
        if (!scope.Capabilities.SequenceEqual(new[] { "kitx.desktop.set-wallpaper@1" }) || scope.MaxCalls != 1
            || scope.ExpiresAtMs != card.ExpiresAtMs || scope.Subject?.Kind != "local_user" || scope.Subject?.Id != "u-local"
            || scope.Resources.Count != 1 || scope.Resources[0].Spec != "media:image/*")
            return await FailAsync("workflow authorizationScope hint shape mismatch");

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null) return await FailAsync("grants.list failed at pending");
        var planGrantsAtPending = session.Grants.Grants.Where(g => g.GrantId.StartsWith("grant-workflow-plan-", StringComparison.Ordinal)).ToList();
        System.Console.WriteLine("[probe-workflow-plan-approval] at pending planGrants=" + planGrantsAtPending.Count
            + " usage=[" + string.Join(",", planGrantsAtPending.Select(g => g.Usage.CallsUsed)) + "]");
        if (planGrantsAtPending.Count != 2 || planGrantsAtPending.Any(g => g.Usage.CallsUsed != 1)
            || session.Grants.Grants.Any(g => g.GrantId.StartsWith("grant-workflow-", StringComparison.Ordinal) && !g.GrantId.StartsWith("grant-workflow-plan-", StringComparison.Ordinal)))
            return await FailAsync("at pending expected exactly 2 consumed plan grants and no gated card grant yet");

        var authorized = await session.AuthorizeRunAsync(started.RunId, card.ApprovalId, card.CardDigest, timeout.Token);
        System.Console.WriteLine("[probe-workflow-plan-approval] run.authorize grantId=" + authorized.GrantId + " reused=" + authorized.Reused
            + " subject=" + (authorized.Subject?.Kind ?? "-") + "/" + (authorized.Subject?.Id ?? "-")
            + " capabilities=[" + string.Join(",", authorized.Capabilities) + "] resources=" + authorized.Resources.Count
            + " maxCalls=" + authorized.Constraints.MaxCalls + " requireApproval=" + authorized.Constraints.RequireApproval
            + " expiresAtMs=" + authorized.Constraints.ExpiresAtMs);
        if (!authorized.GrantId.StartsWith("grant-workflow-", StringComparison.Ordinal)
            || authorized.GrantId.StartsWith("grant-workflow-plan-", StringComparison.Ordinal) || authorized.Reused
            || !authorized.Capabilities.SequenceEqual(new[] { "kitx.desktop.set-wallpaper@1" })
            || authorized.Subject?.Kind != "local_user" || authorized.Subject?.Id != "u-local"
            || authorized.Resources.Count != 1 || authorized.Resources[0].Spec != "media:image/*"
            || authorized.Constraints.RequireApproval != true || authorized.Constraints.MaxCalls != 1
            || authorized.Constraints.ExpiresAtMs != card.ExpiresAtMs)
            return await FailAsync("run.authorize workflow gated grant shape mismatch");

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null) return await FailAsync("grants.list failed after run.authorize");
        var cardGrant = session.Grants.Grants.FirstOrDefault(g => g.GrantId == authorized.GrantId);
        if (cardGrant is null || cardGrant.RevokedAtUnixMs is not null || !cardGrant.Constraints.RequireApproval)
            return await FailAsync("authorized card grant missing/revoked/requireApproval!=true at pending");
        System.Console.WriteLine("[probe-workflow-plan-approval] grants after authorize: total=" + session.Grants.Total
            + " gatedGrant=" + cardGrant.GrantId + " requireApproval=" + cardGrant.Constraints.RequireApproval);

        var approved = await session.ResolveApprovalAsync(
            card.ApprovalId, "approve", "console workflow plan approval probe", card.CardDigest, timeout.Token);
        System.Console.WriteLine("[probe-workflow-plan-approval] approve resolve: status=" + approved.Status + " decision=" + (approved.Decision ?? "-")
            + " alreadyResolved=" + approved.AlreadyResolved);
        if (approved.Status != "approved" || approved.Decision != "approve" || approved.AlreadyResolved)
            return await FailAsync("approvals.resolve approve did not return approved/approve/alreadyResolved=false");

        var terminal = await WaitForTerminalAsync(started.RunId);
        if (terminal is null) return await FailAsync("production plan workflow did not reach terminal");
        System.Console.WriteLine("[probe-workflow-plan-approval] terminal kind=" + (terminal.Kind ?? "-") + " status=" + terminal.Status
            + " exitCode=" + (terminal.ExitCode?.ToString() ?? "-") + " pendingApprovals=" + terminal.PendingApprovals
            + " steps=" + (terminal.Steps?.Count.ToString() ?? "-") + " usage=" + (terminal.Usage?.GetRawText() ?? "-"));
        if (terminal.Kind != "workflow" || terminal.Status != "succeeded" || terminal.ExitCode != 0
            || terminal.PendingApprovals != 0 || terminal.Steps is null || terminal.Steps.Count == 0)
            return await FailAsync("production plan workflow must end succeeded exitCode=0 with steps");
        if (terminal.Usage is not { ValueKind: JsonValueKind.Object })
            return await FailAsync("succeeded workflow must carry usage object");
        foreach (var step in terminal.Steps)
            System.Console.WriteLine("[probe-workflow-plan-approval] step " + step.NodeId + " status=" + step.Status
                + " errorCode=" + (step.ErrorCode ?? "-") + " capability=" + (step.Capability ?? "-"));
        if (!terminal.Steps.Any(s => s.NodeId == "gallery" && s.Status == "succeeded")
            || !terminal.Steps.Any(s => s.NodeId == "style" && s.Status == "succeeded")
            || !terminal.Steps.Any(s => s.NodeId == "approve" && s.Status == "succeeded")
            || !terminal.Steps.Any(s => s.NodeId == "wallpaper" && s.Status == "succeeded"))
            return await FailAsync("production plan workflow steps must include succeeded gallery/style/approve/wallpaper");

        await session.RefreshAuditAsync(200, 0, timeout.Token);
        if (session.Audit is null) return await FailAsync("audit.list failed after production plan workflow");
        var setWallpaperAllows = session.Audit.Records.Where(r => r.Decision == "allow" && r.Capability == "kitx.desktop.set-wallpaper").ToList();
        System.Console.WriteLine("[probe-workflow-plan-approval] audit.total=" + session.Audit.Total + " setWallpaperAllows=" + setWallpaperAllows.Count);
        foreach (var record in setWallpaperAllows)
            System.Console.WriteLine("[probe-workflow-plan-approval] audit allow capability=" + record.Capability + "@" + record.Major
                + " grantId=" + (record.GrantId ?? "-") + " traceId=" + (record.TraceId ?? "-") + " runId=" + (record.RunId ?? "-"));
        if (setWallpaperAllows.Count != 1)
            return await FailAsync("expected exactly 1 governance Allow for kitx.desktop.set-wallpaper after plan approval, actual=" + setWallpaperAllows.Count);

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null) return await FailAsync("grants.list failed after terminal");
        var allGrantsAfter = session.Grants.Grants;
        System.Console.WriteLine("[probe-workflow-plan-approval] grants after terminal: total=" + allGrantsAfter.Count
            + " " + string.Join(", ", allGrantsAfter.Select(g => g.GrantId + ":revoked=" + (g.RevokedAtUnixMs?.ToString() ?? "null") + ",used=" + g.Usage.CallsUsed)));
        if (allGrantsAfter.Count != started.AuthorizationGrants + 1
            || allGrantsAfter.Any(g => g.RevokedAtUnixMs is null)
            || !allGrantsAfter.Any(g => g.GrantId == authorized.GrantId) )
            return await FailAsync("all plan + card grants must exist and be revoked after terminal");

        var (events, tracePage) = await LoadAllTraceAsync(started.RunId);
        if (tracePage is null || !tracePage.Available || events.Count == 0 || tracePage.Redaction is null)
            return await FailAsync("production plan workflow trace unavailable/empty/redaction missing");
        if (!events.Any(e => e.Kind == "approval.decided")
            || !events.Any(e => e.Kind == "node.succeeded" && e.NodeId == "wallpaper")
            || !events.Any(e => e.Kind == "run.finished"))
            return await FailAsync("production plan workflow trace missing approval.decided / wallpaper node.succeeded / run.finished");
        System.Console.WriteLine("[probe-workflow-plan-approval] trace kinds=[" + string.Join(",", events.Select(e => e.Kind).Distinct()) + "]");

        System.Console.WriteLine("[probe-workflow-plan-approval] PASS: default u-local grants0 -> validate authorizationPlan -> digest consent -> authorizationGrants=" + started.AuthorizationGrants
            + " -> pending eligible authorizationScope -> run.authorize gated " + authorized.GrantId + " -> approve -> succeeded exit0 -> usage present -> set-wallpaper Allow=1 -> all " + allGrantsAfter.Count + " grants revoked");
        await session.DisconnectAsync(timeout.Token);
        return 0;
    }

    // ------------------------------------------------------------------ --probe-workflow-wrong-digest (real Node mismatch negative)

    /// <summary>
    /// --probe-workflow-wrong-digest (requires KITX_CONSOLE_SMOKE=1; default u-local, no
    /// dev-test identity): real Node system-info plan. validate -> tamper planDigest ->
    /// StartWorkflowRunAsync with explicit runId -> invalid_argument
    /// details.reason=authorization_plan_mismatch + expectedPlanDigest == real planDigest;
    /// no run was created (run.not_found) and no grant installed. Failure exit1.
    /// </summary>
    public static async Task<int> RunWorkflowWrongDigestProbeAsync(AppCli cli)
    {
        var nodePath = cli.ResolveNodePath();
        if (string.IsNullOrWhiteSpace(nodePath))
        {
            System.Console.Error.WriteLine("[probe-workflow-wrong-digest] no node path: pass --node <path> or set KITX_NODE_PATH.");
            return 2;
        }
        System.Console.WriteLine("[probe-workflow-wrong-digest] node=" + nodePath);
        System.Console.WriteLine("[probe-workflow-wrong-digest] identity=default u-local (no dev-test identity; real Node negative)");

        await using var session = new ConsoleStartupSession();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(60));
        if (!await session.ConnectAsync(cli.CreateNodeOptions(nodePath), timeout.Token))
        {
            System.Console.Error.WriteLine("[probe-workflow-wrong-digest] connect failed: " + (session.LastErrorText ?? "unknown"));
            return 1;
        }
        var ready = session.ReadyInfo;
        System.Console.WriteLine("[probe-workflow-wrong-digest] ready principal=" + (ready?.Principal?.Kind ?? "?") + "/" + (ready?.Principal?.Id ?? "?")
            + " grants=" + (ready?.GrantCount?.ToString() ?? "?") + " isolatedTestIdentity=" + (ready?.IsolatedTestIdentity ?? false));

        async Task<int> FailAsync(string message)
        {
            System.Console.WriteLine("[probe-workflow-wrong-digest][FAIL] " + message);
            await session.DisconnectAsync(timeout.Token);
            return 1;
        }

        if (cli.UsesDevTestIdentity)
            return await FailAsync("probe-workflow-wrong-digest requires default u-local identity (do not pass --dev-test-identity)");
        if (ready?.Principal?.Id != "u-local" || ready.IsolatedTestIdentity == true || (ready.GrantCount ?? 0) != 0)
            return await FailAsync("expected default u-local with grants=0 and isolatedTestIdentity=false");
        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null || session.Grants.Total != 0 || session.Grants.Grants.Count != 0)
            return await FailAsync("baseline must have zero Grants before wrong-digest attempt");

        using var definitionDocument = JsonDocument.Parse(WorkflowExamples.SystemInfoJson);
        var definition = definitionDocument.RootElement.Clone();
        NodeWorkflowValidateResult validation;
        try { validation = await session.ValidateWorkflowAsync(definition, timeout.Token); }
        catch (Exception exception) { return await FailAsync("workflow.validate failed: " + ConsoleStartupSession.DescribeError(exception)); }
        var plan = validation.AuthorizationPlan;
        if (!validation.Valid || !validation.Runnable || plan is null || string.IsNullOrWhiteSpace(plan.PlanDigest))
            return await FailAsync("system-info validate must return valid/runnable authorizationPlan for wrong-digest test");
        System.Console.WriteLine("[probe-workflow-wrong-digest] validate workflowId=" + validation.WorkflowId
            + " planDigest=" + plan.PlanDigest + " entries=" + plan.Entries.Count);

        var wrongDigest = plan.PlanDigest[..^1] + (plan.PlanDigest[^1] == '0' ? '1' : '0');
        if (wrongDigest == plan.PlanDigest || wrongDigest.Length != 71)
            return await FailAsync("could not derive a tampered planDigest");
        System.Console.WriteLine("[probe-workflow-wrong-digest] wrongDigest=" + wrongDigest + " (server planDigest=" + plan.PlanDigest + ")");

        using var inputsDocument = JsonDocument.Parse(WorkflowExamples.SystemInfoInputsJson);
        var runId = "run-wf-wrong-digest-probe-" + Guid.NewGuid().ToString("N")[..12];
        NodeWorkflowRunStartResult? badStart = null;
        NodeIpcException? wrongDigestError = null;
        try
        {
            badStart = await session.StartWorkflowRunAsync(new NodeWorkflowRunStartRequest(
                definition, inputsDocument.RootElement.Clone(), RunId: runId, AuthorizationPlanDigest: wrongDigest), timeout.Token);
        }
        catch (NodeIpcException exception)
        {
            wrongDigestError = exception;
        }
        catch (Exception exception)
        {
            return await FailAsync("wrong digest run.start unexpected failure: " + ConsoleStartupSession.DescribeError(exception));
        }

        if (badStart is not null || wrongDigestError is null)
            return await FailAsync("tampered authorizationPlanDigest unexpectedly started run " + (badStart?.RunId ?? "(unknown)"));
        var details = wrongDigestError.Error?.Details;
        var reason = details is { ValueKind: JsonValueKind.Object } dt && dt.TryGetProperty("reason", out var reasonProp)
            && reasonProp.ValueKind == JsonValueKind.String ? reasonProp.GetString() : null;
        var expectedDigest = details is { ValueKind: JsonValueKind.Object } de && de.TryGetProperty("expectedPlanDigest", out var expectedProp)
            && expectedProp.ValueKind == JsonValueKind.String ? expectedProp.GetString() : null;
        System.Console.WriteLine("[probe-workflow-wrong-digest] run.start error code=" + wrongDigestError.Code
            + " message=" + wrongDigestError.Message + " details=" + (details?.GetRawText() ?? "-"));
        if (wrongDigestError.Code != "invalid_argument" || reason != "authorization_plan_mismatch" || expectedDigest != plan.PlanDigest)
            return await FailAsync("expected invalid_argument reason=authorization_plan_mismatch expectedPlanDigest==real planDigest");

        try
        {
            var status = await session.GetWorkflowRunStatusAsync(runId, timeout.Token);
            return await FailAsync("rejected wrong-digest run unexpectedly exists with status=" + status.Status);
        }
        catch (NodeIpcException exception)
        {
            System.Console.WriteLine("[probe-workflow-wrong-digest] run.status after rejected start: code=" + exception.Code);
            if (exception.Code != "run.not_found")
                return await FailAsync("rejected wrong-digest run should be run.not_found, got " + exception.Code);
        }

        await session.RefreshGrantsAsync(timeout.Token);
        if (session.Grants is null || session.Grants.Total != 0 || session.Grants.Grants.Count != 0)
            return await FailAsync("wrong-digest rejected start must not install any Grant");
        System.Console.WriteLine("[probe-workflow-wrong-digest] grants after rejected start total=" + session.Grants.Total);

        System.Console.WriteLine("[probe-workflow-wrong-digest] PASS: real Node validate plan -> tampered digest -> invalid_argument details.reason=authorization_plan_mismatch + expectedPlanDigest=real planDigest; no run (run.not_found), zero grants");
        await session.DisconnectAsync(timeout.Token);
        return 0;
    }
}
