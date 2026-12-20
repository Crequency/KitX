/// 低层 `dart:ffi` 绑定：KitX Node C ABI v1（对应 `runtime/ffi/include/kitx_node.h`）。
///
/// 只做类型化函数指针与 buffer 分配；生命周期/状态机/JSON 归一在
/// `native_node_bridge.dart`。宿主必须先 `abiVersion()` 比对 `kitxNodeAbiVersion`。
library;

import 'dart:ffi';
import 'dart:io' show Platform;
import 'dart:typed_data';

/// 本绑定针对的 C ABI 主版本（`KITX_NODE_ABI_VERSION`）。
const int kitxNodeAbiVersion = 1;

/// C `kitx_slice`：长度定界 UTF-8 字节（不依赖 NUL）。
final class KitxSlice extends Struct {
  /// 指向字节；回调/调用期间有效。
  external Pointer<Uint8> ptr;

  /// 字节长度（`size_t`，按目标指针宽度）。
  @Size()
  external int len;
}

/// 不透明 `kitx_node_handle`。
final class KitxNodeHandle extends Opaque {}

/// 完成回调的 native 签名（`kitx_complete_cb`）。
typedef KitxCompleteCallbackNative = Void Function(
  Uint64 requestId,
  Int32 ok,
  Pointer<Uint8> payload,
  IntPtr payloadLength,
  Pointer<Void> userData,
);

/// 事件回调的 native 签名（`kitx_event_cb`；M2/M3 最小节点不产生事件）。
typedef KitxEventCallbackNative = Void Function(Pointer<Uint8> eventJson, IntPtr eventLen, Pointer<Void> userData);

typedef _AbiVersionNative = Uint32 Function();
typedef _AbiVersionDart = int Function();
typedef _CreateNative = Int32 Function(
  Pointer<Uint8> configJson,
  IntPtr configLen,
  Pointer<Pointer<KitxNodeHandle>> outHandle,
  Pointer<KitxSlice> errorOut,
);
typedef _CreateDart = int Function(
  Pointer<Uint8> configJson,
  int configLen,
  Pointer<Pointer<KitxNodeHandle>> outHandle,
  Pointer<KitxSlice> errorOut,
);
typedef _BoolWithErrorNative = Int32 Function(Pointer<KitxNodeHandle> handle, Pointer<KitxSlice> errorOut);
typedef _BoolWithErrorDart = int Function(Pointer<KitxNodeHandle> handle, Pointer<KitxSlice> errorOut);
typedef _SubmitNative = Int32 Function(
  Pointer<KitxNodeHandle> handle,
  Uint64 requestId,
  Pointer<Uint8> requestJson,
  IntPtr requestLen,
  Pointer<NativeFunction<KitxCompleteCallbackNative>> onComplete,
  Pointer<NativeFunction<KitxEventCallbackNative>> onEvent,
  Pointer<Void> userData,
  Pointer<KitxSlice> errorOut,
);
typedef _SubmitDart = int Function(
  Pointer<KitxNodeHandle> handle,
  int requestId,
  Pointer<Uint8> requestJson,
  int requestLen,
  Pointer<NativeFunction<KitxCompleteCallbackNative>> onComplete,
  Pointer<NativeFunction<KitxEventCallbackNative>> onEvent,
  Pointer<Void> userData,
  Pointer<KitxSlice> errorOut,
);
typedef _CancelNative = Int32 Function(Pointer<KitxNodeHandle> handle, Uint64 requestId);
typedef _CancelDart = int Function(Pointer<KitxNodeHandle> handle, int requestId);
typedef _HandleOnlyNative = Int32 Function(Pointer<KitxNodeHandle> handle);
typedef _HandleOnlyDart = int Function(Pointer<KitxNodeHandle> handle);
typedef _ShutdownNative = Int32 Function(Pointer<KitxNodeHandle> handle, Uint32 timeoutMs, Pointer<KitxSlice> errorOut);
typedef _ShutdownDart = int Function(Pointer<KitxNodeHandle> handle, int timeoutMs, Pointer<KitxSlice> errorOut);
typedef _DestroyNative = Void Function(Pointer<KitxNodeHandle> handle);
typedef _DestroyDart = void Function(Pointer<KitxNodeHandle> handle);
typedef _ReleaseNative = Void Function(Pointer<KitxNodeHandle> handle, Uint64 requestId);
typedef _ReleaseDart = void Function(Pointer<KitxNodeHandle> handle, int requestId);
typedef _NetworkStartNative = Int32 Function(
  Pointer<KitxNodeHandle> handle,
  Pointer<Uint8> configJson,
  IntPtr configLen,
  Pointer<KitxSlice> outStatus,
  Pointer<KitxSlice> errorOut,
);
typedef _NetworkStartDart = int Function(
  Pointer<KitxNodeHandle> handle,
  Pointer<Uint8> configJson,
  int configLen,
  Pointer<KitxSlice> outStatus,
  Pointer<KitxSlice> errorOut,
);
typedef _NetworkStopNative = Int32 Function(
  Pointer<KitxNodeHandle> handle,
  Uint32 timeoutMs,
  Pointer<KitxSlice> outStatus,
  Pointer<KitxSlice> errorOut,
);
typedef _NetworkStopDart = int Function(
  Pointer<KitxNodeHandle> handle,
  int timeoutMs,
  Pointer<KitxSlice> outStatus,
  Pointer<KitxSlice> errorOut,
);
typedef _NetworkStatusNative = Int32 Function(Pointer<KitxNodeHandle> handle, Pointer<KitxSlice> outStatus, Pointer<KitxSlice> errorOut);
typedef _NetworkStatusDart = int Function(Pointer<KitxNodeHandle> handle, Pointer<KitxSlice> outStatus, Pointer<KitxSlice> errorOut);

