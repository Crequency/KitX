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