// KitX Standard 1.0.0-draft.1 · Dart SDK（最小实现，零外部依赖）
//
// 入口导出：错误模型、严格 JSON / KCJ / SHA-256、KTM 类型解析与值校验、契约、
// manifest、invocation/result、error、resourceRef、grant，以及 conformance 适配器。

library kitx_standard;

export 'src/errors.dart';
export 'src/limits.dart';
export 'src/json.dart';
export 'src/scalars.dart';
export 'src/resource_ref.dart';
export 'src/ktm.dart';
export 'src/contract.dart';
export 'src/manifest.dart';
export 'src/error_object.dart';
export 'src/invocation.dart';
export 'src/grant.dart';
export 'src/adapter.dart';
export 'src/generated/kitx_generated.dart';
