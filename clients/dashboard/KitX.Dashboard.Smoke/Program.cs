using System.Diagnostics;
using System.Net;
using System.Net.Sockets;
using System.Text.Json;
using System.Runtime.InteropServices;
using System.Runtime.Versioning;
using KitX.Dashboard.Core;
using KitX.Dashboard.Presentation;
using KitX.Console.Node;

namespace KitX.Dashboard.Smoke;

internal static class Program
{
    private const string Usage = "Usage: KitX.Dashboard.Smoke --node <kitx-node(.exe)> [--dev-test-identity <label>] [--controller-smoke] [--fault-smoke] [--cancel-smoke] [--devices-smoke] [--discovery-smoke]" + " (or set KITX_NODE_PATH)";

    private static async Task<int> Main(string[] args)
    {
        string? nodePath = null;
        string? devLabel = null;
        var controllerSmoke = false;
        var faultSmoke = false;
        var cancelSmoke = false;
        var devicesSmoke = false;
        var discoverySmoke = false;

        for (var index = 0; index < args.Length; index++)
        {
            switch (args[index])
            {
                case "--help":
                case "-h":
                    System.Console.WriteLine(Usage);
                    return 0;
                case "--node":
                    if (index + 1 >= args.Length) { System.Console.Error.WriteLine(Usage); return 2; }
                    nodePath = args[++index];
                    break;
                case "--dev-test-identity":
                    if (index + 1 >= args.Length) { System.Console.Error.WriteLine(Usage); return 2; }
                    devLabel = args[++index];
                    break;
                case "--controller-smoke":
                    controllerSmoke = true;
                    break;
                case "--fault-smoke":
                    faultSmoke = true;
                    break;
                case "--cancel-smoke":
                    cancelSmoke = true;
                    break;
                case "--devices-smoke":
                    devicesSmoke = true;
                    break;
                case "--discovery-smoke":
                    discoverySmoke = true;
                    break;
                default:
                    System.Console.Error.WriteLine("[dashboard-smoke] unknown argument: " + args[index]);
                    System.Console.Error.WriteLine(Usage);
                    return 2;
            }
        }

        if (string.IsNullOrWhiteSpace(nodePath))
            nodePath = Environment.GetEnvironmentVariable("KITX_NODE_PATH");
        if (string.IsNullOrWhiteSpace(nodePath))
        {
            System.Console.Error.WriteLine("[dashboard-smoke] missing --node (or KITX_NODE_PATH).");
            System.Console.Error.WriteLine(Usage);
            return 2;
        }

        if (devLabel is not null && string.IsNullOrWhiteSpace(devLabel))
        {
            System.Console.Error.WriteLine("[dashboard-smoke] --dev-test-identity requires a non-empty label.");
            return 2;
        }

        if (controllerSmoke)
            return await RunControllerSmokeAsync(nodePath.Trim(), string.IsNullOrWhiteSpace(devLabel) ? null : devLabel.Trim());

        if (faultSmoke)
            return await RunFaultSmokeAsync(nodePath.Trim(), string.IsNullOrWhiteSpace(devLabel) ? null : devLabel.Trim());

        if (cancelSmoke)
            return await RunCancelSmokeAsync(nodePath.Trim(), string.IsNullOrWhiteSpace(devLabel) ? null : devLabel.Trim());

        if (devicesSmoke)
            return await RunDevicesSmokeAsync(nodePath.Trim(), string.IsNullOrWhiteSpace(devLabel) ? null : devLabel.Trim());

        if (discoverySmoke)
            return await RunDiscoverySmokeAsync(nodePath.Trim(), string.IsNullOrWhiteSpace(devLabel) ? null : devLabel.Trim());

        return await RunAsync(nodePath.Trim(), string.IsNullOrWhiteSpace(devLabel) ? null : devLabel.Trim());
    }