/// 对 `DynamicLibrary` 的类型化 C ABI v1 入口。
final class KitxNodeAbi {
  /// 从已打开的库建立绑定；不检查 ABI 版本（调用方先 [abiVersion]）。
  KitxNodeAbi.fromLibrary(DynamicLibrary library) : _library = library {
    _abiVersion = library.lookupFunction<_AbiVersionNative, _AbiVersionDart>('kitx_node_abi_version');
    _create = library.lookupFunction<_CreateNative, _CreateDart>('kitx_node_create');
    _start = library.lookupFunction<_BoolWithErrorNative, _BoolWithErrorDart>('kitx_node_start');
    _submit = library.lookupFunction<_SubmitNative, _SubmitDart>('kitx_node_submit');
    _cancel = library.lookupFunction<_CancelNative, _CancelDart>('kitx_node_cancel');
    _suspend = library.lookupFunction<_HandleOnlyNative, _HandleOnlyDart>('kitx_node_suspend');
    _resume = library.lookupFunction<_HandleOnlyNative, _HandleOnlyDart>('kitx_node_resume');
    _shutdown = library.lookupFunction<_ShutdownNative, _ShutdownDart>('kitx_node_shutdown');
    _destroy = library.lookupFunction<_DestroyNative, _DestroyDart>('kitx_node_destroy');
    _release = library.lookupFunction<_ReleaseNative, _ReleaseDart>('kitx_node_release_completion');
  }

  final DynamicLibrary _library;
  late final _AbiVersionDart _abiVersion;
  late final _CreateDart _create;
  late final _BoolWithErrorDart _start;
  late final _SubmitDart _submit;
  late final _CancelDart _cancel;
  late final _HandleOnlyDart _suspend;
  late final _HandleOnlyDart _resume;
  late final _ShutdownDart _shutdown;
  late final _DestroyDart _destroy;
  late final _ReleaseDart _release;
  // 网络导出是 v1 内 additive：延迟 lookup，旧 v1 库仍可只用本地 ABI。
  late final _NetworkStartDart _networkStart = _library.lookupFunction<_NetworkStartNative, _NetworkStartDart>('kitx_node_network_start');
  late final _NetworkStopDart _networkStop = _library.lookupFunction<_NetworkStopNative, _NetworkStopDart>('kitx_node_network_stop');
  late final _NetworkStatusDart _networkStatus = _library.lookupFunction<_NetworkStatusNative, _NetworkStatusDart>(
    'kitx_node_network_status',
  );

