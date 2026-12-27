using System.Text.Json;
using KitX.Dashboard.Core;

namespace KitX.Dashboard.Smoke;

internal static class Program
{
    private const string Usage = "Usage: KitX.Dashboard.Smoke --node <kitx-node(.exe)> [--dev-test-identity <label>] [--controller-smoke]" + " (or set KITX_NODE_PATH)";

    private static async Task<int> Main(string[] args)
    {
        string? nodePath = null;
        string? devLabel = null;
        var controllerSmoke = false;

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

}
