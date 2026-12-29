using System.Text.Json;
using KitX.Console.Node;
using KitX.Dashboard.Core;

namespace KitX.Dashboard.Core.Tests;

internal static class Program
{
    private static int _checks;
    private static int _failures;

    private static async Task<int> Main()
    {
        await Run("connect happy path + snapshot", HappyConnectAndSnapshotAsync);
        await Run("refresh single-flight/busy", RefreshSingleFlightAsync);
        await Run("invoke single-flight/busy", InvokeSingleFlightAsync);
        await Run("disconnect cancels refresh and fences late result", DisconnectCancelsRefreshAsync);
        await Run("disconnect cancels in-flight invoke", DisconnectCancelsInvokeAsync);
        await Run("disconnect cancels an in-flight connect", DisconnectCancelsConnectAsync);
        await Run("new connect fences old refresh result", NewConnectFencesOldRefreshAsync);
        await Run("new connect fences old connect result", NewConnectFencesOldConnectAsync);
        await Run("fault event disconnects and fences in-flight refresh", FaultEventDisconnectsAsync);
        await Run("approval/unavailable gates never invoke", InvokeGatesAsync);
        await Run("invoke records real result and refreshes activity", InvokeRecordsResultAsync);
        await Run("connect failure message and cleanup", ConnectFailureAsync);
        await Run("prior result cleared by gate rejection", PriorResultClearedByGateRejectionAsync);
        await Run("prior result cleared by busy rejection", PriorResultClearedByBusyRejectionAsync);
        await Run("busy rejection keeps the in-flight attempt", BusyRejectionKeepsInFlightAttemptAsync);
        await Run("disconnect sends cancel before dispose", DisconnectSendsCancelBeforeDisposeAsync);
        await Run("new connect sends cancel to old in-flight invoke", NewConnectSendsCancelToOldInvokeAsync);
        await Run("cancel failure does not block disconnect", CancelFailureDoesNotBlockDisconnectAsync);
        await Run("fault releases session and reconnect works", FaultReleasesSessionAndReconnectWorksAsync);
        await Run("cancellation scopes are disposed across lifecycle", ScopesAreDisposedAcrossLifecycleAsync);
        await Run("devices.list states are distinct and published on connect/refresh/invoke", DevicesStatesAsync);
        await Run("devices snapshot is not half-overwritten and is fenced/cleared with the session", DevicesAtomicityAndFencingAsync);
        await Run("discovery.list states are distinct and published on connect/refresh/invoke", DiscoveryStatesAsync);
        await Run("discovery snapshot is independent, fenced and cleared with the session", DiscoveryAtomicityAndFencingAsync);
        await Run("discovery options forward existing Node flags", DiscoveryOptionsAsync);
        await Run("snapshot reads isolate unexpected failures and preserve cancellation", SnapshotReadBoundaryAsync);
        await Run("Dashboard CLI parser validates discovery flags and keeps raw values", DashboardCliParseAsync);
        await Run("controller and session preserve raw paths, labels and argv", RawValuePassthroughAsync);

        System.Console.WriteLine("[dashboard-core-tests] " + (_failures == 0 ? "PASS" : "FAIL")
            + " checks=" + _checks + " failures=" + _failures);
        return _failures == 0 ? 0 : 1;
    }

    private static void Check(bool condition, string name)
    {
        _checks++;
        if (condition) return;
        _failures++;
        System.Console.Error.WriteLine("[dashboard-core-tests] FAIL " + name);
    }

    private static async Task Run(string name, Func<Task> body)
    {
        try
        {
            await body();
        }
        catch (Exception exception)
        {
            _failures++;
            System.Console.Error.WriteLine("[dashboard-core-tests] EXCEPTION " + name + ": " + exception);
        }
    }

    private static JsonElement Element(string raw) => JsonDocument.Parse(raw).RootElement.Clone();

    private static FakeDashboardSession ConnectedSession(string capability = "kitx.system.info",
        int capabilityCount = 1, params NodeCapabilityInfo[]? capabilities)
    {
        var session = new FakeDashboardSession();
        session.Capabilities = capabilities is { Length: > 0 }
            ? FakeData.Caps(capabilities)
            : FakeData.Caps(FakeData.Capability(capability));
        session.Grants = FakeData.NoGrants();
        session.ConnectHandler = _ =>
        {
            session.ReadyInfo = FakeData.Ready("node-test", capabilityCount: capabilityCount);
            session.MarkConnected();
            return Task.CompletedTask;
        };
        return session;
    }

    private static async Task<DashboardController> ConnectAsync(FakeDashboardSession session,
        Func<string, string?, IDashboardNodeSession>? factory = null)
    {
        var controller = new DashboardController(factory ?? ((_, _) => session));
        var ok = await controller.ConnectAsync("fake-node").WaitAsync(TimeSpan.FromSeconds(3));
        Check(ok, "connect helper succeeds");
        return controller;
    }