    private static async Task<int> RunAsync(string nodePath, string? devTestIdentity)
    {
        var checks = 0;
        var failures = 0;
        void Check(bool condition, string name)
        {
            checks++;
            if (condition)
            {
                System.Console.WriteLine("[dashboard-smoke] ok " + name);
            }
            else
            {
                failures++;
                System.Console.Error.WriteLine("[dashboard-smoke] FAIL " + name);
            }
        }

        try
        {
            await using var session = new DashboardSession(nodePath, devTestIdentity);
            await session.ConnectAsync();
            var ready = session.ReadyInfo;
            Check(session.IsConnected && ready is not null, "connected + ready");
            Check(ready?.Protocol == 1, "ready.protocol == 1");
            Check(!string.IsNullOrWhiteSpace(ready?.InstanceId), "ready.instanceId present");
            Check(ready?.Principal is not null && !string.IsNullOrWhiteSpace(ready.Principal.Id), "ready.principal present");
            Check((ready?.CapabilityCount ?? 0) >= 1, "ready.capabilityCount >= 1");
            System.Console.WriteLine("[dashboard-smoke] ready instanceId=" + (ready?.InstanceId ?? "—")
                + " principal=" + (ready?.Principal?.Id ?? "—")
                + " capabilities=" + (ready?.CapabilityCount.ToString() ?? "—")
                + " grants=" + (ready?.GrantCount?.ToString() ?? "—")
                + " isolated=" + (ready?.IsolatedTestIdentity == true ? "true" : "false"));

            await session.RefreshOverviewAsync();
            var capabilities = session.Capabilities;
            Check(capabilities is not null, "capabilities.list returned");
            Check((capabilities?.Capabilities.Count ?? 0) >= 1, "capabilities.list non-empty");
            Check(capabilities?.Capabilities.Any(c => c.Capability == "kitx.system.info" && c.Major == 1 && c.Available) == true,
                "capabilities includes available kitx.system.info@1");
            Check(session.Grants is not null, "grants.list returned");

            if (devTestIdentity is null)
            {
                Check(ready?.IsolatedTestIdentity == false, "default u-local is not isolated");
                Check(session.Grants?.Total == 0, "u-local grants.list total == 0");
            }
            else
            {
                Check(ready?.IsolatedTestIdentity == true, "explicit dev-test identity is isolated");
                Check(session.Grants?.Total > 0, "explicit dev-test identity has a wildcard test Grant");
            }

            var result = await session.InvokeSystemInfoAsync();
            if (devTestIdentity is null)
            {
                Check(result.Status == "failed", "u-local invoke status == failed");
                Check(result.Error?.Code == "permission.denied", "u-local error.code == permission.denied");
                Check(result.Error?.Layer == "permission", "u-local error.layer == permission");
                System.Console.WriteLine("[dashboard-smoke] u-local system.info status=" + result.Status
                    + " error.code=" + (result.Error?.Code ?? "—")
                    + " layer=" + (result.Error?.Layer ?? "—")
                    + " invocationId=" + result.InvocationId);
            }
            else
            {
                Check(result.IsSuccess, "dev-test invoke succeeded");
                System.Console.WriteLine("[dashboard-smoke] dev-test system.info status=" + result.Status
                    + " invocationId=" + result.InvocationId);
            }

            await session.RefreshOverviewAsync();
            Check(session.Invocations is not null && session.Invocations.Total >= 1, "invocations.list records the invoke");
            Check(session.Invocations?.Invocations.Any(i => i.InvocationId == result.InvocationId) == true,
                "invocation summary matches invocationId");
            Check(session.Audit is not null && session.Audit.Records.Count >= 1, "audit.list records the invoke");
            var expectedDecision = devTestIdentity is null ? "deny" : "allow";
            Check(session.Audit?.Records.Any(a => a.Decision == expectedDecision && a.Capability.StartsWith("kitx.system.info", StringComparison.Ordinal)) == true,
                "audit decision == " + expectedDecision + " for kitx.system.info");
            System.Console.WriteLine("[dashboard-smoke] snapshot capabilities=" + (session.Capabilities?.Capabilities.Count.ToString() ?? "—")
                + " grants=" + (session.Grants?.Total.ToString() ?? "—")
                + " invocations=" + (session.Invocations?.Total.ToString() ?? "—")
                + " audit=" + (session.Audit?.Total.ToString() ?? "—"));

            if (failures != 0)
            {
                System.Console.Error.WriteLine("[dashboard-smoke] FAIL checks=" + checks + " failures=" + failures);
                return 1;
            }

            System.Console.WriteLine("[dashboard-smoke] PASS checks=" + checks + " failures=0 mode=" + (devTestIdentity is null ? "u-local" : "dev-test"));
            return 0;
        }
        catch (Exception exception)
        {
            System.Console.Error.WriteLine("[dashboard-smoke] EXCEPTION: " + exception);
            return 1;
        }
    }


    /// <summary>
    /// Real-Node exercise of the DashboardController state machine + generic invoke path.
    /// This is a separate opt-in mode so the existing CI-checked u-local 18/0 and dev-test 16/0
    /// outputs remain byte-for-byte stable.
    /// </summary>
    private static async Task<int> RunControllerSmokeAsync(string nodePath, string? devTestIdentity)
    {
        var checks = 0;
        var failures = 0;
        void Check(bool condition, string name)
        {
            checks++;
            if (condition) System.Console.WriteLine("[dashboard-controller-smoke] ok " + name);
            else
            {
                failures++;
                System.Console.Error.WriteLine("[dashboard-controller-smoke] FAIL " + name);
            }
        }

        try
        {
            await using var controller = new DashboardController();
            var connected = await controller.ConnectAsync(nodePath, devTestIdentity);
            Check(connected, "controller connect");
            var snapshot = controller.GetSnapshot();
            Check(snapshot.IsConnected && !snapshot.IsBusy, "snapshot connected and idle");
            Check(snapshot.Capabilities?.Capabilities.Any(c => c.Capability == "kitx.system.info" && c.Major == 1 && c.Available) == true,
                "catalogue contains kitx.system.info@1");

            var gated = await controller.InvokeAsync("kitx.desktop.set-wallpaper", 1, JsonDocument.Parse("{}").RootElement.Clone());
            Check(!gated, "unavailable/approval-required capability is refused before Node call");
            Check(controller.GetSnapshot().OperationMessage?.Contains("不可用") == true, "gate explains unavailable capability");
            Check(controller.GetSnapshot().LastInvoke is null, "refused gate has no fake invoke result");

            var input = JsonDocument.Parse("{\"includeProcess\":false}").RootElement.Clone();
            var attempted = await controller.InvokeAsync("kitx.system.info", 1, input);
            Check(attempted, "controller generic invoke completed");
            snapshot = controller.GetSnapshot();
            var result = snapshot.LastInvoke;
            Check(result is not null, "LastInvoke recorded");
            Check(snapshot.LastInvokeCapability == "kitx.system.info@1", "last invoke capability labelled");
            if (devTestIdentity is null)
            {
                Check(result?.Status == "failed", "u-local controller invoke failed");
                Check(result?.Error?.Code == "permission.denied", "u-local controller permission.denied");
                Check(result?.Error?.Layer == "permission", "u-local controller error.layer=permission");
            }
            else
            {
                Check(result?.IsSuccess == true, "dev-test controller invoke succeeded");
                Check(snapshot.ReadyInfo?.IsolatedTestIdentity == true, "dev-test controller isolated identity");
            }
            Check(snapshot.IsConnected && !snapshot.IsBusy, "business failure/success does not disconnect");
            Check(snapshot.Invocations?.Invocations.Any(i => i.InvocationId == result?.InvocationId) == true,
                "invoke triggered invocations refresh");
            var expectedDecision = devTestIdentity is null ? "deny" : "allow";
            Check(snapshot.Audit?.Records.Any(a => a.Decision == expectedDecision && a.Capability.StartsWith("kitx.system.info", StringComparison.Ordinal)) == true,
                "invoke triggered audit refresh with " + expectedDecision);

            var refreshed = await controller.RefreshAsync();
            Check(refreshed, "single-flight refresh works after invoke");
            await controller.DisconnectAsync();
            snapshot = controller.GetSnapshot();
            Check(!snapshot.IsConnected && !snapshot.IsBusy && !snapshot.HasSession, "disconnect clears controller state");

            if (failures != 0)
            {
                System.Console.Error.WriteLine("[dashboard-controller-smoke] FAIL checks=" + checks + " failures=" + failures);
                return 1;
            }
            System.Console.WriteLine("[dashboard-controller-smoke] PASS checks=" + checks + " failures=0 mode="
                + (devTestIdentity is null ? "u-local" : "dev-test"));
            return 0;
        }
        catch (Exception exception)
        {
            System.Console.Error.WriteLine("[dashboard-controller-smoke] EXCEPTION: " + exception);
            return 1;
        }
    }