  /// 读取 `kitx_node_abi_version()`；宿主必须与 [kitxNodeAbiVersion] 比对。
  int abiVersion() => _abiVersion();

  /// 调用 `kitx_node_create`；返回 0 表示成功并写入 [outHandle]。
  int create(Pointer<Uint8> configJson, int configLen, Pointer<Pointer<KitxNodeHandle>> outHandle, Pointer<KitxSlice> errorOut) =>
      _create(configJson, configLen, outHandle, errorOut);

  /// 调用 `kitx_node_start`。
  int start(Pointer<KitxNodeHandle> handle, Pointer<KitxSlice> errorOut) => _start(handle, errorOut);

  /// 调用 `kitx_node_submit`。`onComplete` 指向 `NativeCallable.listener` 的 nativeFunction。
  int submit(
    Pointer<KitxNodeHandle> handle,
    int requestId,
    Pointer<Uint8> requestJson,
    int requestLen,
    Pointer<NativeFunction<KitxCompleteCallbackNative>> onComplete,
    Pointer<NativeFunction<KitxEventCallbackNative>> onEvent,
    Pointer<Void> userData,
    Pointer<KitxSlice> errorOut,
  ) => _submit(handle, requestId, requestJson, requestLen, onComplete, onEvent, userData, errorOut);

  /// 调用 `kitx_node_cancel`：0 在途已发取消、1 未知/完成、-1 无效句柄/内部错误。
  int cancel(Pointer<KitxNodeHandle> handle, int requestId) => _cancel(handle, requestId);

  /// 调用 `kitx_node_suspend`（M3 仍返回 3）。
  int suspend(Pointer<KitxNodeHandle> handle) => _suspend(handle);

  /// 调用 `kitx_node_resume`（M3 仍返回 3）。
  int resume(Pointer<KitxNodeHandle> handle) => _resume(handle);

  /// 调用 `kitx_node_shutdown`（0 成功、1 超时/已抑制、-1 无效句柄）。
  int shutdown(Pointer<KitxNodeHandle> handle, int timeoutMs, Pointer<KitxSlice> errorOut) => _shutdown(handle, timeoutMs, errorOut);

  /// 调用 `kitx_node_destroy`。返回后句柄不可再用。
  void destroy(Pointer<KitxNodeHandle> handle) => _destroy(handle);

  /// M3 additive：调用 `kitx_node_release_completion`（回调复制完 payload 后）。
  void releaseCompletion(Pointer<KitxNodeHandle> handle, int requestId) => _release(handle, requestId);

  /// 调用 `kitx_node_network_start`；`0` 成功、`2` 未受理、`-1` 无效句柄。
  int networkStart(
    Pointer<KitxNodeHandle> handle,
    Pointer<Uint8> configJson,
    int configLen,
    Pointer<KitxSlice> outStatus,
    Pointer<KitxSlice> errorOut,
  ) => _networkStart(handle, configJson, configLen, outStatus, errorOut);

  /// 调用 `kitx_node_network_stop`（幂等）。
  int networkStop(Pointer<KitxNodeHandle> handle, int timeoutMs, Pointer<KitxSlice> outStatus, Pointer<KitxSlice> errorOut) =>
      _networkStop(handle, timeoutMs, outStatus, errorOut);

  /// 调用 `kitx_node_network_status`。
  int networkStatus(Pointer<KitxNodeHandle> handle, Pointer<KitxSlice> outStatus, Pointer<KitxSlice> errorOut) =>
      _networkStatus(handle, outStatus, errorOut);

  /// 底层库；仅诊断/测试使用。
  DynamicLibrary get library => _library;
}

