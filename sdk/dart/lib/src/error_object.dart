// KitX Standard · Dart SDK
// spec/07 错误对象校验（信封 open；code 必须是冻结码表中的码）。

import 'errors.dart';
import 'json.dart';

const Set<String> _errorLayers = {'contract', 'protocol', 'lifecycle', 'permission', 'resource', 'transport'};

/// 校验错误对象；失败抛 KitxException。返回 code 便于调用方做状态一致性判定。
String validateKitxErrorObject(JsonNode node) {
  if (!node.isObject) throw kitxTypeMismatch('error object must be a JSON object');
  for (final name in const ['code', 'layer', 'retryable', 'message']) {
    if (!node.hasField(name)) throw kitxMissing('error object requires ' + name, field: name);
  }
  final codeNode = node.getField('code')!;
  if (!codeNode.isString) throw kitxTypeMismatch('error.code must be a string');
  final code = codeNode.text!;

  final layerNode = node.getField('layer')!;
  if (!layerNode.isString || !_errorLayers.contains(layerNode.text)) {
    throw kitxInvalid('constraint_violation', 'error.layer is not a known layer');
  }
  final layer = layerNode.text!;

  final retryableNode = node.getField('retryable')!;
  if (!retryableNode.isBool) throw kitxTypeMismatch('error.retryable must be a boolean');

  final messageNode = node.getField('message')!;
  if (!messageNode.isString) throw kitxTypeMismatch('error.message must be a string');
  final message = messageNode.text!;
  if (message.isEmpty || message.length > 512 || message.contains('\n') || message.contains('\r')) {
    throw kitxConstraintViolation('error.message must be a single-line non-empty string <= 512');
  }

  final details = node.getField('details');
  if (details != null && !details.isObject) {
    throw kitxTypeMismatch('error.details must be an object');
  }
  final retryAfter = node.getField('retryAfterMs');
  if (retryAfter != null) {
    if (!retryAfter.isNumber || !isPlainJsonIntegerLexeme(retryAfter.text!)) {
      throw kitxTypeMismatch('error.retryAfterMs must be an integer');
    }
    final n = int.tryParse(retryAfter.text!);
    if (n == null || n < 0) throw kitxOutOfRange('error.retryAfterMs must be >= 0');
  }

  final info = kitxErrorCodeTable[code];
  if (info == null) {
    throw KitxException('invalid_argument', message: 'unknown KitX error code: ' + code);
  }
  if (info.layer != layer) {
    throw KitxException('invalid_argument', message: 'error.code + error.layer are inconsistent');
  }
  if (info.retryable != null && info.retryable != retryableNode.booleanValue) {
    throw KitxException('invalid_argument', message: 'error.retryable does not match the code table');
  }
  return code;
}