    /// <summary>
    /// Real-Node check for the protocol cancel path exposed by DashboardSession.CancelInvokeAsync.
    /// Dashboard-visible capabilities are fast, so an in-flight invoke cannot be held deterministically;
    /// this proves the wire request/response against Node's truthful already_completed / not_found answers
    /// (a completed invoke must never be reported as cancelled).
    /// </summary>
    private static async Task<int> RunCancelSmokeAsync(string nodePath, string? devTestIdentity)
    {
        var checks = 0;
        var failures = 0;
        void Check(bool condition, string name)
        {
            checks++;
            if (condition) System.Console.WriteLine("[dashboard-cancel-smoke] ok " + name);
            else
            {
                failures++;
                System.Console.Error.WriteLine("[dashboard-cancel-smoke] FAIL " + name);
            }
        }

        try
        {
            await using var session = new DashboardSession(nodePath, devTestIdentity);
            await session.ConnectAsync();
            Check(session.IsConnected, "session connected");
            await session.RefreshOverviewAsync();
            var requestId = "dashboard-cancel-smoke-" + Guid.NewGuid().ToString("N");
            var result = await session.InvokeAsync(NodeInvokeRequest.ForSystemInfo(false, requestId));
            Check(result.RequestId == requestId, "invoke request id is the controller-style correlation id");
            if (devTestIdentity is null)
                Check(result.Status == "failed" && result.Error?.Code == "permission.denied", "u-local invoke is permission.denied");
            else
                Check(result.IsSuccess, "dev-test invoke succeeded");

            var cancel = await session.CancelInvokeAsync(result.RequestId);
            Check(!cancel.Cancelled, "completed invoke is not reported as cancelled");
            Check(cancel.Reason is "already_completed" or "not_found", "cancel after completion is truthful: reason=" + cancel.Reason);
            System.Console.WriteLine("[dashboard-cancel-smoke] cancel after completion cancelled=" + cancel.Cancelled + " reason=" + cancel.Reason);

            var unknown = await session.CancelInvokeAsync(requestId + "-unknown");
            Check(!unknown.Cancelled, "unknown request is not reported as cancelled");
            Check(unknown.Reason == "not_found", "unknown request returns reason=not_found");

            if (failures != 0)
            {
                System.Console.Error.WriteLine("[dashboard-cancel-smoke] FAIL checks=" + checks + " failures=" + failures);
                return 1;
            }
            System.Console.WriteLine("[dashboard-cancel-smoke] PASS checks=" + checks + " failures=0 mode="
                + (devTestIdentity is null ? "u-local" : "dev-test"));
            return 0;
        }
        catch (Exception exception)
        {
            System.Console.Error.WriteLine("[dashboard-cancel-smoke] EXCEPTION: " + exception);
            return 1;
        }
    }