    private static async Task HappyConnectAndSnapshotAsync()
    {
        var session = ConnectedSession("kitx.system.info", 2,
            FakeData.Capability("kitx.system.info"),
            FakeData.Capability("kitx.other"));
        var controller = new DashboardController((_, _) => session);
        var changes = 0;
        controller.Changed += (_, _) => Interlocked.Increment(ref changes);

        var ok = await controller.ConnectAsync("fake-node").WaitAsync(TimeSpan.FromSeconds(3));
        Check(ok, "ConnectAsync returns true");
        var snapshot = controller.GetSnapshot();
        Check(snapshot.IsConnected, "snapshot IsConnected");
        Check(!snapshot.IsConnecting && !snapshot.IsBusy, "connect busy cleared");
        Check(snapshot.ReadyInfo?.InstanceId == "node-test", "ready captured");
        Check(snapshot.Capabilities?.Capabilities.Count == 2, "capabilities captured");
        Check(snapshot.Grants is not null, "grants snapshot present");
        Check(session.ConnectCalls == 1 && session.RefreshCalls == 1, "one connect + one overview refresh");
        Check(changes > 0, "Changed raised");
        Check(snapshot.Generation > 0, "generation assigned");
        Check(await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)), "explicit refresh succeeds after connect");
        await controller.DisconnectAsync().WaitAsync(TimeSpan.FromSeconds(3));
        snapshot = controller.GetSnapshot();
        Check(!snapshot.IsConnected && !snapshot.HasSession && !snapshot.IsBusy, "disconnect clears live snapshot");
        Check(snapshot.Capabilities is null && snapshot.Generation > 0, "disconnect clears data");
        Check(session.DisposeCalls == 1, "session disposed once");
        Check(session.CancelInvokeCalls == 0, "disconnect without in-flight invoke sends no cancel");
        await controller.DisposeAsync();
    }

    private static async Task RefreshSingleFlightAsync()
    {
        var session = ConnectedSession();
        var controller = await ConnectAsync(session);
        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var refreshesBefore = session.RefreshCalls;
        session.RefreshHandler = _ =>
        {
            entered.TrySetResult(true);
            return gate.Task;
        };

        var first = controller.RefreshAsync();
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
        var snapshot = controller.GetSnapshot();
        Check(snapshot.IsRefreshing && snapshot.IsBusy, "refresh sets busy");
        var second = await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3));
        Check(!second, "second refresh refused");
        Check(session.RefreshCalls == refreshesBefore + 1, "only one refresh call while busy");
        var invoke = await controller.InvokeAsync("kitx.system.info", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3));
        Check(!invoke && session.InvokeCalls == 0, "invoke refused while refresh busy");
        Check(controller.GetSnapshot().OperationMessage?.Contains("有操作正在进行") == true, "busy message visible");

        gate.SetResult(true);
        Check(await first.WaitAsync(TimeSpan.FromSeconds(3)), "first refresh completes");
        snapshot = controller.GetSnapshot();
        Check(!snapshot.IsBusy && !snapshot.IsRefreshing, "busy cleared after refresh");
        Check(snapshot.OperationMessage is null, "operation message cleared after success");
        await controller.DisposeAsync();
    }

    private static async Task InvokeSingleFlightAsync()
    {
        var session = ConnectedSession();
        var controller = await ConnectAsync(session);
        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<NodeInvokeResult>(TaskCreationOptions.RunContinuationsAsynchronously);
        session.InvokeHandler = (_, _) =>
        {
            entered.TrySetResult(true);
            return gate.Task;
        };

        var first = controller.InvokeAsync("kitx.system.info", 1, Element("{}"));
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
        var snapshot = controller.GetSnapshot();
        Check(snapshot.IsInvoking && snapshot.IsBusy, "invoke sets busy");
        Check(!await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)), "refresh refused while invoke busy");
        Check(!await controller.InvokeAsync("kitx.system.info", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)), "second invoke refused");
        Check(session.InvokeCalls == 1, "only one invoke call while busy");
        Check(controller.GetSnapshot().OperationMessage?.Contains("有操作正在进行") == true, "invoke busy message visible");

        var failed = FakeData.FailedInvoke();
        gate.SetResult(failed);
        Check(await first.WaitAsync(TimeSpan.FromSeconds(3)), "first invoke completes operation");
        snapshot = controller.GetSnapshot();
        Check(snapshot.LastInvoke?.Status == "failed", "business failure recorded as LastInvoke");
        Check(ReferenceEquals(snapshot.LastInvoke, failed), "exact Node result retained");
        Check(snapshot.LastInvokeCapability == "kitx.system.info@1", "last invoke capability set");
        Check(snapshot.IsConnected && !snapshot.IsBusy && !snapshot.IsInvoking, "failed invoke is not disconnect");
        Check(snapshot.OperationMessage is null, "no transport error for permission.denied");
        Check(session.RefreshCalls == 2, "invoke triggers overview refresh");
        await controller.DisposeAsync();
    }

    private static async Task DisconnectCancelsRefreshAsync()
    {
        var session = ConnectedSession();
        var controller = await ConnectAsync(session);
        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        session.RefreshHandler = _ =>
        {
            entered.TrySetResult(true);
            return gate.Task;
        };

        var refresh = controller.RefreshAsync();
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
        await controller.DisconnectAsync().WaitAsync(TimeSpan.FromSeconds(3));
        Check(!controller.GetSnapshot().IsConnected, "disconnect during refresh -> disconnected");
        Check(!controller.GetSnapshot().IsRefreshing, "disconnect clears refresh busy");
        gate.SetResult(true);
        Check(!await refresh.WaitAsync(TimeSpan.FromSeconds(3)), "stale refresh result refused");
        var snapshot = controller.GetSnapshot();
        Check(!snapshot.IsConnected && snapshot.Capabilities is null, "stale refresh cannot restore data");
        Check(!snapshot.IsBusy && snapshot.OperationMessage is null, "stale result leaves no error/busy");
        Check(session.DisposeCalls == 1, "disconnect disposed session");
        await controller.DisposeAsync();
    }

    private static async Task DisconnectCancelsInvokeAsync()
    {
        var session = ConnectedSession();
        var controller = await ConnectAsync(session);
        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        session.InvokeHandler = async (_, token) =>
        {
            entered.TrySetResult(true);
            await Task.Delay(Timeout.Infinite, token);
            return FakeData.FailedInvoke();
        };

        var invoke = controller.InvokeAsync("kitx.system.info", 1, Element("{}"));
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
        await controller.DisconnectAsync().WaitAsync(TimeSpan.FromSeconds(3));
        Check(!await invoke.WaitAsync(TimeSpan.FromSeconds(3)), "disconnect cancels in-flight invoke");
        var snapshot = controller.GetSnapshot();
        Check(!snapshot.IsConnected && !snapshot.IsInvoking && snapshot.LastInvoke is null, "invoke busy/result cleared by disconnect");
        Check(session.DisposeCalls == 1, "disconnect disposed session after invoke");
        await controller.DisposeAsync();
    }

    private static async Task DisconnectCancelsConnectAsync()
    {
        var session = new FakeDashboardSession();
        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        session.ConnectHandler = async token =>
        {
            entered.TrySetResult(true);
            await Task.Delay(Timeout.Infinite, token);
        };
        var controller = new DashboardController((_, _) => session);

        var connect = controller.ConnectAsync("fake-node");
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
        await controller.DisconnectAsync().WaitAsync(TimeSpan.FromSeconds(3));
        Check(!await connect.WaitAsync(TimeSpan.FromSeconds(3)), "disconnect cancels in-flight connect");
        var snapshot = controller.GetSnapshot();
        Check(!snapshot.IsConnected && !snapshot.IsConnecting && !snapshot.IsBusy && !snapshot.HasSession, "connect cancel clears state");
        Check(session.DisposeCalls == 1, "cancelled connect session disposed once");
        await controller.DisposeAsync();
    }

    private static async Task NewConnectFencesOldRefreshAsync()
    {
        var firstSession = ConnectedSession();
        var secondSession = ConnectedSession("kitx.second");
        secondSession.Capabilities = FakeData.Caps(FakeData.Capability("kitx.second"));
        secondSession.ConnectHandler = _ =>
        {
            secondSession.ReadyInfo = FakeData.Ready("node-second");
            secondSession.MarkConnected();
            return Task.CompletedTask;
        };
        var made = 0;
        var controller = new DashboardController((_, _) => ++made == 1 ? firstSession : secondSession);
        Check(await controller.ConnectAsync("first-node").WaitAsync(TimeSpan.FromSeconds(3)), "first connect succeeds");

        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        firstSession.RefreshHandler = _ =>
        {
            entered.TrySetResult(true);
            return gate.Task;
        };
        var oldRefresh = controller.RefreshAsync();
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));

        var reconnect = await controller.ConnectAsync("second-node").WaitAsync(TimeSpan.FromSeconds(3));
        Check(reconnect, "new connect supersedes busy old refresh");
        Check(controller.GetSnapshot().ReadyInfo?.InstanceId == "node-second", "new snapshot is second session");
        Check(controller.GetSnapshot().Capabilities?.Capabilities[0].Capability == "kitx.second", "new capabilities visible");
        Check(firstSession.DisposeCalls == 1, "old session disposed during supersede");

        gate.SetResult(true);
        Check(!await oldRefresh.WaitAsync(TimeSpan.FromSeconds(3)), "old refresh success fenced");
        var snapshot = controller.GetSnapshot();
        Check(snapshot.IsConnected && snapshot.ReadyInfo?.InstanceId == "node-second", "new connection survives late old result");
        Check(snapshot.Capabilities?.Capabilities[0].Capability == "kitx.second", "old refresh cannot overwrite capabilities");
        Check(!snapshot.IsBusy && !snapshot.IsRefreshing, "new generation flags remain correct");
        await controller.DisposeAsync();
    }

    private static async Task NewConnectFencesOldConnectAsync()
    {
        var oldSession = new FakeDashboardSession();
        var newSession = ConnectedSession("kitx.second");
        newSession.ConnectHandler = _ =>
        {
            newSession.ReadyInfo = FakeData.Ready("node-new", capabilityCount: 1);
            newSession.MarkConnected();
            return Task.CompletedTask;
        };
        var made = 0;
        var controller = new DashboardController((_, _) => ++made == 1 ? oldSession : newSession);

        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        oldSession.ConnectHandler = async _ =>
        {
            entered.TrySetResult(true);
            await gate.Task;
            oldSession.ReadyInfo = FakeData.Ready("node-old");
            oldSession.MarkConnected();
        };
        var oldConnect = controller.ConnectAsync("old-node");
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));

        Check(await controller.ConnectAsync("new-node").WaitAsync(TimeSpan.FromSeconds(3)), "new connect succeeds while old connect pending");
        gate.SetResult(true);
        Check(!await oldConnect.WaitAsync(TimeSpan.FromSeconds(3)), "old connect resolves false after fence");
        var snapshot = controller.GetSnapshot();
        Check(snapshot.IsConnected && snapshot.ReadyInfo?.InstanceId == "node-new", "old connect cannot overwrite new connection");
        Check(snapshot.Capabilities?.Capabilities[0].Capability == "kitx.second", "new capabilities remain visible");
        Check(oldSession.DisposeCalls == 1, "old connecting session disposed once");
        await controller.DisposeAsync();
    }

    private static async Task FaultEventDisconnectsAsync()
    {
        var session = ConnectedSession();
        var controller = await ConnectAsync(session);
        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        session.RefreshHandler = async token =>
        {
            entered.TrySetResult(true);
            await gate.Task.WaitAsync(token);
        };

        var refresh = controller.RefreshAsync();
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
        session.RaiseFault();
        var snapshot = controller.GetSnapshot();
        Check(!snapshot.IsConnected, "Faulted event marks disconnected");
        Check(!snapshot.IsRefreshing && !snapshot.IsBusy, "Faulted event clears busy");
        Check(snapshot.ConnectionMessage?.Contains("断开") == true, "Faulted event has visible message");
        Check(snapshot.State == NodeConnectionState.Faulted, "snapshot state is Faulted");
        Check(!await refresh.WaitAsync(TimeSpan.FromSeconds(3)), "in-flight refresh result fenced by fault");
        snapshot = controller.GetSnapshot();
        Check(!snapshot.IsConnected && snapshot.ConnectionMessage?.Contains("断开") == true, "late refresh cannot reconnect state");
        await controller.DisconnectAsync().WaitAsync(TimeSpan.FromSeconds(3));
        Check(!controller.GetSnapshot().HasSession, "disconnect after fault cleans session");
        await controller.DisposeAsync();
    }

    private static async Task InvokeGatesAsync()
    {
        var capabilities = FakeData.Caps(
            FakeData.Capability("kitx.approval", approval: "required", effects: "writes"),
            FakeData.Capability("kitx.unavailable", available: false),
            FakeData.Capability("kitx.system.info"));
        var session = ConnectedSession(capabilityCount: 3, capabilities: capabilities.Capabilities.ToArray());
        var controller = await ConnectAsync(session);

        Check(await controller.InvokeAsync("kitx.approval", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3))
              == false, "approval=required invoke refused");
        Check(session.InvokeCalls == 0, "approval=required never hits Node");
        Check(controller.GetSnapshot().OperationMessage?.Contains("approval=required") == true, "approval gate message");
        Check(controller.GetSnapshot().LastInvoke is null, "approval refusal has no fake result");

        Check(await controller.InvokeAsync("kitx.unavailable", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3))
              == false, "unavailable invoke refused");
        Check(session.InvokeCalls == 0, "unavailable never hits Node");
        Check(controller.GetSnapshot().OperationMessage?.Contains("不可用") == true, "unavailable gate message");

        Check(await controller.InvokeAsync("does.not.exist", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3))
              == false, "unknown capability refused");
        Check(session.InvokeCalls == 0, "unknown capability never hits Node");

        Check(DashboardController.RequiresApproval(FakeData.Capability("kitx.approval", approval: "required")), "RequiresApproval true for required");
        Check(!DashboardController.RequiresApproval(FakeData.Capability("kitx.optional", approval: "optional")), "RequiresApproval false for optional");
        await controller.DisposeAsync();
    }

    private static async Task InvokeRecordsResultAsync()
    {
        var session = ConnectedSession();
        var controller = await ConnectAsync(session);
        var failed = FakeData.FailedInvoke();
        session.InvokeHandler = (request, _) =>
        {
            return Task.FromResult(failed);
        };
        var before = session.RefreshCalls;
        var inputText = "{\"includeProcess\":true}";
        var ok = await controller.InvokeAsync("kitx.system.info", 1, Element(inputText)).WaitAsync(TimeSpan.FromSeconds(3));
        Check(ok, "invoke operation recorded");
        Check(session.InvokeCalls == 1, "invoke reached session once");
        Check(session.LastRequest?.Capability == "kitx.system.info" && session.LastRequest?.Major == 1, "invoke request capability/major");
        Check(session.LastRequest?.Input.GetRawText() == inputText, "invoke request JSON input preserved");
        var snapshot = controller.GetSnapshot();
        Check(snapshot.LastInvoke?.Status == "failed" && snapshot.LastInvoke.Error?.Code == "permission.denied", "failed Node result shown factually");
        Check(snapshot.IsConnected && !snapshot.IsBusy && !snapshot.IsInvoking, "failed result is not marked disconnect");
        Check(session.RefreshCalls == before + 1, "invoke refreshes invocations/audit overview once");

        var success = FakeData.SuccessInvoke();
        session.InvokeHandler = (_, _) => Task.FromResult(success);
        before = session.RefreshCalls;
        Check(await controller.InvokeAsync("kitx.system.info", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)), "successful invoke operation recorded");
        snapshot = controller.GetSnapshot();
        Check(snapshot.LastInvoke?.Status == "succeeded" && snapshot.LastInvoke.Output is not null, "successful Node result retained");
        Check(session.RefreshCalls == before + 1, "successful invoke also refreshes activity");
        await controller.DisposeAsync();
    }

    private static async Task ConnectFailureAsync()
    {
        var session = new FakeDashboardSession();
        session.ConnectHandler = _ => throw new NodeIpcException("transport.unreachable", "kitx-node executable not found: fake");
        var controller = new DashboardController((_, _) => session);
        var ok = await controller.ConnectAsync("missing-node").WaitAsync(TimeSpan.FromSeconds(3));
        Check(!ok, "failed connect returns false");
        var snapshot = controller.GetSnapshot();
        Check(!snapshot.IsConnected && !snapshot.IsConnecting && !snapshot.IsBusy, "failed connect clears busy state");
        Check(snapshot.ConnectionMessage?.Contains("连接失败") == true, "failed connect has visible message");
        Check(snapshot.ConnectionMessage?.Contains("transport.unreachable") == true, "failed connect retains code");
        Check(!snapshot.HasSession, "failed connect releases session");
        Check(session.DisposeCalls == 1, "failed connect disposes session once");
        await controller.DisposeAsync();
    }

    private static async Task PriorResultClearedByGateRejectionAsync()
    {
        var capabilities = FakeData.Caps(
            FakeData.Capability("kitx.system.info"),
            FakeData.Capability("kitx.approval", approval: "required", effects: "writes"),
            FakeData.Capability("kitx.unavailable", available: false));
        var session = ConnectedSession(capabilityCount: 3, capabilities: capabilities.Capabilities.ToArray());
        var controller = await ConnectAsync(session);
        var success = FakeData.SuccessInvoke();
        session.InvokeHandler = (_, _) => Task.FromResult(success);

        Check(await controller.InvokeAsync("kitx.system.info", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)),
            "gate-clear: first invoke succeeds");
        var snapshot = controller.GetSnapshot();
        Check(ReferenceEquals(snapshot.LastInvoke, success), "gate-clear: prior result visible");
        Check(snapshot.InvokeAttempt == 1 && snapshot.LastInvokeAttempt == 1, "gate-clear: result bound to attempt 1");
        var callsBefore = session.InvokeCalls;

        Check(!await controller.InvokeAsync("kitx.approval", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)),
            "gate-clear: approval-required rejection returns false");
        snapshot = controller.GetSnapshot();
        Check(snapshot.LastInvoke is null, "gate-clear: stale success cleared by approval gate rejection");
        Check(snapshot.LastInvokeCapability is null, "gate-clear: stale capability cleared by approval gate rejection");
        Check(snapshot.LastInvokeAttempt == 0, "gate-clear: stale attempt binding cleared");
        Check(snapshot.InvokeAttempt == 1, "gate-clear: rejected gate does not create an accepted attempt");
        Check(session.InvokeCalls == callsBefore, "gate-clear: gate rejection never reaches Node");
        Check(snapshot.OperationMessage?.Contains("approval=required") == true, "gate-clear: gate message visible");
        Check(snapshot.IsConnected && !snapshot.IsBusy, "gate-clear: connection stays idle");

        Check(await controller.InvokeAsync("kitx.system.info", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)),
            "gate-clear: second accepted invoke succeeds");
        snapshot = controller.GetSnapshot();
        Check(snapshot.InvokeAttempt == 2 && snapshot.LastInvokeAttempt == 2,
            "gate-clear: next accepted attempt gets a new id and binds its own result");
        Check(ReferenceEquals(snapshot.LastInvoke, success), "gate-clear: new result is visible");

        Check(!await controller.InvokeAsync("kitx.unavailable", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)),
            "gate-clear: unavailable rejection returns false");
        snapshot = controller.GetSnapshot();
        Check(snapshot.LastInvoke is null && snapshot.LastInvokeCapability is null,
            "gate-clear: stale success cleared by unavailable gate rejection");
        Check(snapshot.InvokeAttempt == 2, "gate-clear: unavailable rejection is not a new attempt");

        Check(await controller.InvokeAsync("kitx.system.info", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)),
            "gate-clear: third accepted invoke succeeds");
        Check(!await controller.InvokeAsync("does.not.exist", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)),
            "gate-clear: unknown capability rejection returns false");
        snapshot = controller.GetSnapshot();
        Check(snapshot.LastInvoke is null && snapshot.LastInvokeCapability is null,
            "gate-clear: stale success cleared by unknown capability rejection");
        Check(snapshot.InvokeAttempt == 3, "gate-clear: unknown rejection is not a new attempt");
        await controller.DisposeAsync();
    }

    private static async Task PriorResultClearedByBusyRejectionAsync()
    {
        var session = ConnectedSession();
        var controller = await ConnectAsync(session);
        session.InvokeHandler = (_, _) => Task.FromResult(FakeData.SuccessInvoke());
        Check(await controller.InvokeAsync("kitx.system.info", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)),
            "busy-clear: prior invoke succeeds");
        Check(controller.GetSnapshot().LastInvoke is not null, "busy-clear: prior result visible before busy attempt");
        var attemptBefore = controller.GetSnapshot().InvokeAttempt;
        var callsBefore = session.InvokeCalls;

        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        session.RefreshHandler = _ =>
        {
            entered.TrySetResult(true);
            return gate.Task;
        };
        var refresh = controller.RefreshAsync();
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));

        Check(!await controller.InvokeAsync("kitx.system.info", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)),
            "busy-clear: invoke refused while a refresh is busy");
        var snapshot = controller.GetSnapshot();
        Check(snapshot.IsRefreshing && snapshot.IsBusy, "busy-clear: refresh remains in flight");
        Check(snapshot.LastInvoke is null, "busy-clear: stale success cleared by busy rejection");
        Check(snapshot.LastInvokeCapability is null, "busy-clear: stale capability cleared by busy rejection");
        Check(snapshot.InvokeAttempt == attemptBefore, "busy-clear: refused invoke is not a new attempt");
        Check(session.InvokeCalls == callsBefore, "busy-clear: busy rejection never reaches Node");
        Check(snapshot.OperationMessage?.Contains("有操作正在进行") == true, "busy-clear: busy message visible");

        gate.SetResult(true);
        Check(await refresh.WaitAsync(TimeSpan.FromSeconds(3)), "busy-clear: refresh completes");
        snapshot = controller.GetSnapshot();
        Check(snapshot.LastInvoke is null && !snapshot.IsBusy && snapshot.OperationMessage is null,
            "busy-clear: refresh completion does not resurrect the old result");
        await controller.DisposeAsync();
    }

    private static async Task BusyRejectionKeepsInFlightAttemptAsync()
    {
        var session = ConnectedSession();
        var controller = await ConnectAsync(session);
        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<NodeInvokeResult>(TaskCreationOptions.RunContinuationsAsynchronously);
        session.InvokeHandler = (_, _) =>
        {
            entered.TrySetResult(true);
            return gate.Task;
        };

        var first = controller.InvokeAsync("kitx.system.info", 1, Element("{}"));
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
        var snapshot = controller.GetSnapshot();
        Check(snapshot.IsInvoking && snapshot.LastInvokeCapability == "kitx.system.info@1",
            "busy-inflight: in-flight attempt capability visible while invoking");
        var attempt = snapshot.InvokeAttempt;
        Check(attempt == 1, "busy-inflight: accepted attempt has id 1");

        Check(!await controller.InvokeAsync("kitx.system.info", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)),
            "busy-inflight: second invoke refused while first is in flight");
        snapshot = controller.GetSnapshot();
        Check(snapshot.IsInvoking && snapshot.LastInvokeCapability == "kitx.system.info@1",
            "busy-inflight: rejected call does not clear the in-flight attempt label");
        Check(snapshot.InvokeAttempt == attempt, "busy-inflight: rejected call does not change the attempt id");
        Check(session.InvokeCalls == 1, "busy-inflight: only the first invoke reached Node");

        var success = FakeData.SuccessInvoke();
        gate.SetResult(success);
        Check(await first.WaitAsync(TimeSpan.FromSeconds(3)), "busy-inflight: first invoke completes");
        snapshot = controller.GetSnapshot();
        Check(ReferenceEquals(snapshot.LastInvoke, success), "busy-inflight: in-flight attempt still publishes its result");
        Check(snapshot.LastInvokeAttempt == attempt && snapshot.InvokeAttempt == attempt,
            "busy-inflight: result stays bound to its accepted attempt");
        Check(!snapshot.IsBusy && snapshot.OperationMessage is null, "busy-inflight: operation finished cleanly");
        await controller.DisposeAsync();
    }

    private static async Task DisconnectSendsCancelBeforeDisposeAsync()
    {
        var session = ConnectedSession();
        var controller = await ConnectAsync(session);
        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<NodeInvokeResult>(TaskCreationOptions.RunContinuationsAsynchronously);
        session.InvokeHandler = async (_, token) =>
        {
            entered.TrySetResult(true);
            await gate.Task.WaitAsync(token);
            return await gate.Task;
        };

        var invoke = controller.InvokeAsync("kitx.system.info", 1, Element("{}"));
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
        var requestId = session.LastRequest?.RequestId;
        Check(!string.IsNullOrWhiteSpace(requestId), "cancel-disconnect: controller assigns a request id");

        await controller.DisconnectAsync().WaitAsync(TimeSpan.FromSeconds(3));
        Check(session.CancelInvokeCalls == 1, "cancel-disconnect: one cancel request sent");
        Check(session.LastCancelRequestId == requestId, "cancel-disconnect: cancel uses the in-flight request id");
        var cancelIndex = session.Timeline.IndexOf("cancel:" + requestId);
        var disposeIndex = session.Timeline.IndexOf("dispose");
        Check(cancelIndex >= 0 && disposeIndex > cancelIndex, "cancel-disconnect: cancel precedes session dispose");
        Check(!await invoke.WaitAsync(TimeSpan.FromSeconds(3)), "cancel-disconnect: local invoke is cancelled");
        var snapshot = controller.GetSnapshot();
        Check(!snapshot.IsConnected && !snapshot.IsBusy && snapshot.LastInvoke is null && snapshot.LastInvokeCapability is null,
            "cancel-disconnect: state cleared after cancel + dispose");
        Check(session.DisposeCalls == 1, "cancel-disconnect: session disposed once");
        await controller.DisposeAsync();
    }

    private static async Task NewConnectSendsCancelToOldInvokeAsync()
    {
        var firstSession = ConnectedSession();
        var secondSession = ConnectedSession("kitx.second");
        secondSession.Capabilities = FakeData.Caps(FakeData.Capability("kitx.second"));
        secondSession.ConnectHandler = _ =>
        {
            secondSession.ReadyInfo = FakeData.Ready("node-second");
            secondSession.MarkConnected();
            return Task.CompletedTask;
        };
        var made = 0;
        var controller = new DashboardController((_, _) => ++made == 1 ? firstSession : secondSession);
        Check(await controller.ConnectAsync("first-node").WaitAsync(TimeSpan.FromSeconds(3)),
            "connect-cancel: first connect succeeds");

        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<NodeInvokeResult>(TaskCreationOptions.RunContinuationsAsynchronously);
        firstSession.InvokeHandler = async (_, token) =>
        {
            entered.TrySetResult(true);
            await gate.Task.WaitAsync(token);
            return await gate.Task;
        };
        var oldInvoke = controller.InvokeAsync("kitx.system.info", 1, Element("{}"));
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
        var requestId = firstSession.LastRequest?.RequestId;

        Check(await controller.ConnectAsync("second-node").WaitAsync(TimeSpan.FromSeconds(3)),
            "connect-cancel: new connect supersedes old in-flight invoke");
        Check(firstSession.CancelInvokeCalls == 1 && firstSession.LastCancelRequestId == requestId,
            "connect-cancel: old in-flight invoke got a cancel request");
        var cancelIndex = firstSession.Timeline.IndexOf("cancel:" + requestId);
        var disposeIndex = firstSession.Timeline.IndexOf("dispose");
        Check(cancelIndex >= 0 && disposeIndex > cancelIndex, "connect-cancel: cancel precedes old session dispose");
        Check(firstSession.DisposeCalls == 1, "connect-cancel: old session disposed once");
        Check(!await oldInvoke.WaitAsync(TimeSpan.FromSeconds(3)), "connect-cancel: old invoke is fenced");
        var snapshot = controller.GetSnapshot();
        Check(snapshot.IsConnected && snapshot.ReadyInfo?.InstanceId == "node-second",
            "connect-cancel: new connection is unaffected");
        Check(snapshot.LastInvoke is null, "connect-cancel: old attempt cannot write a result into the new generation");
        await controller.DisposeAsync();
    }

    private static async Task CancelFailureDoesNotBlockDisconnectAsync()
    {
        var session = ConnectedSession();
        var controller = await ConnectAsync(session);
        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<NodeInvokeResult>(TaskCreationOptions.RunContinuationsAsynchronously);
        session.InvokeHandler = async (_, token) =>
        {
            entered.TrySetResult(true);
            await gate.Task.WaitAsync(token);
            return await gate.Task;
        };
        session.CancelInvokeHandler = (_, _) => throw new NodeIpcException("transport.closed", "the fake Node is already gone");

        var invoke = controller.InvokeAsync("kitx.system.info", 1, Element("{}"));
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
        await controller.DisconnectAsync().WaitAsync(TimeSpan.FromSeconds(3));
        Check(session.CancelInvokeCalls == 1, "cancel-failure: cancel was attempted");
        Check(session.DisposeCalls == 1, "cancel-failure: disconnect still disposes the session");
        Check(!controller.GetSnapshot().IsConnected && !controller.GetSnapshot().HasSession,
            "cancel-failure: disconnect completes despite the cancel error");
        Check(!await invoke.WaitAsync(TimeSpan.FromSeconds(3)), "cancel-failure: in-flight invoke ends cancelled");
        await controller.DisposeAsync();
    }

    private static async Task FaultReleasesSessionAndReconnectWorksAsync()
    {
        var firstSession = ConnectedSession();
        var secondSession = ConnectedSession("kitx.second");
        secondSession.Capabilities = FakeData.Caps(FakeData.Capability("kitx.second"));
        secondSession.ConnectHandler = _ =>
        {
            secondSession.ReadyInfo = FakeData.Ready("node-second");
            secondSession.MarkConnected();
            return Task.CompletedTask;
        };
        var made = 0;
        var controller = new DashboardController((_, _) => ++made == 1 ? firstSession : secondSession);
        Check(await controller.ConnectAsync("fake-node").WaitAsync(TimeSpan.FromSeconds(3)),
            "fault-release: connect succeeds");
        firstSession.InvokeHandler = (_, _) => Task.FromResult(FakeData.SuccessInvoke());
        Check(await controller.InvokeAsync("kitx.system.info", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)),
            "fault-release: prior invoke succeeds");
        Check(controller.GetSnapshot().LastInvoke is not null, "fault-release: prior result visible before fault");
        var generationBefore = controller.GetSnapshot().Generation;

        firstSession.RaiseFault();
        var snapshot = controller.GetSnapshot();
        Check(!snapshot.IsConnected, "fault-release: fault marks disconnected immediately");
        Check(snapshot.State == NodeConnectionState.Faulted, "fault-release: snapshot stays Faulted after release");
        Check(snapshot.ConnectionMessage?.Contains("断开") == true, "fault-release: visible disconnected message");
        Check(!snapshot.HasSession, "fault-release: faulted session released before the next operation");
        Check(firstSession.DisposeCalls == 1, "fault-release: faulted session disposed immediately");
        Check(snapshot.LastInvoke is null && snapshot.LastInvokeCapability is null,
            "fault-release: stale invoke result cleared by fault");
        Check(snapshot.Generation > generationBefore, "fault-release: fault advances generation");
        Check(!controller.HasActiveScope, "fault-release: fault disposed its cancellation scope");
        Check(!snapshot.IsBusy && snapshot.OperationMessage is null, "fault-release: busy state cleared after fault");

        firstSession.RaiseFault();
        Check(firstSession.DisposeCalls == 1, "fault-release: duplicate fault after release is ignored");

        Check(await controller.ConnectAsync("fake-node-2").WaitAsync(TimeSpan.FromSeconds(3)),
            "fault-release: reconnect succeeds after fault");
        snapshot = controller.GetSnapshot();
        Check(snapshot.IsConnected && snapshot.ReadyInfo?.InstanceId == "node-second",
            "fault-release: reconnected snapshot is fresh");
        Check(snapshot.State == NodeConnectionState.Connected, "fault-release: state is Connected after reconnect");
        Check(snapshot.LastInvoke is null, "fault-release: reconnect starts with no stale result");
        Check(controller.HasActiveScope, "fault-release: reconnect creates a fresh scope");
        secondSession.InvokeHandler = (_, _) => Task.FromResult(FakeData.SuccessInvoke());
        Check(await controller.InvokeAsync("kitx.second", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)),
            "fault-release: invoke works on the reconnected session");
        Check(controller.GetSnapshot().LastInvokeCapability == "kitx.second@1",
            "fault-release: reconnected invoke result is recorded");
        await controller.DisposeAsync();
        Check(!controller.HasActiveScope, "fault-release: dispose releases the final scope");
    }

    private static async Task ScopesAreDisposedAcrossLifecycleAsync()
    {
        var first = ConnectedSession();
        var second = ConnectedSession("kitx.second");
        second.ConnectHandler = _ =>
        {
            second.ReadyInfo = FakeData.Ready("node-second");
            second.MarkConnected();
            return Task.CompletedTask;
        };
        var made = 0;
        var controller = new DashboardController((_, _) => ++made == 1 ? first : second);
        Check(await controller.ConnectAsync("fake-node").WaitAsync(TimeSpan.FromSeconds(3)), "scope: connect 1");
        Check(controller.CreatedScopeCount == 1 && controller.DisposedScopeCount == 0 && controller.HasActiveScope,
            "scope: one live scope after connect");
        Check(await controller.ConnectAsync("fake-node-2").WaitAsync(TimeSpan.FromSeconds(3)), "scope: connect supersedes old session");
        Check(controller.CreatedScopeCount == 2 && controller.DisposedScopeCount == 1 && controller.HasActiveScope,
            "scope: connect supersede disposed the old scope");
        await controller.DisconnectAsync();
        Check(controller.DisposedScopeCount == 2 && !controller.HasActiveScope,
            "scope: disconnect disposed the current scope");
        await controller.DisposeAsync();
        Check(controller.DisposedScopeCount == 2, "scope: dispose after disconnect does not double-dispose");

        var failing = new FakeDashboardSession();
        failing.ConnectHandler = _ => throw new NodeIpcException("transport.unreachable", "missing fake node");
        var failedController = new DashboardController((_, _) => failing);
        Check(!await failedController.ConnectAsync("missing-node").WaitAsync(TimeSpan.FromSeconds(3)),
            "scope: failed connect returns false");
        Check(failedController.CreatedScopeCount == 1 && failedController.DisposedScopeCount == 1
            && !failedController.HasActiveScope, "scope: failed connect disposed its scope");
        await failedController.DisposeAsync();
        Check(failedController.DisposedScopeCount == 1, "scope: failed controller dispose does not double-dispose");
    }

    private static async Task DevicesStatesAsync()
    {
        var session = ConnectedSession();
        var two = FakeData.DevicesAvailable(
            new NodeDeviceSummary("node-other", "Other Device", 0, 0, 0),
            new NodeDeviceSummary("node-test", "Laptop", 7, 2, 1));
        var empty = FakeData.DevicesAvailable();
        var unavailable = FakeData.DevicesUnavailable();
        session.ListDevicesHandler = _ => Task.FromResult(two);

        var controller = await ConnectAsync(session);
        var snapshot = controller.GetSnapshot();
        Check(session.ListDevicesCalls == 1, "devices: connect performs one devices.list call");
        Check(snapshot.Devices is { IsAvailable: true } && snapshot.Devices.Devices.Count == 2,
            "devices: connect snapshot available with two devices");
        Check(snapshot.Devices?.SelfNodeId == "node-test" && snapshot.Devices?.Revision == 12,
            "devices: selfNodeId/revision kept");
        Check(snapshot.Devices?.IssuerId == "issuer.test" && snapshot.Devices?.AccountId == "acct-1",
            "devices: scope kept");
        Check(snapshot.Devices?.Devices[1].NameRevision == 7 && snapshot.Devices?.Devices[1].PreferenceRevision == 2
            && snapshot.Devices?.Devices[1].RenameConflictCount == 1, "devices: revision fields preserved");

        session.ListDevicesHandler = _ => Task.FromResult(empty);
        Check(await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)),
            "devices: refresh succeeds for empty available snapshot");
        snapshot = controller.GetSnapshot();
        Check(session.ListDevicesCalls == 2, "devices: refresh calls devices.list once");
        Check(snapshot.Devices is { IsAvailable: true } && snapshot.Devices.Devices.Count == 0,
            "devices: available empty stays available empty");

        session.ListDevicesHandler = _ => Task.FromResult(unavailable);
        Check(await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)),
            "devices: refresh succeeds for unavailable result");
        snapshot = controller.GetSnapshot();
        Check(snapshot.Devices is { IsUnavailable: true } && !snapshot.Devices!.IsError,
            "devices: available=false is unavailable, not error");
        Check(snapshot.Devices?.UnavailableReason == "account_state_not_configured" && snapshot.Devices.Devices.Count == 0,
            "devices: unavailable reason kept, not an empty device list");
        Check(snapshot.Devices?.IsAvailable == false, "devices: unavailable is not available");

        session.ListDevicesHandler = _ => throw new NodeIpcException("protocol.error", "bad devices payload");
        Check(await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)),
            "devices: non-transport device error still completes refresh");
        snapshot = controller.GetSnapshot();
        Check(snapshot.Devices is { IsError: true }, "devices: call error is an explicit error state");
        Check(snapshot.Devices?.ErrorCode == "protocol.error" && snapshot.Devices?.ErrorMessage == "bad devices payload",
            "devices: error code/message preserved");
        Check(!snapshot.Devices!.IsAvailable && !snapshot.Devices.IsUnavailable,
            "devices: error is neither available nor unavailable");
        Check(snapshot.IsConnected, "devices: protocol error does not mark the Node disconnected");
        Check(snapshot.OperationMessage is null, "devices: protocol error is not a refresh failure message");

        // A successful invoke triggers the normal overview refresh, which also re-reads devices.list.
        session.InvokeHandler = (_, _) => Task.FromResult(FakeData.SuccessInvoke());
        session.ListDevicesHandler = _ => Task.FromResult(two);
        Check(await controller.InvokeAsync("kitx.system.info", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)),
            "devices: invoke succeeds");
        snapshot = controller.GetSnapshot();
        Check(session.ListDevicesCalls == 5, "devices: post-invoke overview refresh also reads devices.list");
        Check(snapshot.Devices is { IsAvailable: true } && snapshot.Devices.Devices.Count == 2,
            "devices: post-invoke snapshot merges the fresh device list");

        // Transport failure from devices.list follows the existing fault semantics.
        session.ListDevicesHandler = _ => throw new NodeIpcException("transport.closed", "stdin closed");
        Check(!await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)), "devices: transport failure fails refresh");
        snapshot = controller.GetSnapshot();
        Check(!snapshot.IsConnected && snapshot.State == NodeConnectionState.Faulted,
            "devices: transport failure marks session lost");
        Check(snapshot.Devices is null, "devices: transport failure clears device snapshot");
        Check(session.DisposeCalls == 1, "devices: transport failure disposes session once");
        await controller.DisposeAsync();
    }

    private static async Task DevicesAtomicityAndFencingAsync()
    {
        // A failed overview refresh must leave the previous devices snapshot intact.
        var session = ConnectedSession();
        var first = FakeData.DevicesAvailable(new NodeDeviceSummary("node-test", "Laptop", 1, 0, 0));
        session.ListDevicesHandler = _ => Task.FromResult(first);
        var controller = await ConnectAsync(session);
        var initialDevices = controller.GetSnapshot().Devices;
        Check(initialDevices is { IsAvailable: true } && initialDevices.Devices.Count == 1,
            "devices-atomic: initial device snapshot visible");

        session.ListDevicesHandler = _ => Task.FromResult(FakeData.DevicesAvailable(
            new NodeDeviceSummary("node-test", "Renamed", 2, 0, 0),
            new NodeDeviceSummary("node-other", "Other", 0, 0, 0)));
        session.RefreshHandler = _ => throw new NodeIpcException("protocol.error", "grants failed");
        Check(!await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)),
            "devices-atomic: overview failure rejects refresh");
        var snapshot = controller.GetSnapshot();
        Check(ReferenceEquals(snapshot.Devices, initialDevices),
            "devices-atomic: overview failure leaves prior devices snapshot untouched");
        Check(session.ListDevicesCalls == 1, "devices-atomic: overview failure never reads devices");
        Check(snapshot.OperationMessage?.Contains("刷新失败") == true, "devices-atomic: overview failure stays visible");

        session.RefreshHandler = _ => Task.CompletedTask;
        Check(await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)),
            "devices-atomic: next refresh succeeds");
        snapshot = controller.GetSnapshot();
        Check(snapshot.Devices is { IsAvailable: true } && snapshot.Devices.Devices.Count == 2
            && snapshot.Devices.Devices[0].DisplayName == "Renamed", "devices-atomic: successful refresh replaces devices");

        // Fault clears the device state together with the rest of the session snapshot.
        session.RaiseFault();
        snapshot = controller.GetSnapshot();
        Check(snapshot.Devices is null && !snapshot.IsConnected, "devices-atomic: fault clears devices with the session");
        await controller.DisposeAsync();

        // An old refresh that is still awaiting devices.list must not overwrite the new connection.
        var oldSession = ConnectedSession();
        var secondSession = ConnectedSession("kitx.second");
        secondSession.Capabilities = FakeData.Caps(FakeData.Capability("kitx.second"));
        secondSession.ConnectHandler = _ =>
        {
            secondSession.ReadyInfo = FakeData.Ready("node-second");
            secondSession.MarkConnected();
            return Task.CompletedTask;
        };
        var oldDevices = FakeData.DevicesAvailable(new NodeDeviceSummary("node-old", "Old Laptop", 0, 0, 0));
        var newDevices = FakeData.DevicesAvailable(new NodeDeviceSummary("node-new", "New Laptop", 3, 1, 0));
        oldSession.ListDevicesHandler = _ => Task.FromResult(oldDevices);
        secondSession.ListDevicesHandler = _ => Task.FromResult(newDevices);
        var made = 0;
        var fenced = new DashboardController((_, _) => ++made == 1 ? oldSession : secondSession);
        Check(await fenced.ConnectAsync("old-node").WaitAsync(TimeSpan.FromSeconds(3)), "devices-fence: first connect succeeds");
        Check(fenced.GetSnapshot().Devices?.Devices[0].NodeId == "node-old", "devices-fence: old devices visible first");

        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        oldSession.ListDevicesHandler = async _ =>
        {
            entered.TrySetResult(true);
            await gate.Task;
            return oldDevices;
        };
        var staleRefresh = fenced.RefreshAsync();
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
        Check(await fenced.ConnectAsync("new-node").WaitAsync(TimeSpan.FromSeconds(3)),
            "devices-fence: new connect supersedes the pending devices read");
        Check(fenced.GetSnapshot().Devices?.Devices[0].NodeId == "node-new", "devices-fence: new connection shows its own devices");
        gate.SetResult(true);
        Check(!await staleRefresh.WaitAsync(TimeSpan.FromSeconds(3)), "devices-fence: stale refresh resolves false");
        var after = fenced.GetSnapshot();
        Check(after.IsConnected && after.Devices?.Devices[0].NodeId == "node-new",
            "devices-fence: late old devices cannot overwrite the new connection");
        await fenced.DisconnectAsync().WaitAsync(TimeSpan.FromSeconds(3));
        Check(fenced.GetSnapshot().Devices is null, "devices-fence: disconnect clears the device snapshot");
        await fenced.DisposeAsync();
    }

    private static async Task DiscoveryStatesAsync()
    {
        var session = ConnectedSession();
        var two = FakeData.DiscoveryAvailable(
            FakeData.Peer("node-other", "discovered", true, true, new[] { "127.0.0.1:24040" }),
            FakeData.Peer("node-self", "verified", true, false, new[] { "127.0.0.1:24041" }, seq: 9,
                lastAnnouncedUnixMs: 1_766_989_991_000, expiresAtUnixMs: 1_766_989_998_000));
        var empty = FakeData.DiscoveryAvailable();
        var unavailable = FakeData.DiscoveryUnavailable();
        session.ListDiscoveryHandler = _ => Task.FromResult(two);

        var controller = await ConnectAsync(session);
        var snapshot = controller.GetSnapshot();
        Check(session.ListDiscoveryCalls == 1, "discovery: connect performs one discovery.list call");
        Check(snapshot.Discovery is { IsAvailable: true } && snapshot.Discovery.Peers.Count == 2,
            "discovery: connect snapshot available with two peers");
        Check(snapshot.Discovery?.SelfNodeId == "self-discovery-node" && snapshot.Discovery?.NowUnixMs == 1_766_990_000_000
            && snapshot.Discovery?.TableTtlMs == 7000 && snapshot.Discovery?.Source == "network_discovery",
            "discovery: selfNodeId/nowUnixMs/tableTtlMs/source kept");
        Check(snapshot.Discovery?.Peers[0].NodeId == "node-other" && snapshot.Discovery?.Peers[0].Trust == "discovered"
            && snapshot.Discovery?.Peers[0].Fresh == true && snapshot.Discovery?.Peers[0].Dialable == true
            && snapshot.Discovery?.Peers[0].Endpoints.Count == 1 && snapshot.Discovery?.Peers[0].Seq == 12,
            "discovery: first peer fields preserved (endpoints/trust/fresh/dialable/seq)");
        Check(snapshot.Discovery?.Peers[1].NodeId == "node-self" && snapshot.Discovery?.Peers[1].Trust == "verified"
            && snapshot.Discovery?.Peers[1].Fresh == true && snapshot.Discovery?.Peers[1].Dialable == false
            && snapshot.Discovery?.Peers[1].LastAnnouncedUnixMs == 1_766_989_991_000
            && snapshot.Discovery?.Peers[1].ExpiresAtUnixMs == 1_766_989_998_000,
            "discovery: second peer fields preserved (lastAnnounced/expires/dialable)");
        Check(session.ListDevicesCalls == 1 && snapshot.Devices is { IsUnavailable: true },
            "discovery: devices.list is read independently and keeps its own state");

        session.ListDiscoveryHandler = _ => Task.FromResult(empty);
        Check(await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)),
            "discovery: refresh succeeds for empty available snapshot");
        snapshot = controller.GetSnapshot();
        Check(session.ListDiscoveryCalls == 2, "discovery: refresh calls discovery.list once");
        Check(snapshot.Discovery is { IsAvailable: true } && snapshot.Discovery.Peers.Count == 0,
            "discovery: available empty stays available empty");

        session.ListDiscoveryHandler = _ => Task.FromResult(unavailable);
        Check(await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)),
            "discovery: refresh succeeds for unavailable result");
        snapshot = controller.GetSnapshot();
        Check(snapshot.Discovery is { IsUnavailable: true } && !snapshot.Discovery.IsError,
            "discovery: available=false is unavailable, not error");
        Check(snapshot.Discovery?.UnavailableReason == "discovery_not_enabled" && snapshot.Discovery?.Peers.Count == 0,
            "discovery: unavailable reason kept, not an empty discovery table");
        Check(snapshot.Discovery?.IsAvailable == false, "discovery: unavailable is not available");
        Check(snapshot.IsConnected && snapshot.OperationMessage is null,
            "discovery: unavailable is not an error or disconnect");

        session.ListDiscoveryHandler = _ => throw new NodeIpcException("protocol.error", "bad discovery payload");
        Check(await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)),
            "discovery: non-transport error still completes refresh");
        snapshot = controller.GetSnapshot();
        Check(snapshot.Discovery is { IsError: true }, "discovery: call error is an explicit error state");
        Check(snapshot.Discovery?.ErrorCode == "protocol.error" && snapshot.Discovery?.ErrorMessage == "bad discovery payload",
            "discovery: error code/message preserved");
        Check(!snapshot.Discovery!.IsAvailable && !snapshot.Discovery.IsUnavailable,
            "discovery: error is neither available nor unavailable");
        Check(snapshot.IsConnected && snapshot.OperationMessage is null,
            "discovery: protocol error does not mark the Node disconnected");
        Check(snapshot.Devices is { IsUnavailable: true}, "discovery error: devices snapshot unchanged");

        // A devices.list error must not overwrite a good discovery result read in the same refresh.
        session.ListDevicesHandler = _ => throw new NodeIpcException("protocol.error", "bad devices payload");
        session.ListDiscoveryHandler = _ => Task.FromResult(two);
        Check(await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)),
            "discovery: refresh still succeeds when only devices errors");
        snapshot = controller.GetSnapshot();
        Check(snapshot.Devices is { IsError: true }, "discovery: devices error stays explicit");
        Check(snapshot.Discovery is { IsAvailable: true } && snapshot.Discovery.Peers.Count == 2,
            "discovery: devices error does not overwrite discovery snapshot");
        session.ListDevicesHandler = _ => Task.FromResult(FakeData.DevicesUnavailable());

        // A successful invoke triggers the normal overview refresh, which also re-reads discovery.list.
        session.InvokeHandler = (_, _) => Task.FromResult(FakeData.SuccessInvoke());
        var callsBeforeInvoke = session.ListDiscoveryCalls;
        Check(await controller.InvokeAsync("kitx.system.info", 1, Element("{}")).WaitAsync(TimeSpan.FromSeconds(3)),
            "discovery: invoke succeeds");
        snapshot = controller.GetSnapshot();
        Check(session.ListDiscoveryCalls == callsBeforeInvoke + 1,
            "discovery: post-invoke overview refresh also reads discovery.list");
        Check(snapshot.Discovery is { IsAvailable: true } && snapshot.Discovery.Peers.Count == 2,
            "discovery: post-invoke snapshot carries the fresh peer list");

        // Transport failure from discovery.list follows the existing fault semantics.
        session.ListDiscoveryHandler = _ => throw new NodeIpcException("transport.closed", "stdin closed");
        Check(!await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)), "discovery: transport failure fails refresh");
        snapshot = controller.GetSnapshot();
        Check(!snapshot.IsConnected && snapshot.State == NodeConnectionState.Faulted,
            "discovery: transport failure marks session lost");
        Check(snapshot.Discovery is null && snapshot.Devices is null,
            "discovery: transport failure clears both discovery and device snapshots");
        Check(session.DisposeCalls == 1, "discovery: transport failure disposes session once");
        await controller.DisposeAsync();
    }

    private static async Task DiscoveryAtomicityAndFencingAsync()
    {
        // A failed overview refresh must leave the previous discovery snapshot intact.
        var session = ConnectedSession();
        var first = FakeData.DiscoveryAvailable(FakeData.Peer("node-first"));
        session.ListDiscoveryHandler = _ => Task.FromResult(first);
        var controller = await ConnectAsync(session);
        var initialDiscovery = controller.GetSnapshot().Discovery;
        Check(initialDiscovery is { IsAvailable: true } && initialDiscovery.Peers.Count == 1
            && initialDiscovery.Peers[0].NodeId == "node-first",
            "discovery-atomic: initial discovery snapshot visible");

        session.ListDiscoveryHandler = _ => Task.FromResult(FakeData.DiscoveryAvailable(
            FakeData.Peer("node-second"), FakeData.Peer("node-third")));
        session.RefreshHandler = _ => throw new NodeIpcException("protocol.error", "grants failed");
        Check(!await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)),
            "discovery-atomic: overview failure rejects refresh");
        var snapshot = controller.GetSnapshot();
        Check(ReferenceEquals(snapshot.Discovery, initialDiscovery),
            "discovery-atomic: overview failure leaves prior discovery snapshot untouched");
        Check(session.ListDiscoveryCalls == 1, "discovery-atomic: overview failure never reads discovery");
        Check(snapshot.OperationMessage?.Contains("刷新失败") == true, "discovery-atomic: overview failure stays visible");

        session.RefreshHandler = _ => Task.CompletedTask;
        Check(await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)),
            "discovery-atomic: next refresh succeeds");
        snapshot = controller.GetSnapshot();
        Check(snapshot.Discovery is { IsAvailable: true } && snapshot.Discovery.Peers.Count == 2
            && snapshot.Discovery.Peers[0].NodeId == "node-second",
            "discovery-atomic: successful refresh replaces discovery");

        // Fault clears discovery together with the rest of the session snapshot.
        session.RaiseFault();
        snapshot = controller.GetSnapshot();
        Check(snapshot.Discovery is null && snapshot.Devices is null && !snapshot.IsConnected,
            "discovery-atomic: fault clears discovery and devices with the session");
        await controller.DisposeAsync();

        // An old refresh still awaiting discovery.list must not overwrite the new connection.
        var oldSession = ConnectedSession();
        var secondSession = ConnectedSession("kitx.second");
        secondSession.Capabilities = FakeData.Caps(FakeData.Capability("kitx.second"));
        secondSession.ConnectHandler = _ =>
        {
            secondSession.ReadyInfo = FakeData.Ready("node-second");
            secondSession.MarkConnected();
            return Task.CompletedTask;
        };
        oldSession.ListDiscoveryHandler = _ => Task.FromResult(FakeData.DiscoveryAvailable(FakeData.Peer("node-old")));
        secondSession.ListDiscoveryHandler = _ => Task.FromResult(FakeData.DiscoveryAvailable(FakeData.Peer("node-new")));
        var made = 0;
        var fenced = new DashboardController((_, _) => ++made == 1 ? oldSession : secondSession);
        Check(await fenced.ConnectAsync("old-node").WaitAsync(TimeSpan.FromSeconds(3)), "discovery-fence: first connect succeeds");
        Check(fenced.GetSnapshot().Discovery?.Peers[0].NodeId == "node-old", "discovery-fence: old discovery visible first");

        var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        oldSession.ListDiscoveryHandler = async _ =>
        {
            entered.TrySetResult(true);
            await gate.Task;
            return FakeData.DiscoveryAvailable(FakeData.Peer("node-old-late"));
        };
        var staleRefresh = fenced.RefreshAsync();
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
        Check(await fenced.ConnectAsync("new-node").WaitAsync(TimeSpan.FromSeconds(3)),
            "discovery-fence: new connect supersedes the pending discovery read");
        Check(fenced.GetSnapshot().Discovery?.Peers[0].NodeId == "node-new",
            "discovery-fence: new connection shows its own discovery");
        gate.SetResult(true);
        Check(!await staleRefresh.WaitAsync(TimeSpan.FromSeconds(3)), "discovery-fence: stale refresh resolves false");
        var after = fenced.GetSnapshot();
        Check(after.IsConnected && after.Discovery?.Peers[0].NodeId == "node-new",
            "discovery-fence: late old discovery cannot overwrite the new connection");
        await fenced.DisconnectAsync().WaitAsync(TimeSpan.FromSeconds(3));
        Check(fenced.GetSnapshot().Discovery is null, "discovery-fence: disconnect clears the discovery snapshot");
        await fenced.DisposeAsync();
    }

    private static Task DiscoveryOptionsAsync()
    {
        var defaultOptions = new DashboardDiscoveryOptions();
        Check(defaultOptions.IsEmpty && defaultOptions.BuildNodeArguments().Count == 0,
            "discovery-options: default is empty and forwards nothing");
        Check(!new DashboardDiscoveryOptions { Listen = "127.0.0.1:56895" }.IsEmpty,
            "discovery-options: explicit listen makes options non-empty");

        var options = new DashboardDiscoveryOptions
        {
            Listen = "127.0.0.1:56895",
            Discover = true,
            DiscoverBind = "127.0.0.1:0",
            DiscoverPeers = new[] { "127.0.0.1:24041", "127.0.0.1:24042" },
            DiscoverGroup = "239.0.0.1:24040",
            DiscoverIntervalMs = 100,
            DiscoverTtlMs = 5000,
            IdentityFile = "identity.json",
            RevocationsUrl = "https://example.test/base",
            RevocationsToken = "token-x",
            TlsCa = "ca.pem",
            TlsWebpkiRoots = true,
        };
        var args = options.BuildNodeArguments();
        var expected = new[]
        {
            "--listen", "127.0.0.1:56895", "--identity-file", "identity.json",
            "--revocations-url", "https://example.test/base", "--revocations-token", "token-x",
            "--tls-ca", "ca.pem", "--tls-webpki-roots", "--discover",
            "--discover-bind", "127.0.0.1:0", "--discover-peer", "127.0.0.1:24041",
            "--discover-peer", "127.0.0.1:24042", "--discover-group", "239.0.0.1:24040",
            "--discover-interval-ms", "100", "--discover-ttl-ms", "5000",
        };
        Check(args.SequenceEqual(expected), "discovery-options: existing Node flag spelling and values forwarded as argv items");
        Check(new DashboardDiscoveryOptions { Listen = "127.0.0.1:56895" }.BuildNodeArguments()
            .SequenceEqual(new[] { "--listen", "127.0.0.1:56895" }),
            "discovery-options: listen alone does not add --discover");
        Check(new DashboardDiscoveryOptions { Discover = true }.BuildNodeArguments()
            .SequenceEqual(new[] { "--discover" }),
            "discovery-options: discover switch is a bare flag, prerequisites left to Node");
        Check(new DashboardDiscoveryOptions { Listen = "  ", DiscoverPeers = new[] { "", " " } }.BuildNodeArguments().Count == 0,
            "discovery-options: whitespace values are not forwarded");
        Check(new DashboardDiscoveryOptions
        {
            Listen = " ", DiscoverBind = "\t", DiscoverPeers = new[] { " ", "" }, DiscoverGroup = "\r\n",
            IdentityFile = " ", RevocationsUrl = "", RevocationsToken = "  ", TlsCa = "\t",
        }.IsEmpty, "discovery-options: whitespace-only values count as empty (IsNullOrWhiteSpace)");

        // Values are forwarded verbatim: tokens/paths/addresses are sensitive to whitespace and must
        // never be normalized with Trim before reaching Node. Only whitespace-only values are dropped.
        var raw = new DashboardDiscoveryOptions
        {
            Listen = " 127.0.0.1:56895 ",
            Discover = true,
            DiscoverBind = " 127.0.0.1:0 ",
            DiscoverPeers = new[] { " 127.0.0.1:24041 ", " 127.0.0.1:24042 ", "  " },
            DiscoverGroup = " 239.0.0.1:24040 ",
            DiscoverIntervalMs = 100,
            DiscoverTtlMs = 5000,
            IdentityFile = " identity with spaces.json ",
            RevocationsUrl = " https://example.test/base ",
            RevocationsToken = "  token with spaces  ",
            TlsCa = " ca with spaces.pem ",
            TlsWebpkiRoots = true,
        };
        var rawArgs = raw.BuildNodeArguments();
        var rawExpected = new[]
        {
            "--listen", " 127.0.0.1:56895 ", "--identity-file", " identity with spaces.json ",
            "--revocations-url", " https://example.test/base ", "--revocations-token", "  token with spaces  ",
            "--tls-ca", " ca with spaces.pem ", "--tls-webpki-roots", "--discover",
            "--discover-bind", " 127.0.0.1:0 ",
            "--discover-peer", " 127.0.0.1:24041 ", "--discover-peer", " 127.0.0.1:24042 ",
            "--discover-group", " 239.0.0.1:24040 ",
            "--discover-interval-ms", "100", "--discover-ttl-ms", "5000",
        };
        Check(rawArgs.SequenceEqual(rawExpected),
            "discovery-options: raw token/path/address values are forwarded verbatim (no Trim, whitespace peers skipped)");
        Check(rawArgs.Count == rawExpected.Length && rawArgs[7] == "  token with spaces  "
            && rawArgs[3] == " identity with spaces.json ",
            "discovery-options: token and identity path keep leading/trailing whitespace exactly");
        return Task.CompletedTask;
    }

    private static void ThrowsArgumentException(Action action, string messageFragment, string name)
    {
        try
        {
            action();
            Check(false, name + " (no exception thrown)");
        }
        catch (ArgumentException exception)
        {
            Check(exception.Message.Contains(messageFragment, StringComparison.Ordinal), name + " (message)");
        }
        catch (Exception exception)
        {
            Check(false, name + " (wrong exception type " + exception.GetType().Name + ")");
        }
    }

    private static async Task SnapshotReadBoundaryAsync()
    {
        var session = ConnectedSession();
        var controller = await ConnectAsync(session);

        // An unexpected non-NodeIpcException from devices.list becomes Devices.Error, not a failed refresh.
        session.ListDevicesHandler = _ => throw new InvalidOperationException("boom-devices");
        Check(await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)),
            "snapshot-boundary: unexpected devices exception still completes refresh");
        var snapshot = controller.GetSnapshot();
        Check(snapshot.IsConnected && snapshot.OperationMessage is null && session.DisposeCalls == 0,
            "snapshot-boundary: devices exception keeps the connection and does not fail the operation");
        Check(snapshot.Devices is { IsError: true } && snapshot.Devices!.ErrorCode == "unexpected_error",
            "snapshot-boundary: devices exception becomes Devices.Error with unexpected_error code");
        Check(snapshot.Devices?.ErrorMessage?.Contains("InvalidOperationException", StringComparison.Ordinal) == true
            && snapshot.Devices?.ErrorMessage?.Contains("boom-devices", StringComparison.Ordinal) == true,
            "snapshot-boundary: devices unexpected error keeps exception type and message");
        Check(snapshot.Discovery is { IsUnavailable: true },
            "snapshot-boundary: devices exception does not stop discovery.list read in the same refresh");

        // The same isolation for discovery.list, while a good devices snapshot is still published.
        session.ListDevicesHandler = _ => Task.FromResult(FakeData.DevicesAvailable(
            new NodeDeviceSummary("node-ok", "Good Device", 0, 0, 0)));
        session.ListDiscoveryHandler = _ => throw new TimeoutException("slow-discovery");
        Check(await controller.RefreshAsync().WaitAsync(TimeSpan.FromSeconds(3)),
            "snapshot-boundary: unexpected discovery exception still completes refresh");
        snapshot = controller.GetSnapshot();
        Check(snapshot.IsConnected && snapshot.OperationMessage is null && session.DisposeCalls == 0,
            "snapshot-boundary: discovery exception keeps the connection and does not fail the operation");
        Check(snapshot.Discovery is { IsError: true } && snapshot.Discovery!.ErrorCode == "unexpected_error"
            && snapshot.Discovery.ErrorMessage?.Contains("TimeoutException", StringComparison.Ordinal) == true
            && snapshot.Discovery.ErrorMessage?.Contains("slow-discovery", StringComparison.Ordinal) == true,
            "snapshot-boundary: discovery exception becomes Discovery.Error with exception type/message");
        Check(snapshot.Devices is { IsAvailable: true } && snapshot.Devices.Devices.Count == 1
            && snapshot.Devices.Devices[0].NodeId == "node-ok",
            "snapshot-boundary: same-refresh devices snapshot is published beside the discovery error");

        // Cancellation of the read token must still propagate (never turned into a snapshot Error).
        using (var cts = new CancellationTokenSource())
        {
            var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
            var cancellingSession = new FakeDashboardSession
            {
                ListDevicesHandler = async token =>
                {
                    entered.TrySetResult(true);
                    await Task.Delay(Timeout.Infinite, token);
                    return FakeData.DevicesUnavailable();
                },
            };
            var read = DashboardController.ReadDevicesAsync(cancellingSession, cts.Token);
            await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
            cts.Cancel();
            var canceled = false;
            try { await read.WaitAsync(TimeSpan.FromSeconds(3)); }
            catch (OperationCanceledException) { canceled = true; }
            Check(canceled, "snapshot-boundary: canceled read token propagates OperationCanceledException");
        }
        using (var cts = new CancellationTokenSource())
        {
            var entered = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
            var cancellingSession = new FakeDashboardSession
            {
                ListDiscoveryHandler = async token =>
                {
                    entered.TrySetResult(true);
                    await Task.Delay(Timeout.Infinite, token);
                    return FakeData.DiscoveryUnavailable();
                },
            };
            var read = DashboardController.ReadDiscoveryAsync(cancellingSession, cts.Token);
            await entered.Task.WaitAsync(TimeSpan.FromSeconds(3));
            cts.Cancel();
            var canceled = false;
            try { await read.WaitAsync(TimeSpan.FromSeconds(3)); }
            catch (OperationCanceledException) { canceled = true; }
            Check(canceled, "snapshot-boundary: canceled discovery read propagates OperationCanceledException");
        }
        await controller.DisposeAsync();
    }

    private static Task DashboardCliParseAsync()
    {
        var defaults = DashboardCli.Parse(Array.Empty<string>());
        Check(!defaults.Discover && defaults.Listen is null && defaults.DiscoverBind is null && defaults.DiscoverGroup is null
            && defaults.DiscoverPeers.Count == 0 && defaults.DiscoverIntervalMs is null && defaults.DiscoverTtlMs is null
            && defaults.IdentityFile is null && defaults.RevocationsUrl is null && defaults.RevocationsToken is null
            && defaults.TlsCa is null && !defaults.TlsWebpkiRoots,
            "cli-parse: every discovery/listen flag defaults off/null");
        Check(defaults.BuildDiscoveryOptions() is { IsEmpty: true }
            && defaults.BuildDiscoveryOptions().BuildNodeArguments().Count == 0,
            "cli-parse: default options are empty and forward no Node arguments");

        ThrowsArgumentException(() => DashboardCli.Parse(new[] { "--discover" }),
            "--discover requires --listen", "cli-parse: --discover without --listen is rejected");
        ThrowsArgumentException(() => DashboardCli.Parse(new[] { "--discover", "--listen", "   " }),
            "--discover requires --listen", "cli-parse: --discover with whitespace-only --listen is rejected");
        ThrowsArgumentException(() => DashboardCli.Parse(new[] { "--listen", "127.0.0.1:0", "--discover-interval-ms", "0" }),
            "positive integer", "cli-parse: --discover-interval-ms 0 is rejected");
        ThrowsArgumentException(() => DashboardCli.Parse(new[] { "--listen", "127.0.0.1:0", "--discover-interval-ms", "-5" }),
            "positive integer", "cli-parse: --discover-interval-ms negative is rejected");
        ThrowsArgumentException(() => DashboardCli.Parse(new[] { "--listen", "127.0.0.1:0", "--discover-interval-ms", "abc" }),
            "positive integer", "cli-parse: --discover-interval-ms non-numeric is rejected");
        ThrowsArgumentException(() => DashboardCli.Parse(new[] { "--listen", "127.0.0.1:0", "--discover-interval-ms" }),
            "requires a value", "cli-parse: --discover-interval-ms without value is rejected");
        ThrowsArgumentException(() => DashboardCli.Parse(new[] { "--listen", "127.0.0.1:0", "--discover-ttl-ms", "0" }),
            "positive integer", "cli-parse: --discover-ttl-ms 0 is rejected");
        ThrowsArgumentException(() => DashboardCli.Parse(new[] { "--listen", "127.0.0.1:0", "--discover-ttl-ms", "-1" }),
            "positive integer", "cli-parse: --discover-ttl-ms negative is rejected");
        ThrowsArgumentException(() => DashboardCli.Parse(new[] { "--listen", "127.0.0.1:0", "--discover-ttl-ms", "abc" }),
            "positive integer", "cli-parse: --discover-ttl-ms non-numeric is rejected");
        ThrowsArgumentException(() => DashboardCli.Parse(new[] { "--listen", "127.0.0.1:0", "--discover-ttl-ms" }),
            "requires a value", "cli-parse: --discover-ttl-ms without value is rejected");
        ThrowsArgumentException(() => DashboardCli.Parse(new[] { "--discover-peer" }),
            "requires a value", "cli-parse: --discover-peer without value is rejected");

        var parsed = DashboardCli.Parse(new[]
        {
            "--listen", " 127.0.0.1:0 ", "--discover", "--discover-bind", " 127.0.0.1:0 ",
            "--discover-peer", " 127.0.0.1:24041 ",
            "--discover-peer", " 127.0.0.1:24042 ",
            "--discover-group", " 239.0.0.1:24040 ",
            "--discover-interval-ms", "100", "--discover-ttl-ms", "5000",
            "--identity-file", " identity with spaces.json ",
            "--revocations-url", " https://example.test/base ",
            "--revocations-token", "  token with spaces  ",
            "--tls-ca", " ca with spaces.pem ", "--tls-webpki-roots",
        });
        Check(parsed.Discover && parsed.Listen == " 127.0.0.1:0 " && parsed.DiscoverBind == " 127.0.0.1:0 "
            && parsed.DiscoverGroup == " 239.0.0.1:24040 " && parsed.DiscoverIntervalMs == 100 && parsed.DiscoverTtlMs == 5000
            && parsed.IdentityFile == " identity with spaces.json " && parsed.RevocationsUrl == " https://example.test/base "
            && parsed.RevocationsToken == "  token with spaces  " && parsed.TlsCa == " ca with spaces.pem "
            && parsed.TlsWebpkiRoots,
            "cli-parse: explicit flags parsed with raw token/path/address values (no Trim)");
        Check(parsed.DiscoverPeers.SequenceEqual(new[] { " 127.0.0.1:24041 ", " 127.0.0.1:24042 " }),
            "cli-parse: repeatable --discover-peer keeps every occurrence and raw value in order");
        var parsedArgs = parsed.BuildDiscoveryOptions().BuildNodeArguments();
        var expectedArgs = new[]
        {
            "--listen", " 127.0.0.1:0 ", "--identity-file", " identity with spaces.json ",
            "--revocations-url", " https://example.test/base ", "--revocations-token", "  token with spaces  ",
            "--tls-ca", " ca with spaces.pem ", "--tls-webpki-roots", "--discover",
            "--discover-bind", " 127.0.0.1:0 ",
            "--discover-peer", " 127.0.0.1:24041 ", "--discover-peer", " 127.0.0.1:24042 ",
            "--discover-group", " 239.0.0.1:24040 ",
            "--discover-interval-ms", "100", "--discover-ttl-ms", "5000",
        };
        Check(parsedArgs.SequenceEqual(expectedArgs),
            "cli-parse: BuildDiscoveryOptions forwards the parsed raw values and repeated peers as argv items");
        var reversed = DashboardCli.Parse(new[] { "--discover", "--listen", "127.0.0.1:0" });
        Check(reversed.Discover && reversed.Listen == "127.0.0.1:0" && reversed.DiscoverPeers.Count == 0
            && reversed.DiscoverIntervalMs is null && reversed.DiscoverTtlMs is null && reversed.TlsWebpkiRoots == false,
            "cli-parse: --discover with --listen is accepted in either order and other flags stay default");
        ThrowsArgumentException(() => DashboardCli.Parse(new[] { "--revocations-token", "--listen" }),
            "requires a value", "cli-parse: a following --flag is not swallowed as a flag value");

        Check(DashboardCli.UsageText.Contains("--revocations-token", StringComparison.Ordinal)
            && DashboardCli.UsageText.Contains("command line", StringComparison.Ordinal)
            && DashboardCli.UsageText.Contains("sensitive environments", StringComparison.Ordinal)
            && DashboardCli.UsageText.Contains("prefer", StringComparison.Ordinal),
            "cli-parse: --help warns that --revocations-token is visible in process command lines");
        return Task.CompletedTask;
    }

    private static async Task RawValuePassthroughAsync()
    {
        // Controller validates whitespace but never trims a non-blank node path or dev/test label.
        string? seenPath = null;
        string? seenDev = null;
        var session = ConnectedSession();
        var controller = new DashboardController((path, dev) =>
        {
            seenPath = path;
            seenDev = dev;
            return session;
        });
        Check(await controller.ConnectAsync("  fake node path.exe  ", " dev label ").WaitAsync(TimeSpan.FromSeconds(3)),
            "raw-passthrough: connect with whitespace-bearing path/label succeeds");
        Check(seenPath == "  fake node path.exe  " && seenDev == " dev label ",
            "raw-passthrough: controller hands raw node path and dev label to the session factory");
        await controller.DisposeAsync();

        var factoryCalls = 0;
        var blankController = new DashboardController((_, _) => { factoryCalls++; return ConnectedSession(); });
        Check(!await blankController.ConnectAsync("   ").WaitAsync(TimeSpan.FromSeconds(3))
            && factoryCalls == 0,
            "raw-passthrough: whitespace-only node path is rejected by IsNullOrWhiteSpace before any session");
        Check(blankController.GetSnapshot().ConnectionMessage?.Contains("请先填写", StringComparison.Ordinal) == true,
            "raw-passthrough: whitespace node path still shows the existing message");
        await blankController.DisposeAsync();

        // DashboardSession keeps raw label/account path/NodePath and forwards discovery raw values.
        var options = new DashboardDiscoveryOptions
        {
            Listen = " 127.0.0.1:56895 ",
            Discover = true,
            DiscoverPeers = new[] { " 127.0.0.1:24041 " },
            RevocationsToken = "  token with spaces  ",
        };
        var rawSession = new DashboardSession(" node with spaces.exe ", " label with spaces ", "  state with spaces.json  ", options);
        Check(rawSession.NodePath == " node with spaces.exe ",
            "raw-passthrough: DashboardSession keeps NodePath raw (no Trim)");
        Check(rawSession.DevTestIdentity == " label with spaces "
            && rawSession.AccountStatePath == "  state with spaces.json  ",
            "raw-passthrough: DashboardSession keeps dev label and account-state path raw (no Trim)");
        var expectedArgs = new[]
        {
            "--stdio", "--identity", " label with spaces ",
            "--account-state", "  state with spaces.json  ",
            "--listen", " 127.0.0.1:56895 ", "--revocations-token", "  token with spaces  ",
            "--discover", "--discover-peer", " 127.0.0.1:24041 ",
        };
        Check(rawSession.NodeArguments.SequenceEqual(expectedArgs),
            "raw-passthrough: DashboardSession passes raw whitespace-bearing values as separate argv items");
        await rawSession.DisposeAsync();

        var plainSession = new DashboardSession("node.exe");
        Check(plainSession.NodeArguments.SequenceEqual(new[] { "--stdio" })
            && plainSession.DevTestIdentity is null && plainSession.AccountStatePath is null && plainSession.DiscoveryOptions is null,
            "raw-passthrough: default DashboardSession stays plain --stdio (no discovery/identity flags)");
        await plainSession.DisposeAsync();
        var blankSession = new DashboardSession("node.exe", "   ", "  ");
        Check(blankSession.DevTestIdentity is null && blankSession.AccountStatePath is null
            && blankSession.NodeArguments.SequenceEqual(new[] { "--stdio" }),
            "raw-passthrough: whitespace-only label/account path become null and add no argv");
        await blankSession.DisposeAsync();
        ThrowsArgumentException(() => new DashboardSession("   "), "required",
            "raw-passthrough: whitespace-only node path still rejected by DashboardSession");
    }
}
