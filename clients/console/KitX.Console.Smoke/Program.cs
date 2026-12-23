using System.Text.Json;
using KitX.Console.Node;

namespace KitX.Console.Smoke;

/// <summary>
/// Headless startup vertical slice for the new Console:
/// connect -> ready/ping -> capabilities -> invoke kitx.system.info@1 -> errors -> permission denial.
/// Usage: KitX.Console.Smoke --node &lt;path-to-kitx-node(.exe)&gt; [--identity console-ui]
///        (or set KITX_NODE_PATH)
/// Exit codes: 0 all passed; 1 at least one failed; 2 usage.
/// </summary>
internal static class Program
{
    private static int _passed;
    private static int _failed;

    private static async Task<int> Main(string[] args)
    {
        // The same executable doubles as a scripted protocol-1 peer for pending-map regression tests.
        if (args.Length > 0 && args[0] == "--fake-node")
            return FakeNode.Run(args.Skip(1).ToArray());

        // Optional fake-host mode for Console App UI smoke: the App starts this executable with
        // "--stdio". KITX_CONSOLE_FAKE_NODE selects the scenario (test only).
        if (args.Contains("--stdio")
            && Environment.GetEnvironmentVariable("KITX_CONSOLE_FAKE_NODE") is { Length: > 0 } fakeScenario)
            return FakeNode.Run(new[] { fakeScenario });

        string? nodePath = null;
        var identity = "console-ui";

        for (var index = 0; index < args.Length; index++)
        {
            switch (args[index])
            {
                case "--node":
                    if (index + 1 >= args.Length)
                        return Usage("--node needs a value");
                    nodePath = args[++index];
                    break;
                case "--identity":
                    if (index + 1 >= args.Length)
                        return Usage("--identity needs a value");
                    identity = args[++index];
                    break;
                case "--help":
                case "-h":
                    PrintUsage();
                    return 0;
                default:
                    return Usage("unknown argument: " + args[index]);
            }
        }

        nodePath ??= Environment.GetEnvironmentVariable("KITX_NODE_PATH");
        if (string.IsNullOrWhiteSpace(nodePath))
            return Usage("no node path: pass --node <path> or set KITX_NODE_PATH");
        if (!File.Exists(nodePath))
            return Usage("kitx-node not found: " + nodePath);

        System.Console.WriteLine("[smoke] kitx-node: " + nodePath);

        try
        {
            await RunStartupFlowAsync(nodePath, identity);
            await RunPermissionDeniedFlowAsync(nodePath);
            await RunConsoleApiFlowAsync(nodePath);
            await RunApprovalsRunFlowAsync();
            await RunWorkflowFlowAsync();
            await RunPendingRegressionFlowAsync();
        }
        catch (Exception exception)
        {
            _failed++;
            System.Console.Error.WriteLine("[FAIL] unexpected: " + Describe(exception));
        }

        System.Console.WriteLine("[smoke] passed=" + _passed + " failed=" + _failed);
        return _failed == 0 ? 0 : 1;
    }

    private static async Task RunStartupFlowAsync(string nodePath, string identity)
    {
        var options = NodeIpcOptions.ForKitxNodeWithIsolatedTestIdentity(nodePath, identity);
        await using var client = new NodeIpcClient(options);
        client.StateChanged += (_, e) => System.Console.WriteLine("[state] " + e.State);

        await Case(
            "connect (isolated test identity)",
            async () =>
            {
                await client.ConnectAsync(Seconds(20));
                Require(client.State == NodeConnectionState.Connected, "State should be Connected");

                var ready = client.ReadyInfo ?? throw new InvalidOperationException("ReadyInfo missing");
                System.Console.WriteLine(
                    "[ready] protocol=" + ready.Protocol
                    + " standardVersion=" + ready.StandardVersion
                    + " nodeVersion=" + ready.NodeVersion
                    + " instanceId=" + ready.InstanceId
                    + " capabilities=" + ready.CapabilityCount
                    + " principal=" + (ready.Principal?.Kind ?? "?") + "/" + (ready.Principal?.Id ?? "?")
                    + " grants=" + (ready.GrantCount?.ToString() ?? "?")
                    + " isolatedTestIdentity=" + ready.IsolatedTestIdentity
                );

                Require(ready.Protocol == 1, "ready.protocol == 1");
                Require(!string.IsNullOrEmpty(ready.StandardVersion), "ready.standardVersion is present");
                Require(!string.IsNullOrEmpty(ready.NodeVersion), "ready.nodeVersion is present");
                Require(ready.InstanceId.StartsWith("node-", StringComparison.Ordinal), "ready.instanceId starts with node-");
                Require(ready.IsolatedTestIdentity, "ready.isolatedTestIdentity == true (dev/test identity)");
                Require(
                    ready.Principal?.Kind == "local_user" && ready.Principal.Id.StartsWith("u-kitx-test-", StringComparison.Ordinal),
                    "principal is the isolated local test user"
                );
                Require(ready.GrantCount is >= 1, "ready.grants >= 1");
            }
        );

        await Case(
            "ping (node status)",
            async () =>
            {
                var ping = await client.PingAsync(Seconds(20));
                System.Console.WriteLine(
                    "[ping] pong=" + ping.Pong + " state=" + ping.State
                    + " nodeVersion=" + ping.NodeVersion + " instanceId=" + ping.InstanceId
                );
                Require(ping.Pong, "pong == true");
                Require(ping.State == "ready", "state == ready");
            }
        );

        NodeCapabilitiesResult? capabilities = null;
        await Case(
            "capabilities",
            async () =>
            {
                capabilities = await client.GetCapabilitiesAsync(includeTestOnly: false, Seconds(20));
                System.Console.WriteLine(
                    "[capabilities] count=" + capabilities.Capabilities.Count
                    + " standardVersion=" + capabilities.StandardVersion
                    + " nodeVersion=" + capabilities.NodeVersion
                );
                foreach (var item in capabilities.Capabilities)
                {
                    var permissions = string.Join(",", item.Permissions.Select(p => p.Resource is null ? p.Scope : p.Scope + ":" + p.Resource));
                    System.Console.WriteLine(
                        "  - " + item.Id + " available=" + item.Available
                        + (item.UnavailableReason is null ? "" : " reason=" + item.UnavailableReason)
                        + (permissions.Length == 0 ? "" : " permissions=[" + permissions + "]")
                        + (item.Summary is null ? "" : " :: " + item.Summary)
                    );
                }

                Require(capabilities.Capabilities.Count > 0, "capabilities non-empty");
                var systemInfo = capabilities.Capabilities.FirstOrDefault(c => c.Id == "kitx.system.info@1")
                    ?? throw new InvalidOperationException("kitx.system.info@1 missing from capabilities");
                Require(systemInfo.Available, "kitx.system.info@1 is available");
                Require(systemInfo.ProviderId == "kitx.builtin.system", "system.info providerId == kitx.builtin.system");
            }
        );

        NodeInvokeResult? ok = null;
        await Case(
            "invoke kitx.system.info@1",
            async () =>
            {
                var request = NodeInvokeRequest.ForSystemInfo(includeProcess: true, requestId: "smoke-system-info");
                ok = await client.InvokeAsync(request, Seconds(20));
                System.Console.WriteLine(
                    "[invoke] requestId=" + ok.RequestId + " invocationId=" + ok.InvocationId
                    + " status=" + ok.Status + " replayed=" + ok.Replayed + " traceId=" + ok.TraceId
                );
                if (ok.Output is { } output)
                    System.Console.WriteLine("[output] " + output.GetRawText());
                if (ok.Error is { } error)
                    System.Console.WriteLine("[error] " + error.Code + " layer=" + error.Layer + " message=" + error.Message);

                Require(ok.IsSuccess, "status == succeeded");
                Require(ok.Error is null, "no error on success");
                Require(ok.Output is { ValueKind: JsonValueKind.Object }, "output object present");
                var value = ok.Output!.Value;
                Require(value.TryGetProperty("os", out var os) && os.ValueKind == JsonValueKind.String, "output.os");
                Require(value.TryGetProperty("arch", out _), "output.arch");
                Require(value.TryGetProperty("cpuCount", out _), "output.cpuCount");
                Require(value.TryGetProperty("pointerWidthBits", out _), "output.pointerWidthBits");
                Require(value.TryGetProperty("byteOrder", out _), "output.byteOrder");
                Require(value.TryGetProperty("processId", out _), "output.processId (includeProcess=true)");
                Require(ok.InvocationId.StartsWith("inv-", StringComparison.Ordinal), "invocationId starts with inv-");
                Require(ok.TraceId is not null && ok.TraceId.StartsWith("tr-", StringComparison.Ordinal), "traceId starts with tr-");
                Require(
                    ok.Binding is { } binding && binding.TryGetProperty("providerId", out var providerId)
                        && providerId.GetString() == "kitx.builtin.system",
                    "binding.providerId == kitx.builtin.system"
                );
                Require(client.PendingRequestCount == 0, "PendingRequestCount == 0 after invoke success");
            }
        );

        await Case(
            "status by invocationId",
            async () =>
            {
                if (ok is null)
                    throw new InvalidOperationException("previous invoke missing");
                var status = await client.GetStatusAsync(ok.InvocationId, Seconds(20));
                System.Console.WriteLine("[status] found=" + status.Found + " invocationId=" + status.InvocationId + " status=" + status.Status);
                Require(status.Found, "status.found == true");
                Require(status.Status == "succeeded", "status == succeeded");
            }
        );

        await Case(
            "invalid argument",
            async () =>
            {
                var input = JsonSerializer.SerializeToElement(new Dictionary<string, object?> { ["includeProcess"] = "yes" });
                var bad = new NodeInvokeRequest("kitx.system.info", 1, input, "smoke-invalid-arg");
                var result = await client.InvokeAsync(bad, Seconds(20));
                System.Console.WriteLine(
                    "[invoke-bad] status=" + result.Status
                    + " error.code=" + result.Error?.Code + " layer=" + result.Error?.Layer
                    + " message=" + result.Error?.Message
                );
                Require(!result.IsSuccess, "status should not be succeeded");
                Require(result.Error?.Code == "invalid_argument", "error.code == invalid_argument");
                Require(result.Error?.Layer == "contract", "error.layer == contract");
            }
        );

        await Case(
            "unknown capability",
            async () =>
            {
                var input = JsonSerializer.SerializeToElement(new Dictionary<string, object?>());
                var result = await client.InvokeAsync(
                    new NodeInvokeRequest("kitx.no.such.capability", 1, input, "smoke-absent"),
                    Seconds(20)
                );
                System.Console.WriteLine("[invoke-absent] status=" + result.Status + " error.code=" + result.Error?.Code);
                Require(!result.IsSuccess, "status should not be succeeded");
                Require(result.Error?.Code == "capability_unavailable", "error.code == capability_unavailable");
            }
        );

        await Case(
            "cancel unknown request (control)",
            async () =>
            {
                var cancel = await client.CancelAsync("smoke-no-such-request", Seconds(20));
                System.Console.WriteLine("[cancel-unknown] cancelled=" + cancel.Cancelled + " reason=" + cancel.Reason);
                Require(!cancel.Cancelled, "cancelled == false");
                Require(cancel.Reason == "not_found", "reason == not_found");
            }
        );

        await Case(
            "disconnect",
            async () =>
            {
                await client.DisconnectAsync(Seconds(20));
                Require(client.State == NodeConnectionState.Disconnected, "State == Disconnected after DisconnectAsync");
            }
        );
    }

