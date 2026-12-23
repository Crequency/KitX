import 'dart:async';

import 'package:kitx_mobile/runtime/node_bridge.dart';

/// Default [NodeBridge] for builds that do not link a native KitX Node yet.
///
/// It is a bridge/lifecycle failure, not a contract wire error: every operation
/// throws [NodeBridgeException] with [NodeBridgeFailure.nodeUnavailable] instead
/// of fabricating a result or a contract code. It is intentionally not
/// referenced from `main.dart`: the M0 app keeps its current behaviour until a
/// real transport is selected and verified.
class UnavailableNodeBridge implements NodeBridge {
  /// Creates the stub. [reason] is included in the structured error.
  UnavailableNodeBridge({this.reason = 'The KitX Node native runtime is not linked into this build.'});

  /// Human-readable explanation included in thrown errors.
  final String reason;

  final StreamController<NodeBridgeState> _states = StreamController<NodeBridgeState>.broadcast(sync: true);

  NodeBridgeState _state = NodeBridgeState.stopped;

  @override
  NodeBridgeState get state => _state;

  @override
  Stream<NodeBridgeState> get states => _states.stream;

  void _setState(NodeBridgeState next) {
    if (_state == next) return;
    _state = next;
    if (!_states.isClosed) _states.add(next);
  }

  @override
  Future<void> start() async {
    if (_state == NodeBridgeState.closed) {
      throw const NodeBridgeException(NodeBridgeFailure.closed, 'The bridge is closed.');
    }
    _setState(NodeBridgeState.starting);
    _setState(NodeBridgeState.failed);
    throw NodeBridgeException(NodeBridgeFailure.nodeUnavailable, reason);
  }

  @override
  Future<NodeInvocationResult> invoke(NodeInvocationRequest request, {Duration? timeout}) async {
    if (_state == NodeBridgeState.closed) {
      throw NodeBridgeException(NodeBridgeFailure.closed, 'The bridge is closed.', invocationId: request.invocationId);
    }
    throw NodeBridgeException(NodeBridgeFailure.nodeUnavailable, reason, invocationId: request.invocationId);
  }

  @override
  Future<void> cancel(String invocationId) async {}

  @override
  Future<void> suspend() async {}

  @override
  Future<void> resume() async {}

  @override
  Future<void> close() async {
    if (_state == NodeBridgeState.closed) return;
    _setState(NodeBridgeState.closed);
    await _states.close();
  }
}