    /// <summary>
    /// Real-Node lifecycle e2e (opt-in): connect through DashboardController, kill the child
    /// kitx-node process, observe Faulted -> disconnected + visible message + immediate session
    /// release, verify a late invoke is refused, then reconnect on a fresh generation and invoke.
    /// Kept as a separate mode so the existing smoke output/counts stay unchanged.
    /// </summary>
    private static async Task<int> RunFaultSmokeAsync(string nodePath, string? devTestIdentity)
    {
        var checks = 0;
        var failures = 0;
        void Check(bool condition, string name)
        {
            checks++;
            if (condition) System.Console.WriteLine("[dashboard-fault-smoke] ok " + name);
            else
            {
                failures++;
                System.Console.Error.WriteLine("[dashboard-fault-smoke] FAIL " + name);
            }
        }

        try
        {
            var fullNodePath = Path.GetFullPath(nodePath);
            var connectStarted = DateTime.Now;
            await using var controller = new DashboardController();
            var connected = await controller.ConnectAsync(nodePath, devTestIdentity);
            Check(connected, "controller connect");
            var snapshot = controller.GetSnapshot();
            Check(snapshot.IsConnected && !snapshot.IsBusy, "snapshot connected and idle");
            Check(snapshot.Capabilities?.Capabilities.Any(c => c.Capability == "kitx.system.info" && c.Major == 1 && c.Available) == true,
                "catalogue contains kitx.system.info@1");

            var children = FindChildNodeProcessIds(fullNodePath);
            Check(children.Count == 1, "exactly one kitx-node child process discovered");
            if (children.Count != 1)
            {
                System.Console.Error.WriteLine("[dashboard-fault-smoke] FAIL checks=" + checks + " failures=" + (failures + 1));
                return 1;
            }

            using var nodeProcess = Process.GetProcessById(children[0]);
            var modulePath = nodeProcess.MainModule?.FileName;
            Check(modulePath is not null && string.Equals(Path.GetFullPath(modulePath), fullNodePath, StringComparison.OrdinalIgnoreCase),
                "child executable path verified");
            var startedAt = nodeProcess.StartTime;
            Check(startedAt >= connectStarted.AddSeconds(-1) && startedAt <= DateTime.Now,
                "child start time is within this connect");

            var input = JsonDocument.Parse("{\"includeProcess\":false}").RootElement.Clone();
            Check(await controller.InvokeAsync("kitx.system.info", 1, input), "pre-fault invoke completed");
            snapshot = controller.GetSnapshot();
            Check(snapshot.LastInvoke is not null && snapshot.LastInvokeCapability == "kitx.system.info@1",
                "pre-fault result recorded");

            var changed = 0;
            controller.Changed += (_, _) => Interlocked.Increment(ref changed);
            var changedBeforeKill = Volatile.Read(ref changed);
            nodeProcess.Kill(entireProcessTree: true);
            Check(await WaitForExitAsync(nodeProcess, TimeSpan.FromSeconds(5)), "node child process exited after kill");

            var observed = await WaitUntilAsync(() =>
            {
                var s = controller.GetSnapshot();
                return !s.IsConnected && s.State == NodeConnectionState.Faulted;
            }, TimeSpan.FromSeconds(5));
            Check(observed, "StateChanged(Faulted) observed as disconnected");
            snapshot = controller.GetSnapshot();
            Check(snapshot.State == NodeConnectionState.Faulted, "snapshot state Faulted");
            Check(snapshot.ConnectionMessage?.Contains("断开") == true, "visible disconnected message");
            Check(!snapshot.IsConnected && !snapshot.IsBusy, "fault clears connected/busy");
            Check(snapshot.Capabilities is null, "fault clears stale capability snapshot");
            Check(snapshot.LastInvoke is null && snapshot.LastInvokeCapability is null, "fault clears stale invoke result");
            var released = await WaitUntilAsync(() => !controller.GetSnapshot().HasSession, TimeSpan.FromSeconds(3));
            Check(released, "faulted session released without another operation");
            Check(Volatile.Read(ref changed) > changedBeforeKill, "fault raised controller Changed notifications");

            var late = await controller.InvokeAsync("kitx.system.info", 1, input);
            Check(!late, "invoke after fault is refused");
            snapshot = controller.GetSnapshot();
            Check(snapshot.OperationMessage?.Contains("请先连接") == true, "late invoke message asks to connect");
            Check(snapshot.LastInvoke is null, "late invoke after fault does not fabricate a result");
            Check(!snapshot.IsBusy, "late invoke after fault leaves controller idle");

            var generationBefore = snapshot.Generation;
            var reconnected = await controller.ConnectAsync(nodePath, devTestIdentity);
            Check(reconnected, "reconnect succeeds after fault");
            snapshot = controller.GetSnapshot();
            Check(snapshot.IsConnected && !snapshot.IsBusy, "reconnected snapshot connected and idle");
            Check(snapshot.State == NodeConnectionState.Connected, "reconnected state Connected");
            Check(snapshot.Generation > generationBefore, "reconnect created a new generation");
            Check(snapshot.Capabilities?.Capabilities.Any(c => c.Capability == "kitx.system.info" && c.Major == 1 && c.Available) == true,
                "catalogue after reconnect contains kitx.system.info@1");
            Check(snapshot.ConnectionMessage is null && snapshot.OperationMessage is null, "reconnect clears messages");

            var reconnectedChildren = FindChildNodeProcessIds(fullNodePath);
            Check(reconnectedChildren.Count == 1 && reconnectedChildren[0] != nodeProcess.Id,
                "reconnect spawned a fresh node child process");
            var again = await controller.InvokeAsync("kitx.system.info", 1, input);
            Check(again, "invoke after reconnect completed");
            snapshot = controller.GetSnapshot();
            Check(snapshot.LastInvoke is not null && snapshot.LastInvokeCapability == "kitx.system.info@1",
                "post-reconnect result recorded");
            if (devTestIdentity is null)
                Check(snapshot.LastInvoke?.Error?.Code == "permission.denied", "u-local post-reconnect invoke remains denied");
            else
                Check(snapshot.LastInvoke?.IsSuccess == true, "dev-test post-reconnect invoke succeeds");

            await controller.DisconnectAsync();
            snapshot = controller.GetSnapshot();
            Check(!snapshot.IsConnected && !snapshot.HasSession && !snapshot.IsBusy, "disconnect after reconnect clears state");

            if (failures != 0)
            {
                System.Console.Error.WriteLine("[dashboard-fault-smoke] FAIL checks=" + checks + " failures=" + failures);
                return 1;
            }
            System.Console.WriteLine("[dashboard-fault-smoke] PASS checks=" + checks + " failures=0 mode="
                + (devTestIdentity is null ? "u-local" : "dev-test"));
            return 0;
        }
        catch (Exception exception)
        {
            System.Console.Error.WriteLine("[dashboard-fault-smoke] EXCEPTION: " + exception);
            return 1;
        }
    }

    private const string PopulatedAccountStateJson = """
{
  "schema": "kitx.account-state/1",
  "scope": { "issuerId": "issuer.kitx.test", "accountId": "acct-dashboard" },
  "nodeId": "node-dashboard-self",
  "revision": 12,
  "cursor": "cursor-dashboard-smoke",
  "snapshot": {
    "version": 1,
    "devices": [
      {
        "node_id": "node-dashboard-blank",
        "display_name": "",
        "name_revision": "0",
        "name_actor_node_id": "node-dashboard-blank",
        "name_operation_id": null,
        "preference_revision": "0",
        "rename_conflicts": [],
        "preferences": []
      },
      {
        "node_id": "node-dashboard-other",
        "display_name": "Other Device",
        "name_revision": "0",
        "name_actor_node_id": "node-dashboard-other",
        "name_operation_id": null,
        "preference_revision": "0",
        "rename_conflicts": [],
        "preferences": []
      },
      {
        "node_id": "node-dashboard-self",
        "display_name": "Dashboard Laptop",
        "name_revision": "7",
        "name_actor_node_id": "node-dashboard-self",
        "name_operation_id": null,
        "preference_revision": "2",
        "rename_conflicts": [
          { "display_name": "Old Name", "revision": "5", "actor_node_id": "node-dashboard-other", "operation_id": null }
        ],
        "preferences": []
      }
    ],
    "account_preference_revision": "0",
    "account_preferences": [],
    "favorites": [],
    "grants": [],
    "revoked_devices": []
  },
  "localSequence": 0,
  "nextLogSeq": 0,
  "pending": [],
  "records": []
}
""";

    private const string EmptyAccountStateJson = """
{
  "schema": "kitx.account-state/1",
  "scope": { "issuerId": "issuer.kitx.test", "accountId": "acct-dashboard-empty" },
  "nodeId": "node-dashboard-self",
  "revision": 3,
  "cursor": null,
  "snapshot": {
    "version": 1,
    "devices": [],
    "account_preference_revision": "0",
    "account_preferences": [],
    "favorites": [],
    "grants": [],
    "revoked_devices": []
  },
  "localSequence": 0,
  "nextLogSeq": 0,
  "pending": [],
  "records": []
}
""";

