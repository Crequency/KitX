using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Text;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;

namespace KitX.Dashboard.Node;

/// <summary>
/// Desktop implementation of the kitx-node M0 stdio NDJSON protocol (m0-runtime 2026-12-17 回执).
///
/// - launches kitx-node as a child process, no arguments;
/// - waits for {"event":"ready","protocol":1,...} before InvokeAsync is usable;
/// - one JSON object per stdout line, requests correlated by id;
/// - stdout is protocol only; stderr is drained and kept as a small diagnostic tail;
/// - on child exit / stdout close all pending requests fail with node.unreachable;
/// - DisconnectAsync closes stdin (EOF makes the Node cancel in-flight calls and exit)
///   and, if the process does not exit in time, kills that exact child.
///
/// Not yet verified by a compiler (parallel M0 rule): treat as draft until a build passes.
/// </summary>
public sealed class StdioNodeClient : INodeClient
{
    /// <summary>The protocol version carried by the ready frame (m0-runtime: 1).</summary>
    public const int SupportedProtocolVersion = 1;

    private const int StderrTailLimit = 20;

    private readonly NodeClientOptions _options;

    private readonly SemaphoreSlim _lifecycleGate = new(1, 1);
    private readonly SemaphoreSlim _writeGate = new(1, 1);
    private readonly object _sync = new();

    private readonly Dictionary<string, TaskCompletionSource<JsonElement>> _pending = new(StringComparer.Ordinal);
    private readonly Queue<string> _stderrTail = new();

    private Process? _process;
    private Task? _stdoutPump;
    private Task? _stderrPump;
    private TaskCompletionSource<JsonElement>? _ready;
    private NodeConnectionState _state = NodeConnectionState.Disconnected;
    private bool _stopRequested;
    private long _requestSequence;

    private string? _nodeVersion;
    private string? _instanceId;
    private int _capabilityCount;
    private string? _lastProtocolDiagnostic;

    public StdioNodeClient(NodeClientOptions options)
    {
        _options = options ?? throw new ArgumentNullException(nameof(options));
    }

    /// <summary>Protocol version from the last ready frame, if any.</summary>
    public int? NegotiatedProtocolVersion { get; private set; }

    public string? NodeVersion { get { lock (_sync) return _nodeVersion; } }

    public string? InstanceId { get { lock (_sync) return _instanceId; } }

    public int CapabilityCount { get { lock (_sync) return _capabilityCount; } }

    public NodeConnectionState State
    {
        get { lock (_sync) return _state; }
    }

    public event EventHandler<NodeConnectionStateChangedEventArgs>? StateChanged;

    /// <summary>The last stderr lines of the current/last child, for diagnostics only.</summary>
    public IReadOnlyList<string> RecentStderr
    {
        get { lock (_sync) return new List<string>(_stderrTail); }
    }

    /// <summary>
    /// Last unmatched diagnostic frame received from the Node (the runtime uses the fixed
    /// synthetic id "protocol-error" for malformed requests). Diagnostic only: unmatched
    /// frames never fail pending invocations.
    /// </summary>
    public string? LastProtocolDiagnostic
    {
        get { lock (_sync) return _lastProtocolDiagnostic; }
    }

