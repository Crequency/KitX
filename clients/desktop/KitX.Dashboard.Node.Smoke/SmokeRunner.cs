using System;
using System.Collections.Generic;
using System.IO;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using KitX.Dashboard.Node;

namespace KitX.Dashboard.Node.Smoke;

/// <summary>
/// Smoke cases against the real kitx-node stdio protocol (m0-runtime records §6).
/// Self-check cases exercise the dependency-free boundary without a Node process.
/// This is a one-shot console runner, so the counters/static filter are intentionally static.
/// </summary>
internal static class SmokeRunner
{
    private const string Greet = "kitx.example.greet@1";
    private const string GreetSlow = "kitx.example.greet.slow@1";
    private const string GreetFail = "kitx.example.greet.fail@1";
    private const string GreetVersionTwo = "kitx.example.greet@2";
    private const string Absent = "kitx.example.absent@1";

    private static readonly TimeSpan ConnectTimeout = TimeSpan.FromSeconds(20);
    private static readonly TimeSpan InvokeTimeout = TimeSpan.FromSeconds(20);

    private static int _passed;
    private static int _failed;
    private static string? _filter;

    public static async Task<int> RunAsync(NodeClientOptions options, string? filter)
    {
        Reset(filter);

        await using var client = new StdioNodeClient(options);
        client.StateChanged += (_, args) => Console.WriteLine("[state] " + args.State);

        try
        {
            using var connectTimeout = new CancellationTokenSource(ConnectTimeout);
            await client.ConnectAsync(connectTimeout.Token);
        }
        catch (Exception exception)
        {
            Console.Error.WriteLine("[FAIL] connect: " + Describe(exception));
            return 1;
        }

        Console.WriteLine(
            "[smoke] connected protocol="
                + (client.NegotiatedProtocolVersion?.ToString() ?? "?")
                + " nodeVersion="
                + (client.NodeVersion ?? "?")
                + " instanceId="
                + (client.InstanceId ?? "?")
                + " capabilities="
                + client.CapabilityCount
        );

        await RunCaseAsync(
            "success",
            async () =>
            {
                var request = NodeInvocationRequest.ForGreet("Dynesshely", "smoke-success");
                AssertEqual(request.Capability, Greet, "ForGreet capability");

                var result = await InvokeAsync(client, request);

                AssertTrue(result.IsSuccess, "expected success, got " + DescribeError(result.Error));
                AssertEqual(ReadMessage(result.Output), "Hello, Dynesshely!", "result.message");
                AssertTrue(
                    result.InvocationId.StartsWith("call-", StringComparison.Ordinal),
                    "invocationId should look like call-NNNN, got '" + result.InvocationId + "'"
                );
                AssertTrue(client.NegotiatedProtocolVersion == 1, "negotiated protocol == 1");
                AssertTrue(!string.IsNullOrEmpty(client.InstanceId), "instanceId recorded from ready frame");
                AssertTrue(client.CapabilityCount > 0, "capabilities recorded from ready frame");
                AssertTrue(client.State == NodeConnectionState.Connected, "State == Connected");

                var late = await client.CancelAsync("smoke-success");
                AssertTrue(!late.Cancelled, "cancel after completion must be cancelled:false");
                AssertTrue(
                    late.Error is null,
                    "cancel after completion must not be an error: " + DescribeError(late.Error)
                );
            }
        );

        await RunCaseAsync(
            "missing-name",
            async () =>
            {
                var request = new NodeInvocationRequest(Greet, EmptyObject(), "smoke-missing-name");
                var result = await InvokeAsync(client, request);
                var error = ExpectError(result);
                AssertEqual(error.Code, "invalid_argument", "error.code");
                AssertTrue(!error.Retryable, "retryable must be false in M0");
            }
        );

        await RunCaseAsync(
            "wrong-major",
            async () =>
            {
                var request = new NodeInvocationRequest(GreetVersionTwo, Input(("name", "Ada")), "smoke-major-v2");
                var error = ExpectError(await InvokeAsync(client, request));
                AssertEqual(error.Code, "version_not_supported", "error.code");
            }
        );

        await RunCaseAsync(
            "unknown-capability",
            async () =>
            {
                var request = new NodeInvocationRequest(Absent, Input(("name", "Ada")), "smoke-absent");
                var error = ExpectError(await InvokeAsync(client, request));
                AssertEqual(error.Code, "capability_unavailable", "error.code");
            }
        );

        await RunCaseAsync(
            "execution-failed",
            async () =>
            {
                var request = new NodeInvocationRequest(GreetFail, Input(("name", "Ada")), "smoke-fail");
                var error = ExpectError(await InvokeAsync(client, request));
                AssertEqual(error.Code, "execution_failed", "error.code");
            }
        );

        await RunCaseAsync(
            "concurrent-success",
            async () =>
            {
                var names = new[] { "Ada", "Grace", "Linus", "Margaret" };
                using var timeout = new CancellationTokenSource(InvokeTimeout);
                var tasks = new List<Task<NodeInvocationResult>>();

                for (var index = 0; index < names.Length; index++)
                {
                    var request = NodeInvocationRequest.ForGreet(names[index], "smoke-concurrent-" + index);
                    tasks.Add(client.InvokeAsync(request, timeout.Token));
                }

                var results = await Task.WhenAll(tasks);

                for (var index = 0; index < names.Length; index++)
                {
                    AssertTrue(
                        results[index].IsSuccess,
                        "concurrent[" + index + "] failed: " + DescribeError(results[index].Error)
                    );
                    AssertEqual(
                        ReadMessage(results[index].Output),
                        "Hello, " + names[index] + "!",
                        "concurrent[" + index + "].message"
                    );
                }
            }
        );

        await RunCaseAsync(
            "cancel-inflight",
            async () =>
            {
                const string requestId = "smoke-cancel-inflight";
                using var timeout = new CancellationTokenSource(InvokeTimeout);
                var pending = client.InvokeAsync(
                    new NodeInvocationRequest(GreetSlow, Input(("name", "Ada")), requestId),
                    timeout.Token
                );

                var cancelled = false;
                NodeCancelResult? accepted = null;
                var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(10);

                while (!cancelled && !pending.IsCompleted && DateTime.UtcNow < deadline)
                {
                    await Task.Delay(25, timeout.Token);
                    var cancelResult = await client.CancelAsync(requestId, timeout.Token);
                    AssertTrue(
                        cancelResult.Error is null,
                        "cancel returned error: " + DescribeError(cancelResult.Error)
                    );
                    if (cancelResult.Cancelled)
                    {
                        cancelled = true;
                        accepted = cancelResult;
                    }
                }

                AssertTrue(cancelled, "cancel was never accepted while the slow invocation was in flight");
                AssertTrue(accepted is not null, "cancel result missing");
                AssertEqual(accepted!.RequestId, requestId, "cancel.requestId");
                AssertTrue(
                    !string.IsNullOrEmpty(accepted.InvocationId),
                    "cancel.invocationId should be resolved from requestId"
                );

                var result = await pending.WaitAsync(TimeSpan.FromSeconds(10));
                AssertTrue(!result.IsSuccess, "cancelled invocation must not report success");
                var error = ExpectError(result);
                AssertEqual(error.Code, "cancelled", "error.code");
            }
        );

        await RunCaseAsync(
            "cancel-immediate",
            async () =>
            {
                const string requestId = "smoke-cancel-immediate";
                using var timeout = new CancellationTokenSource(InvokeTimeout);
                var pending = client.InvokeAsync(
                    new NodeInvocationRequest(GreetSlow, Input(("name", "Ada")), requestId),
                    timeout.Token
                );

                // No polling: the runtime submits synchronously on its stdin reader thread
                // before reading the next line (m0-runtime §15.4), so this cancel frame must
                // hit the already in-flight slow call.
                var cancel = await client.CancelAsync(requestId, timeout.Token);

                AssertTrue(
                    cancel.Error is null,
                    "immediate cancel returned error: " + DescribeError(cancel.Error)
                );
                AssertTrue(cancel.Cancelled, "immediate cancel by requestId must hit the slow call");
                AssertEqual(cancel.RequestId, requestId, "cancel.requestId");
                AssertTrue(!string.IsNullOrEmpty(cancel.InvocationId), "cancel.invocationId resolved");

                var result = await pending.WaitAsync(TimeSpan.FromSeconds(10));
                var error = ExpectError(result);
                AssertEqual(error.Code, "cancelled", "error.code");
            }
        );

        await RunCaseAsync(
            "cancel-unknown-request",
            async () =>
            {
                using var timeout = new CancellationTokenSource(InvokeTimeout);
                var cancel = await client.CancelAsync("smoke-no-such-request", timeout.Token);
                AssertTrue(!cancel.Cancelled, "unknown requestId must be cancelled:false");
                AssertTrue(cancel.Error is null, "unknown requestId is not an error: " + DescribeError(cancel.Error));
                AssertEqual(cancel.RequestId, "smoke-no-such-request", "cancel.requestId");
            }
        );

        await RunCaseAsync(
            "disconnect-reconnect",
            async () =>
            {
                await client.DisconnectAsync();
                AssertTrue(client.State == NodeConnectionState.Disconnected, "state after DisconnectAsync == Disconnected");

                using var connectTimeout = new CancellationTokenSource(ConnectTimeout);
                await client.ConnectAsync(connectTimeout.Token);
                AssertTrue(client.State == NodeConnectionState.Connected, "state after second ConnectAsync == Connected");

                var result = await InvokeAsync(client, NodeInvocationRequest.ForGreet("Again", "smoke-after-reconnect"));
                AssertTrue(result.IsSuccess, "greet after reconnect failed: " + DescribeError(result.Error));
                AssertEqual(ReadMessage(result.Output), "Hello, Again!", "message after reconnect");
            }
        );

        await RunCaseAsync(
            "unreachable-path",
            async () =>
            {
                var missingPath = Path.Combine(
                    Path.GetTempPath(),
                    "kitx-node-does-not-exist-" + Guid.NewGuid().ToString("N") + ".exe"
                );

                await using var missingClient = new StdioNodeClient(new NodeClientOptions(missingPath));

                try
                {
                    await missingClient.ConnectAsync();
                    throw new InvalidOperationException("ConnectAsync should have failed for a missing executable");
                }
                catch (NodeTransportException exception)
                {
                    AssertEqual(exception.ErrorCode, NodeErrorCodes.Unreachable, "ErrorCode");
                }

                AssertTrue(missingClient.State == NodeConnectionState.Faulted, "state after failed connect == Faulted");
            }
        );

        return Summary();
    }

