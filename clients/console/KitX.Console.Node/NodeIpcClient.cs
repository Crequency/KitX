using System.Diagnostics;
using System.Globalization;
using System.Text;
using System.Text.Json;

namespace KitX.Console.Node;

/// <summary>
/// Console-side client for the relaunch Node's local stdio NDJSON protocol (protocol 1,
/// runtime/node/PROTOCOL.md). It spawns kitx-node --stdio ..., waits for the ready frame and
/// correlates responses by id. stdout is protocol only; stderr is drained into a small tail.
///
/// Deliberately BCL-only: the UI shell (Avalonia) and the C# Standard SDK can sit on top later.
/// </summary>
public sealed class NodeIpcClient : IAsyncDisposable
{
    public const int ProtocolVersion = 1;

    /// <summary>Max frame size, not counting the line terminator (runtime/node/PROTOCOL.md §1).</summary>
    public const int MaxFrameBytes = 4 * 1024 * 1024;

    private const int StderrTailLimit = 40;

    private readonly NodeIpcOptions _options;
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
    private NodeReadyInfo? _readyInfo;
    private bool _stopRequested;
    private long _requestSequence;
    private string? _lastUnmatchedError;

    public NodeIpcClient(NodeIpcOptions options)
    {
        _options = options ?? throw new ArgumentNullException(nameof(options));
    }

    public NodeConnectionState State
    {
        get { lock (_sync) return _state; }
    }

    /// <summary>Number of requests still waiting for a response frame (diagnostics and tests).</summary>
    public int PendingRequestCount
    {
        get { lock (_sync) return _pending.Count; }
    }

    /// <summary>The parsed ready frame of the current/last connection, if any.</summary>
    public NodeReadyInfo? ReadyInfo
    {
        get { lock (_sync) return _readyInfo; }
    }

    /// <summary>Last uncorrelated error text (protocol diagnostic only; never fails pending calls).</summary>
    public string? LastUnmatchedError
    {
        get { lock (_sync) return _lastUnmatchedError; }
    }

    /// <summary>Last lines written by the Node to stderr (diagnostics only).</summary>
    public IReadOnlyList<string> RecentStderr
    {
        get { lock (_sync) return new List<string>(_stderrTail); }
    }

    public event EventHandler<NodeConnectionStateChangedEventArgs>? StateChanged;

    // ------------------------------------------------------------------ lifecycle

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
            catch (NodeIpcException)
            {
                SetState(NodeConnectionState.Faulted);
                throw;
            }

