/// M3 [NodeBridge] 实现：通过 C ABI v1（`dart:ffi`）驱动进程内的 KitX Node。
///
/// - 原生侧运行 `runtime/ffi` 的 cdylib/staticlib（M3 落盘，尚未 Android/iOS 构建/实测）。
/// - 完成回调用 `NativeCallable.listener`（可来自任意 Rust 线程）；回调体先复制 payload，
///   再调用 `kitx_node_release_completion`（ABI v1 的 M3 additive 导出），然后投递结果。
/// - 这里只做 ABI 适配：不伪造 wire code、不用本地文案补 response 字段；
///   `error_out`（lifecycle./protocol./ffi.）只变成 [NodeBridgeException]，永不进入 [NodeContractError]。
library;

import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:typed_data';

import 'package:kitx_mobile/runtime/ffi/kitx_node_abi.dart';
import 'package:kitx_mobile/runtime/node_bridge.dart';

/// 一个 in-flight 调用的 Dart 侧状态。
class _PendingInvocation {
  _PendingInvocation({required this.invocationId, required this.timeout, required this.completer});

  final String invocationId;
  final Duration? timeout;
  final Completer<NodeInvocationResult> completer;
  Timer? timer;
}

/// 通过 [KitxNodeAbi] 驱动内嵌 Node 的 [NodeBridge]。
class NativeNodeBridge implements NodeBridge {
  /// 构造时只建立回调通道；native create/start 在 [start] 里做。
  NativeNodeBridge({
    required this.abi,
    Map<String, Object?> config = const <String, Object?>{},
    this.shutdownTimeout = const Duration(milliseconds: 500),
  }) : _config = Map<String, Object?>.unmodifiable(config) {
    _completeCallable = NativeCallable<KitxCompleteCallbackNative>.listener(_onComplete);
  }

  /// Low-level typed C ABI v1 binding used by this bridge.
  final KitxNodeAbi abi;

  final Map<String, Object?> _config;

  /// Maximum time passed to `kitx_node_shutdown` while [close] runs (default 500 ms).
  final Duration shutdownTimeout;
  final StreamController<NodeBridgeState> _states = StreamController<NodeBridgeState>.broadcast(sync: true);
  late final NativeCallable<KitxCompleteCallbackNative> _completeCallable;

  NodeBridgeState _state = NodeBridgeState.stopped;
  Pointer<KitxNodeHandle>? _handle;
  bool _closing = false;
  bool _networkRunning = false;
  int _nextRequestId = 1;
  int _generatedInvocationSequence = 0;
  final Map<int, _PendingInvocation> _pendingByRequestId = <int, _PendingInvocation>{};
  final Map<String, int> _requestIdByInvocationId = <String, int>{};

  @override
  NodeBridgeState get state => _state;