    private static async Task RunPermissionDeniedFlowAsync(string nodePath)
    {
        // Default kitx-node --stdio identity: local_user u-local with 0 Grants.
        var options = NodeIpcOptions.ForKitxNode(nodePath);
        await using var client = new NodeIpcClient(options);
        client.StateChanged += (_, e) => System.Console.WriteLine("[state:no-grant] " + e.State);

        await Case(
            "permission denied without a Grant (default u-local)",
            async () =>
            {
                await client.ConnectAsync(Seconds(20));
                var ready = client.ReadyInfo ?? throw new InvalidOperationException("ReadyInfo missing");
                System.Console.WriteLine(
                    "[ready:no-grant] principal=" + (ready.Principal?.Kind ?? "?") + "/" + (ready.Principal?.Id ?? "?")
                    + " grants=" + (ready.GrantCount?.ToString() ?? "?")
                    + " isolatedTestIdentity=" + ready.IsolatedTestIdentity
                );
                Require(!ready.IsolatedTestIdentity, "default identity is not the isolated test identity");
                Require(ready.GrantCount == 0, "grants == 0");

                var result = await client.InvokeAsync(
                    NodeInvokeRequest.ForSystemInfo(includeProcess: false, requestId: "smoke-no-grant"),
                    Seconds(20)
                );
                System.Console.WriteLine(
                    "[invoke:no-grant] status=" + result.Status
                    + " error.code=" + result.Error?.Code + " layer=" + result.Error?.Layer
                    + " message=" + result.Error?.Message
                );
                if (result.Error?.Details is { } details && details.TryGetProperty("missing", out var missing))
                    System.Console.WriteLine("[invoke:no-grant] details.missing=" + missing.GetRawText());

                Require(!result.IsSuccess, "status should not be succeeded");
                Require(result.Error?.Code == "permission.denied", "error.code == permission.denied");
                Require(result.Error?.Layer == "permission", "error.layer == permission");

                // Default u-local: the Console local API lists work normally (empty grants, one denied record).
                var grants = await client.GetGrantsAsync(Seconds(20));
                Require(grants.Total == 0 && grants.Grants.Count == 0, "default u-local grants.list returns an empty list");
                System.Console.WriteLine("[console-api:no-grant] grants total=" + grants.Total);

                var invocations = await client.GetInvocationsAsync(new NodeInvocationListQuery(Limit: 5), Seconds(20));
                Require(invocations.Available && invocations.Total == 1 && invocations.Invocations.Count == 1,
                    "the denied invoke is recorded in invocations.list");
                Require(invocations.Invocations[0].Status == "failed" && invocations.Invocations[0].ErrorCode == "permission.denied",
                    "invocations.list shows failed permission.denied");
                System.Console.WriteLine("[console-api:no-grant] invocations total=" + invocations.Total
                    + " status=" + invocations.Invocations[0].Status + " errorCode=" + invocations.Invocations[0].ErrorCode);

                var audit = await client.GetAuditAsync(50, 0, Seconds(20));
                Require(audit.Total >= 1 && audit.Records.Count >= 1, "the denied invoke is recorded in audit.list");
                var latestAudit = audit.Records[0];
                Require(latestAudit.Decision == "deny" && latestAudit.ErrorCode == "permission.denied",
                    "audit.list newest record is a permission.denied deny");
                System.Console.WriteLine("[console-api:no-grant] audit total=" + audit.Total
                    + " decision=" + latestAudit.Decision + " errorCode=" + latestAudit.ErrorCode);

                await client.DisconnectAsync(Seconds(20));
            }
        );
    }