    public static async Task<int> RunSelfCheckAsync(string? filter)
    {
        Reset(filter);

        await RunCaseAsync(
            "self-check-stub",
            async () =>
            {
                var stub = new UnavailableNodeClient("self-check stub");

                AssertTrue(stub.State == NodeConnectionState.Disconnected, "stub state");

                try
                {
                    await stub.ConnectAsync();
                    throw new InvalidOperationException("stub ConnectAsync must throw");
                }
                catch (NodeTransportException exception)
                {
                    AssertEqual(exception.ErrorCode, NodeErrorCodes.TransportNotImplemented, "ConnectAsync ErrorCode");
                }

                try
                {
                    await stub.InvokeAsync(NodeInvocationRequest.ForGreet("Ada"));
                    throw new InvalidOperationException("stub InvokeAsync must throw");
                }
                catch (NodeTransportException exception)
                {
                    AssertEqual(exception.ErrorCode, NodeErrorCodes.TransportNotImplemented, "InvokeAsync ErrorCode");
                }

                try
                {
                    await stub.CancelAsync("desk-1");
                    throw new InvalidOperationException("stub CancelAsync must throw");
                }
                catch (NodeTransportException exception)
                {
                    AssertEqual(exception.ErrorCode, NodeErrorCodes.TransportNotImplemented, "CancelAsync ErrorCode");
                }
            }
        );

        await RunCaseAsync(
            "self-check-request-shape",
            () =>
            {
                var request = NodeInvocationRequest.ForGreet("Ada");
                AssertEqual(request.Capability, Greet, "ForGreet capability");
                AssertEqual(request.Input.GetProperty("name").GetString(), "Ada", "input.name");
                AssertTrue(request.RequestId is null, "default RequestId is null");

                var withId = NodeInvocationRequest.ForGreet("Ada", "desk-7");
                AssertEqual(withId.RequestId, "desk-7", "explicit RequestId");
                return Task.CompletedTask;
            }
        );

        await RunCaseAsync(
            "self-check-error-codes",
            () =>
            {
                AssertEqual(NodeErrorCodes.InvalidArgument, "invalid_argument", "InvalidArgument");
                AssertEqual(NodeErrorCodes.CapabilityUnavailable, "capability_unavailable", "CapabilityUnavailable");
                AssertEqual(NodeErrorCodes.VersionNotSupported, "version_not_supported", "VersionNotSupported");
                AssertEqual(NodeErrorCodes.ExecutionFailed, "execution_failed", "ExecutionFailed");
                AssertEqual(NodeErrorCodes.Cancelled, "cancelled", "Cancelled");
                AssertEqual(NodeErrorCodes.TimedOut, "timed_out", "TimedOut");
                AssertEqual(NodeErrorCodes.Internal, "internal", "Internal");
                AssertEqual(NodeErrorCodes.ProtocolError, "protocol_error", "ProtocolError");
                AssertEqual(NodeErrorCodes.NodeNotReady, "node_not_ready", "NodeNotReady");
                AssertEqual(NodeErrorCodes.Unreachable, "node.unreachable", "Unreachable");
                return Task.CompletedTask;
            }
        );

        return Summary();
    }

