using System.Text.Json;
using KitX.Console.Node;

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
}