    private static async Task RunConsoleApiFlowAsync(string nodePath)
    {
        var options = NodeIpcOptions.ForKitxNodeWithIsolatedTestIdentity(nodePath, "console-ui");
        await using var client = new NodeIpcClient(options);
        client.StateChanged += (_, e) => System.Console.WriteLine("[state:console-api] " + e.State);

        await Case(
            "console api: grants.list shows the isolated test grant (usage/remaining shape)",
            async () =>
            {
                await client.ConnectAsync(Seconds(20));
                var grants = await client.GetGrantsAsync(Seconds(20));
                System.Console.WriteLine("[grants] total=" + grants.Total + " count=" + grants.Grants.Count + " nowUnixMs=" + grants.NowUnixMs);
                foreach (var listed in grants.Grants)
                    System.Console.WriteLine("  grant " + listed.GrantId + " revokedAt=" + (listed.RevokedAtUnixMs?.ToString() ?? "null"));

                Require(grants.Grants.Count == 1, "exactly one isolated test grant expected");
                var grant = grants.Grants[0];
                Require(grant.GrantId == "grant-test-console-ui", "grantId == grant-test-console-ui");
                Require(grant.RevokedAtUnixMs is null, "test grant is not revoked before revoke");
                Require(grant.Subject?.Kind == "local_user" && grant.Subject.Id == "u-kitx-test-console-ui", "subject is the isolated test user");
                Require(grant.Capabilities.Count == 1 && grant.Capabilities[0] == "*", "wildcard test capability");
                Require(grant.Constraints.MaxCalls is null && grant.Remaining.Calls is null, "no maxCalls -> remaining.calls is null");
                Require(grant.Usage.CallsUsed == 0 && grant.Usage.ActiveCalls == 0, "fresh usage snapshot");
                Require(grant.Resources.Count == 0, "test grant has no resources");
            }
        );

        await Case(
            "console api: audit.list / invocations.list start empty with retention metadata",
            async () =>
            {
                var audit = await client.GetAuditAsync(50, 0, Seconds(20));
                Require(audit.Total == 0 && audit.Records.Count == 0, "audit is empty before any call");
                Require(audit.NewestFirst && audit.Limit == 50 && audit.Offset == 0 && !audit.HasMore, "audit paging metadata");

                var invocations = await client.GetInvocationsAsync(new NodeInvocationListQuery(Limit: 10), Seconds(20));
                Require(invocations.Available && invocations.Total == 0 && invocations.Invocations.Count == 0, "invocations are empty before any call");
                Require(invocations.Source == "in-memory" && invocations.MaxRetained == 200, "in-memory source with maxRetained 200");
                Require(invocations.Limit == 10 && invocations.Offset == 0 && !invocations.HasMore, "invocations paging metadata");
            }
        );

        NodeInvokeResult? invoke = null;
        await Case(
            "console api: invoke then invocations.list summary + filters + paging",
            async () =>
            {
                invoke = await client.InvokeAsync(NodeInvokeRequest.ForSystemInfo(includeProcess: true, requestId: "smoke-console-api"), Seconds(20));
                Require(invoke.IsSuccess, "system.info invoke succeeds with the test identity");

                var invocations = await client.GetInvocationsAsync(new NodeInvocationListQuery(Limit: 10), Seconds(20));
                Require(invocations.Total == 1 && invocations.Invocations.Count == 1, "one invocation summary after invoke");
                var item = invocations.Invocations[0];
                System.Console.WriteLine("[invocations] " + item.InvocationId + " status=" + item.Status
                    + " capability=" + item.Capability + "@" + item.Major + " traceId=" + item.TraceId);
                Require(item.InvocationId == invoke.InvocationId, "invocationId matches the invoke result");
                Require(item.Status == "succeeded" && item.ErrorCode is null, "summary status succeeded, no errorCode");
                Require(item.Capability == "kitx.system.info" && item.Major == 1, "summary capability@major");
                Require(item.TraceId == invoke.TraceId, "summary traceId matches");
                Require(item.Principal is not null, "summary principal present");
                Require(item.StartedAtUnixMs > 0 && item.Timing is not null, "startedAt / timing present");
                Require(!item.Replayed, "replayed == false");

                var byStatus = await client.GetInvocationsAsync(new NodeInvocationListQuery(Status: "succeeded"), Seconds(20));
                Require(byStatus.Total == 1, "status filter succeeded -> 1");
                var byFailed = await client.GetInvocationsAsync(new NodeInvocationListQuery(Status: "failed"), Seconds(20));
                Require(byFailed.Total == 0, "status filter failed -> 0");
                var byCapability = await client.GetInvocationsAsync(new NodeInvocationListQuery(Capability: "kitx.system.info"), Seconds(20));
                Require(byCapability.Total == 1, "capability filter -> 1");
                var byTrace = await client.GetInvocationsAsync(new NodeInvocationListQuery(TraceId: invoke.TraceId), Seconds(20));
                Require(byTrace.Total == 1, "traceId filter -> 1");
                var byMissingTrace = await client.GetInvocationsAsync(new NodeInvocationListQuery(TraceId: "no-such-trace"), Seconds(20));
                Require(byMissingTrace.Total == 0, "unknown traceId filter -> 0");

                var beyond = await client.GetInvocationsAsync(new NodeInvocationListQuery(Limit: 1, Offset: 1), Seconds(20));
                Require(beyond.Total == 1 && beyond.Invocations.Count == 0 && !beyond.HasMore, "offset 1 of total 1 -> empty page, hasMore false");
            }
        );

        await Case(
            "console api: audit.list records the allow decision (summary only)",
            async () =>
            {
                if (invoke is null)
                    throw new InvalidOperationException("previous invoke missing");
                var audit = await client.GetAuditAsync(50, 0, Seconds(20));
                Require(audit.Total >= 1 && audit.Records.Count >= 1, "audit has a record after the allow");
                var record = audit.Records[0];
                System.Console.WriteLine("[audit] decision=" + record.Decision + " capability=" + record.Capability + "@" + record.Major
                    + " errorCode=" + (record.ErrorCode ?? "-") + " grantId=" + (record.GrantId ?? "-"));
                Require(record.Decision == "allow" && record.ErrorCode is null, "latest audit record is allow");
                Require(record.Capability == "kitx.system.info" && record.Major == 1, "audit capability@major");
                Require(record.GrantId == "grant-test-console-ui", "audit grantId");
                Require(record.TraceId == invoke.TraceId, "audit traceId matches the invoke");
                Require(record.Principal.Kind == "local_user" && record.Principal.Id == "u-kitx-test-console-ui", "audit principal");
                Require(audit.NewestFirst && audit.Limit == 50 && audit.Offset == 0, "audit paging metadata");

                var limited = await client.GetAuditAsync(1, 0, Seconds(20));
                Require(limited.Records.Count == 1 && limited.Limit == 1 && limited.Offset == 0, "audit limit 1 respected");
            }
        );

        await Case(
            "console api: grants.revoke → revokedAt, idempotent repeat, permission.revoked afterwards",
            async () =>
            {
                var revoked = await client.RevokeGrantAsync("grant-test-console-ui", Seconds(20));
                System.Console.WriteLine("[revoke] grantId=" + revoked.GrantId + " revoked=" + revoked.Revoked
                    + " alreadyRevoked=" + revoked.AlreadyRevoked + " revokedAt=" + revoked.RevokedAtUnixMs);
                Require(revoked.Revoked && !revoked.AlreadyRevoked, "first revoke: revoked=true, alreadyRevoked=false");
                Require(revoked.RevokedAtUnixMs > 0, "revokedAt > 0");

                var grants = await client.GetGrantsAsync(Seconds(20));
                Require(grants.Total == 1 && grants.Grants.Count == 1, "revoked grant stays in the list");
                Require(grants.Grants[0].RevokedAtUnixMs == revoked.RevokedAtUnixMs, "grants.list shows revokedAt");

                var repeat = await client.RevokeGrantAsync("grant-test-console-ui", Seconds(40));
                Require(repeat.AlreadyRevoked && repeat.Revoked && repeat.RevokedAtUnixMs == revoked.RevokedAtUnixMs,
                    "second revoke is idempotent and keeps the first revokedAt");

                var afterRevoke = await client.InvokeAsync(NodeInvokeRequest.ForSystemInfo(), Seconds(20));
                Require(afterRevoke.Status == "failed" && afterRevoke.Error?.Code == "permission.revoked",
                    "invoke after revoke is permission.revoked");
            }
        );

        await Case(
            "console api: grants.revoke unknown grant → invalid_argument + grant_not_found",
            async () =>
            {
                var exception = await RequireThrowsAsync<NodeIpcException>(() => client.RevokeGrantAsync("smoke-no-such-grant", Seconds(20)));
                System.Console.WriteLine("[revoke-missing] code=" + exception.Code + " message=" + exception.Message);
                Require(exception.Code == "invalid_argument", "error code invalid_argument");
                Require(exception.Error?.Details is { } details
                    && details.TryGetProperty("reason", out var reason) && reason.GetString() == "grant_not_found",
                    "details.reason == grant_not_found");
            }
        );

        await Case(
            "console api: disconnect",
            async () =>
            {
                await client.DisconnectAsync(Seconds(20));
                Require(client.State == NodeConnectionState.Disconnected, "State == Disconnected after DisconnectAsync");
            }
        );
    }