    /// <summary>
    /// Real-Node devices.list smoke (opt-in): default start is available=false (unavailable, not an
    /// error); a synthetic AccountReplica JSON passed through DashboardSession's explicit
    /// account-state path yields available=true with multiple devices; an empty synthetic state
    /// yields available=true with zero devices. Synthetic files live in %TEMP% and are deleted.
    /// </summary>
    private static async Task<int> RunDevicesSmokeAsync(string nodePath, string? devTestIdentity)
    {
        var checks = 0;
        var failures = 0;
        void Check(bool condition, string name)
        {
            checks++;
            if (condition) System.Console.WriteLine("[dashboard-devices-smoke] ok " + name);
            else
            {
                failures++;
                System.Console.Error.WriteLine("[dashboard-devices-smoke] FAIL " + name);
            }
        }

        var tempDir = Path.Combine(Path.GetTempPath(), "kitx-dashboard-devices-smoke-" + Guid.NewGuid().ToString("N"));
        try
        {
            Directory.CreateDirectory(tempDir);
            var populatedState = Path.Combine(tempDir, "account-state-populated.json");
            var emptyState = Path.Combine(tempDir, "account-state-empty.json");
            File.WriteAllText(populatedState, PopulatedAccountStateJson);
            File.WriteAllText(emptyState, EmptyAccountStateJson);

            // 1) Default start: no --account-state -> available=false is a normal ControlResult.
            await using (var controller = new DashboardController())
            {
                Check(await controller.ConnectAsync(nodePath, devTestIdentity), "default connect (no account-state)");
                var snapshot = controller.GetSnapshot();
                Check(snapshot.Devices is { IsUnavailable: true }, "no account-state: Devices is Unavailable");
                Check(snapshot.Devices?.UnavailableReason == "account_state_not_configured",
                    "no account-state: unavailableReason=account_state_not_configured");
                Check(snapshot.Devices?.IsError == false && snapshot.Devices?.Devices.Count == 0,
                    "no account-state: not an error and no fabricated devices");
                Check(snapshot.IsConnected, "no account-state: Node remains connected");
                var vm = new DashboardViewModel(controller);
                vm.Apply(snapshot);
                Check(vm.IsDevicesUnavailableVisible && !vm.IsDevicesErrorVisible && !vm.IsDevicesEmptyVisible,
                    "no account-state: view model shows unavailable, not error/empty");
                Check(vm.DevicesUnavailableHintText.Contains("--account-state <file>", StringComparison.Ordinal),
                    "no account-state: view model hint documents --account-state <file>");
                await controller.DisconnectAsync();
            }

            // 2) Explicit account-state with three confirmed devices.
            await using (var controller = new DashboardController((path, dev) => new DashboardSession(path, dev, populatedState)))
            {
                Check(await controller.ConnectAsync(nodePath, devTestIdentity), "account-state connect");
                var snapshot = controller.GetSnapshot();
                var devices = snapshot.Devices;
                Check(devices is { IsAvailable: true }, "account-state: available=true");
                Check(devices?.Devices.Count == 3, "account-state: three confirmed devices");
                Check(devices?.IssuerId == "issuer.kitx.test" && devices?.AccountId == "acct-dashboard",
                    "account-state: scope issuer/account preserved");
                Check(devices?.SelfNodeId == "node-dashboard-self", "account-state: selfNodeId preserved");
                Check(devices?.Revision == 12, "account-state: revision 12 preserved");
                var self = devices?.Devices.FirstOrDefault(d => d.NodeId == "node-dashboard-self");
                Check(self is { DisplayName: "Dashboard Laptop", NameRevision: 7, PreferenceRevision: 2, RenameConflictCount: 1 },
                    "account-state: self device displayName/revisions/conflict count preserved");
                Check(devices?.Devices.Any(d => d.NodeId == "node-dashboard-other" && d.DisplayName == "Other Device") == true,
                    "account-state: second device present");
                Check(devices?.Devices.Any(d => d.NodeId == "node-dashboard-blank" && d.DisplayName == "") == true,
                    "account-state: blank displayName device present");

                var vm = new DashboardViewModel(controller, accountStatePath: populatedState);
                vm.Apply(snapshot);
                Check(vm.DeviceItems.Count == 3, "view model: three device rows");
                var selfRow = vm.DeviceItems.FirstOrDefault(i => i.IsSelf);
                Check(selfRow?.BadgeText == "本机" && selfRow?.NodeId == "node-dashboard-self",
                    "view model: self row carries the 本机 badge");
                var blankRow = vm.DeviceItems.FirstOrDefault(i => i.NodeId == "node-dashboard-blank");
                Check(blankRow?.DisplayName == "node-dashboard-blank",
                    "view model: blank displayName falls back to nodeId");
                Check(vm.DeviceItems.Count(i => i.IsSelf) == 1, "view model: exactly one self row");
                Check(vm.DevicesListSummaryText.Contains("revision 12", StringComparison.Ordinal)
                    && vm.DevicesListSummaryText.Contains("selfNodeId node-dashboard-self", StringComparison.Ordinal),
                    "view model: summary carries revision and selfNodeId");
                Check(vm.IsDevicesListVisible && !vm.IsDevicesEmptyVisible && !vm.IsDevicesUnavailableVisible && !vm.IsDevicesErrorVisible,
                    "view model: available list state selected");
                Check(vm.IsDeviceSearchEnabled, "view model: device filter enabled with rows");
                vm.DeviceSearchQuery = "dashboard laptop";
                Check(vm.DeviceItems.Count == 1 && vm.DeviceItems[0].IsSelf, "view model: device filter matches self");
                vm.DeviceSearchQuery = string.Empty;

                Check(await controller.RefreshAsync(), "account-state: explicit refresh succeeds");
                Check(controller.GetSnapshot().Devices is { IsAvailable: true, Devices.Count: 3 },
                    "account-state: refresh keeps the three devices");
                await controller.DisconnectAsync();
            }

            // 3) Explicit account-state with an empty confirmed snapshot.
            await using (var controller = new DashboardController((path, dev) => new DashboardSession(path, dev, emptyState)))
            {
                Check(await controller.ConnectAsync(nodePath, devTestIdentity), "empty account-state connect");
                var snapshot = controller.GetSnapshot();
                Check(snapshot.Devices is { IsAvailable: true } && snapshot.Devices.Devices.Count == 0,
                    "empty account-state: available=true with zero devices");
                Check(snapshot.Devices?.IsError == false && snapshot.Devices?.IsUnavailable == false,
                    "empty account-state: distinct from unavailable and error");
                var vm = new DashboardViewModel(controller, accountStatePath: emptyState);
                vm.Apply(snapshot);
                Check(vm.IsDevicesEmptyVisible && !vm.IsDevicesUnavailableVisible && !vm.IsDevicesErrorVisible && !vm.IsDevicesListVisible,
                    "empty account-state: view model shows the empty state only");
                await controller.DisconnectAsync();
            }

            if (failures != 0)
            {
                System.Console.Error.WriteLine("[dashboard-devices-smoke] FAIL checks=" + checks + " failures=" + failures);
                return 1;
            }
            System.Console.WriteLine("[dashboard-devices-smoke] PASS checks=" + checks + " failures=0 mode="
                + (devTestIdentity is null ? "u-local" : "dev-test"));
            return 0;
        }
        catch (Exception exception)
        {
            System.Console.Error.WriteLine("[dashboard-devices-smoke] EXCEPTION: " + exception);
            return 1;
        }
        finally
        {
            try { Directory.Delete(tempDir, recursive: true); }
            catch { /* best-effort cleanup of synthetic temp state */ }
        }
    }