/// C ABI 所需的小块 native 内存分配（malloc/free）——不依赖 `package:ffi`。
///
/// Android/iOS 用 `DynamicLibrary.process()` 的 libc 符号；Windows 单元测试宿主回退到
/// `ucrtbase.dll`/`msvcrt.dll`。全部使用 [release] 释放。
final class KitxFfiAllocator {
  KitxFfiAllocator._(this._malloc, this._free);

  static KitxFfiAllocator? _shared;

  /// 进程内共享分配器（不可重入问题由 malloc 自己保证）。
  static KitxFfiAllocator get instance => _shared ??= KitxFfiAllocator._load();

  final Pointer<Void> Function(int size) _malloc;
  final void Function(Pointer<Void> pointer) _free;

  static KitxFfiAllocator _load() {
    final library = _libcLibrary();
    final malloc = library.lookupFunction<Pointer<Void> Function(IntPtr), Pointer<Void> Function(int)>('malloc');
    final free = library.lookupFunction<Void Function(Pointer<Void>), void Function(Pointer<Void>)>('free');
    return KitxFfiAllocator._(malloc, free);
  }

  /// 分配 [byteLength] 字节并转成 `Pointer<T>`；失败抛 [StateError]。
  Pointer<T> allocate<T extends NativeType>(int byteLength) {
    if (byteLength <= 0) {
      throw StateError('native allocation size must be positive');
    }
    final address = _malloc(byteLength);
    if (address.address == 0) {
      throw StateError('native malloc($byteLength) returned null');
    }
    return address.cast<T>();
  }

  /// 分配并初始化一个 [KitxSlice]（空错误：null/0）。
  Pointer<KitxSlice> allocateSlice() {
    final pointer = allocate<KitxSlice>(sizeOf<KitxSlice>());
    pointer.ref.ptr = nullptr;
    pointer.ref.len = 0;
    return pointer;
  }

  /// 分配一个可写句柄槽并初始化为 null。
  Pointer<Pointer<KitxNodeHandle>> allocateHandleSlot() {
    final pointer = allocate<Pointer<KitxNodeHandle>>(sizeOf<Pointer<KitxNodeHandle>>());
    pointer.value = nullptr.cast<KitxNodeHandle>();
    return pointer;
  }

  /// 复制 UTF-8 字节到 native 缓冲；空字节返回 null 指针（len=0 合法）。
  Pointer<Uint8> allocateBytes(List<int> bytes) {
    if (bytes.isEmpty) {
      return nullptr.cast<Uint8>();
    }
    final pointer = allocate<Uint8>(bytes.length);
    pointer.asTypedList(bytes.length).setAll(0, bytes);
    return pointer;
  }

  /// 释放 [allocate] / [allocateSlice] / [allocateHandleSlot] / [allocateBytes] 的指针。
  void release(Pointer<NativeType> pointer) {
    if (pointer.address == 0) {
      return;
    }
    _free(pointer.cast<Void>());
  }
}

DynamicLibrary _libcLibrary() {
  if (Platform.isWindows) {
    for (final name in const <String>['ucrtbase.dll', 'msvcrt.dll']) {
      try {
        return DynamicLibrary.open(name);
      } catch (_) {
        // try next candidate
      }
    }
  }
  if (Platform.isLinux) {
    try {
      return DynamicLibrary.open('libc.so.6');
    } catch (_) {
      // fall through to process symbols
    }
  }
  return DynamicLibrary.process();
}

/// 把 `kitx_slice` 指向的字节复制成 Dart [Uint8List]（调用方应在 FFI 调用返回前/回调内调用）。
Uint8List copySliceBytes(KitxSlice slice) {
  if (slice.len == 0 || slice.ptr.address == 0) {
    return Uint8List(0);
  }
  return Uint8List.fromList(slice.ptr.asTypedList(slice.len));
}

/// 把回调 payload 指针复制成 Dart 字节；null 指针 + 0 长度返回空字节。
Uint8List copyPayloadBytes(Pointer<Uint8> payload, int length) {
  if (length == 0) {
    return Uint8List(0);
  }
  if (payload.address == 0) {
    throw StateError('native callback returned a null payload with non-zero length');
  }
  return Uint8List.fromList(payload.asTypedList(length));
}