    private static async Task RunApprovalsRunFlowAsync()
    {
        var options = FakeNodeOptions("approvals-run");
        await using var client = new NodeIpcClient(options);
        client.StateChanged += (_, e) => System.Console.WriteLine("[state:fake-approvals] " + e.State);

        await Case(
            "approvals.list (fake): pending DTO parse, sanitized card (no input field), status filter",
            async () =>
            {
                await client.ConnectAsync(Seconds(20));
                var page = await client.GetApprovalsAsync(new NodeApprovalsListQuery(), Seconds(20));
                System.Console.WriteLine("[approvals.list] total=" + page.Total + " pending=" + page.Pending
                    + " shown=" + page.Approvals.Count + " hasMore=" + page.HasMore);
                Require(page.Total == 1 && page.Pending == 1 && page.Approvals.Count == 1, "one pending approval expected");
                Require(!page.HasMore && page.Retention.Terminal == 256 && page.Retention.MaxPending == 64, "retention/page metadata");

                var card = page.Approvals[0];
                Require(card.ApprovalId == "apr-fake-0001" && card.RequestId == "apr-fake-0001", "approvalId/requestId");
                Require(card.Source == "agent" && card.Kind == "tool" && card.Status == "pending", "source/kind/status");
                Require(card.RunId == "run-fake-0001" && card.TraceId == "tr-fake-approval-1", "runId/traceId");
                Require(card.NodeId is null && card.Provider == "kitx.fake", "nodeId/provider");
                Require(card.Capability == "kitx.desktop.setWallpaper@1", "capability");
                Require(card.Summary == "fake approval summary" && card.Reason == "fake approval reason", "summary/reason");
                Require(card.Effects == "writes" && card.Permissions.Count == 1 && card.Permissions[0] == "desktop.wallpaper.write", "effects/permissions");
                Require(card.RequiresApproval && card.CreatedAtMs == 1700000000000 && card.ExpiresAtMs == 1700000300000, "requiresApproval/createdAt/expiresAt");
                Require(card.ResolvedAtMs is null && card.Resolution is null, "pending card has no resolution");
                Require(card.CardDigest == "sha256:fake-digest-0001", "cardDigest");

                var scope = card.AuthorizationScope
                    ?? throw new InvalidOperationException("authorizationScope hint missing on pending card");
                System.Console.WriteLine("[approval.scope] eligible=" + scope.Eligible
                    + " subject=" + (scope.Subject?.Kind ?? "-") + "/" + (scope.Subject?.Id ?? "-")
                    + " capabilities=" + string.Join(",", scope.Capabilities)
                    + " resources=" + scope.Resources.Count + " maxCalls=" + scope.MaxCalls
                    + " expiresAtMs=" + scope.ExpiresAtMs);
                Require(scope.Eligible && scope.Reason is null, "authorizationScope eligible=true, reason=null");
                Require(scope.Subject is { Kind: "agent_session", Id: "run-fake-0001" }, "authorizationScope subject agent_session/run");
                Require(scope.Subject?.OnBehalfOf is { Kind: "local_user", Id: "u-fake" }, "authorizationScope subject onBehalfOf local_user/u-fake");
                Require(scope.Capabilities.Count == 1 && scope.Capabilities[0] == "kitx.desktop.setWallpaper@1", "authorizationScope capabilities");
                Require(scope.Resources.Count == 1 && scope.Resources[0].Kind == "desktop"
                    && scope.Resources[0].Pattern == "wallpaper" && scope.Resources[0].Spec == "desktop:wallpaper",
                    "authorizationScope resources kind/pattern/spec");
                Require(scope.MaxCalls == 1 && scope.ExpiresAtMs == 1700000300000, "authorizationScope maxCalls/expiresAtMs");

                var serialized = JsonSerializer.Serialize(card);
                Require(serialized.Contains("authorizationScope", StringComparison.OrdinalIgnoreCase), "authorizationScope is serialized in the DTO");
                Require(!serialized.Contains("input", StringComparison.OrdinalIgnoreCase),
                    "sanitized approval DTO exposes no input field");
                Require(!serialized.Contains("extraScopeNoise", StringComparison.Ordinal),
                    "unknown authorizationScope fields are ignored by the DTO whitelist");
                Require(!serialized.Contains("extraCardNoise", StringComparison.Ordinal),
                    "unknown extra fields from the wire are ignored by the DTO whitelist");

                var approvedEmpty = await client.GetApprovalsAsync(new NodeApprovalsListQuery(Status: "approved"), Seconds(20));
                Require(approvedEmpty.Total == 0 && approvedEmpty.Approvals.Count == 0, "status filter approved -> empty page before resolve");
                var allPage = await client.GetApprovalsAsync(new NodeApprovalsListQuery(Status: "all"), Seconds(20));
                Require(allPage.Total == 1 && allPage.Approvals.Count == 1, "status=all includes pending card");
            }
        );

        await Case(
            "run.authorize (fake): rejects stale digest / bad args, grants narrow scope, repeat reused",
            async () =>
            {
                var stale = await RequireThrowsAsync<NodeIpcException>(() =>
                    client.AuthorizeRunAsync("run-fake-0001", "apr-fake-0001", "sha256:wrong-digest", Seconds(20)));
                Require(stale.Code == "approval.stale" && stale.Error?.Layer == "permission", "wrong digest -> approval.stale");

                var badRun = await RequireThrowsAsync<ArgumentException>(() =>
                    client.AuthorizeRunAsync("", "apr-fake-0001", "sha256:fake-digest-0001", Seconds(20)));
                Require(badRun.ParamName == "runId", "empty runId must be rejected client-side");
                var badDigest = await RequireThrowsAsync<ArgumentException>(() =>
                    client.AuthorizeRunAsync("run-fake-0001", "apr-fake-0001", "", Seconds(20)));
                Require(badDigest.ParamName == "expectedCardDigest", "empty digest must be rejected client-side");

                var missingRun = await RequireThrowsAsync<NodeIpcException>(() =>
                    client.AuthorizeRunAsync("run-other", "apr-fake-0001", "sha256:fake-digest-0001", Seconds(20)));
                Require(missingRun.Code == "run.not_found", "unknown run -> run.not_found");
                var missingApproval = await RequireThrowsAsync<NodeIpcException>(() =>
                    client.AuthorizeRunAsync("run-fake-0001", "apr-other", "sha256:fake-digest-0001", Seconds(20)));
                Require(missingApproval.Code == "approval.not_found", "unknown approval -> approval.not_found");

                var first = await client.AuthorizeRunAsync(
                    "run-fake-0001", "apr-fake-0001", "sha256:fake-digest-0001", Seconds(20));
                System.Console.WriteLine("[run.authorize] grantId=" + first.GrantId + " reused=" + first.Reused
                    + " issuer=" + (first.Issuer?.Kind ?? "-") + "/" + (first.Issuer?.Id ?? "-")
                    + " subject=" + (first.Subject?.Kind ?? "-") + "/" + (first.Subject?.Id ?? "-")
                    + " capabilities=" + string.Join(",", first.Capabilities)
                    + " resources=" + first.Resources.Count + " maxCalls=" + first.Constraints.MaxCalls
                    + " expiresAtMs=" + first.Constraints.ExpiresAtMs + " requireApproval=" + first.Constraints.RequireApproval);
                Require(first.RunId == "run-fake-0001" && first.ApprovalId == "apr-fake-0001", "run.authorize runId/approvalId");
                Require(first.GrantId == "grant-fake-authorize-0001" && !first.Reused, "first run.authorize grantId/reused=false");
                Require(first.Issuer is { Kind: "local_user", Id: "u-fake" }, "issuer local_user/u-fake");
                Require(first.Subject is { Kind: "agent_session", Id: "run-fake-0001" }
                    && first.Subject?.OnBehalfOf is { Kind: "local_user", Id: "u-fake" }, "subject agent_session onBehalfOf local_user");
                Require(first.Capabilities.Count == 1 && first.Capabilities[0] == "kitx.desktop.setWallpaper@1", "capabilities parsed");
                Require(first.Resources.Count == 1 && first.Resources[0].Kind == "desktop"
                    && first.Resources[0].Pattern == "wallpaper" && first.Resources[0].Spec == "desktop:wallpaper", "resources parsed");
                Require(first.Constraints.MaxCalls == 1 && first.Constraints.ExpiresAtMs == 1700000300000
                    && first.Constraints.RequireApproval, "constraints parsed");

                var repeat = await client.AuthorizeRunAsync(
                    "run-fake-0001", "apr-fake-0001", "sha256:fake-digest-0001", Seconds(20));
                Require(repeat.Reused && repeat.GrantId == first.GrantId, "repeat run.authorize -> reused=true same grantId");
            }
        );

        await Case(
            "invocations.list (fake): agentRunId parsed, ordinary invocation nil, agentRunId filter ANDed",
            async () =>
            {
                var all = await client.GetInvocationsAsync(new NodeInvocationListQuery(Limit: 20), Seconds(20));
                System.Console.WriteLine("[invocations.fake] total=" + all.Total + " shown=" + all.Invocations.Count
                    + " agent=" + all.Invocations.Count(i => i.AgentRunId is not null));
                Require(all.Available && all.Total == 3 && all.Invocations.Count == 3, "fake fixture: 3 mixed invocations");
                Require(all.MaxRetained == 200 && all.Source == "in-memory", "fake invocations metadata");

                var agentInvocation = all.Invocations.FirstOrDefault(i => i.InvocationId == "inv-fake-agent-0001")
                    ?? throw new InvalidOperationException("agent invocation fixture missing");
                Require(agentInvocation.AgentRunId == "run-fake-0001", "agentRunId parsed from optional JSON field");
                Require(agentInvocation.Status == "succeeded" && agentInvocation.Capability == "kitx.system.info"
                    && agentInvocation.Major == 1, "agent invocation summary fields");
                Require(agentInvocation.TraceId == "tr-fake-agent-0001" && agentInvocation.RequestId == "agent-inv-fake-agent-0001",
                    "agent invocation traceId/requestId");
                Require(agentInvocation.Principal is { ValueKind: JsonValueKind.Object } agentPrincipal
                    && agentPrincipal.GetProperty("kind").GetString() == "agent_session", "agent invocation principal kind");

                var ordinary = all.Invocations.FirstOrDefault(i => i.InvocationId == "inv-fake-normal-0002")
                    ?? throw new InvalidOperationException("ordinary invocation fixture missing");
                Require(ordinary.AgentRunId is null, "ordinary invocation has no agentRunId (null)");
                Require(ordinary.Status == "succeeded" && ordinary.TraceId == "tr-fake-normal-0002", "ordinary invocation fields");
                var failed = all.Invocations.FirstOrDefault(i => i.InvocationId == "inv-fake-failed-0003")
                    ?? throw new InvalidOperationException("failed invocation fixture missing");
                Require(failed.AgentRunId is null && failed.Status == "failed" && failed.ErrorCode == "permission.denied",
                    "failed ordinary invocation keeps nil agentRunId/errorCode");

                var byAgent = await client.GetInvocationsAsync(
                    new NodeInvocationListQuery(AgentRunId: "run-fake-0001"), Seconds(20));
                System.Console.WriteLine("[invocations.fake] agentRunId=run-fake-0001 -> total=" + byAgent.Total);
                Require(byAgent.Total == 1 && byAgent.Invocations.Count == 1
                    && byAgent.Invocations[0].InvocationId == "inv-fake-agent-0001"
                    && byAgent.Invocations[0].AgentRunId == "run-fake-0001", "agentRunId filter returns only the agent invocation");
                var byUnknownAgent = await client.GetInvocationsAsync(
                    new NodeInvocationListQuery(AgentRunId: "run-none"), Seconds(20));
                Require(byUnknownAgent.Total == 0 && byUnknownAgent.Invocations.Count == 0, "unknown agentRunId -> 0");
                var agentAndStatus = await client.GetInvocationsAsync(
                    new NodeInvocationListQuery(AgentRunId: "run-fake-0001", Status: "failed"), Seconds(20));
                Require(agentAndStatus.Total == 0, "agentRunId AND status filter");
                var agentAndCapability = await client.GetInvocationsAsync(
                    new NodeInvocationListQuery(AgentRunId: "run-fake-0001", Capability: "kitx.system.info"), Seconds(20));
                Require(agentAndCapability.Total == 1, "agentRunId AND capability filter");
                var byStatus = await client.GetInvocationsAsync(new NodeInvocationListQuery(Status: "failed"), Seconds(20));
                Require(byStatus.Total == 1 && byStatus.Invocations[0].InvocationId == "inv-fake-failed-0003", "status filter still works");
                var byCapability = await client.GetInvocationsAsync(
                    new NodeInvocationListQuery(Capability: "kitx.system.info"), Seconds(20));
                Require(byCapability.Total == 2, "capability filter still works (agent + normal)");
                var byTrace = await client.GetInvocationsAsync(
                    new NodeInvocationListQuery(TraceId: "tr-fake-agent-0001"), Seconds(20));
                Require(byTrace.Total == 1 && byTrace.Invocations[0].AgentRunId == "run-fake-0001", "traceId filter still works");
            }
        );

        await Case(
            "approvals.resolve (fake): stale → approve → repeat alreadyResolved → conflict → resolved list",
            async () =>
            {
                var stale = await RequireThrowsAsync<NodeIpcException>(() =>
                    client.ResolveApprovalAsync("apr-fake-0001", "approve", null, "sha256:wrong-digest", Seconds(20)));
                Require(stale.Code == "approval.stale" && stale.Error?.Layer == "permission", "wrong digest -> approval.stale (layer permission)");

                var first = await client.ResolveApprovalAsync(
                    "apr-fake-0001", "approve", "smoke says yes", "sha256:fake-digest-0001", Seconds(20));
                System.Console.WriteLine("[approval.resolve] status=" + first.Status + " decision=" + first.Decision
                    + " alreadyResolved=" + first.AlreadyResolved + " resolvedBy=" + first.ResolvedBy);
                Require(first.ApprovalId == "apr-fake-0001" && first.Status == "approved" && first.Decision == "approve", "first approve result");
                Require(first.Scope == "once" && first.ResolvedBy == "local-stdio" && !first.AlreadyResolved, "scope/resolvedBy/alreadyResolved=false");
                Require(first.Reason == "smoke says yes" && first.ResolvedAtMs == 1700000100000, "reason/resolvedAtMs");

                var repeat = await client.ResolveApprovalAsync(
                    "apr-fake-0001", "approve", null, "sha256:fake-digest-0001", Seconds(20));
                Require(repeat.AlreadyResolved && repeat.Status == "approved" && repeat.Decision == "approve", "same decision -> alreadyResolved=true");
                Require(repeat.ResolvedAtMs == first.ResolvedAtMs, "repeat keeps resolvedAtMs");

                var conflict = await RequireThrowsAsync<NodeIpcException>(() =>
                    client.ResolveApprovalAsync("apr-fake-0001", "deny", null, "sha256:fake-digest-0001", Seconds(20)));
                System.Console.WriteLine("[approval.conflict] code=" + conflict.Code
                    + " details=" + (conflict.Error?.Details?.GetRawText() ?? "-"));
                Require(conflict.Code == "approval.already_resolved" && conflict.Error?.Layer == "permission", "other decision -> approval.already_resolved");
                Require(conflict.Error?.Details is { } conflictDetails
                    && conflictDetails.TryGetProperty("status", out var conflictStatus)
                    && conflictStatus.ValueKind == JsonValueKind.String
                    && conflictStatus.GetString() == "approved", "conflict details.status=approved");

                var notFound = await RequireThrowsAsync<NodeIpcException>(() =>
                    client.ResolveApprovalAsync("apr-missing", "approve", null, null, Seconds(20)));
                Require(notFound.Code == "approval.not_found", "unknown approval -> approval.not_found");

                var pendingAfter = await client.GetApprovalsAsync(new NodeApprovalsListQuery(Status: "pending"), Seconds(20));
                Require(pendingAfter.Total == 0 && pendingAfter.Approvals.Count == 0 && pendingAfter.Pending == 0, "pending list is empty after resolve");
                var approvedPage = await client.GetApprovalsAsync(new NodeApprovalsListQuery(Status: "approved"), Seconds(20));
                Require(approvedPage.Total == 1 && approvedPage.Approvals.Count == 1, "approved list has the resolved card");
                var resolved = approvedPage.Approvals[0];
                var resolution = resolved.Resolution
                    ?? throw new InvalidOperationException("resolved card carries resolution");
                Require(resolved.Status == "approved", "resolved card status approved");
                Require(resolution.ResolvedBy == "local-stdio" && resolution.Decision == "approve"
                    && resolution.Scope == "once" && !resolution.AlreadyResolved, "resolution fields");
                Require(resolved.ResolvedAtMs == first.ResolvedAtMs, "resolvedAtMs on resolved card");
                Require(resolved.CardDigest == "sha256:fake-digest-0001", "resolved card keeps cardDigest");
                Require(resolved.AuthorizationScope is null, "resolved card has no pending authorizationScope hint");

                var notPending = await RequireThrowsAsync<NodeIpcException>(() =>
                    client.AuthorizeRunAsync("run-fake-0001", "apr-fake-0001", "sha256:fake-digest-0001", Seconds(20)));
                Require(notPending.Code == "approval.not_pending", "run.authorize after approval -> approval.not_pending");
            }
        );

        await Case(
            "agent run (fake): run.start → run.status → run.cancel → cancelled status, run.not_found, script_invalid",
            async () =>
            {
                using var scriptDocument = JsonDocument.Parse("[{\"kind\":\"finish\",\"summary\":\"smoke fake\"}]");
                var started = await client.StartAgentRunAsync(
                    new NodeAgentRunStartRequest("smoke fake goal", scriptDocument.RootElement.Clone()), Seconds(20));
                System.Console.WriteLine("[run.start] runId=" + started.RunId + " traceId=" + started.TraceId + " status=" + started.Status);
                Require(started.RunId == "run-fake-0001" && started.TraceId == "tr-fake-run-1" && started.Status == "running", "run.start result");

                var running = await client.GetRunStatusAsync(started.RunId, Seconds(20));
                System.Console.WriteLine("[run.status] status=" + running.Status + " exitCode=" + (running.ExitCode?.ToString() ?? "-")
                    + " pendingApprovals=" + running.PendingApprovals + " cancelRequested=" + running.CancelRequested);
                Require(running.RunId == started.RunId && running.TraceId == started.TraceId && running.Status == "running", "running status");
                Require(running.ExitCode is null && running.EndedAtMs is null && running.Error is null && !running.CancelRequested, "running nulls");
                Require(running.StartedAtMs == 1700000000100, "startedAtMs");
                Require(running.PendingApprovals == 0, "pendingApprovals parsed (0 after approval was resolved)");

                var cancel = await client.CancelAgentRunAsync(started.RunId, Seconds(20));
                System.Console.WriteLine("[run.cancel] cancelled=" + cancel.Cancelled + " cancelRequested=" + cancel.CancelRequested
                    + " pendingApprovalsCancelled=" + cancel.PendingApprovalsCancelled + " status=" + cancel.Status);
                Require(cancel.RunId == started.RunId && cancel.Cancelled && cancel.CancelRequested, "cancel response booleans");
                Require(cancel.PendingApprovalsCancelled == 1 && cancel.Status == "running", "pendingApprovalsCancelled/status");
                Require(cancel.Note.Contains("fake cancel note", StringComparison.Ordinal), "cancel note");

                var cancelledStatus = await client.GetRunStatusAsync(started.RunId, Seconds(20));
                Require(cancelledStatus.Status == "cancelled" && cancelledStatus.CancelRequested, "status after cancel");
                Require(cancelledStatus.Error == "run_cancelled" && cancelledStatus.EndedAtMs == 1700000000900, "cancelled error/endedAtMs");

                var missingStatus = await RequireThrowsAsync<NodeIpcException>(() => client.GetRunStatusAsync("run-missing", Seconds(20)));
                Require(missingStatus.Code == "run.not_found", "unknown run.status -> run.not_found");
                var missingCancel = await RequireThrowsAsync<NodeIpcException>(() => client.CancelAgentRunAsync("run-missing", Seconds(20)));
                Require(missingCancel.Code == "run.not_found", "unknown run.cancel -> run.not_found");

                using var invalidScript = JsonDocument.Parse("[]");
                var invalidStart = await RequireThrowsAsync<NodeIpcException>(() =>
                    client.StartAgentRunAsync(new NodeAgentRunStartRequest("", invalidScript.RootElement.Clone()), Seconds(20)));
                Require(invalidStart.Code == "agent.script_invalid" && invalidStart.Error?.Layer == "lifecycle", "invalid goal/script -> agent.script_invalid");

                await client.DisconnectAsync(Seconds(20));
                Require(client.State == NodeConnectionState.Disconnected, "disconnected after fake approvals-run flow");
            }
        );
    }