    private static int FreshUdpPort()
    {
        using var socket = new UdpClient(new IPEndPoint(IPAddress.Loopback, 0));
        return ((IPEndPoint)socket.Client.LocalEndPoint!).Port;
    }

    private static DashboardDiscoveryOptions DiscoveryNodeOptions(int udpPort, int peerPort) => new()
    {
        Listen = "127.0.0.1:0",
        Discover = true,
        DiscoverBind = "127.0.0.1:" + udpPort.ToString(System.Globalization.CultureInfo.InvariantCulture),
        DiscoverPeers = new[] { "127.0.0.1:" + peerPort.ToString(System.Globalization.CultureInfo.InvariantCulture) },
        DiscoverIntervalMs = 100,
        DiscoverTtlMs = 5000,
    };

    /// <summary>
    /// Real-Node discovery.list smoke (opt-in): default start is unavailable (discovery_not_enabled,
    /// not an error). Then two real Node processes are started with the Dashboard's explicit
    /// discovery options forwarded verbatim (--listen 127.0.0.1:0 --discover --discover-bind
    /// 127.0.0.1:&lt;free udp&gt; --discover-peer 127.0.0.1:&lt;other free udp&gt; ...): each discovery.list
    /// shows the other peer as discovered, fresh and dialable, but not verified/account-confirmed.
    /// </summary>
    private static async Task<int> RunDiscoverySmokeAsync(string nodePath, string? devTestIdentity)
    {
        var checks = 0;
        var failures = 0;
        void Check(bool condition, string name)
        {
            checks++;
            if (condition) System.Console.WriteLine("[dashboard-discovery-smoke] ok " + name);
            else
            {
                failures++;
                System.Console.Error.WriteLine("[dashboard-discovery-smoke] FAIL " + name);
            }
        }

        try
        {
            // 1) Default start: no --listen/--discover -> discovery.list available=false is normal.
            await using (var controller = new DashboardController())
            {
                Check(await controller.ConnectAsync(nodePath, devTestIdentity), "default connect (no discovery flags)");
                var snapshot = controller.GetSnapshot();
                Check(snapshot.Devices is { IsUnavailable: true }, "default: devices stays unavailable without account-state");
                Check(snapshot.Discovery is { IsUnavailable: true }, "default: Discovery is Unavailable");
                Check(snapshot.Discovery?.UnavailableReason == "discovery_not_enabled",
                    "default: unavailableReason=discovery_not_enabled");
                Check(snapshot.Discovery?.IsError == false && snapshot.Discovery?.Peers.Count == 0,
                    "default: not an error and no fabricated peers");
                Check(snapshot.IsConnected, "default: Node remains connected");
                var vm = new DashboardViewModel(controller);
                vm.Apply(snapshot);
                Check(vm.IsDiscoveryUnavailableVisible && !vm.IsDiscoveryErrorVisible && !vm.IsDiscoveryEmptyVisible,
                    "default: view model shows discovery unavailable, not error/empty");
                Check(vm.DevicesUnavailableHintText.Contains("--account-state <file>", StringComparison.Ordinal),
                    "default: account-state hint remains intact");
                Check(!vm.IsDevicesListVisible && vm.DeviceItems.Count == 0, "default: no device rows fabricated");
                await controller.DisconnectAsync();
            }

            // 2) Two real Node processes with explicit loopback discovery flags forwarded by DashboardSession.
            // FreshUdpPort probes a free loopback UDP port by binding :0 and releasing it before Node binds
            // it; that probe/release has a tiny race with other processes. Instead of relying on one fixed
            // port pair, retry with newly probed ports (bounded) when a Node fails to bind (Node exits 70).
            const int maxDiscoveryPortAttempts = 6;
            DashboardController? controllerA = null;
            DashboardController? controllerB = null;
            for (var attempt = 1; attempt <= maxDiscoveryPortAttempts && controllerA is null; attempt++)
            {
                var udpA = FreshUdpPort();
                var udpB = FreshUdpPort();
                while (udpB == udpA)
                    udpB = FreshUdpPort();
                var optionsA = DiscoveryNodeOptions(udpA, udpB);
                var optionsB = DiscoveryNodeOptions(udpB, udpA);
                var candidateA = new DashboardController((path, dev) => new DashboardSession(path, dev, null, optionsA));
                var candidateB = new DashboardController((path, dev) => new DashboardSession(path, dev, null, optionsB));
                try
                {
                    var connectedA = await candidateA.ConnectAsync(nodePath, devTestIdentity);
                    var connectedB = connectedA && await candidateB.ConnectAsync(nodePath, devTestIdentity);
                    if (connectedA && connectedB
                        && candidateA.GetSnapshot().Discovery is { IsAvailable: true } availableA
                        && candidateB.GetSnapshot().Discovery is { IsAvailable: true } availableB
                        && availableA.SelfNodeId is { Length: 43 }
                        && availableB.SelfNodeId is { Length: 43 }
                        && !string.Equals(availableA.SelfNodeId, availableB.SelfNodeId, StringComparison.Ordinal))
                    {
                        controllerA = candidateA;
                        controllerB = candidateB;
                        break;
                    }
                    System.Console.WriteLine("[dashboard-discovery-smoke] note: UDP port pair attempt " + attempt
                        + " did not establish both discovery Nodes (A=" + connectedA + ", B=" + connectedB + "); retrying.");
                }
                catch (Exception exception)
                {
                    System.Console.WriteLine("[dashboard-discovery-smoke] note: UDP port pair attempt " + attempt
                        + " failed (" + exception.GetType().Name + "); retrying.");
                }
                await QuietDisposeAsync(candidateB);
                await QuietDisposeAsync(candidateA);
                await Task.Delay(100);
            }
            Check(controllerA is not null && controllerB is not null,
                "discovery: both loopback Nodes bound a newly probed UDP port pair within bounded retries");
            if (controllerA is null || controllerB is null)
                throw new InvalidOperationException("could not start two discovery Nodes after "
                    + maxDiscoveryPortAttempts + " UDP port attempts");
            try
            {
                Check(controllerA.GetSnapshot().IsConnected, "discovery A connect");
                Check(controllerB.GetSnapshot().IsConnected, "discovery B connect");
                var connectedA = controllerA.GetSnapshot();
                var connectedB = controllerB.GetSnapshot();
                Check(connectedA.Discovery is { IsAvailable: true }, "discovery A: available=true with --listen --discover forwarded");
                Check(connectedB.Discovery is { IsAvailable: true }, "discovery B: available=true with --listen --discover forwarded");
                Check(connectedA.Discovery?.Source == "network_discovery" && connectedA.Discovery?.TableTtlMs == 5000,
                    "discovery A: source and tableTtlMs=5000 preserved");
                Check(connectedA.Discovery?.SelfNodeId is { Length: 43 }, "discovery A: selfNodeId is 43 chars");
                Check(connectedB.Discovery?.SelfNodeId is { Length: 43 }, "discovery B: selfNodeId is 43 chars");
                var selfA = connectedA.Discovery?.SelfNodeId ?? string.Empty;
                var selfB = connectedB.Discovery?.SelfNodeId ?? string.Empty;
                Check(selfA.Length == 43 && selfB.Length == 43 && !string.Equals(selfA, selfB, StringComparison.Ordinal),
                    "discovery: two ephemeral loopback identities have distinct selfNodeIds");
                Check(connectedA.Devices is { IsUnavailable: true }, "discovery A: devices stays unavailable without account-state");

                // discovery.list is a pull snapshot (no event push): poll with explicit RefreshAsync.
                var seen = false;
                var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(12);
                while (!seen && DateTime.UtcNow < deadline)
                {
                    await controllerA.RefreshAsync();
                    await controllerB.RefreshAsync();
                    var a = controllerA.GetSnapshot().Discovery;
                    var b = controllerB.GetSnapshot().Discovery;
                    seen = a is { IsAvailable: true } && b is { IsAvailable: true }
                        && a.Peers.Any(p => p.NodeId == selfB) && b.Peers.Any(p => p.NodeId == selfA);
                    if (!seen)
                        await Task.Delay(100);
                }
                Check(seen, "discovery: two loopback Node processes discover each other within 12s");
                var snapA = controllerA.GetSnapshot();
                var snapB = controllerB.GetSnapshot();
                var peerInA = snapA.Discovery?.Peers.FirstOrDefault(p => p.NodeId == selfB);
                var peerInB = snapB.Discovery?.Peers.FirstOrDefault(p => p.NodeId == selfA);
                Check(peerInA is not null && peerInB is not null, "discovery: each live table carries the other NodeId");
                Check(peerInA?.Trust == "discovered", "discovery: trust is discovered, not auto-verified");
                Check(peerInA is { Fresh: true, Dialable: true }, "discovery: live loopback peer is fresh && dialable");
                Check(peerInA is { Endpoints.Count: 1 }
                    && peerInA.Endpoints[0].StartsWith("127.0.0.1:", StringComparison.Ordinal),
                    "discovery: signed announce endpoint is the loopback listener");
                Check(peerInA is { Account: null, CertificateExpiresAtUnixMs: null },
                    "discovery: peer is not account-confirmed (account/certificate null)");
                Check(peerInA is not null && peerInA.LastAnnouncedUnixMs > 0
                    && peerInA.ExpiresAtUnixMs == peerInA.LastAnnouncedUnixMs + 5000,
                    "discovery: expiresAtUnixMs = lastAnnouncedUnixMs + tableTtlMs");
                Check(peerInA is not null && (snapA.Discovery?.NowUnixMs ?? 0) < peerInA.ExpiresAtUnixMs,
                    "discovery: fresh peer expires after the Node nowUnixMs");
                Check(peerInA is not null && peerInA.Seq >= 1, "discovery: announce seq is recorded");
                var peerInAEndpoints = peerInA?.Endpoints ?? Array.Empty<string>();
                Check(!peerInAEndpoints.Any(e => e.StartsWith("0.0.0.0", StringComparison.Ordinal)),
                    "discovery: endpoint is the concrete 127.0.0.1 listener, not a wildcard bind");

                // ViewModel: discovery-only rows (account devices unavailable) merged by nodeId.
                var vm = new DashboardViewModel(controllerA);
                vm.Apply(snapA);
                var peerCount = snapA.Discovery?.Peers.Count ?? -1;
                Check(peerCount >= 1 && vm.IsDevicesListVisible && vm.DeviceItems.Count == peerCount,
                    "discovery vm: every peer gets a merged row even without account devices");
                var row = vm.DeviceItems.FirstOrDefault(i => i.NodeId == selfB);
                Check(row is { IsDiscoveryOnly: true, IsSelf: false, HasDiscovery: true },
                    "discovery vm: loopback peer is a discovery-only row, not self/account");
                Check(row?.DisplayName == selfB, "discovery vm: peer-only row displays nodeId");
                Check(row?.IsDialableCandidate == true, "discovery vm: fresh && dialable peer is a dialable candidate");
                Check(row?.DiscoveryTrustText.Contains("已发现（未验证）", StringComparison.Ordinal) == true,
                    "discovery vm: trust wording is discovered (unverified)");
                Check(row?.DiscoveryEndpointsText.Contains("127.0.0.1:", StringComparison.Ordinal) == true,
                    "discovery vm: endpoint shown from signed announce");
                Check(row?.DiscoveryAnnouncedText.Contains("sender", StringComparison.Ordinal) == true,
                    "discovery vm: announce time labelled as sender time");
                Check(vm.DiscoveryBadgeText == "已启用" && vm.DevicesUnavailableHintText.Length > 0,
                    "discovery vm: enabled discovery badge with account unavailable hint still present");
                Check(!vm.IsDiscoveryIdentityMismatchVisible, "discovery vm: account unavailable means no mismatch warning");

                Check(await controllerA.RefreshAsync(), "discovery A: explicit refresh succeeds");
                var refreshedA = controllerA.GetSnapshot().Discovery;
                Check(refreshedA is { IsAvailable: true } && refreshedA.Peers.Any(p => p.NodeId == selfB),
                    "discovery A: refresh re-reads the live discovery list");
                Check(controllerA.GetSnapshot().Devices is { IsUnavailable: true },
                    "discovery A: refresh keeps devices unavailable");

                await controllerA.DisconnectAsync();
                Check(controllerA.GetSnapshot().Discovery is null, "discovery A: disconnect clears the discovery snapshot");
            }
            finally
            {
                await controllerB.DisconnectAsync();
                await controllerA.DisposeAsync();
                await controllerB.DisposeAsync();
            }

            if (failures != 0)
            {
                System.Console.Error.WriteLine("[dashboard-discovery-smoke] FAIL checks=" + checks + " failures=" + failures);
                return 1;
            }
            System.Console.WriteLine("[dashboard-discovery-smoke] PASS checks=" + checks + " failures=0 mode="
                + (devTestIdentity is null ? "u-local" : "dev-test"));
            return 0;
        }
        catch (Exception exception)
        {
            System.Console.Error.WriteLine("[dashboard-discovery-smoke] EXCEPTION: " + exception);
            return 1;
        }
    }
    private static async Task QuietDisposeAsync(DashboardController controller)
    {
        try { await controller.DisposeAsync(); }
        catch { /* best-effort cleanup for a failed discovery port attempt */ }
    }