            lock (_sync)
            {
                _process = process;
                _ready = ready;
                _readyInfo = null;
                _stopRequested = false;
                _stderrTail.Clear();
                _lastUnmatchedError = null;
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
            {
                SetState(NodeConnectionState.Faulted);
                throw new NodeIpcException("transport.closed", "The Node closed before the connection became usable.");
            }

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
            lock (_sync)
                _stopRequested = true;

            if (_process is not null)
            {
                // Polite shutdown first; closing stdin (EOF) is the fallback below.
                try
                {
                    using var shutdownTimeout = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
                    shutdownTimeout.CancelAfter(TimeSpan.FromSeconds(2));
                    await SendRequestAsync(NewRequestId("console-shutdown"), "shutdown", null, shutdownTimeout.Token)
                        .ConfigureAwait(false);

                    // The Node can acknowledge shutdown before its in-flight workers write their final
                    // result frames (observed with kitx.system.info). Let those already-arriving
                    // results resolve by id for a short moment before the rest is failed as closed.
                    await WaitForPendingResponsesAsync(TimeSpan.FromMilliseconds(500)).ConfigureAwait(false);
                }
                catch (Exception)
                {
                    // The child may already be gone; StopProcessAsync still cleans up.
                }
            }

            await StopProcessAsync(_options.ShutdownGracePeriod).ConfigureAwait(false);
            SetState(NodeConnectionState.Disconnected);
        }
        finally
        {
            _lifecycleGate.Release();
        }
    }

    public async ValueTask DisposeAsync()
    {
        try
        {
            await DisconnectAsync().ConfigureAwait(false);
        }
        catch (Exception)
        {
            // Best effort on shutdown.
        }
    }

    // ------------------------------------------------------------------ protocol methods

    public async Task<NodePingResult> PingAsync(CancellationToken cancellationToken = default)
    {
        var frame = await SendRequestAsync(NewRequestId("console-ping"), "ping", null, cancellationToken).ConfigureAwait(false);
        var result = RequireResult(frame, "ping");

        return new NodePingResult(
            result.TryGetProperty("pong", out var pong) && pong.ValueKind == JsonValueKind.True,
            ReadString(result, "state") ?? "unknown",
            ReadString(result, "nodeVersion"),
            ReadString(result, "instanceId"),
            ReadString(result, "standardVersion")
        );
    }

    public async Task<NodeCapabilitiesResult> GetCapabilitiesAsync(
        bool includeTestOnly = false,
        CancellationToken cancellationToken = default
    )
    {
        var parameters = JsonSerializer.SerializeToElement(
            new CapabilitiesParamsWire { IncludeTestOnly = includeTestOnly },
            NodeIpcJsonContext.Default.CapabilitiesParamsWire);
        var frame = await SendRequestAsync(NewRequestId("console-capabilities"), "capabilities", parameters, cancellationToken)
            .ConfigureAwait(false);
        var result = RequireResult(frame, "capabilities");

        var capabilities = new List<NodeCapabilityInfo>();
        if (result.TryGetProperty("capabilities", out var list) && list.ValueKind == JsonValueKind.Array)
        {
            foreach (var item in list.EnumerateArray())
            {
                if (item.ValueKind == JsonValueKind.Object)
                    capabilities.Add(ParseCapability(item));
            }
        }

        return new NodeCapabilitiesResult(
            ReadString(result, "standardVersion"),
            ReadString(result, "nodeVersion"),
            ReadString(result, "instanceId"),
            capabilities
        );
    }

    public async Task<NodeInvokeResult> InvokeAsync(NodeInvokeRequest request, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(request);
        if (string.IsNullOrWhiteSpace(request.Capability))
            throw new ArgumentException("Capability must be non-empty.", nameof(request));
        if (request.Major < 1)
            throw new ArgumentOutOfRangeException(nameof(request), "Major must be >= 1.");

        var id = string.IsNullOrWhiteSpace(request.RequestId) ? NewRequestId("console") : request.RequestId!;
        var parameters = new InvokeParamsWire
        {
            Capability = request.Capability,
            Major = request.Major,
            Input = request.Input,
            TimeoutMs = request.TimeoutMs,
            IdempotencyKey = string.IsNullOrWhiteSpace(request.IdempotencyKey) ? null : request.IdempotencyKey,
            TraceId = string.IsNullOrWhiteSpace(request.TraceId) ? null : request.TraceId,
        };

        var frame = await SendRequestAsync(
                id,
                "invoke",
                JsonSerializer.SerializeToElement(parameters, NodeIpcJsonContext.Default.InvokeParamsWire),
                cancellationToken
            )
            .ConfigureAwait(false);

        // An error frame (no status) is a protocol/lifecycle failure, not an invocation result.
        if (!frame.TryGetProperty("status", out _))
        {
            if (frame.TryGetProperty("error", out var errorProperty) && errorProperty.ValueKind == JsonValueKind.Object)
            {
                var error = ParseError(errorProperty);
                throw new NodeIpcException(error.Code, error.Message, error);
            }

            throw new NodeIpcException("protocol.error", "The invoke response has neither status nor error.");
        }

        return new NodeInvokeResult(
            id,
            ReadString(frame, "invocationId") ?? string.Empty,
            ReadString(frame, "status") ?? "unknown",
            frame.TryGetProperty("output", out var output) ? output.Clone() : null,
            frame.TryGetProperty("error", out var resultError) && resultError.ValueKind == JsonValueKind.Object
                ? ParseError(resultError)
                : null,
            frame.TryGetProperty("binding", out var binding) ? binding.Clone() : null,
            ReadString(frame, "traceId"),
            frame.TryGetProperty("replayed", out var replayed) && replayed.ValueKind == JsonValueKind.True,
            frame.TryGetProperty("timing", out var timing) ? timing.Clone() : null
        );
    }

    /// <summary>Request cancellation of an in-flight invoke by the console-side request id.</summary>
    public async Task<NodeCancelResult> CancelAsync(string requestId, CancellationToken cancellationToken = default)
    {
        if (string.IsNullOrWhiteSpace(requestId))
            throw new ArgumentException("requestId must be non-empty.", nameof(requestId));

        var parameters = JsonSerializer.SerializeToElement(
            new CancelParamsWire { RequestId = requestId },
            NodeIpcJsonContext.Default.CancelParamsWire);
        var frame = await SendRequestAsync(NewRequestId("console-cancel"), "cancel", parameters, cancellationToken)
            .ConfigureAwait(false);

        if (frame.TryGetProperty("error", out var errorProperty) && errorProperty.ValueKind == JsonValueKind.Object)
        {
            var error = ParseError(errorProperty);
            throw new NodeIpcException(error.Code, error.Message, error);
        }

        return new NodeCancelResult(
            ReadString(frame, "id") ?? string.Empty,
            frame.TryGetProperty("cancelled", out var cancelled) && cancelled.ValueKind == JsonValueKind.True,
            ReadString(frame, "invocationId"),
            ReadString(frame, "reason") ?? "unknown"
        );
    }

    /// <summary>Reconciliation query: status by invocationId (spec/06 §10).</summary>
    public async Task<NodeStatusResult> GetStatusAsync(string invocationId, CancellationToken cancellationToken = default)
    {
        if (string.IsNullOrWhiteSpace(invocationId))
            throw new ArgumentException("invocationId must be non-empty.", nameof(invocationId));

        var parameters = JsonSerializer.SerializeToElement(
            new StatusParamsWire { InvocationId = invocationId },
            NodeIpcJsonContext.Default.StatusParamsWire);
        var frame = await SendRequestAsync(NewRequestId("console-status"), "status", parameters, cancellationToken)
            .ConfigureAwait(false);
        var result = RequireResult(frame, "status");

        var found = result.TryGetProperty("found", out var foundProperty) && foundProperty.ValueKind == JsonValueKind.True;
        if (!found)
            return new NodeStatusResult(false, null, null, null, null, null);

        return new NodeStatusResult(
            true,
            ReadString(result, "invocationId"),
            ReadString(result, "status"),
            result.TryGetProperty("output", out var output) ? output.Clone() : null,
            result.TryGetProperty("error", out var error) && error.ValueKind == JsonValueKind.Object
                ? ParseError(error)
                : null,
            result.TryGetProperty("binding", out var binding) ? binding.Clone() : null
        );
    }

    // ------------------------------------------------------------------ Console local API (protocol 1 additive)
    // grants.list / grants.revoke / audit.list / invocations.list (PROTOCOL.md §3.6).
    // All are ControlResult + ErrorFrame; there is no grants.create / grant signing here.

    /// <summary>grants.list — read-only grants from the Node governance store, with usage/remaining snapshots.</summary>
    public async Task<NodeGrantsResult> GetGrantsAsync(CancellationToken cancellationToken = default)
    {
        var frame = await SendRequestAsync(NewRequestId("console-grants"), "grants.list", null, cancellationToken)
            .ConfigureAwait(false);
        var result = RequireResult(frame, "grants.list");

        var grants = new List<NodeGrant>();
        if (result.TryGetProperty("grants", out var array) && array.ValueKind == JsonValueKind.Array)
        {
            foreach (var item in array.EnumerateArray())
            {
                if (item.ValueKind == JsonValueKind.Object)
                    grants.Add(ParseGrant(item));
            }
        }

        return new NodeGrantsResult(grants, GetLong(result, "total") ?? grants.Count, GetLong(result, "nowUnixMs") ?? 0);
    }

    /// <summary>
    /// devices.list — read-only confirmed account device snapshot (camelCase wire shape, PROTOCOL.md
    /// §3.8). available=false with unavailableReason is a normal ControlResult when no account state
    /// is configured; available=true with devices=[] is a real empty confirmed snapshot.
    /// </summary>
    public async Task<NodeDevicesListResult> ListDevicesAsync(CancellationToken cancellationToken = default)
    {
        var frame = await SendRequestAsync(NewRequestId("console-devices"), "devices.list", null, cancellationToken)
            .ConfigureAwait(false);
        return ParseDevicesListResult(RequireResult(frame, "devices.list"));
    }

    /// <summary>
    /// Parse the devices.list ControlResult object through the source-generated context. A
    /// malformed payload (bad JSON shape, missing/null devices array) is a protocol.error
    /// NodeIpcException — never silently treated as an empty device list — and keeps the
    /// original JsonException as InnerException. Internal so SerializationSmoke can exercise
    /// the real parsing path without a Node.
    /// </summary>
    internal static NodeDevicesListResult ParseDevicesListResult(JsonElement result)
    {
        NodeDevicesListResult? parsed;
        try
        {
            parsed = JsonSerializer.Deserialize(result.GetRawText(), NodeIpcJsonContext.Default.NodeDevicesListResult);
        }
        catch (JsonException exception)
        {
            throw new NodeIpcException(
                "protocol.error",
                "The Node response to devices.list is not a valid NodeDevicesListResult.",
                null,
                exception
            );
        }
        if (parsed is null)
            throw new NodeIpcException("protocol.error", "The Node response to devices.list could not be read as NodeDevicesListResult.");
        if (parsed.Devices is null)
            throw new NodeIpcException("protocol.error", "The Node response to devices.list is missing a devices array.");
        return parsed;
    }

    /// <summary>
    /// discovery.list — read-only network discovery snapshot (camelCase wire shape, PROTOCOL.md
    /// §3.9), local stdio control-plane only. available=false with
    /// unavailableReason="discovery_not_enabled" is a normal ControlResult when the Node was not
    /// started with --discover; available=true with peers=[] is a running discovery table with no
    /// fresh signed announce. Peers are clues, not account-confirmed devices.
    /// </summary>
    public async Task<NodeDiscoveryListResult> ListDiscoveryAsync(CancellationToken cancellationToken = default)
    {
        var frame = await SendRequestAsync(NewRequestId("console-discovery"), "discovery.list", null, cancellationToken)
            .ConfigureAwait(false);
        return ParseDiscoveryListResult(RequireResult(frame, "discovery.list"));
    }

    /// <summary>
    /// Parse the discovery.list ControlResult through the source-generated context. A malformed
    /// payload (missing/null peers array, null endpoints, wrong JSON shape) is a protocol.error
    /// NodeIpcException — never treated as an empty discovery table — and keeps the original
    /// JsonException as InnerException. Internal so SerializationSmoke can exercise the real
    /// parsing path without a Node.
    /// </summary>
    internal static NodeDiscoveryListResult ParseDiscoveryListResult(JsonElement result)
    {
        NodeDiscoveryListResult? parsed;
        try
        {
            parsed = JsonSerializer.Deserialize(result.GetRawText(), NodeIpcJsonContext.Default.NodeDiscoveryListResult);
        }
        catch (JsonException exception)
        {
            throw new NodeIpcException(
                "protocol.error",
                "The Node response to discovery.list is not a valid NodeDiscoveryListResult.",
                null,
                exception
            );
        }
        if (parsed is null)
            throw new NodeIpcException("protocol.error", "The Node response to discovery.list could not be read as NodeDiscoveryListResult.");
        if (parsed.Peers is null)
            throw new NodeIpcException("protocol.error", "The Node response to discovery.list is missing a peers array.");
        foreach (var peer in parsed.Peers)
        {
            if (peer is null || peer.Endpoints is null)
                throw new NodeIpcException("protocol.error", "The Node response to discovery.list contains a peer without an endpoints array.");
        }
        return parsed;
    }

    /// <summary>
    /// grants.revoke {grantId} — the only mutating Console local API. Immediate; a revoked grant is
    /// never revived and repeated revocation is idempotent (alreadyRevoked=true, same revokedAt).
    /// Unknown grants produce NodeIpcException with Error.Details.reason == "grant_not_found".
    /// </summary>
    public async Task<NodeGrantRevokeResult> RevokeGrantAsync(string grantId, CancellationToken cancellationToken = default)
    {
        if (string.IsNullOrWhiteSpace(grantId))
            throw new ArgumentException("grantId must be non-empty.", nameof(grantId));

        var parameters = JsonSerializer.SerializeToElement(
            new GrantRevokeParamsWire { GrantId = grantId },
            NodeIpcJsonContext.Default.GrantRevokeParamsWire);
        var frame = await SendRequestAsync(NewRequestId("console-grant-revoke"), "grants.revoke", parameters, cancellationToken)
            .ConfigureAwait(false);
        var result = RequireResult(frame, "grants.revoke");

        return new NodeGrantRevokeResult(
            ReadString(result, "grantId") ?? grantId,
            GetBool(result, "revoked"),
            GetBool(result, "alreadyRevoked"),
            GetLong(result, "revokedAt") ?? 0
        );
    }

    /// <summary>audit.list — audit summaries (newest first by default); never input/output plaintext.</summary>
    public async Task<NodeAuditListResult> GetAuditAsync(int limit = 50, int offset = 0, CancellationToken cancellationToken = default)
    {
        var parameters = JsonSerializer.SerializeToElement(
            new AuditListParamsWire { Limit = limit, Offset = offset },
            NodeIpcJsonContext.Default.AuditListParamsWire);
        var frame = await SendRequestAsync(NewRequestId("console-audit"), "audit.list", parameters, cancellationToken)
            .ConfigureAwait(false);
        var result = RequireResult(frame, "audit.list");

        var records = new List<NodeAuditRecord>();
        if (result.TryGetProperty("records", out var array) && array.ValueKind == JsonValueKind.Array)
        {
            foreach (var item in array.EnumerateArray())
            {
                if (item.ValueKind == JsonValueKind.Object)
                    records.Add(ParseAuditRecord(item));
            }
        }

        return new NodeAuditListResult(
            records,
            GetInt(result, "total") ?? records.Count,
            GetInt(result, "limit") ?? limit,
            GetInt(result, "offset") ?? offset,
            GetBool(result, "hasMore"),
            GetBool(result, "newestFirst")
        );
    }

    /// <summary>invocations.list — in-memory recent invocation summaries; newest first, paged, optional AND filters.</summary>
    public async Task<NodeInvocationsListResult> GetInvocationsAsync(
        NodeInvocationListQuery? query = null,
        CancellationToken cancellationToken = default
    )
    {
        query ??= new NodeInvocationListQuery();
        var parameters = new InvocationsListParamsWire
        {
            Limit = query.Limit,
            Offset = query.Offset,
            Status = string.IsNullOrWhiteSpace(query.Status) ? null : query.Status,
            Capability = string.IsNullOrWhiteSpace(query.Capability) ? null : query.Capability,
            Major = query.Major,
            TraceId = string.IsNullOrWhiteSpace(query.TraceId) ? null : query.TraceId,
            AgentRunId = string.IsNullOrWhiteSpace(query.AgentRunId) ? null : query.AgentRunId,
        };

        var frame = await SendRequestAsync(
                NewRequestId("console-invocations"),
                "invocations.list",
                JsonSerializer.SerializeToElement(parameters, NodeIpcJsonContext.Default.InvocationsListParamsWire),
                cancellationToken
            )
            .ConfigureAwait(false);
        var result = RequireResult(frame, "invocations.list");

        var invocations = new List<NodeInvocationSummary>();
        if (result.TryGetProperty("invocations", out var array) && array.ValueKind == JsonValueKind.Array)
        {
            foreach (var item in array.EnumerateArray())
            {
                if (item.ValueKind == JsonValueKind.Object)
                    invocations.Add(ParseInvocationSummary(item));
            }
        }

        return new NodeInvocationsListResult(
            GetBool(result, "available"),
            ReadString(result, "source"),
            ReadString(result, "retention"),
            GetInt(result, "maxRetained") ?? 0,
            invocations,
            GetInt(result, "total") ?? invocations.Count,
            GetInt(result, "limit") ?? query.Limit,
            GetInt(result, "offset") ?? query.Offset,
            GetBool(result, "hasMore")
        );
    }

    // ------------------------------------------------------------------ Console approvals + Agent run (PROTOCOL.md §3.7)

    /// <summary>approvals.list — sanitized approval cards (never action.input plaintext).</summary>
    public async Task<NodeApprovalsListResult> GetApprovalsAsync(
        NodeApprovalsListQuery? query = null,
        CancellationToken cancellationToken = default
    )
    {
        query ??= new NodeApprovalsListQuery();
        var parameters = new ApprovalsListParamsWire
        {
            Limit = query.Limit,
            Offset = query.Offset,
            Status = string.IsNullOrWhiteSpace(query.Status) ? null : query.Status,
            RunId = string.IsNullOrWhiteSpace(query.RunId) ? null : query.RunId,
            Source = string.IsNullOrWhiteSpace(query.Source) ? null : query.Source,
            IncludeResolved = query.IncludeResolved,
        };

        var frame = await SendRequestAsync(
                NewRequestId("console-approvals"),
                "approvals.list",
                JsonSerializer.SerializeToElement(parameters, NodeIpcJsonContext.Default.ApprovalsListParamsWire),
                cancellationToken
            )
            .ConfigureAwait(false);
        var result = RequireResult(frame, "approvals.list");

        var approvals = new List<NodeApprovalView>();
        if (result.TryGetProperty("approvals", out var array) && array.ValueKind == JsonValueKind.Array)
        {
            foreach (var item in array.EnumerateArray())
            {
                if (item.ValueKind == JsonValueKind.Object)
                    approvals.Add(ParseApprovalView(item));
            }
        }

        var retention = new NodeApprovalRetention(0, 0);
        if (result.TryGetProperty("retention", out var retentionProperty) && retentionProperty.ValueKind == JsonValueKind.Object)
        {
            retention = new NodeApprovalRetention(
                GetInt(retentionProperty, "terminal") ?? 0,
                GetInt(retentionProperty, "maxPending") ?? 0
            );
        }

        return new NodeApprovalsListResult(
            approvals,
            GetInt(result, "total") ?? approvals.Count,
            GetInt(result, "pending") ?? 0,
            GetLong(result, "nowUnixMs") ?? 0,
            GetBool(result, "hasMore"),
            retention
        );
    }

    /// <summary>
    /// approvals.resolve — one-shot approve/deny carrying the selected card's digest. Node errors
    /// (approval.not_found / approval.not_pending / approval.expired / approval.already_resolved /
    /// approval.stale / ...) are ErrorFrames surfaced as NodeIpcException.
    /// </summary>
    public async Task<NodeApprovalResolution> ResolveApprovalAsync(
        string approvalId,
        string decision,
        string? reason = null,
        string? expectedCardDigest = null,
        CancellationToken cancellationToken = default
    )
    {
        if (string.IsNullOrWhiteSpace(approvalId))
            throw new ArgumentException("approvalId must be non-empty.", nameof(approvalId));
        if (decision is not ("approve" or "deny"))
            throw new ArgumentException("decision must be approve or deny.", nameof(decision));

        var parameters = new ApprovalResolveParamsWire
        {
            ApprovalId = approvalId,
            Decision = decision,
            Reason = string.IsNullOrWhiteSpace(reason) ? null : reason,
            ExpectedCardDigest = string.IsNullOrWhiteSpace(expectedCardDigest) ? null : expectedCardDigest,
        };

        var frame = await SendRequestAsync(
                NewRequestId("console-approval-resolve"),
                "approvals.resolve",
                JsonSerializer.SerializeToElement(parameters, NodeIpcJsonContext.Default.ApprovalResolveParamsWire),
                cancellationToken
            )
            .ConfigureAwait(false);
        var result = RequireResult(frame, "approvals.resolve");
        return ParseApprovalResolution(result);
    }

    /// <summary>run.start — always kind=agent; no principal/policy/grant overrides are sent.</summary>
    public async Task<NodeAgentRunStartResult> StartAgentRunAsync(
        NodeAgentRunStartRequest request,
        CancellationToken cancellationToken = default
    )
    {
        ArgumentNullException.ThrowIfNull(request);

        var parameters = new AgentRunStartParamsWire
        {
            Goal = request.Goal,
            Script = request.Script,
            GoalId = string.IsNullOrWhiteSpace(request.GoalId) ? null : request.GoalId,
            TraceId = string.IsNullOrWhiteSpace(request.TraceId) ? null : request.TraceId,
        };

        var frame = await SendRequestAsync(
                NewRequestId("console-run-start"),
                "run.start",
                JsonSerializer.SerializeToElement(parameters, NodeIpcJsonContext.Default.AgentRunStartParamsWire),
                cancellationToken
            )
            .ConfigureAwait(false);
        var result = RequireResult(frame, "run.start");

        return new NodeAgentRunStartResult(
            ReadString(result, "runId") ?? string.Empty,
            ReadString(result, "traceId") ?? string.Empty,
            ReadString(result, "status") ?? "unknown"
        );
    }

    public async Task<NodeAgentRunStatus> GetRunStatusAsync(string runId, CancellationToken cancellationToken = default)
    {
        if (string.IsNullOrWhiteSpace(runId))
            throw new ArgumentException("runId must be non-empty.", nameof(runId));

        var parameters = JsonSerializer.SerializeToElement(
            new RunIdParamsWire { RunId = runId },
            NodeIpcJsonContext.Default.RunIdParamsWire);
        var frame = await SendRequestAsync(NewRequestId("console-run-status"), "run.status", parameters, cancellationToken)
            .ConfigureAwait(false);
        var result = RequireResult(frame, "run.status");

        IReadOnlyList<NodeWorkflowStep>? steps = null;
        if (result.TryGetProperty("steps", out var stepsProperty) && stepsProperty.ValueKind == JsonValueKind.Array)
        {
            var parsedSteps = new List<NodeWorkflowStep>();
            foreach (var item in stepsProperty.EnumerateArray())
            {
                if (item.ValueKind != JsonValueKind.Object)
                    continue;
                parsedSteps.Add(new NodeWorkflowStep(
                    ReadString(item, "nodeId") ?? string.Empty,
                    ReadString(item, "status") ?? "unknown",
                    GetLong(item, "durationMs"),
                    ReadString(item, "errorCode"),
                    ReadString(item, "capability"),
                    ReadString(item, "skippedReason")
                ));
            }
            steps = parsedSteps;
        }

        JsonElement? errorDetail = null;
        if (result.TryGetProperty("error", out var errorProperty) && errorProperty.ValueKind == JsonValueKind.Object)
            errorDetail = errorProperty.Clone();
        JsonElement? usage = null;
        if (result.TryGetProperty("usage", out var usageProperty) && usageProperty.ValueKind == JsonValueKind.Object)
            usage = usageProperty.Clone();

        return new NodeAgentRunStatus(
            ReadString(result, "runId") ?? runId,
            ReadString(result, "traceId") ?? string.Empty,
            ReadString(result, "status") ?? "unknown",
            GetLong(result, "startedAtMs") ?? 0,
            GetLong(result, "endedAtMs"),
            GetInt(result, "exitCode"),
            ReadString(result, "error"),
            GetInt(result, "pendingApprovals") ?? 0,
            GetBool(result, "cancelRequested"),
            ReadString(result, "kind"),
            ReadString(result, "workflowId"),
            GetLong(result, "workflowRevision"),
            GetInt(result, "stepCount"),
            steps,
            errorDetail,
            usage
        );
    }

    public async Task<NodeAgentRunCancelResult> CancelAgentRunAsync(string runId, CancellationToken cancellationToken = default)
    {
        if (string.IsNullOrWhiteSpace(runId))
            throw new ArgumentException("runId must be non-empty.", nameof(runId));

        var parameters = JsonSerializer.SerializeToElement(
            new RunIdParamsWire { RunId = runId },
            NodeIpcJsonContext.Default.RunIdParamsWire);
        var frame = await SendRequestAsync(NewRequestId("console-run-cancel"), "run.cancel", parameters, cancellationToken)
            .ConfigureAwait(false);
        var result = RequireResult(frame, "run.cancel");

        return new NodeAgentRunCancelResult(
            ReadString(result, "runId") ?? runId,
            GetBool(result, "cancelled"),
            GetBool(result, "cancelRequested"),
            GetInt(result, "pendingApprovalsCancelled") ?? 0,
            ReadString(result, "status") ?? "unknown",
            ReadString(result, "note") ?? string.Empty,
            ReadString(result, "kind")
        );
    }

    /// <summary>
    /// run.authorize — explicit run-bound narrow authorization for the pending card.
    /// Request params are strictly exactly the three non-empty strings below (no scope overrides).
    /// This does NOT approve the card; call ResolveApprovalAsync approve with the same digest after it.
    /// </summary>
    public async Task<NodeRunAuthorizeResult> AuthorizeRunAsync(
        string runId,
        string approvalId,
        string expectedCardDigest,
        CancellationToken cancellationToken = default
    )
    {
        if (string.IsNullOrWhiteSpace(runId))
            throw new ArgumentException("runId must be non-empty.", nameof(runId));
        if (string.IsNullOrWhiteSpace(approvalId))
            throw new ArgumentException("approvalId must be non-empty.", nameof(approvalId));
        if (string.IsNullOrWhiteSpace(expectedCardDigest))
            throw new ArgumentException("expectedCardDigest must be non-empty.", nameof(expectedCardDigest));

        var parameters = new RunAuthorizeParamsWire
        {
            RunId = runId,
            ApprovalId = approvalId,
            ExpectedCardDigest = expectedCardDigest,
        };

        var frame = await SendRequestAsync(
                NewRequestId("console-run-authorize"),
                "run.authorize",
                JsonSerializer.SerializeToElement(parameters, NodeIpcJsonContext.Default.RunAuthorizeParamsWire),
                cancellationToken
            )
            .ConfigureAwait(false);
        var result = RequireResult(frame, "run.authorize");
        return ParseRunAuthorization(result);
    }

    // ------------------------------------------------------------------ Workflow (PROTOCOL.md §3.7)

    /// <summary>workflow.validate with an inline workflow IR object (also accepts JSON text).</summary>
    public Task<NodeWorkflowValidateResult> ValidateWorkflowAsync(JsonElement definition, CancellationToken cancellationToken = default) =>
        ValidateWorkflowCoreAsync(definition, cancellationToken);

    /// <summary>workflow.validate with workflow definition JSON text (Node accepts object or text).</summary>
    public Task<NodeWorkflowValidateResult> ValidateWorkflowAsync(string definitionJsonText, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(definitionJsonText);
        return ValidateWorkflowCoreAsync(
            JsonSerializer.SerializeToElement(definitionJsonText, NodeIpcJsonContext.Default.String),
            cancellationToken);
    }

    private async Task<NodeWorkflowValidateResult> ValidateWorkflowCoreAsync(JsonElement workflow, CancellationToken cancellationToken)
    {
        var parameters = new WorkflowValidateParamsWire { Workflow = workflow };
        var frame = await SendRequestAsync(
                NewRequestId("console-workflow-validate"),
                "workflow.validate",
                JsonSerializer.SerializeToElement(parameters, NodeIpcJsonContext.Default.WorkflowValidateParamsWire),
                cancellationToken
            )
            .ConfigureAwait(false);
        var result = RequireResult(frame, "workflow.validate");

        var issues = new List<NodeWorkflowIssue>();
        if (result.TryGetProperty("issues", out var issuesProperty) && issuesProperty.ValueKind == JsonValueKind.Array)
        {
            foreach (var item in issuesProperty.EnumerateArray())
            {
                if (item.ValueKind != JsonValueKind.Object)
                    continue;
                issues.Add(new NodeWorkflowIssue(
                    ReadString(item, "code") ?? string.Empty,
                    ReadString(item, "severity") ?? string.Empty,
                    ReadString(item, "message") ?? string.Empty,
                    ReadString(item, "nodeId"),
                    ReadString(item, "edgeId"),
                    ReadString(item, "path")
                ));
            }
        }

        var requirements = new NodeWorkflowRequirements(
            Array.Empty<string>(), Array.Empty<string>(), Array.Empty<string>(), Array.Empty<string>(),
            Array.Empty<string>(), Array.Empty<string>(), Array.Empty<string>());
        if (result.TryGetProperty("requirements", out var requirementsProperty)
            && requirementsProperty.ValueKind == JsonValueKind.Object)
        {
            requirements = new NodeWorkflowRequirements(
                ReadStringArray(requirementsProperty, "capabilities"),
                ReadStringArray(requirementsProperty, "permissions"),
                ReadStringArray(requirementsProperty, "effects"),
                ReadStringArray(requirementsProperty, "resources"),
                ReadStringArray(requirementsProperty, "approvals"),
                ReadStringArray(requirementsProperty, "contractApproval"),
                ReadStringArray(requirementsProperty, "unresolved")
            );
        }

        var availability = new List<NodeWorkflowAvailability>();
        if (result.TryGetProperty("availability", out var availabilityProperty)
            && availabilityProperty.ValueKind == JsonValueKind.Array)
        {
            foreach (var item in availabilityProperty.EnumerateArray())
            {
                if (item.ValueKind != JsonValueKind.Object)
                    continue;
                availability.Add(new NodeWorkflowAvailability(
                    ReadString(item, "capability") ?? string.Empty,
                    GetBool(item, "available"),
                    GetBool(item, "testOnly"),
                    ReadString(item, "reason")
                ));
            }
        }

        NodeWorkflowAuthorizationPlan? authorizationPlan = null;
        if (result.TryGetProperty("authorizationPlan", out var authorizationPlanProperty)
            && authorizationPlanProperty.ValueKind == JsonValueKind.Object)
        {
            var planEntries = new List<NodeWorkflowAuthorizationPlanEntry>();
            if (authorizationPlanProperty.TryGetProperty("entries", out var planEntriesProperty)
                && planEntriesProperty.ValueKind == JsonValueKind.Array)
            {
                foreach (var entry in planEntriesProperty.EnumerateArray())
                {
                    if (entry.ValueKind != JsonValueKind.Object)
                        continue;
                    planEntries.Add(new NodeWorkflowAuthorizationPlanEntry(
                        ReadString(entry, "capability") ?? string.Empty,
                        ReadStringArray(entry, "resources"),
                        GetLong(entry, "maxCalls") ?? 0,
                        GetBool(entry, "requireApproval")
                    ));
                }
            }
            authorizationPlan = new NodeWorkflowAuthorizationPlan(
                ReadString(authorizationPlanProperty, "schema") ?? string.Empty,
                ReadString(authorizationPlanProperty, "planDigest") ?? string.Empty,
                ReadString(authorizationPlanProperty, "workflowId") ?? string.Empty,
                GetLong(authorizationPlanProperty, "workflowRevision") ?? 0,
                planEntries,
                ReadStringArray(authorizationPlanProperty, "gated"),
                GetBool(authorizationPlanProperty, "empty")
            );
        }

        return new NodeWorkflowValidateResult(
            ReadString(result, "workflowId") ?? string.Empty,
            GetLong(result, "workflowRevision") ?? 0,
            GetBool(result, "valid"),
            GetInt(result, "errorCount") ?? 0,
            GetInt(result, "warningCount") ?? 0,
            issues,
            ReadStringArray(result, "order"),
            requirements,
            GetLong(result, "normalizedEdges") ?? 0,
            availability,
            GetBool(result, "runnable"),
            authorizationPlan,
            ReadString(result, "authorizationPlanError")
        );
    }

    /// <summary>
    /// run.start kind=workflow — inline definition (object or JSON text), optional inputs object,
    /// optional runId/traceId/deadline (wire "deadline" absolute Unix ms). No agent goal/script fields.
    /// </summary>
    public async Task<NodeWorkflowRunStartResult> StartWorkflowRunAsync(
        NodeWorkflowRunStartRequest request,
        CancellationToken cancellationToken = default
    )
    {
        ArgumentNullException.ThrowIfNull(request);
        if (request.Workflow.ValueKind is not (JsonValueKind.Object or JsonValueKind.String))
            throw new ArgumentException("Workflow must be a JSON object or JSON text string.", nameof(request));

        if (request.Inputs is { ValueKind: not JsonValueKind.Object })
            throw new ArgumentException("Inputs must be a JSON object keyed by workflow input name.", nameof(request));

        var parameters = new WorkflowRunStartParamsWire
        {
            Workflow = request.Workflow,
            Inputs = request.Inputs,
            RunId = string.IsNullOrWhiteSpace(request.RunId) ? null : request.RunId,
            TraceId = string.IsNullOrWhiteSpace(request.TraceId) ? null : request.TraceId,
            Deadline = request.DeadlineMs,
            AuthorizationPlanDigest = string.IsNullOrWhiteSpace(request.AuthorizationPlanDigest) ? null : request.AuthorizationPlanDigest,
        };

        var frame = await SendRequestAsync(
                NewRequestId("console-workflow-run-start"),
                "run.start",
                JsonSerializer.SerializeToElement(parameters, NodeIpcJsonContext.Default.WorkflowRunStartParamsWire),
                cancellationToken
            )
            .ConfigureAwait(false);
        var result = RequireResult(frame, "run.start");

        return new NodeWorkflowRunStartResult(
            ReadString(result, "runId") ?? string.Empty,
            ReadString(result, "traceId") ?? string.Empty,
            ReadString(result, "status") ?? "unknown",
            ReadString(result, "workflowId"),
            GetLong(result, "workflowRevision"),
            ReadString(result, "authorizationPlanDigest"),
            GetInt(result, "authorizationGrants") ?? 0
        );
    }

    /// <summary>run.trace — sanitized workflow trace page (afterSeq exclusive, limit page size).</summary>
    public async Task<NodeWorkflowTraceResult> GetWorkflowTraceAsync(
        string runId,
        long? afterSeq = null,
        int? limit = null,
        CancellationToken cancellationToken = default
    )
    {
        if (string.IsNullOrWhiteSpace(runId))
            throw new ArgumentException("runId must be non-empty.", nameof(runId));
        if (afterSeq is < 0)
            throw new ArgumentOutOfRangeException(nameof(afterSeq), "afterSeq must be non-negative.");
        if (limit is < 0)
            throw new ArgumentOutOfRangeException(nameof(limit), "limit must be non-negative.");

        var parameters = new WorkflowTraceParamsWire
        {
            RunId = runId,
            AfterSeq = afterSeq,
            Limit = limit,
        };

        var frame = await SendRequestAsync(
                NewRequestId("console-run-trace"),
                "run.trace",
                JsonSerializer.SerializeToElement(parameters, NodeIpcJsonContext.Default.WorkflowTraceParamsWire),
                cancellationToken
            )
            .ConfigureAwait(false);
        var result = RequireResult(frame, "run.trace");

        var events = new List<NodeWorkflowTraceEvent>();
        if (result.TryGetProperty("events", out var eventsProperty) && eventsProperty.ValueKind == JsonValueKind.Array)
        {
            foreach (var item in eventsProperty.EnumerateArray())
            {
                if (item.ValueKind != JsonValueKind.Object)
                    continue;
                events.Add(new NodeWorkflowTraceEvent(
                    GetLong(item, "seq") ?? 0,
                    GetLong(item, "atMs") ?? 0,
                    ReadString(item, "runId"),
                    ReadString(item, "traceId"),
                    ReadString(item, "kind") ?? string.Empty,
                    ReadString(item, "nodeId"),
                    ReadString(item, "capability"),
                    item.TryGetProperty("detail", out var detailProperty) ? detailProperty.Clone() : null,
                    ReadString(item, "detailDigest")
                ));
            }
        }

        JsonElement? redaction = null;
        NodeWorkflowTraceRedaction? redactionInfo = null;
        if (result.TryGetProperty("redaction", out var redactionProperty) && redactionProperty.ValueKind == JsonValueKind.Object)
        {
            redaction = redactionProperty.Clone();
            redactionInfo = new NodeWorkflowTraceRedaction(
                ReadString(redactionProperty, "policy"),
                ReadStringArray(redactionProperty, "fields")
            );
        }

        return new NodeWorkflowTraceResult(
            ReadString(result, "runId") ?? runId,
            ReadString(result, "traceId") ?? string.Empty,
            GetBool(result, "available"),
            ReadString(result, "reason"),
            events,
            GetLong(result, "total") ?? 0,
            GetInt(result, "returned") ?? events.Count,
            GetBool(result, "truncated"),
            redaction,
            GetLong(result, "afterSeq"),
            redactionInfo
        );
    }

    // ------------------------------------------------------------------ transport internals

    private async Task<JsonElement> SendRequestAsync(
        string id,
        string method,
        JsonElement? parameters,
        CancellationToken cancellationToken
    )
    {
        var source = new TaskCompletionSource<JsonElement>(TaskCreationOptions.RunContinuationsAsynchronously);

        lock (_sync)
        {
            if (_state != NodeConnectionState.Connected || _process is null)
                throw new NodeIpcException("transport.closed", "The Node is not connected.");
            if (_pending.ContainsKey(id))
                throw new InvalidOperationException("Request id '" + id + "' is already in flight.");
            _pending[id] = source;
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
                    throw new NodeIpcException("transport.closed", "The Node connection is closed.");

                var frame = new NodeIpcRequestFrameWire
                {
                    Protocol = ProtocolVersion,
                    Id = id,
                    Method = method,
                    Params = parameters,
                };

                var json = JsonSerializer.Serialize(frame, NodeIpcJsonContext.Default.NodeIpcRequestFrameWire);
                if (Encoding.UTF8.GetByteCount(json) > MaxFrameBytes)
                    throw new NodeIpcException("protocol.frame_too_large", "Request frame exceeds 4 MiB.");

                await process.StandardInput.WriteLineAsync(json).ConfigureAwait(false);
                await process.StandardInput.FlushAsync().ConfigureAwait(false);
            }
            finally
            {
                _writeGate.Release();
            }

            return await source.Task.WaitAsync(cancellationToken).ConfigureAwait(false);
        }
        catch (Exception exception) when (exception is IOException or ObjectDisposedException or InvalidOperationException)
        {
            throw new NodeIpcException("transport.closed", "Writing to Node stdin failed: " + exception.Message, innerException: exception);
        }
        finally
        {
            // Always settle the correlation slot: success, failure and cancellation all pass here.
            // DispatchLine removes the entry when it delivers the frame; the reference check keeps
            // this finally safe if the same id was already re-registered by a new request.
            RemovePending(id, source);
        }
    }

    private void RemovePending(string id, TaskCompletionSource<JsonElement> source)
    {
        lock (_sync)
        {
            if (_pending.TryGetValue(id, out var current) && ReferenceEquals(current, source))
                _pending.Remove(id);
        }
    }

    private string NewRequestId(string prefix) =>
        prefix + "-" + Interlocked.Increment(ref _requestSequence).ToString(CultureInfo.InvariantCulture);

    private Process StartNodeProcess()
    {
        var executablePath = _options.ExecutablePath;
        if (string.IsNullOrWhiteSpace(executablePath))
            throw new NodeIpcException("transport.unreachable", "No Node executable path is configured.");
        if (!File.Exists(executablePath))
            throw new NodeIpcException("transport.unreachable", "kitx-node executable not found: " + executablePath);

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

        foreach (var argument in _options.Arguments)
            startInfo.ArgumentList.Add(argument);

        var process = new Process { StartInfo = startInfo };
        try
        {
            if (!process.Start())
                throw new NodeIpcException("transport.unreachable", "Could not start kitx-node.");
        }
        catch (NodeIpcException)
        {
            process.Dispose();
            throw;
        }
        catch (Exception exception)
        {
            process.Dispose();
            throw new NodeIpcException("transport.unreachable", "Could not start kitx-node: " + exception.Message, innerException: exception);
        }

        return process;
    }

    private async Task PumpStdoutAsync(Process process)
    {
        var message = "Node stdout closed.";
        try
        {
            var stream = process.StandardOutput.BaseStream;
            var buffer = new byte[8192];
            var line = new MemoryStream();
            var oversized = false;

            while (true)
            {
                var read = await stream.ReadAsync(buffer.AsMemory(0, buffer.Length)).ConfigureAwait(false);
                if (read == 0)
                    break;

                for (var index = 0; index < read; index++)
                {
                    var value = buffer[index];
                    if (value == (byte)'\n')
                    {
                        if (!oversized)
                        {
                            var length = (int)line.Length;
                            if (length > 0 && line.GetBuffer()[length - 1] == (byte)'\r')
                                length--;

                            if (length > MaxFrameBytes)
                            {
                                oversized = true;
                            }
                            else if (length > 0)
                            {
                                DispatchLine(Encoding.UTF8.GetString(line.GetBuffer(), 0, length));
                            }
                        }

                        line.SetLength(0);
                        if (oversized)
                        {
                            message = "Node stdout frame exceeds " + MaxFrameBytes + " bytes.";
                            RecordUnmatchedError("protocol.frame_too_large", message);
                            try { process.StandardInput.Close(); } catch (Exception) { /* child is aborted below */ }
                            return; // finally -> OnTransportClosed -> Faulted + fail pending
                        }
                    }
                    else if (!oversized)
                    {
                        if (line.Length >= MaxFrameBytes + 1)
                        {
                            oversized = true;
                            line.SetLength(0); // never buffer more than the cap
                        }
                        else
                        {
                            line.WriteByte(value);
                        }
                    }
                }
            }

            // A final frame without a trailing newline: honour it, but still enforce the cap.
            if (!oversized && line.Length > 0)
            {
                var length = (int)line.Length;
                if (length > 0 && line.GetBuffer()[length - 1] == (byte)'\r')
                    length--;
                if (length > MaxFrameBytes)
                {
                    message = "Node stdout frame exceeds " + MaxFrameBytes + " bytes.";
                    RecordUnmatchedError("protocol.frame_too_large", message);
                    return;
                }

                if (length > 0)
                    DispatchLine(Encoding.UTF8.GetString(line.GetBuffer(), 0, length));
            }
            else if (oversized)
            {
                message = "Node stdout frame exceeds " + MaxFrameBytes + " bytes.";
                RecordUnmatchedError("protocol.frame_too_large", message);
                try { process.StandardInput.Close(); } catch (Exception) { /* child is aborted below */ }
            }
        }
        catch (Exception exception) when (exception is IOException or ObjectDisposedException or InvalidOperationException)
        {
            message = "Reading Node stdout failed: " + exception.Message;
        }
        finally
        {
            OnTransportClosed(process, message);
        }
    }

    /// <summary>Wait (bounded) until every pending request has been settled by a frame or a failure.</summary>
    private async Task WaitForPendingResponsesAsync(TimeSpan timeout)
    {
        using var timeoutSource = new CancellationTokenSource(timeout);
        while (true)
        {
            Task[] waiting;
            lock (_sync)
            {
                if (_pending.Count == 0)
                    return;
                waiting = _pending.Values.Select(source => (Task)source.Task).ToArray();
            }

            try
            {
                await Task.WhenAll(waiting).WaitAsync(timeoutSource.Token).ConfigureAwait(false);
            }
            catch (OperationCanceledException)
            {
                return;
            }
            catch (Exception)
            {
                // Faulted requests were already removed; loop to check whether any remain.
            }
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
            // stderr is diagnostics only.
        }
    }

    private void DispatchLine(string line)
    {
        JsonDocument document;
        try
        {
            document = JsonDocument.Parse(line);
        }
        catch (JsonException exception)
        {
            RecordUnmatchedError("protocol.error", "Node wrote a non-JSON stdout line: " + exception.Message);
            return;
        }

        using (document)
        {
            var root = document.RootElement.Clone();
            if (root.ValueKind != JsonValueKind.Object)
            {
                RecordUnmatchedError("protocol.error", "Node frame is not a JSON object.");
                return;
            }

            if (root.TryGetProperty("event", out var eventProperty))
            {
                if (eventProperty.ValueKind == JsonValueKind.String && eventProperty.GetString() == "ready")
                    HandleReady(root);
                // spec/06 §8 events are reserved; M2 produces none. Unknown events are ignored.
                return;
            }

            if (root.TryGetProperty("id", out var idProperty) && idProperty.ValueKind == JsonValueKind.String)
            {
                var id = idProperty.GetString() ?? string.Empty;
                TaskCompletionSource<JsonElement>? pending = null;
                if (id.Length != 0)
                {
                    lock (_sync)
                    {
                        if (_pending.TryGetValue(id, out pending))
                            _pending.Remove(id);
                    }
                }

                if (pending is not null)
                {
                    pending.TrySetResult(root);
                    return;
                }

                RecordUnmatchedErrorFromFrame(root);
                return;
            }

            // ErrorFrame without id: global protocol diagnostic, never fails unrelated pending calls.
            RecordUnmatchedErrorFromFrame(root);
        }
    }

    private void HandleReady(JsonElement root)
    {
        TaskCompletionSource<JsonElement>? ready;
        lock (_sync)
            ready = _ready;

        if (ready is null)
            return;

        var protocol = GetInt(root, "protocol");
        if (protocol != ProtocolVersion)
        {
            ready.TrySetException(new NodeIpcException(
                "protocol.version_unsupported",
                "The ready frame does not speak protocol " + ProtocolVersion + "."
            ));
            return;
        }

        NodePrincipalInfo? principal = null;
        if (root.TryGetProperty("principal", out var principalProperty) && principalProperty.ValueKind == JsonValueKind.Object)
            principal = ParsePrincipal(principalProperty);

        var info = new NodeReadyInfo(
            protocol!.Value,
            ReadString(root, "standardVersion") ?? string.Empty,
            ReadString(root, "nodeVersion") ?? string.Empty,
            ReadString(root, "instanceId") ?? string.Empty,
            GetInt(root, "capabilities") ?? 0,
            principal,
            GetInt(root, "grants"),
            root.TryGetProperty("isolatedTestIdentity", out var isolated) && isolated.ValueKind == JsonValueKind.True
        );

        lock (_sync)
            _readyInfo = info;
        ready.TrySetResult(root);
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

        ready?.TrySetException(new NodeIpcException("transport.closed", message));
        FailAllPending(new NodeIpcException("transport.closed", message));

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

        FailAllPending(new NodeIpcException("transport.closed", "The Node connection has been closed."));

        if (process is null)
            return;

        try
        {
            process.StandardInput.Close();
        }
        catch (Exception)
        {
            // The child may already be gone.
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
                // ignore: tearing down this child anyway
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

    private void FailAllPending(NodeIpcException exception)
    {
        TaskCompletionSource<JsonElement>? ready;
        List<TaskCompletionSource<JsonElement>> pending;

        lock (_sync)
        {
            ready = _ready;
            pending = new List<TaskCompletionSource<JsonElement>>(_pending.Values);
            _pending.Clear();
        }

        ready?.TrySetException(exception);
        foreach (var source in pending)
            source.TrySetException(exception);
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

    private void RecordUnmatchedErrorFromFrame(JsonElement frame)
    {
        if (frame.TryGetProperty("error", out var errorProperty) && errorProperty.ValueKind == JsonValueKind.Object)
        {
            var error = ParseError(errorProperty);
            RecordUnmatchedError(error.Code, error.Message);
        }
    }

    private void RecordUnmatchedError(string code, string message)
    {
        lock (_sync)
            _lastUnmatchedError = code + ": " + message;
    }

    private static JsonElement RequireResult(JsonElement frame, string method)
    {
        if (frame.TryGetProperty("error", out var errorProperty) && errorProperty.ValueKind == JsonValueKind.Object)
        {
            var error = ParseError(errorProperty);
            throw new NodeIpcException(error.Code, error.Message, error);
        }

        if (frame.TryGetProperty("result", out var resultProperty) && resultProperty.ValueKind == JsonValueKind.Object)
            return resultProperty;

        throw new NodeIpcException("protocol.error", "The Node response to " + method + " has no result object.");
    }

    private static NodeCapabilityInfo ParseCapability(JsonElement item)
    {
        var capability = ReadString(item, "capability") ?? string.Empty;
        var major = GetInt(item, "major") ?? 0;
        var id = ReadString(item, "id")
            ?? capability + "@" + major.ToString(CultureInfo.InvariantCulture);

        var permissions = new List<NodePermission>();
        if (item.TryGetProperty("permissions", out var permissionsProperty) && permissionsProperty.ValueKind == JsonValueKind.Array)
        {
            foreach (var permission in permissionsProperty.EnumerateArray())
            {
                if (permission.ValueKind == JsonValueKind.Object)
                    permissions.Add(new NodePermission(ReadString(permission, "scope") ?? string.Empty, ReadString(permission, "resource")));
                else if (permission.ValueKind == JsonValueKind.String)
                    permissions.Add(new NodePermission(permission.GetString() ?? string.Empty, null));
            }
        }

        return new NodeCapabilityInfo(
            id,
            capability,
            major,
            ReadString(item, "summary"),
            ReadString(item, "contractDigest"),
            ReadString(item, "providerId"),
            ReadString(item, "providerVersion"),
            item.TryGetProperty("available", out var available) && available.ValueKind == JsonValueKind.True,
            ReadString(item, "unavailableReason"),
            item.TryGetProperty("testOnly", out var testOnly) && testOnly.ValueKind == JsonValueKind.True,
            item.TryGetProperty("deprecated", out var deprecated) && deprecated.ValueKind == JsonValueKind.True,
            item.TryGetProperty("experimental", out var experimental) && experimental.ValueKind == JsonValueKind.True,
            ReadString(item, "effects"),
            ReadString(item, "approval"),
            permissions
        );
    }

    private static NodePrincipalInfo? ParsePrincipal(JsonElement value)
    {
        var kind = ReadString(value, "kind");
        var id = ReadString(value, "id");
        if (kind is null || id is null)
            return null;

        NodePrincipalInfo? onBehalfOf = null;
        if (value.TryGetProperty("onBehalfOf", out var parent) && parent.ValueKind == JsonValueKind.Object)
            onBehalfOf = ParsePrincipal(parent);

        return new NodePrincipalInfo(kind, id, ReadString(value, "accountId"), ReadString(value, "deviceId"), onBehalfOf);
    }

    private static NodeError ParseError(JsonElement error) =>
        new(
            ReadString(error, "code") ?? "internal",
            ReadString(error, "layer") ?? "protocol",
            error.TryGetProperty("retryable", out var retryable) && retryable.ValueKind == JsonValueKind.True,
            ReadString(error, "message") ?? string.Empty,
            error.TryGetProperty("details", out var details) ? details.Clone() : null
        );

    private static string? ReadString(JsonElement element, string propertyName) =>
        element.TryGetProperty(propertyName, out var property) && property.ValueKind == JsonValueKind.String
            ? property.GetString()
            : null;

    private static int? GetInt(JsonElement element, string propertyName)
    {
        if (!element.TryGetProperty(propertyName, out var property) || property.ValueKind != JsonValueKind.Number)
            return null;
        return property.TryGetInt32(out var value) ? value : null;
    }

    private static long? GetLong(JsonElement element, string propertyName)
    {
        if (!element.TryGetProperty(propertyName, out var property) || property.ValueKind != JsonValueKind.Number)
            return null;
        return property.TryGetInt64(out var value) ? value : null;
    }

    private static bool GetBool(JsonElement element, string propertyName) =>
        element.TryGetProperty(propertyName, out var property) && property.ValueKind == JsonValueKind.True;

    private static IReadOnlyList<string> ReadStringArray(JsonElement element, string propertyName)
    {
        var values = new List<string>();
        if (element.TryGetProperty(propertyName, out var property) && property.ValueKind == JsonValueKind.Array)
        {
            foreach (var item in property.EnumerateArray())
            {
                if (item.ValueKind == JsonValueKind.String)
                    values.Add(item.GetString() ?? string.Empty);
            }
        }
        return values;
    }

    private static NodeGrant ParseGrant(JsonElement item)
    {
        NodePrincipalInfo? issuer = null;
        if (item.TryGetProperty("issuer", out var issuerProperty) && issuerProperty.ValueKind == JsonValueKind.Object)
            issuer = ParsePrincipal(issuerProperty);

        NodePrincipalInfo? subject = null;
        if (item.TryGetProperty("subject", out var subjectProperty) && subjectProperty.ValueKind == JsonValueKind.Object)
            subject = ParsePrincipal(subjectProperty);

        var resources = new List<NodeGrantResource>();
        if (item.TryGetProperty("resources", out var resourcesProperty) && resourcesProperty.ValueKind == JsonValueKind.Array)
        {
            foreach (var resource in resourcesProperty.EnumerateArray())
            {
                if (resource.ValueKind != JsonValueKind.Object)
                    continue;
                resources.Add(new NodeGrantResource(
                    ReadString(resource, "kind") ?? string.Empty,
                    ReadString(resource, "pattern") ?? string.Empty,
                    ReadString(resource, "spec")
                ));
            }
        }

        var constraints = item.TryGetProperty("constraints", out var constraintsProperty) && constraintsProperty.ValueKind == JsonValueKind.Object
            ? ParseGrantConstraints(constraintsProperty)
            : new NodeGrantConstraints(null, null, null, null, 0, false, null);

        var usage = new NodeGrantUsage(0, 0, 0, 0);
        if (item.TryGetProperty("usage", out var usageProperty) && usageProperty.ValueKind == JsonValueKind.Object)
        {
            usage = new NodeGrantUsage(
                GetLong(usageProperty, "callsUsed") ?? 0,
                GetLong(usageProperty, "bytesUsed") ?? 0,
                GetLong(usageProperty, "costUnitsUsed") ?? 0,
                GetLong(usageProperty, "activeCalls") ?? 0
            );
        }

        var remaining = new NodeGrantRemaining(null, null, null, 0);
        if (item.TryGetProperty("remaining", out var remainingProperty) && remainingProperty.ValueKind == JsonValueKind.Object)
        {
            remaining = new NodeGrantRemaining(
                GetLong(remainingProperty, "calls"),
                GetLong(remainingProperty, "bytes"),
                GetLong(remainingProperty, "concurrency"),
                GetLong(remainingProperty, "costUnits") ?? 0
            );
        }

        return new NodeGrant(
            ReadString(item, "grantId") ?? string.Empty,
            issuer,
            subject,
            ReadStringArray(item, "capabilities"),
            resources,
            constraints,
            GetBool(item, "delegable"),
            ReadStringArray(item, "delegationChain"),
            GetLong(item, "revokedAt"),
            usage,
            remaining
        );
    }

    private static NodeGrantConstraints ParseGrantConstraints(JsonElement value)
    {
        NodeGrantTimeWindow? timeWindow = null;
        if (value.TryGetProperty("timeWindow", out var window) && window.ValueKind == JsonValueKind.Object)
        {
            timeWindow = new NodeGrantTimeWindow(
                ReadString(window, "from"),
                ReadString(window, "to"),
                ReadString(window, "timeZone")
            );
        }

        return new NodeGrantConstraints(
            GetLong(value, "expiresAt"),
            GetLong(value, "maxCalls"),
            GetLong(value, "maxConcurrency"),
            GetLong(value, "maxBytes"),
            GetLong(value, "costUnits") ?? 0,
            GetBool(value, "requireApproval"),
            timeWindow
        );
    }

    private static NodeAuditRecord ParseAuditRecord(JsonElement item)
    {
        var principal = new NodeAuditPrincipal(string.Empty, string.Empty, Array.Empty<string>());
        if (item.TryGetProperty("principal", out var principalProperty) && principalProperty.ValueKind == JsonValueKind.Object)
        {
            principal = new NodeAuditPrincipal(
                ReadString(principalProperty, "kind") ?? string.Empty,
                ReadString(principalProperty, "id") ?? string.Empty,
                ReadStringArray(principalProperty, "onBehalfOf")
            );
        }

        return new NodeAuditRecord(
            GetLong(item, "atMs") ?? 0,
            principal,
            ReadString(item, "capability") ?? string.Empty,
            GetInt(item, "major") ?? 0,
            ReadString(item, "grantId"),
            ReadString(item, "capabilityPattern"),
            ReadStringArray(item, "matchedResources"),
            ReadStringArray(item, "requestedResources"),
            ReadString(item, "decision") ?? string.Empty,
            ReadString(item, "errorCode"),
            ReadString(item, "reason"),
            ReadStringArray(item, "missing"),
            ReadString(item, "approvalId"),
            ReadString(item, "inputDigest"),
            ReadString(item, "binding"),
            ReadString(item, "traceId"),
            ReadString(item, "runId"),
            ReadString(item, "nodeId")
        );
    }

    private static NodeInvocationSummary ParseInvocationSummary(JsonElement item) =>
        new(
            ReadString(item, "invocationId") ?? string.Empty,
            ReadString(item, "requestId") ?? string.Empty,
            ReadString(item, "capability") ?? string.Empty,
            GetInt(item, "major") ?? 0,
            ReadString(item, "status") ?? "unknown",
            ReadString(item, "traceId"),
            item.TryGetProperty("principal", out var principal) ? principal.Clone() : null,
            GetLong(item, "startedAtUnixMs") ?? 0,
            item.TryGetProperty("timing", out var timing) && timing.ValueKind == JsonValueKind.Object ? timing.Clone() : null,
            GetBool(item, "replayed"),
            ReadString(item, "parentInvocationId"),
            ReadString(item, "errorCode"),
            ReadString(item, "agentRunId")
        );


    private static NodeApprovalResolution ParseApprovalResolution(JsonElement item) =>
        new(
            ReadString(item, "approvalId") ?? string.Empty,
            ReadString(item, "status") ?? string.Empty,
            ReadString(item, "decision"),
            ReadString(item, "scope") ?? string.Empty,
            GetLong(item, "resolvedAtMs") ?? 0,
            ReadString(item, "resolvedBy") ?? string.Empty,
            ReadString(item, "reason"),
            GetBool(item, "alreadyResolved")
        );

    private static NodeApprovalView ParseApprovalView(JsonElement item)
    {
        NodeApprovalResolution? resolution = null;
        if (item.TryGetProperty("resolution", out var resolutionProperty) && resolutionProperty.ValueKind == JsonValueKind.Object)
            resolution = ParseApprovalResolution(resolutionProperty);

        return new NodeApprovalView(
            ReadString(item, "approvalId") ?? string.Empty,
            ReadString(item, "requestId") ?? string.Empty,
            ReadString(item, "source") ?? string.Empty,
            ReadString(item, "kind") ?? string.Empty,
            ReadString(item, "status") ?? "unknown",
            ReadString(item, "runId") ?? string.Empty,
            ReadString(item, "traceId") ?? string.Empty,
            ReadString(item, "nodeId"),
            ReadString(item, "capability"),
            ReadString(item, "provider"),
            ReadString(item, "summary") ?? string.Empty,
            ReadString(item, "reason") ?? string.Empty,
            ReadStringArray(item, "permissions"),
            ReadString(item, "effects"),
            GetBool(item, "requiresApproval"),
            GetLong(item, "createdAtMs") ?? 0,
            GetLong(item, "expiresAtMs") ?? 0,
            GetLong(item, "resolvedAtMs"),
            resolution,
            ReadString(item, "cardDigest") ?? string.Empty,
            ParseAuthorizationScope(item),
            ParseWorkflowApprovalMaterial(item)
        );
    }

    private static NodeWorkflowApprovalMaterial? ParseWorkflowApprovalMaterial(JsonElement item)
    {
        if (!item.TryGetProperty("workflow", out var workflow) || workflow.ValueKind != JsonValueKind.Object)
            return null;

        var inputs = new List<NodeWorkflowApprovalInput>();
        if (workflow.TryGetProperty("inputs", out var inputsProperty) && inputsProperty.ValueKind == JsonValueKind.Array)
        {
            foreach (var entry in inputsProperty.EnumerateArray())
            {
                if (entry.ValueKind != JsonValueKind.Object)
                    continue;
                inputs.Add(new NodeWorkflowApprovalInput(
                    ReadString(entry, "node") ?? string.Empty,
                    ReadString(entry, "port") ?? string.Empty,
                    ReadString(entry, "type"),
                    ReadString(entry, "source"),
                    GetBool(entry, "resolved"),
                    ReadString(entry, "digest"),
                    ReadString(entry, "description")
                ));
            }
        }

        var resources = new List<NodeWorkflowApprovalResource>();
        if (workflow.TryGetProperty("resources", out var resourcesProperty) && resourcesProperty.ValueKind == JsonValueKind.Array)
        {
            foreach (var entry in resourcesProperty.EnumerateArray())
            {
                if (entry.ValueKind != JsonValueKind.Object)
                    continue;
                resources.Add(new NodeWorkflowApprovalResource(
                    ReadString(entry, "node") ?? string.Empty,
                    ReadString(entry, "port") ?? string.Empty,
                    ReadString(entry, "fileId"),
                    ReadString(entry, "mediaType"),
                    ReadString(entry, "size"),
                    ReadString(entry, "revision"),
                    ReadString(entry, "digest")
                ));
            }
        }

        return new NodeWorkflowApprovalMaterial(
            ReadString(workflow, "approvalId"),
            ReadString(workflow, "runId"),
            ReadString(workflow, "traceId"),
            ReadString(workflow, "nodeId"),
            ReadString(workflow, "prompt"),
            ReadString(workflow, "capability"),
            ReadString(workflow, "materialDigest"),
            ReadStringArray(workflow, "permissions"),
            ReadStringArray(workflow, "effects"),
            ReadStringArray(workflow, "gates"),
            inputs,
            resources
        );
    }

    private static NodeAuthorizationScope? ParseAuthorizationScope(JsonElement item)
    {
        if (!item.TryGetProperty("authorizationScope", out var scopeProperty)
            || scopeProperty.ValueKind != JsonValueKind.Object)
            return null;

        NodePrincipalInfo? subject = null;
        if (scopeProperty.TryGetProperty("subject", out var subjectProperty)
            && subjectProperty.ValueKind == JsonValueKind.Object)
            subject = ParsePrincipal(subjectProperty);

        return new NodeAuthorizationScope(
            GetBool(scopeProperty, "eligible"),
            ReadString(scopeProperty, "reason"),
            subject,
            ReadStringArray(scopeProperty, "capabilities"),
            ParseGrantResources(scopeProperty),
            GetLong(scopeProperty, "maxCalls") ?? 0,
            GetLong(scopeProperty, "expiresAtMs") ?? 0
        );
    }

    private static IReadOnlyList<NodeGrantResource> ParseGrantResources(JsonElement container)
    {
        var resources = new List<NodeGrantResource>();
        if (!container.TryGetProperty("resources", out var resourcesProperty)
            || resourcesProperty.ValueKind != JsonValueKind.Array)
            return resources;

        foreach (var resource in resourcesProperty.EnumerateArray())
        {
            if (resource.ValueKind != JsonValueKind.Object)
                continue;
            resources.Add(new NodeGrantResource(
                ReadString(resource, "kind") ?? string.Empty,
                ReadString(resource, "pattern") ?? string.Empty,
                ReadString(resource, "spec")
            ));
        }
        return resources;
    }

    private static NodeRunAuthorizeResult ParseRunAuthorization(JsonElement item)
    {
        NodePrincipalInfo? issuer = null;
        if (item.TryGetProperty("issuer", out var issuerProperty) && issuerProperty.ValueKind == JsonValueKind.Object)
            issuer = ParsePrincipal(issuerProperty);

        NodePrincipalInfo? subject = null;
        if (item.TryGetProperty("subject", out var subjectProperty) && subjectProperty.ValueKind == JsonValueKind.Object)
            subject = ParsePrincipal(subjectProperty);

        var constraints = new NodeRunAuthorizeConstraints(0, 0, false);
        if (item.TryGetProperty("constraints", out var constraintsProperty)
            && constraintsProperty.ValueKind == JsonValueKind.Object)
        {
            constraints = new NodeRunAuthorizeConstraints(
                GetLong(constraintsProperty, "maxCalls") ?? 0,
                GetLong(constraintsProperty, "expiresAtMs") ?? 0,
                GetBool(constraintsProperty, "requireApproval")
            );
        }

        return new NodeRunAuthorizeResult(
            ReadString(item, "runId") ?? string.Empty,
            ReadString(item, "approvalId") ?? string.Empty,
            ReadString(item, "grantId") ?? string.Empty,
            GetBool(item, "reused"),
            issuer,
            subject,
            ReadStringArray(item, "capabilities"),
            ParseGrantResources(item),
            constraints
        );
    }
}