    private static void Reset(string? filter)
    {
        _passed = 0;
        _failed = 0;
        _filter = filter;
    }

    private static async Task RunCaseAsync(string name, Func<Task> body)
    {
        if (_filter is not null && !name.Contains(_filter, StringComparison.OrdinalIgnoreCase))
            return;

        try
        {
            await body();
            _passed++;
            Console.WriteLine("[PASS] " + name);
        }
        catch (Exception exception)
        {
            _failed++;
            Console.Error.WriteLine("[FAIL] " + name + ": " + Describe(exception));
        }
    }

    private static int Summary()
    {
        Console.WriteLine("[smoke] passed=" + _passed + " failed=" + _failed);

        if (_passed + _failed == 0)
        {
            Console.Error.WriteLine("[smoke] no case matched --case filter: " + (_filter ?? ""));
            return 2;
        }

        return _failed == 0 ? 0 : 1;
    }

    private static async Task<NodeInvocationResult> InvokeAsync(INodeClient client, NodeInvocationRequest request)
    {
        using var timeout = new CancellationTokenSource(InvokeTimeout);
        try
        {
            return await client.InvokeAsync(request, timeout.Token);
        }
        catch (OperationCanceledException)
        {
            throw new InvalidOperationException(
                "invoke '" + request.Capability + "' (requestId '" + (request.RequestId ?? "<auto>")
                    + "') timed out after " + InvokeTimeout.TotalSeconds + "s"
            );
        }
    }