    private static async Task<bool> WaitUntilAsync(Func<bool> condition, TimeSpan timeout)
    {
        var deadline = DateTime.UtcNow + timeout;
        while (DateTime.UtcNow < deadline)
        {
            if (condition())
                return true;
            await Task.Delay(25).ConfigureAwait(false);
        }
        return condition();
    }

    private static async Task<bool> WaitForExitAsync(Process process, TimeSpan timeout)
    {
        try
        {
            using var cancellation = new CancellationTokenSource(timeout);
            await process.WaitForExitAsync(cancellation.Token).ConfigureAwait(false);
            return true;
        }
        catch (OperationCanceledException)
        {
            return process.HasExited;
        }
    }

    /// <summary>Find direct child kitx-node processes of this test process, verifying full exe path.</summary>
    private static IReadOnlyList<int> FindChildNodeProcessIds(string fullNodePath)
    {
        var ids = new List<int>();
        if (!OperatingSystem.IsWindows())
            return ids;

        var expectedName = Path.GetFileName(fullNodePath);
        foreach (var entry in EnumerateWindowsProcesses())
        {
            if (entry.ParentId != Environment.ProcessId)
                continue;
            if (!string.Equals(entry.ExeName, expectedName, StringComparison.OrdinalIgnoreCase))
                continue;
            try
            {
                using var process = Process.GetProcessById(entry.ProcessId);
                var module = process.MainModule?.FileName;
                if (module is not null && string.Equals(Path.GetFullPath(module), fullNodePath, StringComparison.OrdinalIgnoreCase))
                    ids.Add(entry.ProcessId);
            }
            catch (Exception)
            {
                // The process ended or is unreadable: not a usable candidate.
            }
        }
        return ids;
    }

