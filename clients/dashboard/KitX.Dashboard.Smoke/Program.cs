using System.Diagnostics;
using System.Text.Json;
using System.Runtime.InteropServices;
using System.Runtime.Versioning;
using KitX.Dashboard.Core;
using KitX.Console.Node;

namespace KitX.Dashboard.Smoke;

internal static class Program
{
    private const string Usage = "Usage: KitX.Dashboard.Smoke --node <kitx-node(.exe)> [--dev-test-identity <label>] [--controller-smoke] [--fault-smoke] [--cancel-smoke]" + " (or set KITX_NODE_PATH)";

    private static async Task<int> Main(string[] args)
    {
        string? nodePath = null;
        string? devLabel = null;
        var controllerSmoke = false;
        var faultSmoke = false;
        var cancelSmoke = false;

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