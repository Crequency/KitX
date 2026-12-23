/// Transport-neutral boundary between the Flutter UI and the local KitX Node.
///
/// This interface is transport-neutral and is kept unchanged in M3. The M3
/// dart:ffi adapter lives beside it in `runtime/ffi/` and `runtime/node_ffi.dart`;
/// it maps the C ABI v1 onto these types (see `runtime/README.md`).
///
/// Two error families are kept separate on purpose:
/// - [NodeContractError] carries the exact Node `error.code` string. The seven
///   M0 experimental wire codes remain in [NodeContractError.knownWireCodes];
///   from M3 the FFI adapter also forwards M1/M2 codes verbatim (for example
///   `contract_mismatch`, `budget_exceeded`, `permission.denied`).
/// - [NodeBridgeException] reports lifecycle/transport failures raised by the
///   bridge itself. These are not contract wire codes and must stay separate
///   in UI and logs.
library;

/// Lifecycle state reported by a [NodeBridge].
enum NodeBridgeState {
  /// No runtime is attached yet.
  stopped,

  /// The runtime is starting and cannot accept invocations yet.
  starting,

  /// The runtime is ready to accept invocations.
  ready,

  /// The host moved the app to the background, so invocations are rejected.
  suspended,

  /// Starting failed, or the runtime reported an unrecoverable failure.
  failed,

  /// The bridge was closed; it cannot be reused.
  closed,
}

/// Lifecycle or transport failure produced by the bridge itself.
///
/// These values are **not** the seven wire error codes. Never send them to the
/// UI or logs as if a Node/provider had returned them.
enum NodeBridgeFailure {
  /// No native runtime implementation is linked into this build.
  nodeUnavailable,

  /// The loaded native runtime reports an incompatible ABI version.
  unsupportedAbi,

  /// The bridge is not in [NodeBridgeState.ready].
  notReady,

  /// The request could not be encoded for the bridge (for example a
  /// non-JSON value or an empty capability). Argument validation performed by
  /// the Node/provider is reported as the contract code `invalid_argument`.
  invalidRequest,

  /// A caller-supplied invocation id is already in flight.
  duplicateInvocationId,

  /// The runtime answered with bytes that are not a readable bridge envelope.
  protocolViolation,

  /// The runtime reported an internal failure (`ffi.internal`), not a contract error.
  runtimeInternal,

  /// The native runtime went away after the request was accepted.
  transportFailure,

  /// The bridge was closed before the invocation completed.
  closed,
}

/// Error thrown when a [NodeBridge] cannot accept or complete a request.
///
/// This is a bridge/lifecycle failure, not one of the seven contract codes.
class NodeBridgeException implements Exception {
  /// Creates an error with a bridge-level [code] and a human-readable [message].
  const NodeBridgeException(this.code, this.message, {this.invocationId, this.runtimeCode, this.details});

  /// Bridge-level failure category.
  final NodeBridgeFailure code;

  /// Human-readable explanation. Not intended for programmatic branching.
  final String message;

  /// Correlation id of the affected invocation, when one exists.
  final String? invocationId;

  /// Optional ABI/bridge diagnostic such as `lifecycle.not_ready` or
  /// `protocol.duplicate_request_id`.
  ///
  /// This is never one of the seven contract wire codes; the adapter must not
  /// copy it into [NodeContractError]. It is diagnostic context only.
  final String? runtimeCode;

  /// Optional structured context from the adapter.
  final Map<String, Object?>? details;

  @override
  String toString() {
    final suffix = invocationId == null ? '' : '[$invocationId]';
    return 'NodeBridgeException(${code.name})$suffix: $message';
  }
}

/// Where a [NodeContractError] came from.
enum NodeContractErrorOrigin {
  /// Returned by the Node/provider error envelope.
  node,

  /// The caller's own wait window elapsed before a Node result arrived.
  /// This is not a Node response and must not be described as a Node timeout.
  callerWaitTimeout,
}

