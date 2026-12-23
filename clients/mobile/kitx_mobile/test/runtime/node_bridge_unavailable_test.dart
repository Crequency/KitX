import 'package:flutter_test/flutter_test.dart';
import 'package:kitx_mobile/runtime/node_bridge.dart';
import 'package:kitx_mobile/runtime/unavailable_node_bridge.dart';

void main() {
  group('UnavailableNodeBridge', () {
    late UnavailableNodeBridge bridge;

    setUp(() {
      bridge = UnavailableNodeBridge();
    });

    tearDown(() async {
      await bridge.close();
    });

    test('reports stopped before start and failed after a rejected start', () async {
      final observed = <NodeBridgeState>[];
      final subscription = bridge.states.listen(observed.add);

      expect(bridge.state, NodeBridgeState.stopped);
      await expectLater(
        bridge.start(),
        throwsA(isA<NodeBridgeException>().having((NodeBridgeException error) => error.code, 'code', NodeBridgeFailure.nodeUnavailable)),
      );
      expect(bridge.state, NodeBridgeState.failed);
      expect(observed, [NodeBridgeState.starting, NodeBridgeState.failed]);

      await subscription.cancel();
    });

    test('invoke reports a bridge failure, never a fabricated result or contract code', () async {
      const request = NodeInvocationRequest(capability: 'kitx.example.greet', majorVersion: 1, params: {'name': 'Dynesshely'});

      await expectLater(
        bridge.invoke(request),
        throwsA(
          isA<NodeBridgeException>()
              .having((NodeBridgeException error) => error.code, 'code', NodeBridgeFailure.nodeUnavailable)
              .having((NodeBridgeException error) => error.message, 'message', contains('not linked')),
        ),
      );
    });

    test('close is idempotent, closes the state stream and rejects reuse', () async {
      try {
        await bridge.start();
      } on NodeBridgeException {
        // Expected: this build has no native runtime.
      }
      await bridge.close();
      await bridge.close();

      expect(bridge.state, NodeBridgeState.closed);
      await expectLater(
        bridge.start(),
        throwsA(isA<NodeBridgeException>().having((NodeBridgeException error) => error.code, 'code', NodeBridgeFailure.closed)),
      );
      await expectLater(
        bridge.invoke(const NodeInvocationRequest(capability: 'kitx.example.greet', majorVersion: 1, params: {})),
        throwsA(isA<NodeBridgeException>().having((NodeBridgeException error) => error.code, 'code', NodeBridgeFailure.closed)),
      );
      await bridge.cancel('unknown-id');
      await bridge.suspend();
      await bridge.resume();
    });
  });

  group('M0 contract error model', () {
    test('matches the seven wire strings shared with hello-kitx', () {
      expect(NodeContractError.knownWireCodes, {
        'invalid_argument',
        'capability_unavailable',
        'version_not_supported',
        'execution_failed',
        'cancelled',
        'timed_out',
        'internal',
      });
    });

    test('caller wait timeout reuses timed_out but is marked as caller-origin', () {
      final error = NodeContractError.callerWaitTimeout(const Duration(seconds: 2));

      expect(error.code, 'timed_out');
      expect(error.origin, NodeContractErrorOrigin.callerWaitTimeout);
      expect(error.isKnownWireCode, isTrue);
      expect(error.message, contains('no Node result'));
    });

    test('bridge diagnostics keep the ABI namespace separate from wire codes', () {
      const error = NodeBridgeException(NodeBridgeFailure.notReady, 'runtime is not ready', runtimeCode: 'lifecycle.not_ready');

      expect(error.runtimeCode, 'lifecycle.not_ready');
      expect(NodeContractError.knownWireCodes.contains(error.runtimeCode), isFalse);
    });
  });
}