  /// 网络 listener 是否由本桥报告为运行中（状态以 native `network_status` 为准）。
  bool get networkRunning => _networkRunning;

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
    if (_state == NodeBridgeState.ready) return;
    if (_state != NodeBridgeState.stopped) {
      throw NodeBridgeException(NodeBridgeFailure.notReady, 'The bridge cannot start from state ${_state.name}.');
    }
    _setState(NodeBridgeState.starting);
    final allocator = KitxFfiAllocator.instance;
    Pointer<Uint8> configPointer = nullptr.cast<Uint8>();
    Pointer<KitxSlice> errorOut = nullptr.cast<KitxSlice>();
    Pointer<Pointer<KitxNodeHandle>> handleSlot = nullptr.cast<Pointer<KitxNodeHandle>>();
    Pointer<KitxNodeHandle>? created;
    try {
      final version = abi.abiVersion();
      if (version != kitxNodeAbiVersion) {
        throw NodeBridgeException(
          NodeBridgeFailure.unsupportedAbi,
          'KitX Node ABI version $version is not supported (expected $kitxNodeAbiVersion).',
          runtimeCode: 'protocol.unsupportedabi',
        );
      }
      final encoded = Uint8List.fromList(utf8.encode(jsonEncode(_config)));
      configPointer = allocator.allocateBytes(encoded);
      errorOut = allocator.allocateSlice();
      handleSlot = allocator.allocateHandleSlot();
      final createCode = abi.create(configPointer, encoded.length, handleSlot, errorOut);
      if (createCode != 0) {
        throw _bridgeExceptionFromErrorOut(errorOut);
      }
      final handle = handleSlot.value;
      if (handle.address == 0) {
        throw const NodeBridgeException(NodeBridgeFailure.runtimeInternal, 'kitx_node_create returned 0 without a handle.');
      }
      created = handle;
      final startCode = abi.start(handle, errorOut);
      if (startCode != 0) {
        throw _bridgeExceptionFromErrorOut(errorOut);
      }
      _handle = handle;
      _networkRunning = false;
      created = null;
      _setState(NodeBridgeState.ready);
    } on NodeBridgeException {
      if (created != null) {
        abi.destroy(created);
      }
      _setState(NodeBridgeState.failed);
      rethrow;
    } catch (error) {
      if (created != null) {
        abi.destroy(created);
      }
      _setState(NodeBridgeState.failed);
      throw NodeBridgeException(NodeBridgeFailure.runtimeInternal, 'Failed to start the native KitX Node: $error');
    } finally {
      if (configPointer.address != 0) allocator.release(configPointer);
      if (errorOut.address != 0) allocator.release(errorOut);
      if (handleSlot.address != 0) allocator.release(handleSlot);
    }
  }

  int _allocateRequestId() {
    while (true) {
      final id = _nextRequestId;
      _nextRequestId = id >= 0x7fffffffffffffff ? 1 : id + 1;
      if (id == 0) continue;
      if (!_pendingByRequestId.containsKey(id)) return id;
    }
  }

  String _generateInvocationId() {
    while (true) {
      _generatedInvocationSequence += 1;
      final candidate = 'ffi-$_generatedInvocationSequence';
      if (!_requestIdByInvocationId.containsKey(candidate)) return candidate;
    }
  }

  @override
  Future<NodeInvocationResult> invoke(NodeInvocationRequest request, {Duration? timeout}) async {
    if (_state == NodeBridgeState.closed) {
      throw NodeBridgeException(NodeBridgeFailure.closed, 'The bridge is closed.', invocationId: request.invocationId);
    }
    if (_state != NodeBridgeState.ready) {
      throw NodeBridgeException(
        NodeBridgeFailure.notReady,
        'The bridge is not ready (state: ${_state.name}).',
        invocationId: request.invocationId,
        runtimeCode: _state == NodeBridgeState.suspended ? 'lifecycle.suspended' : null,
      );
    }
    final handle = _handle;
    if (handle == null) {
      throw NodeBridgeException(NodeBridgeFailure.notReady, 'The bridge has no native node handle.', invocationId: request.invocationId);
    }
    if (request.capability.isEmpty || request.capability.contains('@') || request.majorVersion < 1) {
      throw NodeBridgeException(
        NodeBridgeFailure.invalidRequest,
        'capability must be a non-empty bare id (without @major) and majorVersion must be >= 1.',
        invocationId: request.invocationId,
      );
    }
    final String requestJson;
    try {
      requestJson = jsonEncode(<String, Object?>{
        'capability': request.capability,
        'major': request.majorVersion,
        'params': request.params,
      });
    } catch (error) {
      throw NodeBridgeException(
        NodeBridgeFailure.invalidRequest,
        'The invocation request is not JSON encodable: $error',
        invocationId: request.invocationId,
      );
    }
    final String invocationId;
    if (request.invocationId != null) {
      if (request.invocationId!.isEmpty) {
        throw const NodeBridgeException(NodeBridgeFailure.invalidRequest, 'invocationId must not be empty when supplied.');
      }
      if (_requestIdByInvocationId.containsKey(request.invocationId)) {
        throw NodeBridgeException(
          NodeBridgeFailure.duplicateInvocationId,
          'Invocation id is already in flight.',
          invocationId: request.invocationId,
        );
      }
      invocationId = request.invocationId!;
    } else {
      invocationId = _generateInvocationId();
    }

    final requestId = _allocateRequestId();
    final pending = _PendingInvocation(invocationId: invocationId, timeout: timeout, completer: Completer<NodeInvocationResult>());
    _pendingByRequestId[requestId] = pending;
    _requestIdByInvocationId[invocationId] = requestId;

    final allocator = KitxFfiAllocator.instance;
    Pointer<Uint8> requestPointer = nullptr.cast<Uint8>();
    Pointer<KitxSlice> errorOut = nullptr.cast<KitxSlice>();
    try {
      final encoded = Uint8List.fromList(utf8.encode(requestJson));
      requestPointer = allocator.allocateBytes(encoded);
      errorOut = allocator.allocateSlice();
      final submitCode = abi.submit(
        handle,
        requestId,
        requestPointer,
        encoded.length,
        _completeCallable.nativeFunction,
        nullptr.cast<NativeFunction<KitxEventCallbackNative>>(),
        nullptr,
        errorOut,
      );
      if (submitCode != 0) {
        throw _bridgeExceptionFromErrorOut(errorOut, invocationId: invocationId);
      }
    } catch (error) {
      _pendingByRequestId.remove(requestId);
      if (_requestIdByInvocationId[invocationId] == requestId) {
        _requestIdByInvocationId.remove(invocationId);
      }
      if (error is NodeBridgeException) rethrow;
      throw NodeBridgeException(
        NodeBridgeFailure.runtimeInternal,
        'Failed to submit the native invocation: $error',
        invocationId: invocationId,
      );
    } finally {
      if (requestPointer.address != 0) allocator.release(requestPointer);
      if (errorOut.address != 0) allocator.release(errorOut);
    }

    if (timeout != null) {
      pending.timer = Timer(timeout, () => _onCallerTimeout(requestId));
    }
    return pending.completer.future;
  }

  void _onCallerTimeout(int requestId) {
    final pending = _pendingByRequestId[requestId];
    if (pending == null || pending.completer.isCompleted) return;
    pending.completer.complete(
      NodeInvocationResult(
        invocationId: pending.invocationId,
        status: NodeInvocationStatus.callerTimedOut,
        contractError: NodeContractError.callerWaitTimeout(pending.timeout),
      ),
    );
  }

  void _onComplete(int requestId, int ok, Pointer<Uint8> payload, int payloadLength, Pointer<Void> userData) {
    if (_closing || _state == NodeBridgeState.closed) {
      // 关闭已开始：native payload 可能随后被 destroy 释放，绝对不能读；也不调用原生 API。
      return;
    }
    final handle = _handle;
    Uint8List bytes;
    try {
      bytes = copyPayloadBytes(payload, payloadLength);
    } catch (error) {
      if (handle != null) abi.releaseCompletion(handle, requestId);
      final pending = _pendingByRequestId.remove(requestId);
      if (pending != null) {
        if (_requestIdByInvocationId[pending.invocationId] == requestId) {
          _requestIdByInvocationId.remove(pending.invocationId);
        }
        pending.timer?.cancel();
        if (!pending.completer.isCompleted) {
          pending.completer.completeError(
            NodeBridgeException(
              NodeBridgeFailure.protocolViolation,
              'The native completion payload could not be copied: $error',
              invocationId: pending.invocationId,
            ),
          );
        }
      }
      return;
    }
    // payload 已复制；异步 listener 复制完后必须释放 C ABI 的 retained 载荷。
    if (handle != null) abi.releaseCompletion(handle, requestId);
    final pending = _pendingByRequestId.remove(requestId);
    if (pending == null) return;
    if (_requestIdByInvocationId[pending.invocationId] == requestId) {
      _requestIdByInvocationId.remove(pending.invocationId);
    }
    pending.timer?.cancel();
    if (pending.completer.isCompleted) return;
    try {
      final result = _decodeCompletion(pending.invocationId, ok, bytes);
      pending.completer.complete(result);
    } on FormatException catch (error) {
      pending.completer.completeError(
        NodeBridgeException(
          NodeBridgeFailure.protocolViolation,
          'Invalid completion payload: ${error.message}',
          invocationId: pending.invocationId,
        ),
      );
    } catch (error) {
      pending.completer.completeError(
        NodeBridgeException(NodeBridgeFailure.protocolViolation, 'Invalid completion payload: $error', invocationId: pending.invocationId),
      );
    }
  }

  NodeInvocationResult _decodeCompletion(String invocationId, int ok, Uint8List bytes) {
    final String text;
    try {
      text = utf8.decode(bytes);
    } catch (error) {
      throw FormatException('completion payload is not valid UTF-8: $error');
    }
    final Object? decoded;
    try {
      decoded = jsonDecode(text);
    } catch (error) {
      throw FormatException('completion payload is not valid JSON: $error');
    }
    if (decoded is! Map<String, dynamic>) {
      throw const FormatException('completion payload must be a JSON object');
    }
    final object = Map<String, Object?>.from(decoded);
    if (ok == 1) {
      return NodeInvocationResult(invocationId: invocationId, status: NodeInvocationStatus.succeeded, output: object);
    }
    if (ok != 0) {
      throw FormatException('completion ok must be 0 or 1, got $ok');
    }
    final code = object['code'];
    final message = object['message'];
    if (code is! String || code.isEmpty || message is! String) {
      throw const FormatException('completion error payload must carry string code and message');
    }
    return NodeInvocationResult(
      invocationId: invocationId,
      status: NodeInvocationStatus.failed,
      contractError: NodeContractError(code: code, message: message, origin: NodeContractErrorOrigin.node),
    );
  }

  @override
  Future<void> cancel(String invocationId) async {
    if (_state == NodeBridgeState.closed) return;
    final requestId = _requestIdByInvocationId[invocationId];
    if (requestId == null) return;
    final handle = _handle;
    if (handle == null) return;
    final resultCode = abi.cancel(handle, requestId);
    if (resultCode == 0 || resultCode == 1) return;
    throw NodeBridgeException(
      NodeBridgeFailure.runtimeInternal,
      'kitx_node_cancel returned $resultCode.',
      invocationId: invocationId,
      runtimeCode: 'ffi.internal',
    );
  }

  @override
  Future<void> suspend() async {
    if (_state == NodeBridgeState.closed) return;
    if (_state != NodeBridgeState.ready) return;
    final handle = _handle;
    if (handle == null) return;
    final resultCode = abi.suspend(handle);
    if (resultCode == -1) {
      throw NodeBridgeException(
        NodeBridgeFailure.runtimeInternal,
        'kitx_node_suspend returned -1 (invalid handle).',
        runtimeCode: 'ffi.internal',
      );
    }
    // ABI v1 仍固定返回 3（lifecycle.unsupported_operation）：这里只改 Dart 本地状态，
    // 不向界面宣称 Node 自身已挂起（Node 仍 Ready；只是本桥拒绝新调用）。
    _setState(NodeBridgeState.suspended);
  }

  @override
  Future<void> resume() async {
    if (_state != NodeBridgeState.suspended) return;
    final handle = _handle;
    if (handle != null) {
      final resultCode = abi.resume(handle);
      if (resultCode == -1) {
        throw NodeBridgeException(
          NodeBridgeFailure.runtimeInternal,
          'kitx_node_resume returned -1 (invalid handle).',
          runtimeCode: 'ffi.internal',
        );
      }
    }
    _setState(NodeBridgeState.ready);
  }

  /// 启动 FFI 内嵌 Node 的网络 listener（KSH-1 + RemoteService）。
  ///
  /// config 直接对应 `runtime/ffi/abi-v1.md` 的 network JSON：至少 `bind` +
  /// `identityFile`（或 test-only `ephemeralLabel`）；显式授权用 `grants[]`。
  Future<Map<String, Object?>> startNetwork(Map<String, Object?> config) async {
    if (_state == NodeBridgeState.closed) {
      throw const NodeBridgeException(NodeBridgeFailure.closed, 'The bridge is closed.');
    }
    if (_state != NodeBridgeState.ready) {
      throw const NodeBridgeException(NodeBridgeFailure.notReady, 'Network can only start when the Node bridge is ready.');
    }
    final handle = _handle;
    if (handle == null) {
      throw const NodeBridgeException(NodeBridgeFailure.notReady, 'The bridge has no native node handle.');
    }
    final allocator = KitxFfiAllocator.instance;
    Pointer<Uint8> configPointer = nullptr.cast<Uint8>();
    Pointer<KitxSlice> statusOut = nullptr.cast<KitxSlice>();
    Pointer<KitxSlice> errorOut = nullptr.cast<KitxSlice>();
    try {
      final encoded = Uint8List.fromList(utf8.encode(jsonEncode(config)));
      configPointer = allocator.allocateBytes(encoded);
      statusOut = allocator.allocateSlice();
      errorOut = allocator.allocateSlice();
      final code = abi.networkStart(handle, configPointer, encoded.length, statusOut, errorOut);
      if (code != 0) {
        throw _bridgeExceptionFromErrorOut(errorOut);
      }
      final object = _decodeNetworkStatus(statusOut);
      _networkRunning = object['running'] == true;
      return object;
    } finally {
      if (configPointer.address != 0) allocator.release(configPointer);
      if (statusOut.address != 0) allocator.release(statusOut);
      if (errorOut.address != 0) allocator.release(errorOut);
    }
  }

  /// 停止网络 listener（幂等；Node 未 ready 或句柄已释放时返回 `running:false`）。
  Future<Map<String, Object?>> stopNetwork({Duration timeout = const Duration(seconds: 2)}) async {
    if (_state == NodeBridgeState.closed) {
      throw const NodeBridgeException(NodeBridgeFailure.closed, 'The bridge is closed.');
    }
    final handle = _handle;
    if (handle == null) {
      _networkRunning = false;
      return <String, Object?>{'running': false};
    }
    final allocator = KitxFfiAllocator.instance;
    Pointer<KitxSlice> statusOut = nullptr.cast<KitxSlice>();
    Pointer<KitxSlice> errorOut = nullptr.cast<KitxSlice>();
    try {
      statusOut = allocator.allocateSlice();
      errorOut = allocator.allocateSlice();
      final code = abi.networkStop(handle, timeout.inMilliseconds, statusOut, errorOut);
      if (code != 0) {
        throw _bridgeExceptionFromErrorOut(errorOut);
      }
      final object = _decodeNetworkStatus(statusOut);
      _networkRunning = object['running'] == true;
      return object;
    } finally {
      if (statusOut.address != 0) allocator.release(statusOut);
      if (errorOut.address != 0) allocator.release(errorOut);
    }
  }

  /// 读取网络 listener 状态；未启动时返回 `running:false`。
  Future<Map<String, Object?>> networkStatus() async {
    final handle = _handle;
    if (handle == null) {
      _networkRunning = false;
      return <String, Object?>{'running': false};
    }
    final allocator = KitxFfiAllocator.instance;
    Pointer<KitxSlice> statusOut = nullptr.cast<KitxSlice>();
    Pointer<KitxSlice> errorOut = nullptr.cast<KitxSlice>();
    try {
      statusOut = allocator.allocateSlice();
      errorOut = allocator.allocateSlice();
      final code = abi.networkStatus(handle, statusOut, errorOut);
      if (code != 0) {
        throw _bridgeExceptionFromErrorOut(errorOut);
      }
      final object = _decodeNetworkStatus(statusOut);
      _networkRunning = object['running'] == true;
      return object;
    } finally {
      if (statusOut.address != 0) allocator.release(statusOut);
      if (errorOut.address != 0) allocator.release(errorOut);
    }
  }

  Map<String, Object?> _decodeNetworkStatus(Pointer<KitxSlice> statusOut) {
    final bytes = copySliceBytes(statusOut.ref);
    if (bytes.isEmpty) {
      return <String, Object?>{'running': false};
    }
    final Object? decoded;
    try {
      decoded = jsonDecode(utf8.decode(bytes));
    } catch (error) {
      throw NodeBridgeException(NodeBridgeFailure.protocolViolation, 'Invalid network status JSON: $error');
    }
    if (decoded is! Map<String, dynamic>) {
      throw const NodeBridgeException(NodeBridgeFailure.protocolViolation, 'Network status must be a JSON object.');
    }
    return Map<String, Object?>.from(decoded);
  }

  @override
  Future<void> close() async {
    if (_state == NodeBridgeState.closed) return;
    _closing = true;
    final handle = _handle;
    _handle = null;
    if (handle != null) {
      final allocator = KitxFfiAllocator.instance;
      Pointer<KitxSlice> errorOut = nullptr.cast<KitxSlice>();
      Pointer<KitxSlice> statusOut = nullptr.cast<KitxSlice>();
      try {
        errorOut = allocator.allocateSlice();
        statusOut = allocator.allocateSlice();
        // 先显式停 listener（native shutdown 也会停；这里让端口尽快释放）。
        try {
          abi.networkStop(handle, 0, statusOut, errorOut);
        } catch (_) {
          // 清理路径不抛出；随后 shutdown 仍会停止 listener。
        }
        _networkRunning = false;
        abi.shutdown(handle, shutdownTimeout.inMilliseconds, errorOut);
        // 0 或 1（lifecycle.shutdown_timeout）都意味着返回后不再有回调；
        // 超时的 runtimeCode 只是诊断，不合成契约错误。
      } catch (_) {
        // 清理路径不抛出：后续 destroy 尽力释放。
      } finally {
        if (statusOut.address != 0) allocator.release(statusOut);
        if (errorOut.address != 0) allocator.release(errorOut);
      }
      try {
        abi.destroy(handle);
      } catch (_) {
        // 同上。
      }
    }
    final pending = _pendingByRequestId.values.toList();
    _pendingByRequestId.clear();
    _requestIdByInvocationId.clear();
    for (final call in pending) {
      call.timer?.cancel();
      if (!call.completer.isCompleted) {
        call.completer.completeError(
          NodeBridgeException(
            NodeBridgeFailure.closed,
            'The bridge was closed before the invocation completed.',
            invocationId: call.invocationId,
          ),
        );
      }
    }
    _setState(NodeBridgeState.closed);
    try {
      _completeCallable.close();
    } catch (_) {
      // NativeCallable may already be closed.
    }
    if (!_states.isClosed) await _states.close();
  }

  NodeBridgeException _bridgeExceptionFromErrorOut(Pointer<KitxSlice> errorOut, {String? invocationId}) {
    final bytes = copySliceBytes(errorOut.ref);
    var rawCode = 'ffi.internal';
    var message = 'The native runtime returned an error without a message.';
    Map<String, Object?>? details;
    if (bytes.isNotEmpty) {
      try {
        final Object? decoded = jsonDecode(utf8.decode(bytes));
        if (decoded is Map<String, dynamic>) {
          final codeValue = decoded['code'];
          final messageValue = decoded['message'];
          final detailsValue = decoded['details'];
          if (codeValue is String && codeValue.isNotEmpty) rawCode = codeValue;
          if (messageValue is String) message = messageValue;
          if (detailsValue is Map<String, dynamic>) {
            details = Map<String, Object?>.from(detailsValue);
          }
        } else {
          message = 'The native runtime returned a non-object error payload.';
        }
      } catch (_) {
        rawCode = 'ffi.internal';
        message = 'The native runtime returned a malformed error payload.';
      }
    }
    return NodeBridgeException(
      _failureForRuntimeCode(rawCode),
      message,
      invocationId: invocationId,
      runtimeCode: rawCode,
      details: details,
    );
  }

  NodeBridgeFailure _failureForRuntimeCode(String code) {
    if (code == 'lifecycle.invalid_config') return NodeBridgeFailure.invalidRequest;
    if (code == 'lifecycle.invalid_state' || code == 'lifecycle.not_ready' || code == 'lifecycle.suspended') {
      return NodeBridgeFailure.notReady;
    }
    if (code == 'lifecycle.shutdown_timeout') return NodeBridgeFailure.closed;
    if (code == 'lifecycle.unsupported_operation') return NodeBridgeFailure.runtimeInternal;
    if (code == 'protocol.invalid_request') return NodeBridgeFailure.invalidRequest;
    if (code == 'protocol.duplicate_request_id') return NodeBridgeFailure.duplicateInvocationId;
    if (code == 'protocol.unsupportedabi') return NodeBridgeFailure.unsupportedAbi;
    return NodeBridgeFailure.runtimeInternal;
  }
}