    private static async Task RunWorkflowFlowAsync()
    {
        var options = FakeNodeOptions("workflow-run");
        await using var client = new NodeIpcClient(options);
        using var workflowDocument = JsonDocument.Parse(
            "{\"schema\":\"kitx.workflow/1\",\"id\":\"wf-cli-system-info\",\"revision\":1,\"nodes\":[]}");
        var workflow = workflowDocument.RootElement.Clone();

        await Case(
            "workflow.validate (fake): valid/issues/order/requirements/availability + JSON text overload",
            async () =>
            {
                await client.ConnectAsync(Seconds(20));
                var validation = await client.ValidateWorkflowAsync(workflow, Seconds(20));
                System.Console.WriteLine("[workflow.validate] workflowId=" + validation.WorkflowId
                    + " valid=" + validation.Valid + " runnable=" + validation.Runnable
                    + " issues=" + validation.Issues.Count + " order=" + string.Join(",", validation.Order)
                    + " availability=" + validation.Availability.Count);
                Require(validation.WorkflowId == "wf-cli-system-info" && validation.WorkflowRevision == 1, "workflowId/revision");
                Require(validation.Valid && validation.Runnable && validation.ErrorCount == 0 && validation.WarningCount == 0, "valid/runnable counts");
                Require(validation.NormalizedEdges == 3, "normalizedEdges parsed");
                Require(validation.Issues.Count == 1 && validation.Issues[0].Code == "workflow.normalized"
                    && validation.Issues[0].Severity == "info" && validation.Issues[0].Message == "fake normalized info", "issues parsed");
                Require(validation.Order.SequenceEqual(new[] { "info", "has_cpu", "gate", "info_again" }), "order parsed");
                Require(validation.Requirements.Capabilities.SequenceEqual(new[] { "kitx.system.info@1" }), "requirements capabilities");
                Require(validation.Requirements.Effects.SequenceEqual(new[] { "pure" }), "requirements effects");
                Require(validation.Requirements.Permissions.Count == 0 && validation.Requirements.Approvals.Count == 0
                    && validation.Requirements.Unresolved.Count == 0 && validation.Requirements.ContractApproval.Count == 0, "requirements empty lists");
                Require(validation.Availability.Count == 1 && validation.Availability[0].Capability == "kitx.system.info@1"
                    && validation.Availability[0].Available && !validation.Availability[0].TestOnly
                    && validation.Availability[0].Reason is null, "availability parsed");
                var plan = validation.AuthorizationPlan ?? throw new InvalidOperationException("authorizationPlan missing");
                Require(plan.Schema == "kitx.workflow-authorization-plan/1" && plan.PlanDigest == "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                    && plan.WorkflowId == "wf-cli-system-info" && plan.WorkflowRevision == 1 && !plan.Empty, "authorizationPlan identity/digest parsed");
                Require(plan.Entries.Count == 1 && plan.Entries[0].Capability == "kitx.system.info@1"
                    && plan.Entries[0].Resources.Count == 0 && plan.Entries[0].MaxCalls == 2
                    && !plan.Entries[0].RequireApproval && plan.Gated.Count == 0, "authorizationPlan entry/gated parsed");
                Require(validation.AuthorizationPlanError is null, "authorizationPlanError null");

                var fromText = await client.ValidateWorkflowAsync(
                    "{\"schema\":\"kitx.workflow/1\",\"id\":\"wf-cli-system-info\",\"revision\":1,\"nodes\":[]}", Seconds(20));
                Require(fromText.Valid && fromText.WorkflowId == validation.WorkflowId, "workflow.validate string overload accepted");
            }
        );

        await Case(
            "run.start kind=workflow → workflow run.status steps → run.trace afterSeq paging",
            async () =>
            {
                using var inputsDocument = JsonDocument.Parse("{\"includeProcess\":true}");
                var started = await client.StartWorkflowRunAsync(new NodeWorkflowRunStartRequest(
                    workflow, inputsDocument.RootElement.Clone()), Seconds(20));
                System.Console.WriteLine("[workflow.run.start] runId=" + started.RunId + " workflowId=" + started.WorkflowId);
                Require(started.RunId == "run-fake-workflow-0001" && started.TraceId == "tr-fake-workflow-0001"
                    && started.Status == "running", "workflow run.start result");
                Require(started.WorkflowId == "wf-cli-system-info" && started.WorkflowRevision == 1, "workflow run.start workflowId/revision");
                Require(started.AuthorizationPlanDigest is null && started.AuthorizationGrants == 0, "run.start without digest sends none/grants0");

                var status = await client.GetRunStatusAsync(started.RunId, Seconds(20));
                System.Console.WriteLine("[workflow.run.status] kind=" + (status.Kind ?? "-") + " status=" + status.Status
                    + " exitCode=" + (status.ExitCode?.ToString() ?? "-") + " steps=" + (status.Steps?.Count.ToString() ?? "null"));
                Require(status.Kind == "workflow" && status.Status == "succeeded" && status.ExitCode == 0
                    && status.PendingApprovals == 0 && !status.CancelRequested, "workflow status basics");
                Require(status.WorkflowId == "wf-cli-system-info" && status.WorkflowRevision == 1
                    && status.StepCount == 4 && status.Steps is { Count: 4 }, "workflow status workflowId/revision/stepCount");
                var infoStep = status.Steps![0];
                Require(infoStep.NodeId == "info" && infoStep.Status == "succeeded" && infoStep.DurationMs == 1
                    && infoStep.ErrorCode is null && infoStep.Capability == "kitx.system.info@1", "step info parsed");
                var skipped = status.Steps[3];
                Require(skipped.NodeId == "info_again" && skipped.Status == "skipped"
                    && skipped.DurationMs is null && skipped.SkippedReason == "condition_false", "skippedReason parsed");
                Require(status.Usage is { ValueKind: JsonValueKind.Object } usage && usage.GetProperty("calls").GetInt32() == 1, "workflow usage parsed");

                var trace = await client.GetWorkflowTraceAsync(started.RunId, null, 2, Seconds(20));
                System.Console.WriteLine("[workflow.run.trace] available=" + trace.Available + " total=" + trace.Total
                    + " returned=" + trace.Returned + " truncated=" + trace.Truncated + " events=" + trace.Events.Count);
                Require(trace.Available && trace.Total == 7 && trace.Returned == 2 && trace.Events.Count == 2 && trace.Truncated,
                    "trace first page metadata");
                Require(trace.Redaction is not null && trace.RedactionInfo is { Policy: "fake-redact-policy" }
                    && trace.RedactionInfo.Fields.Count == 1, "trace redaction parsed");
                Require(trace.Events[0].Seq == 1 && trace.Events[0].Kind == "run.started"
                    && trace.Events[1].Seq == 2 && trace.Events[1].NodeId == "info"
                    && trace.Events[1].Capability == "kitx.system.info", "trace event parsed");
                Require(trace.Events[1].Detail is not null && trace.Events[1].DetailDigest == "sha256:fake-trace-digest-2", "trace detail/detailDigest parsed");

                var next = await client.GetWorkflowTraceAsync(started.RunId, trace.Events[^1].Seq, 2, Seconds(20));
                System.Console.WriteLine("[workflow.run.trace.next] afterSeq=" + (next.AfterSeq?.ToString() ?? "-")
                    + " firstSeq=" + (next.Events.Count > 0 ? next.Events[0].Seq.ToString() : "-") + " returned=" + next.Returned);
                Require(next.AfterSeq == 2 && next.Events.Count == 2 && next.Events[0].Seq == 3 && next.Events[1].Seq == 4
                    && next.Events.All(e => e.Seq > 2), "trace afterSeq paging advances seq");

                var missing = await RequireThrowsAsync<NodeIpcException>(() => client.GetWorkflowTraceAsync("run-none", null, 10, Seconds(20)));
                Require(missing.Code == "run.not_found", "run.trace unknown runId -> run.not_found");
            }
        );

        await Case(
            "workflow authorizationPlan (fake): start with planDigest → echo + authorizationGrants=1; wrong digest → authorization_plan_mismatch",
            async () =>
            {
                var validation = await client.ValidateWorkflowAsync(workflow, Seconds(20));
                var plan = validation.AuthorizationPlan ?? throw new InvalidOperationException("fake authorizationPlan missing");
                var planned = await client.StartWorkflowRunAsync(new NodeWorkflowRunStartRequest(
                    workflow, AuthorizationPlanDigest: plan.PlanDigest), Seconds(20));
                System.Console.WriteLine("[workflow.plan.start] digest=" + (planned.AuthorizationPlanDigest ?? "-")
                    + " grants=" + planned.AuthorizationGrants);
                Require(planned.AuthorizationPlanDigest == plan.PlanDigest && planned.AuthorizationGrants == 1,
                    "start with planDigest echoes digest and reports authorizationGrants=1");
                var wrongDigest = "sha256:" + new string('0', 64);
                var mismatch = await RequireThrowsAsync<NodeIpcException>(() => client.StartWorkflowRunAsync(
                    new NodeWorkflowRunStartRequest(workflow, AuthorizationPlanDigest: wrongDigest), Seconds(20)));
                Require(mismatch.Code == "invalid_argument" && mismatch.Error?.Details is { } details
                    && details.TryGetProperty("reason", out var reason) && reason.GetString() == "authorization_plan_mismatch"
                    && details.TryGetProperty("expectedPlanDigest", out var expected)
                    && expected.GetString() == plan.PlanDigest, "wrong planDigest -> authorization_plan_mismatch + expectedPlanDigest");
            }
        );

        await Case(
            "workflow approval card (fake): workflow material parsed, no authorizationScope, run.authorize ineligible, approve",
            async () =>
            {
                var pending = await client.GetApprovalsAsync(new NodeApprovalsListQuery(Status: "pending"), Seconds(20));
                Require(pending.Total == 1 && pending.Pending == 1 && pending.Approvals.Count == 1, "one workflow pending card");
                var card = pending.Approvals[0];
                System.Console.WriteLine("[workflow.approval] card=" + card.ApprovalId + " source=" + card.Source
                    + " kind=" + card.Kind + " capability=" + (card.Capability ?? "-") + " nodeId=" + (card.NodeId ?? "-"));
                Require(card.Source == "workflow" && card.Kind == "workflow_approval" && card.Status == "pending", "workflow card source/kind/status");
                Require(card.RunId == "run-fake-workflow-0001" && card.NodeId == "approve"
                    && card.Capability == "kitx.desktop.set-wallpaper@1" && card.RequiresApproval, "workflow card ids/capability");
                Require(card.AuthorizationScope is null, "workflow card has no authorizationScope");
                var material = card.Workflow ?? throw new InvalidOperationException("workflow approval material missing");
                System.Console.WriteLine("[workflow.approval] material prompt=" + material.Prompt + " gates=" + string.Join(",", material.Gates)
                    + " inputs=" + material.Inputs.Count + " resources=" + material.Resources.Count + " digest=" + material.MaterialDigest);
                Require(material.Prompt == "fake workflow approval prompt" && material.Gates.SequenceEqual(new[] { "wallpaper" })
                    && material.Permissions.SequenceEqual(new[] { "desktop.wallpaper.write" })
                    && material.Effects.SequenceEqual(new[] { "writes" }) && material.MaterialDigest == "sha256:fake-workflow-material-digest", "workflow material summary parsed");
                Require(material.Inputs.Count == 1 && material.Inputs[0].Node == "wallpaper" && material.Inputs[0].Port == "image"
                    && material.Inputs[0].Type == "resourceRef" && material.Inputs[0].Source == "style.image"
                    && material.Inputs[0].Resolved && material.Inputs[0].Digest == "sha256:fake-input-digest"
                    && material.Inputs[0].Description == "resourceRef - image/png - 2048 bytes", "workflow material inputs parsed");
                Require(material.Resources.Count == 1 && material.Resources[0].Node == "wallpaper"
                    && material.Resources[0].FileId == "file-fake-1" && material.Resources[0].MediaType == "image/png"
                    && material.Resources[0].Size == "2048" && material.Resources[0].Revision == "r1"
                    && material.Resources[0].Digest == "sha256:fake-resource-digest", "workflow material resources parsed");
                Require(!JsonSerializer.Serialize(card).Contains("extraCardNoise", StringComparison.Ordinal), "unknown workflow card noise ignored");

                var ineligible = await RequireThrowsAsync<NodeIpcException>(() =>
                    client.AuthorizeRunAsync("run-fake-workflow-0001", "apr-wf-approve-1", "sha256:fake-workflow-approval-digest", Seconds(20)));
                Require(ineligible.Code == "invalid_argument"
                    && ineligible.Error?.Details is { } ineligibleDetails
                    && ineligibleDetails.TryGetProperty("reason", out var ineligibleReason)
                    && ineligibleReason.ValueKind == JsonValueKind.String
                    && ineligibleReason.GetString() == "run.authorize_not_eligible", "workflow approval is run.authorize ineligible");

                var stale = await RequireThrowsAsync<NodeIpcException>(() =>
                    client.ResolveApprovalAsync("apr-wf-approve-1", "approve", null, "sha256:wrong-wf-digest", Seconds(20)));
                Require(stale.Code == "approval.stale", "workflow approval wrong digest -> approval.stale");
                var resolved = await client.ResolveApprovalAsync(
                    "apr-wf-approve-1", "approve", "smoke workflow approve", "sha256:fake-workflow-approval-digest", Seconds(20));
                System.Console.WriteLine("[workflow.approval.resolve] status=" + resolved.Status + " decision=" + (resolved.Decision ?? "-"));
                Require(resolved.Status == "approved" && resolved.Decision == "approve" && !resolved.AlreadyResolved, "workflow approval approve result");
                var after = await client.GetApprovalsAsync(new NodeApprovalsListQuery(Status: "pending"), Seconds(20));
                Require(after.Total == 0 && after.Pending == 0, "workflow pending cleared after approve");
                var all = await client.GetApprovalsAsync(new NodeApprovalsListQuery(Status: "all"), Seconds(20));
                Require(all.Total == 1 && all.Approvals[0].Status == "approved"
                    && all.Approvals[0].Resolution?.Decision == "approve", "workflow approved card retained");
            }
        );

        await client.DisconnectAsync(Seconds(20));
        Require(client.State == NodeConnectionState.Disconnected, "disconnected after workflow-run fake flow");
    }

    private static async Task RunPendingRegressionFlowAsync()
    {
        await DuplicateRequestIdFlowAsync();
        await OutOfOrderFlowAsync();
        await ShutdownAckBeforeResultFlowAsync();
        await OversizedInboundFrameFlowAsync();
    }

    private static NodeIpcOptions FakeNodeOptions(string scenario)
    {
        var executable = Path.Combine(
            AppContext.BaseDirectory,
            OperatingSystem.IsWindows() ? "KitX.Console.Smoke.exe" : "KitX.Console.Smoke"
        );
        if (!File.Exists(executable))
            throw new InvalidOperationException("fake node apphost not found: " + executable);

        return new NodeIpcOptions
        {
            ExecutablePath = executable,
            Arguments = new[] { "--fake-node", scenario },
        };
    }

    private static async Task DuplicateRequestIdFlowAsync()
    {
        var options = FakeNodeOptions("duplicate");
        await using var client = new NodeIpcClient(options);
        client.StateChanged += (_, e) => System.Console.WriteLine("[state:fake-duplicate] " + e.State);

        await Case(
            "pending: duplicate in-flight id rejected; settled entry removed; same id reusable",
            async () =>
            {
                await client.ConnectAsync(Seconds(20));

                var holdInput = JsonSerializer.SerializeToElement(new Dictionary<string, object?> { ["hold"] = true });
                var first = client.InvokeAsync(new NodeInvokeRequest("kitx.system.info", 1, holdInput, "dup-request"));

                var duplicate = await RequireThrowsAsync<InvalidOperationException>(
                    () => client.InvokeAsync(new NodeInvokeRequest("kitx.system.info", 1, holdInput, "dup-request"))
                );
                System.Console.WriteLine("[duplicate] rejected in-flight duplicate: " + duplicate.Message);
                Require(client.PendingRequestCount == 1, "PendingRequestCount == 1 while first is in flight");

                var cancel = await client.CancelAsync("dup-request", Seconds(20));
                Require(!cancel.Cancelled && cancel.Reason == "not_found", "fake cancel response parsed");

                var firstResult = await first;
                Require(firstResult.IsSuccess && firstResult.RequestId == "dup-request", "parked first request resolved by id");
                Require(client.PendingRequestCount == 0, "PendingRequestCount == 0 after success");

                var again = await client.InvokeAsync(
                    new NodeInvokeRequest("kitx.system.info", 1, holdInput, "dup-request"),
                    Seconds(20)
                );
                Require(again.IsSuccess && again.RequestId == "dup-request", "same request id accepted again after settlement");
                Require(client.PendingRequestCount == 0, "PendingRequestCount == 0 after id reuse");

                await client.DisconnectAsync(Seconds(20));
                Require(client.State == NodeConnectionState.Disconnected, "State == Disconnected");
            }
        );
    }

    private static async Task OutOfOrderFlowAsync()
    {
        var options = FakeNodeOptions("out-of-order");
        await using var client = new NodeIpcClient(options);
        client.StateChanged += (_, e) => System.Console.WriteLine("[state:fake-out-of-order] " + e.State);

        await Case(
            "pending: out-of-order responses map back by request id",
            async () =>
            {
                await client.ConnectAsync(Seconds(20));

                var inputA = JsonSerializer.SerializeToElement(new Dictionary<string, object?> { ["which"] = "A" });
                var inputB = JsonSerializer.SerializeToElement(new Dictionary<string, object?> { ["which"] = "B" });

                var firstTask = client.InvokeAsync(new NodeInvokeRequest("kitx.system.info", 1, inputA, "ooo-A"));
                var secondTask = client.InvokeAsync(new NodeInvokeRequest("kitx.system.info", 1, inputB, "ooo-B"));
                Require(client.PendingRequestCount == 2, "two requests in flight");

                var results = await Task.WhenAll(firstTask, secondTask);
                var a = results[0];
                var b = results[1];

                System.Console.WriteLine(
                    "[out-of-order] A invocationId=" + a.InvocationId + " echo=" + (a.Output?.GetRawText() ?? "null")
                    + " | B invocationId=" + b.InvocationId + " echo=" + (b.Output?.GetRawText() ?? "null")
                );

                Require(a.RequestId == "ooo-A" && b.RequestId == "ooo-B", "request ids preserved");
                Require(a.IsSuccess && b.IsSuccess, "both succeeded");
                Require(ReadWhich(a.Output) == "A", "A received A's output");
                Require(ReadWhich(b.Output) == "B", "B received B's output");
                // The fake answered B first and A second: the invocation ids show the reversed wire order.
                Require(b.InvocationId == "inv-fake-0001" && a.InvocationId == "inv-fake-0002", "responses arrived out of order and still mapped by id");
                Require(client.PendingRequestCount == 0, "PendingRequestCount == 0 after out-of-order responses");

                await client.DisconnectAsync(Seconds(20));
                Require(client.State == NodeConnectionState.Disconnected, "State == Disconnected");
            }
        );
    }

    private static async Task ShutdownAckBeforeResultFlowAsync()
    {
        var options = FakeNodeOptions("shutdown-race");
        await using var client = new NodeIpcClient(options);
        client.StateChanged += (_, e) => System.Console.WriteLine("[state:fake-shutdown] " + e.State);

        await Case(
            "pending: shutdown ack can arrive before the in-flight invoke result",
            async () =>
            {
                await client.ConnectAsync(Seconds(20));

                var input = JsonSerializer.SerializeToElement(new Dictionary<string, object?> { ["which"] = "S" });
                var invokeTask = client.InvokeAsync(new NodeInvokeRequest("kitx.system.info", 1, input, "shutdown-pending"));
                Require(client.PendingRequestCount == 1, "invoke is in flight before shutdown");

                await client.DisconnectAsync(Seconds(20));
                Require(client.State == NodeConnectionState.Disconnected, "State == Disconnected after shutdown");

                var result = await invokeTask;
                System.Console.WriteLine(
                    "[shutdown-ack] in-flight result delivered after ack: status=" + result.Status
                    + " requestId=" + result.RequestId + " invocationId=" + result.InvocationId
                );
                Require(result.IsSuccess && result.RequestId == "shutdown-pending", "in-flight result delivered after the shutdown ack");
                Require(ReadWhich(result.Output) == "S", "in-flight result matches its request id");
                Require(client.PendingRequestCount == 0, "PendingRequestCount == 0 after shutdown");
            }
        );
    }

    private static async Task OversizedInboundFrameFlowAsync()
    {
        var options = FakeNodeOptions("oversized");
        await using var client = new NodeIpcClient(options);
        client.StateChanged += (_, e) => System.Console.WriteLine("[state:fake-oversized] " + e.State);

        await Case(
            "inbound: a node frame larger than 4 MiB is rejected without unbounded buffering",
            async () =>
            {
                await client.ConnectAsync(Seconds(20));

                var pingTask = client.PingAsync(Seconds(20));
                var failure = await RequireThrowsAsync<NodeIpcException>(() => pingTask);
                System.Console.WriteLine("[oversized] ping failed with " + failure.Code + ": " + failure.Message);
                Require(failure.Code == "transport.closed", "pending ping fails with transport.closed when the oversized frame aborts the transport");

                var sawLimit = false;
                for (var attempt = 0; attempt < 200 && !sawLimit; attempt++)
                {
                    sawLimit = (client.LastUnmatchedError ?? "").Contains("protocol.frame_too_large", StringComparison.Ordinal);
                    if (!sawLimit)
                        await Task.Delay(10);
                }

                System.Console.WriteLine("[oversized] LastUnmatchedError=" + (client.LastUnmatchedError ?? "null"));
                Require(sawLimit, "LastUnmatchedError reports protocol.frame_too_large");
                Require(client.State == NodeConnectionState.Faulted, "State == Faulted after oversized inbound frame");
                Require(client.PendingRequestCount == 0, "PendingRequestCount == 0 after oversized frame");

                await client.DisconnectAsync(Seconds(20));
                Require(client.State == NodeConnectionState.Disconnected, "State == Disconnected after cleanup");
            }
        );
    }

    private static string? ReadWhich(JsonElement? output) =>
        output is { ValueKind: JsonValueKind.Object } value
        && value.TryGetProperty("which", out var which)
        && which.ValueKind == JsonValueKind.String
            ? which.GetString()
            : null;

    private static async Task<TException> RequireThrowsAsync<TException>(Func<Task> action) where TException : Exception
    {
        try
        {
            await action();
        }
        catch (TException exception)
        {
            return exception;
        }

        throw new InvalidOperationException("Expected " + typeof(TException).Name + " but the call succeeded.");
    }

    private static async Task Case(string name, Func<Task> body)
    {
        try
        {
            await body();
            _passed++;
            System.Console.WriteLine("[PASS] " + name);
        }
        catch (Exception exception)
        {
            _failed++;
            System.Console.Error.WriteLine("[FAIL] " + name + ": " + Describe(exception));
        }
    }

    private static void Require(bool condition, string message)
    {
        if (!condition)
            throw new InvalidOperationException(message);
    }

    private static string Describe(Exception exception)
    {
        if (exception is NodeIpcException ipc)
            return "NodeIpcException[" + ipc.Code + "]: " + ipc.Message;
        return exception.GetType().Name + ": " + exception.Message;
    }

    private static CancellationToken Seconds(double seconds) =>
        new CancellationTokenSource(TimeSpan.FromSeconds(seconds)).Token;

    private static int Usage(string message)
    {
        System.Console.Error.WriteLine("[smoke] " + message);
        PrintUsage();
        return 2;
    }

    private static void PrintUsage()
    {
        System.Console.WriteLine("Usage: KitX.Console.Smoke --node <path-to-kitx-node(.exe)> [--identity console-ui]");
        System.Console.WriteLine("       (or set KITX_NODE_PATH)");
        System.Console.WriteLine("       internal test peer: KitX.Console.Smoke --fake-node duplicate|out-of-order|shutdown-race");
        System.Console.WriteLine("Exit codes: 0 = all passed, 1 = failed, 2 = usage.");
    }
}