/// Contract error keyed by its exact wire string, e.g. `invalid_argument`.
///
/// [knownWireCodes] is the M0 seven-code subset (kept identical to
/// `examples/hello-kitx/contract/manifests/error-codes.json`). Since M3 the
/// FFI adapter forwards Node `error.code` verbatim, so [code] may also be one
/// of the other M1 contract-layer codes (e.g. `contract_mismatch`,
/// `budget_exceeded`, `idempotency_conflict`, `outcome_unknown`) or a layered
/// code such as `permission.denied`. Do not reject a non-M0 code and do not
/// rewrite its case. Only the wire string travels across the boundary.
class NodeContractError {
  /// Creates an error for [code] with a human-readable [message].
  const NodeContractError({required this.code, required this.message, this.origin = NodeContractErrorOrigin.node});

  /// The seven M0 wire error strings shared with the CLI and desktop clients.
  static const Set<String> knownWireCodes = <String>{
    'invalid_argument',
    'capability_unavailable',
    'version_not_supported',
    'execution_failed',
    'cancelled',
    'timed_out',
    'internal',
  };

  /// Exact wire string, for example `invalid_argument` or `timed_out`.
  ///
  /// Do not rewrite its case or replace it with variants such as `TIMEOUT`.
  final String code;

  /// Human-readable message from the Node envelope, or the caller-timeout note.
  final String message;

  /// Whether the Node/provider returned this error or the caller's wait expired.
  final NodeContractErrorOrigin origin;

  /// Whether [code] is one of the seven M0 wire error strings.
  bool get isKnownWireCode => knownWireCodes.contains(code);

  /// Builds the caller-side wait timeout record.
  ///
  /// `timed_out` is a reserved wire code with no producer in M0. This helper
  /// reuses the string only for the caller's own wait expiry, and sets
  /// [origin] to [NodeContractErrorOrigin.callerWaitTimeout] so the UI and
  /// logs cannot confuse it with a Node result.
  factory NodeContractError.callerWaitTimeout(Duration? timeout) {
    final window = timeout == null ? 'the caller wait window' : '${timeout.inMilliseconds} ms';
    return NodeContractError(
      code: 'timed_out',
      message: 'caller stopped waiting after $window; no Node result was received',
      origin: NodeContractErrorOrigin.callerWaitTimeout,
    );
  }

  @override
  String toString() => 'NodeContractError($code, ${origin.name}): $message';
}

/// A request to invoke one capability through the local KitX Node.
class NodeInvocationRequest {
  /// Creates a request.
  ///
  /// [capability] is the logical id without a version suffix, for example
  /// `kitx.example.greet`; [majorVersion] is the contract major, for example
  /// `1`. [params] is an experimental JSON-encodable map for M0 only; M1
  /// replaces it with generated contract bindings.
  const NodeInvocationRequest({required this.capability, required this.majorVersion, required this.params, this.invocationId});

  /// Capability id without a version suffix, for example `kitx.example.greet`.
  final String capability;

  /// Contract major version, for example `1`; requesting `2` is a contract
  /// error with wire code `version_not_supported`.
  final int majorVersion;

  /// JSON-encodable request payload. For the M0 hello-kitx contract this is
  /// `{'name': '...'}`. Do not put binary or non-JSON data here.
  final Map<String, Object?> params;

  /// Optional caller-chosen correlation id; the bridge assigns one when null.
  final String? invocationId;
}

/// Outcome of one invocation as seen by the caller.
enum NodeInvocationStatus {
  /// The Node/provider returned a successful result.
  succeeded,

  /// The Node/provider returned one of the seven contract wire errors;
  /// inspect [NodeInvocationResult.contractError].
  failed,

  /// The caller's own wait window elapsed before any Node result arrived.
  /// This does not imply that the Node stopped; see [NodeBridge.cancel].
  callerTimedOut,
}

/// Result of one invocation as observed by the caller.
class NodeInvocationResult {
  /// Creates a result for [invocationId].
  const NodeInvocationResult({required this.invocationId, required this.status, this.output, this.contractError});

  /// Correlation id assigned by [NodeBridge] when the request omitted one.
  final String invocationId;

  /// Outcome observed by the caller.
  final NodeInvocationStatus status;

