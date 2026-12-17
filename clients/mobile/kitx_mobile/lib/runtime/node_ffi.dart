/// M3 移动 Node 的 FFI 入口：按平台打开库并返回 [NativeNodeBridge]。
///
/// 当前仅在 Dart/ABI 层落盘（本轮不做 Android/iOS 构建）。未打包 native 库时调用方应继续使用
/// UnavailableNodeBridge；[createNativeNodeBridge] 在加载失败时抛 [NodeBridgeException] 的
/// [NodeBridgeFailure.nodeUnavailable]（不伪造结果，不产生契约错误）。
library;

import 'dart:ffi';
import 'dart:io' show Platform;

import 'package:kitx_mobile/runtime/ffi/kitx_node_abi.dart';
import 'package:kitx_mobile/runtime/ffi/native_node_bridge.dart';
import 'package:kitx_mobile/runtime/node_bridge.dart';

/// 按当前平台打开 C ABI 库。
///
/// - Android：DynamicLibrary.open('libkitx_node.so')（`jniLibs/<abi>/`）；
/// - iOS：DynamicLibrary.process()（staticlib/xcframework 链入进程）；
/// - 桌面调试：so/dylib/dll。Android/iOS 产物本轮未构建，只定义加载约定。
DynamicLibrary openKitxNodeLibrary({String? libraryPath}) {
  if (libraryPath != null && libraryPath.isNotEmpty) {
    return DynamicLibrary.open(libraryPath);
  }
  if (Platform.isAndroid) return DynamicLibrary.open('libkitx_node.so');
  if (Platform.isIOS) return DynamicLibrary.process();
  if (Platform.isMacOS) return DynamicLibrary.open('libkitx_node.dylib');
  if (Platform.isWindows) return DynamicLibrary.open('kitx_node.dll');
  if (Platform.isLinux) return DynamicLibrary.open('libkitx_node.so');
  throw UnsupportedError('KitX Node FFI is not supported on this platform.');
}

/// 创建 FFI-backed [NodeBridge]；加载/符号缺失 → [NodeBridgeException] nodeUnavailable。
///
/// [config] 对应 runtime/ffi/abi-v1.md 的 config JSON：空 map 使用默认内嵌 Node（greet +
/// system.info）；testSupport=true 才启用 test-only 模拟 provider（慢调用/相机）。
/// [libraryPath] 仅桌面调试用；Android/iOS 传入 null 走平台默认。
NodeBridge createNativeNodeBridge({
  Map<String, Object?> config = const <String, Object?>{},
  String? libraryPath,
  Duration shutdownTimeout = const Duration(milliseconds: 500),
}) {
  try {
    final library = openKitxNodeLibrary(libraryPath: libraryPath);
    final abi = KitxNodeAbi.fromLibrary(library);
    return NativeNodeBridge(abi: abi, config: config, shutdownTimeout: shutdownTimeout);
  } on NodeBridgeException {
    rethrow;
  } catch (error) {
    throw NodeBridgeException(
      NodeBridgeFailure.nodeUnavailable,
      'The KitX Node native library could not be loaded: $error',
      details: <String, Object?>{'error': '$error'},
    );
  }
}
