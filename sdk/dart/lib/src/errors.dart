// KitX Standard · Dart SDK
// standard: 1.0.0-draft.1
// 错误模型 (spec/07)：code 是跨端常量，reason 取冻结词表，不在这里自创同义词。

class KitxErrorCodeInfo {
  final String code;
  final String layer;
  final bool? retryable; // null 表示“由契约幂等性决定”
  final int exitCode;

  const KitxErrorCodeInfo(this.code, this.layer, this.retryable, this.exitCode);
}

/// 契约层全部 wire 码（spec/07 §3）。
const List<KitxErrorCodeInfo> kitxContractWireCodes = [
  KitxErrorCodeInfo('invalid_argument', 'contract', false, 2),
  KitxErrorCodeInfo('capability_unavailable', 'contract', false, 3),
  KitxErrorCodeInfo('version_not_supported', 'contract', false, 4),
  KitxErrorCodeInfo('contract_mismatch', 'contract', false, 4),
  KitxErrorCodeInfo('execution_failed', 'contract', null, 5),
  KitxErrorCodeInfo('cancelled', 'contract', false, 6),
  KitxErrorCodeInfo('timed_out', 'contract', null, 7),
  KitxErrorCodeInfo('idempotency_conflict', 'contract', false, 12),
  KitxErrorCodeInfo('outcome_unknown', 'contract', false, 13),
  KitxErrorCodeInfo('budget_exceeded', 'contract', false, 5),
  KitxErrorCodeInfo('internal', 'contract', false, 70),
];

/// 非契约层码（spec/07 §4），形态 <layer>.<name>。
const List<KitxErrorCodeInfo> kitxLayeredCodes = [
  KitxErrorCodeInfo('protocol.error', 'protocol', false, 10),
  KitxErrorCodeInfo('protocol.frame_too_large', 'protocol', false, 10),
  KitxErrorCodeInfo('protocol.duplicate_key', 'protocol', false, 10),
  KitxErrorCodeInfo('protocol.version_unsupported', 'protocol', false, 10),
  KitxErrorCodeInfo('transport.closed', 'transport', null, 10),
  KitxErrorCodeInfo('transport.timeout', 'transport', null, 10),
  KitxErrorCodeInfo('transport.unreachable', 'transport', true, 10),
  KitxErrorCodeInfo('lifecycle.not_ready', 'lifecycle', true, 11),
  KitxErrorCodeInfo('lifecycle.stopping', 'lifecycle', false, 11),
  KitxErrorCodeInfo('lifecycle.shutdown_timeout', 'lifecycle', false, 11),
  KitxErrorCodeInfo('lifecycle.unsupported_operation', 'lifecycle', false, 11),
  KitxErrorCodeInfo('permission.denied', 'permission', false, 8),
  KitxErrorCodeInfo('permission.revoked', 'permission', false, 8),
  KitxErrorCodeInfo('permission.scope_exceeded', 'permission', false, 8),
  KitxErrorCodeInfo('permission.approval_denied', 'permission', false, 8),
  KitxErrorCodeInfo('resource.not_found', 'resource', false, 9),
  KitxErrorCodeInfo('resource.expired', 'resource', false, 9),
  KitxErrorCodeInfo('resource.denied', 'resource', false, 9),
  KitxErrorCodeInfo('resource.unavailable', 'resource', true, 9),
  KitxErrorCodeInfo('resource.digest_mismatch', 'resource', true, 9),
];

/// 契约文档中 errors 唯一允许声明的两项（spec/04 §4，errata 后收紧）。
const Set<String> kitxDeclarableInContract = {'invalid_argument', 'execution_failed'};

final Map<String, KitxErrorCodeInfo> kitxErrorCodeTable = () {
  final map = <String, KitxErrorCodeInfo>{};
  for (final info in kitxContractWireCodes) {
    map[info.code] = info;
  }
  for (final info in kitxLayeredCodes) {
    map[info.code] = info;
  }
  return map;
}();

/// 宿主层（任何调用都可能遇到）的契约层码；用于失败样例 error.code 合法性。
const Set<String> kitxHostProducedContractCodes = {
  'capability_unavailable',
  'version_not_supported',
  'contract_mismatch',
  'cancelled',
  'timed_out',
  'idempotency_conflict',
  'outcome_unknown',
  'budget_exceeded',
  'internal',
};

bool kitxIsKnownErrorCode(String code) => kitxErrorCodeTable.containsKey(code);

String kitxErrorLayerOf(String code) {
  final info = kitxErrorCodeTable[code];
  if (info != null) return info.layer;
  final dot = code.indexOf('.');
  return dot > 0 ? code.substring(0, dot) : 'contract';
}

/// 校验失败的内部载体。适配器只把它映射为 verdict 的 code + reason。
class KitxException implements Exception {
  final String code;
  final String? reason;
  final String message;
  final Map<String, Object?> details;

  KitxException(this.code, {this.reason, String? message, Map<String, Object?>? details})
      : message = message ?? reason ?? code,
        details = details ?? <String, Object?>{};

  String get layer => kitxErrorLayerOf(code);

  @override
  String toString() => 'KitxException(' + code + (reason == null ? '' : '/' + reason!) + ': ' + message + ')';
}

KitxException kitxInvalid(String reason, String message) =>
    KitxException('invalid_argument', reason: reason, message: message);

KitxException kitxMissing(String message, {String? field}) =>
    KitxException('invalid_argument', reason: 'missing', message: message, details: {if (field != null) 'field': field});

KitxException kitxTypeMismatch(String message) =>
    KitxException('invalid_argument', reason: 'type_mismatch', message: message);

KitxException kitxUnknownField(String field) =>
    KitxException('invalid_argument', reason: 'unknown_field', message: 'unknown field: ' + field);

KitxException kitxNullNotAllowed(String message) =>
    KitxException('invalid_argument', reason: 'null_not_allowed', message: message);

KitxException kitxOutOfRange(String message) =>
    KitxException('invalid_argument', reason: 'out_of_range', message: message);

KitxException kitxLimitExceeded(String message) =>
    KitxException('invalid_argument', reason: 'limit_exceeded', message: message);

KitxException kitxConstraintViolation(String message) =>
    KitxException('invalid_argument', reason: 'constraint_violation', message: message);

KitxException kitxProtocol(String code, String? reason, String message) =>
    KitxException(code, reason: reason, message: message);

KitxException kitxVersionNotSupported(String reason, String message) =>
    KitxException('version_not_supported', reason: reason, message: message);

KitxException kitxContractMismatch(String message) =>
    KitxException('contract_mismatch', message: message);

KitxException kitxCapabilityUnavailable(String message, {String? reason}) =>
    KitxException('capability_unavailable', reason: reason, message: message);

KitxException kitxPermissionDenied(String message, {String? reason, List<String>? missing}) =>
    KitxException('permission.denied', reason: reason, message: message,
        details: {if (missing != null) 'missing': missing});