    private readonly record struct ProcessEntry(int ProcessId, int ParentId, string ExeName);

    [SupportedOSPlatform("windows")]
    private static IReadOnlyList<ProcessEntry> EnumerateWindowsProcesses()
    {
        var entries = new List<ProcessEntry>();
        var snapshot = CreateToolhelp32Snapshot(0x00000002, 0);
        if (snapshot == IntPtr.Zero || snapshot == new IntPtr(-1))
            return entries;
        try
        {
            var entry = new ProcessEntry32 { Size = (uint)Marshal.SizeOf<ProcessEntry32>() };
            if (!Process32First(snapshot, ref entry))
                return entries;
            do
            {
                entries.Add(new ProcessEntry((int)entry.ProcessId, (int)entry.ParentProcessId, entry.ExeName ?? string.Empty));
            }
            while (Process32Next(snapshot, ref entry));
        }
        finally
        {
            CloseHandle(snapshot);
        }
        return entries;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct ProcessEntry32
    {
        public uint Size;
        public uint Usage;
        public uint ProcessId;
        public IntPtr DefaultHeapId;
        public uint ModuleId;
        public uint Threads;
        public uint ParentProcessId;
        public int BasePriority;
        public uint Flags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)]
        public string? ExeName;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr CreateToolhelp32Snapshot(uint flags, uint processId);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool Process32First(IntPtr snapshot, ref ProcessEntry32 entry);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool Process32Next(IntPtr snapshot, ref ProcessEntry32 entry);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CloseHandle(IntPtr handle);

}