    private static JsonElement Input(params (string Name, string Value)[] fields)
    {
        var map = new Dictionary<string, string>(StringComparer.Ordinal);
        foreach (var field in fields)
            map[field.Name] = field.Value;
        return JsonSerializer.SerializeToElement(map);
    }

    private static JsonElement EmptyObject() =>
        JsonSerializer.SerializeToElement(new Dictionary<string, string>(StringComparer.Ordinal));

    private static string? ReadMessage(JsonElement? output)
    {
        if (output is null || output.Value.ValueKind != JsonValueKind.Object)
            return null;
        if (!output.Value.TryGetProperty("message", out var message) || message.ValueKind != JsonValueKind.String)
            return null;
        return message.GetString();
    }

    private static NodeApiError ExpectError(NodeInvocationResult result)
    {
        if (result.IsSuccess)
            throw new InvalidOperationException("expected a structured error but the invocation succeeded");
        if (result.Error is null)
            throw new InvalidOperationException("expected a structured error but result.Error is null");
        return result.Error;
    }

    private static void AssertTrue(bool condition, string message)
    {
        if (!condition)
            throw new InvalidOperationException(message);
    }

    private static void AssertEqual(string? actual, string? expected, string what)
    {
        if (!string.Equals(actual, expected, StringComparison.Ordinal))
            throw new InvalidOperationException(what + ": expected '" + expected + "', got '" + (actual ?? "<null>") + "'");
    }

    private static string Describe(Exception exception)
    {
        if (exception is NodeTransportException transport)
            return "NodeTransportException[" + transport.ErrorCode + "]: " + transport.Message;
        return exception.GetType().Name + ": " + exception.Message;
    }

    private static string DescribeError(NodeApiError? error) =>
        error is null
            ? "<no error>"
            : "[" + error.Code + "] " + error.Message + (error.Retryable ? " (retryable)" : "");
}