    public async Task ConnectAsync(CancellationToken cancellationToken = default)
    {
        await _lifecycleGate.WaitAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            if (State == NodeConnectionState.Connected)
                return;

            await StopProcessAsync(TimeSpan.FromSeconds(2)).ConfigureAwait(false);
            SetState(NodeConnectionState.Connecting);

            var ready = new TaskCompletionSource<JsonElement>(TaskCreationOptions.RunContinuationsAsynchronously);
            Process process;
            try
            {
                process = StartNodeProcess();
            }
            catch (NodeTransportException)
            {
                SetState(NodeConnectionState.Faulted);
                throw;
            }

            lock (_sync)
            {
                _process = process;
                _ready = ready;
                _stopRequested = false;
                _stderrTail.Clear();
            }

            _stdoutPump = Task.Run(() => PumpStdoutAsync(process));
            _stderrPump = Task.Run(() => PumpStderrAsync(process));

            try
            {
                await ready.Task.WaitAsync(cancellationToken).ConfigureAwait(false);
            }
            catch (OperationCanceledException)
            {
                ready.TrySetCanceled(cancellationToken);
                await StopProcessAsync(TimeSpan.FromSeconds(1)).ConfigureAwait(false);
                SetState(NodeConnectionState.Faulted);
                throw;
            }
            catch (Exception)
            {
                await StopProcessAsync(TimeSpan.FromSeconds(1)).ConfigureAwait(false);
                SetState(NodeConnectionState.Faulted);
                throw;
            }

            var connected = false;
            lock (_sync)
            {
                if (ReferenceEquals(_process, process) && !_stopRequested)
                {
                    _state = NodeConnectionState.Connected;
                    connected = true;
                }
            }

            if (!connected)
                throw new NodeTransportException(NodeErrorCodes.Unreachable, "Node 在 ready 之后立即退出。");

            RaiseStateChanged(NodeConnectionState.Connected);
        }
        finally
        {
            _lifecycleGate.Release();
        }
    }

    public async Task DisconnectAsync(CancellationToken cancellationToken = default)
    {
        await _lifecycleGate.WaitAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            await StopProcessAsync(TimeSpan.FromSeconds(3)).ConfigureAwait(false);
            SetState(NodeConnectionState.Disconnected);
        }
        finally
        {
            _lifecycleGate.Release();
        }
    }

    public async Task<NodeInvocationResult> InvokeAsync(
        NodeInvocationRequest request,
        CancellationToken cancellationToken = default
    )
    {
        ArgumentNullException.ThrowIfNull(request);

        if (State != NodeConnectionState.Connected)
            throw new NodeTransportException(NodeErrorCodes.Unreachable, "Node 尚未连接。");

        var id = string.IsNullOrWhiteSpace(request.RequestId)
            ? "desk-auto-" + Interlocked.Increment(ref _requestSequence).ToString(CultureInfo.InvariantCulture)
            : request.RequestId!;
        var frame = new Dictionary<string, object?>
        {
            ["id"] = id,
            ["method"] = "invoke",
            ["params"] = new Dictionary<string, object?>
            {
                ["capability"] = request.Capability,
                ["input"] = request.Input,
            },
        };

        var response = await SendFrameAsync(id, frame, cancellationToken).ConfigureAwait(false);

        var ok = response.TryGetProperty("ok", out var okProperty) && okProperty.ValueKind == JsonValueKind.True;
        var invocationId =
            response.TryGetProperty("invocationId", out var invocationProperty)
            && invocationProperty.ValueKind == JsonValueKind.String
                ? invocationProperty.GetString() ?? string.Empty
                : string.Empty;

        if (ok)
        {
            var output = response.TryGetProperty("result", out var resultProperty)
                ? resultProperty.Clone()
                : (JsonElement?)null;
            return new NodeInvocationResult(invocationId, true, output, null);
        }

        var error = ReadApiError(response);

        return new NodeInvocationResult(invocationId, false, null, error);
    }

    public async Task<NodeCancelResult> CancelAsync(string requestId, CancellationToken cancellationToken = default)
    {
        if (string.IsNullOrWhiteSpace(requestId))
            throw new ArgumentException("requestId must be a non-empty string.", nameof(requestId));

        if (State != NodeConnectionState.Connected)
            throw new NodeTransportException(NodeErrorCodes.Unreachable, "Node 尚未连接。");

        var id = "desk-cancel-" + Interlocked.Increment(ref _requestSequence).ToString(CultureInfo.InvariantCulture);
        var frame = new Dictionary<string, object?>
        {
            ["id"] = id,
            ["method"] = "cancel",
            ["params"] = new Dictionary<string, object?> { ["requestId"] = requestId },
        };

        var response = await SendFrameAsync(id, frame, cancellationToken).ConfigureAwait(false);

        var ok = response.TryGetProperty("ok", out var okProperty) && okProperty.ValueKind == JsonValueKind.True;
        if (!ok)
            return new NodeCancelResult(false, requestId, null, ReadApiError(response));

        var cancelled = false;
        string? resolvedRequestId = requestId;
        string? invocationId = null;

        if (response.TryGetProperty("result", out var resultProperty) && resultProperty.ValueKind == JsonValueKind.Object)
        {
            cancelled = resultProperty.TryGetProperty("cancelled", out var cancelledProperty)
                && cancelledProperty.ValueKind == JsonValueKind.True;
            resolvedRequestId = ReadString(resultProperty, "requestId") ?? requestId;
            invocationId = ReadString(resultProperty, "invocationId");
        }

        return new NodeCancelResult(cancelled, resolvedRequestId, invocationId, null);
    }

    public async ValueTask DisposeAsync()
    {
        try
        {
            await DisconnectAsync().ConfigureAwait(false);
        }
        catch (Exception)
        {
            // Best effort on shutdown; the process is about to end.
        }
    }

    private Process StartNodeProcess()
    {
        var executablePath = _options.ExecutablePath;
        if (string.IsNullOrWhiteSpace(executablePath))
            throw new NodeTransportException(NodeErrorCodes.Unreachable, "未配置 Node 可执行文件路径（KITX_NODE_PATH）。");
        if (!File.Exists(executablePath))
            throw new NodeTransportException(NodeErrorCodes.Unreachable, $"找不到 Node 可执行文件：{executablePath}");

        var encoding = new UTF8Encoding(encoderShouldEmitUTF8Identifier: false);
        var startInfo = new ProcessStartInfo
        {
            FileName = executablePath,
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardInput = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            StandardInputEncoding = encoding,
            StandardOutputEncoding = encoding,
            StandardErrorEncoding = encoding,
        };

        if (!string.IsNullOrWhiteSpace(_options.WorkingDirectory))
            startInfo.WorkingDirectory = _options.WorkingDirectory;

        if (_options.Arguments is not null)
            foreach (var argument in _options.Arguments)
                startInfo.ArgumentList.Add(argument);

        var process = new Process { StartInfo = startInfo };
        try
        {
            if (!process.Start())
                throw new NodeTransportException(NodeErrorCodes.Unreachable, "无法启动 Node 进程。");
        }
        catch (NodeTransportException)
        {
            process.Dispose();
            throw;
        }
        catch (Exception ex)
        {
            process.Dispose();
            throw new NodeTransportException(
                NodeErrorCodes.Unreachable,
                $"无法启动 Node 进程（{executablePath}）：{ex.Message}",
                ex
            );
        }

        return process;
    }

    private async Task<JsonElement> SendFrameAsync(
        string id,
        Dictionary<string, object?> frame,
        CancellationToken cancellationToken
    )
    {
        var responseSource = new TaskCompletionSource<JsonElement>(TaskCreationOptions.RunContinuationsAsynchronously);

        lock (_sync)
        {
            if (_state != NodeConnectionState.Connected || _process is null)
                throw new NodeTransportException(NodeErrorCodes.Unreachable, "Node 尚未连接。");
            if (_pending.ContainsKey(id))
                throw new InvalidOperationException($"Request id '{id}' is already pending.");
            _pending[id] = responseSource;
        }

        try
        {
            await _writeGate.WaitAsync(cancellationToken).ConfigureAwait(false);
            try
            {
                Process? process;
                lock (_sync)
                    process = _process;

                if (process is null)
                    throw new NodeTransportException(NodeErrorCodes.Unreachable, "Node 连接已关闭。");

                var json = JsonSerializer.Serialize(frame);
                await process.StandardInput.WriteLineAsync(json).ConfigureAwait(false);
                await process.StandardInput.FlushAsync().ConfigureAwait(false);
            }
            finally
            {
                _writeGate.Release();
            }

            return await responseSource.Task.WaitAsync(cancellationToken).ConfigureAwait(false);
        }
        catch (OperationCanceledException)
        {
            lock (_sync)
                _pending.Remove(id);
            // M0: the timeout is measured by the desktop. The Node-side call may keep running;
            // this method only stops waiting for its response.
            throw;
        }
        catch (NodeTransportException)
        {
            lock (_sync)
                _pending.Remove(id);
            throw;
        }
        catch (Exception ex) when (ex is IOException or ObjectDisposedException or InvalidOperationException)
        {
            lock (_sync)
                _pending.Remove(id);
            throw new NodeTransportException(NodeErrorCodes.Unreachable, $"写入 Node stdin 失败：{ex.Message}", ex);
        }
    }

    private async Task PumpStdoutAsync(Process process)
    {
        var message = "Node stdout 已关闭（进程可能已退出）。";
        try
        {
            var reader = process.StandardOutput;
            while (true)
            {
                var line = await reader.ReadLineAsync().ConfigureAwait(false);
                if (line is null)
                    break;
                if (line.Length == 0)
                    continue;
                DispatchLine(line);
            }
        }
        catch (Exception ex) when (ex is IOException or ObjectDisposedException or InvalidOperationException)
        {
            message = $"读取 Node stdout 失败：{ex.Message}";
        }
        finally
        {
            OnTransportClosed(process, message);
        }
    }

    private async Task PumpStderrAsync(Process process)
    {
        try
        {
            var reader = process.StandardError;
            while (true)
            {
                var line = await reader.ReadLineAsync().ConfigureAwait(false);
                if (line is null)
                    break;

                lock (_sync)
                {
                    _stderrTail.Enqueue(line);
                    while (_stderrTail.Count > StderrTailLimit)
                        _stderrTail.Dequeue();
                }
            }
        }
        catch (Exception)
        {
            // stderr is diagnostics only; losing it must not affect the protocol loop.
        }
    }

    private void DispatchLine(string line)
    {
        JsonDocument document;
        try
        {
            document = JsonDocument.Parse(line);
        }
        catch (JsonException ex)
        {
            FailAllPending(NodeErrorCodes.ProtocolError, $"Node 输出不是合法 JSON：{ex.Message}");
            return;
        }

        using (document)
        {
            var root = document.RootElement.Clone();
            if (root.ValueKind != JsonValueKind.Object)
            {
                FailAllPending(NodeErrorCodes.ProtocolError, "Node 输出不是 JSON 对象。");
                return;
            }

            if (root.TryGetProperty("event", out var eventProperty))
            {
                if (eventProperty.ValueKind == JsonValueKind.String && eventProperty.GetString() == "ready")
                    HandleReady(root);
                // Unknown future events are ignored (contract: unknown fields/events must be tolerated).
                return;
            }

            if (root.TryGetProperty("id", out var idProperty) && idProperty.ValueKind == JsonValueKind.String)
            {
                var id = idProperty.GetString() ?? string.Empty;

                TaskCompletionSource<JsonElement>? pending = null;
                if (id.Length != 0)
                {
                    lock (_sync)
                        _pending.TryGetValue(id, out pending);
                }

                if (pending is not null)
                {
                    pending.TrySetResult(root);
                    return;
                }

                // Unmatched ids (the runtime uses the fixed synthetic id "protocol-error" for
                // malformed requests) are global diagnostics only: do NOT fail pending calls.
                NoteUnmatchedFrame(root);
                return;
            }

            FailAllPending(NodeErrorCodes.ProtocolError, "Node 帧既没有 event 也没有字符串 id。");
        }
    }

    private void HandleReady(JsonElement root)
    {
        TaskCompletionSource<JsonElement>? ready;
        lock (_sync)
            ready = _ready;

        if (ready is null)
            return;

        if (
            !root.TryGetProperty("protocol", out var protocolProperty)
            || protocolProperty.ValueKind != JsonValueKind.Number
            || !protocolProperty.TryGetInt32(out var protocol)
            || protocol != SupportedProtocolVersion
        )
        {
            ready.TrySetException(
                new NodeTransportException(
                    NodeErrorCodes.ProtocolError,
                    $"Node ready 帧的 protocol 不是受支持的 {SupportedProtocolVersion}。"
                )
            );
            return;
        }

        lock (_sync)
        {
            _nodeVersion = ReadString(root, "nodeVersion") ?? _nodeVersion;
            _instanceId = ReadString(root, "instanceId") ?? _instanceId;
            if (
                root.TryGetProperty("capabilities", out var capabilityProperty)
                && capabilityProperty.ValueKind == JsonValueKind.Number
                && capabilityProperty.TryGetInt32(out var capabilityCount)
            )
                _capabilityCount = capabilityCount;
        }

        NegotiatedProtocolVersion = protocol;
        ready.TrySetResult(root);
    }

    private void NoteUnmatchedFrame(JsonElement root)
    {
        var error = ReadApiError(root);
        if (error is null || error.Code != NodeErrorCodes.ProtocolError)
            return;

        lock (_sync)
            _lastProtocolDiagnostic = $"{error.Code}: {error.Message}";
    }

    private void OnTransportClosed(Process process, string message)
    {
        TaskCompletionSource<JsonElement>? ready;
        var stateChanged = false;

        lock (_sync)
        {
            if (!ReferenceEquals(_process, process))
                return;

            _process = null;
            ready = _ready;
            _ready = null;

            if (!_stopRequested && _state != NodeConnectionState.Faulted)
            {
                _state = NodeConnectionState.Faulted;
                stateChanged = true;
            }
        }

        ready?.TrySetException(new NodeTransportException(NodeErrorCodes.Unreachable, message));
        FailAllPending(NodeErrorCodes.Unreachable, message);

        if (stateChanged)
            RaiseStateChanged(NodeConnectionState.Faulted);
    }

    private async Task StopProcessAsync(TimeSpan grace)
    {
        Process? process;
        Task? stdoutPump;
        Task? stderrPump;

        lock (_sync)
        {
            process = _process;
            _process = null;
            _ready = null;
            _stopRequested = true;
            stdoutPump = _stdoutPump;
            stderrPump = _stderrPump;
            _stdoutPump = null;
            _stderrPump = null;
        }

        FailAllPending(NodeErrorCodes.Unreachable, "Node 连接已关闭。");

        if (process is null)
            return;

        try
        {
            process.StandardInput.Close();
        }
        catch (Exception)
        {
            // The child may have exited already.
        }

        try
        {
            using var timeout = new CancellationTokenSource(grace);
            await process.WaitForExitAsync(timeout.Token).ConfigureAwait(false);
        }
        catch (OperationCanceledException)
        {
            try
            {
                process.Kill(entireProcessTree: true);
            }
            catch (Exception)
            {
                // already gone
            }

            try
            {
                await process.WaitForExitAsync().ConfigureAwait(false);
            }
            catch (Exception)
            {
                // ignore: we are tearing down this child anyway
            }
        }

        try
        {
            var pumps = new List<Task>();
            if (stdoutPump is not null)
                pumps.Add(stdoutPump);
            if (stderrPump is not null)
                pumps.Add(stderrPump);
            if (pumps.Count > 0)
                await Task.WhenAny(Task.WhenAll(pumps), Task.Delay(TimeSpan.FromSeconds(1))).ConfigureAwait(false);
        }
        catch (Exception)
        {
            // ignore
        }

        try
        {
            process.Dispose();
        }
        catch (Exception)
        {
            // ignore
        }
    }

    private void FailAllPending(string code, string message)
    {
        TaskCompletionSource<JsonElement>? ready;
        List<TaskCompletionSource<JsonElement>> pending;

        lock (_sync)
        {
            ready = _ready;
            pending = new List<TaskCompletionSource<JsonElement>>(_pending.Values);
            _pending.Clear();
        }

        ready?.TrySetException(new NodeTransportException(code, message));

        foreach (var source in pending)
            source.TrySetException(new NodeTransportException(code, message));
    }

    private void SetState(NodeConnectionState state)
    {
        var changed = false;
        lock (_sync)
        {
            if (_state != state)
            {
                _state = state;
                changed = true;
            }
        }

        if (changed)
            RaiseStateChanged(state);
    }

    private void RaiseStateChanged(NodeConnectionState state) =>
        StateChanged?.Invoke(this, new NodeConnectionStateChangedEventArgs(state));

    private static string? ReadString(JsonElement element, string propertyName) =>
        element.TryGetProperty(propertyName, out var property) && property.ValueKind == JsonValueKind.String
            ? property.GetString()
            : null;

    private static NodeApiError? ReadApiError(JsonElement frame)
    {
        if (!frame.TryGetProperty("error", out var errorProperty) || errorProperty.ValueKind != JsonValueKind.Object)
            return null;

        var code = ReadString(errorProperty, "code") ?? NodeErrorCodes.Internal;
        var message = ReadString(errorProperty, "message") ?? string.Empty;
        var retryable = errorProperty.TryGetProperty("retryable", out var retryableProperty)
            && retryableProperty.ValueKind == JsonValueKind.True;
        return new NodeApiError(code, message, retryable);
    }
}