  /// Decoded provider output for [NodeInvocationStatus.succeeded].
  ///
  /// For the M0 hello-kitx contract this is `{'message': 'Hello, ...!'}` and
  /// the value must be copied from the Node response. It is null for failures.
  final Map<String, Object?>? output;

  /// Contract error for [NodeInvocationStatus.failed] (origin `node`) and
  /// [NodeInvocationStatus.callerTimedOut] (origin `callerWaitTimeout`).
  final NodeContractError? contractError;
}

/// Contract between the mobile UI and a local KitX Node implementation.
///
/// Implementations must:
/// - accept invocations only while [state] is [NodeBridgeState.ready];
/// - return Node/provider errors as a result with status
///   [NodeInvocationStatus.failed] and the exact wire [NodeContractError.code];
/// - throw [NodeBridgeException] only for bridge/lifecycle failures, never for
///   a contract wire code;
/// - keep [cancel] idempotent, and never let a late completion settle a call
///   that already returned [NodeInvocationStatus.callerTimedOut];
/// - report the caller's own wait expiry as [NodeInvocationStatus.callerTimedOut]
///   with a `timed_out` error whose origin is `callerWaitTimeout`; the M0 Node
///   never produces `timed_out` itself;
/// - copy provider output (especially `message`) from the response and never
///   synthesize it locally; a missing required output field is reported as the
///   contract code `internal` rather than filled with local text;
/// - complete every pending invocation with [NodeBridgeException] code
///   [NodeBridgeFailure.closed] when [close] runs.
///
/// Adapter mapping for the FFI v1 contract (M3 adapter in `runtime/ffi/`):
/// - the ABI's M3 additive `kitx_node_release_completion` is called after the
///   copied payload is handed off; completion payload stays readable until then;
/// - completion `ok=1` becomes [NodeInvocationStatus.succeeded] and `output`
///   holds the copied capability response object (for example `{'message': ...}`);
/// - completion `ok=0` becomes [NodeInvocationStatus.failed] and
///   [NodeContractError.code] is the copied wire string from the payload;
/// - `error_out` (lifecycle/protocol/ffi errors) becomes [NodeBridgeException]
///   with [NodeBridgeException.runtimeCode] preserved for diagnostics;
/// - `cancel` return `0` (in flight) and `1` (unknown/completed) both complete
///   normally; `-1` is a bridge failure;
/// - `suspend`/`resume` return `3` on the M0 ABI; the adapter may only change
///   local bridge state and must not claim the Node itself suspended;
/// - shutdown/destroy suppress callbacks; pending futures settle with
///   [NodeBridgeFailure.closed], never with a fabricated contract error.
abstract interface class NodeBridge {
  /// Current lifecycle state, readable synchronously by the UI.
  NodeBridgeState get state;

  /// Lifecycle transitions. This is a broadcast stream without replay, so
  /// listeners read [state] first and then subscribe before calling [start].
  Stream<NodeBridgeState> get states;

  /// Starts the local Node. Throws [NodeBridgeException] on failure.
  Future<void> start();

  /// Submits one invocation and waits for its result or the optional [timeout].
  ///
  /// A returned [NodeInvocationStatus.callerTimedOut] means only that the
  /// caller stopped waiting; the runtime may still be executing. Call [cancel]
  /// to request cancellation and ignore any late completion.
  Future<NodeInvocationResult> invoke(NodeInvocationRequest request, {Duration? timeout});

  /// Requests cancellation of [invocationId]. Idempotent; cancellation is not
  /// a guarantee until the Node reports the wire code `cancelled`.
  ///
  /// The adapter maps ABI return `0` (in flight) and `1` (unknown/already
  /// completed) to a completed future; `-1` becomes a transport failure.
  Future<void> cancel(String invocationId);

  /// Tells the runtime that the app can no longer keep executing.
  ///
  /// The M0 ABI reports suspend as unsupported. Until M2, an adapter may only
  /// change local bridge state and must not claim the Node itself suspended.
  Future<void> suspend();

  /// Tells the runtime that the app returned to the foreground.
  ///
  /// The M0 ABI reports resume as unsupported; see [suspend].
  Future<void> resume();

  /// Stops accepting invocations, releases the native runtime and is idempotent.
  Future<void> close();
}
