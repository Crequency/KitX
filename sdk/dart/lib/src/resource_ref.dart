// KitX Standard · Dart SDK
// spec/08 ResourceRef：结构校验（schema + kitx.core.ResourceRef 语义）与派生 URI。

import 'dart:convert' show utf8;

import 'errors.dart';
import 'json.dart';
import 'limits.dart';
import 'scalars.dart';

final RegExp _uuidLower = RegExp(r'^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$');
final RegExp _accountPattern = RegExp(r'^acct-[A-Za-z0-9._-]{1,64}$');
final RegExp _devicePattern = RegExp(r'^dev-[A-Za-z0-9._-]{1,64}$');
final RegExp _mediaTypePattern = RegExp(r'^[a-z0-9][a-z0-9!#$&^_.+-]{0,63}/[a-z0-9][a-z0-9!#$&^_.+-]{0,63}(;[a-zA-Z0-9=._-]+)*$');

bool kitxIsValidUuidLower(String value) => _uuidLower.hasMatch(value);

/// 校验 ResourceRef。返回修订版对应的派生 URI（仅用于日志/UI，不是授权凭证）。
/// [mediaType] / [immutable] 来自 KTM resourceRef 约束；[digestRequired] 缺省 true。
String validateResourceRef(
  JsonNode node, {
  String? mediaType,
  bool? immutable,
  bool? digestRequired,
  String path = '\$',
}) {
  if (!node.isObject) {
    throw kitxTypeMismatch('ResourceRef must be an object: ' + path);
  }
  const required = ['owner', 'fileId', 'revision', 'digest', 'size', 'mediaType', 'immutable', 'uploadedAt'];
  for (final name in required) {
    if (!node.hasField(name)) {
      throw kitxMissing('ResourceRef.$name is required: ' + path, field: name);
    }
  }
  const allowed = {
    'owner', 'fileId', 'revision', 'digest', 'size', 'mediaType', 'immutable',
    'uploadedAt', 'expiresAt', 'storage',
  };
  for (final entry in node.entries!) {
    if (!allowed.contains(entry.name)) throw kitxUnknownField(entry.name);
  }

  final owner = node.getField('owner')!;
  if (!owner.isObject) throw kitxTypeMismatch('ResourceRef.owner must be an object');
  for (final name in const ['account', 'device']) {
    if (!owner.hasField(name)) throw kitxMissing('ResourceRef.owner.$name is required', field: name);
  }
  for (final entry in owner.entries!) {
    if (entry.name != 'account' && entry.name != 'device') throw kitxUnknownField(entry.name);
  }
  final account = owner.getField('account')!;
  final device = owner.getField('device')!;
  if (!account.isString || !_accountPattern.hasMatch(account.text!)) {
    throw kitxTypeMismatch('ResourceRef.owner.account is not a valid account id');
  }
  if (!device.isString || !_devicePattern.hasMatch(device.text!)) {
    throw kitxTypeMismatch('ResourceRef.owner.device is not a valid device id');
  }

  final fileId = node.getField('fileId')!;
  if (!fileId.isString) throw kitxTypeMismatch('ResourceRef.fileId must be a string');
  if (!_uuidLower.hasMatch(fileId.text!)) throw kitxTypeMismatch('ResourceRef.fileId must be a lowercase hyphenated UUID');

  final revisionNode = node.getField('revision')!;
  if (!revisionNode.isString) throw kitxTypeMismatch('ResourceRef.revision must be a UInt64 string');
  final revision = kitxParseUInt64String(revisionNode.text!);
  if (revision < BigInt.one) throw kitxOutOfRange('ResourceRef.revision must be >= 1');

  final digest = node.getField('digest')!;
  if (!digest.isString) throw kitxTypeMismatch('ResourceRef.digest must be a string');
  if (!kitxIsSha256Digest(digest.text!)) throw kitxTypeMismatch('ResourceRef.digest must be sha256:<64 lowercase hex>');

  final sizeNode = node.getField('size')!;
  if (!sizeNode.isString) throw kitxTypeMismatch('ResourceRef.size must be a UInt64 string');
  kitxParseUInt64String(sizeNode.text!);

  final mediaTypeNode = node.getField('mediaType')!;
  if (!mediaTypeNode.isString) throw kitxTypeMismatch('ResourceRef.mediaType must be a string');
  final mt = mediaTypeNode.text!;
  if (mt.length > 255 || !_mediaTypePattern.hasMatch(mt)) {
    throw kitxConstraintViolation('ResourceRef.mediaType is not a valid lowercase media type');
  }

  final immutableNode = node.getField('immutable')!;
  if (!immutableNode.isBool) throw kitxTypeMismatch('ResourceRef.immutable must be a boolean');
  final isImmutable = immutableNode.booleanValue;

  final uploadedAt = node.getField('uploadedAt')!;
  if (!uploadedAt.isString) throw kitxTypeMismatch('ResourceRef.uploadedAt must be a DateTime string');
  kitxParseDateTimeString(uploadedAt.text!, granularity: 'ns');

  final expiresAt = node.getField('expiresAt');
  if (expiresAt != null) {
    if (expiresAt.isNull) throw kitxNullNotAllowed('ResourceRef.expiresAt must not be null');
    if (!expiresAt.isString) throw kitxTypeMismatch('ResourceRef.expiresAt must be a DateTime string');
    kitxParseDateTimeString(expiresAt.text!, granularity: 'ns');
  }

  final storage = node.getField('storage');
  if (storage != null) {
    if (storage.isNull) throw kitxNullNotAllowed('ResourceRef.storage must not be null');
    if (!storage.isObject) throw kitxTypeMismatch('ResourceRef.storage must be an object');
    final kind = storage.getField('kind');
    if (kind != null && (!kind.isString || !const {'node', 'object', 'disk'}.contains(kind.text))) {
      throw kitxConstraintViolation('ResourceRef.storage.kind must be node/object/disk');
    }
    final id = storage.getField('id');
    if (id != null && !id.isString) throw kitxTypeMismatch('ResourceRef.storage.id must be a string');
  }

  if (mediaType != null && !kitxMediaTypeSatisfies(mt, mediaType)) {
    throw kitxConstraintViolation('ResourceRef.mediaType does not satisfy constraint ' + mediaType);
  }
  if (immutable != null && isImmutable != immutable) {
    throw kitxConstraintViolation('ResourceRef.immutable does not satisfy constraint');
  }
  if (digestRequired != null && digestRequired && digest.text!.isEmpty) {
    throw kitxConstraintViolation('ResourceRef.digest is required');
  }

  // 引用对象自身 JSON 大小上限 4 KiB（规范 UTF-8 字节）。
  final canonical = kitxCanonicalize(node);
  if (utf8.encode(canonical).length > KitxLimits.resourceRefJsonBytes) {
    throw kitxLimitExceeded('ResourceRef JSON exceeds 4 KiB');
  }

  return 'kitx-tmpfs://' + account.text! + '/' + device.text! + '/' + fileId.text! + '@' + revisionNode.text!;
}

/// mediaType 约束：精确值，或 type/* 前缀（例如 image/*）。
bool kitxMediaTypeSatisfies(String actual, String constraint) {
  if (constraint == actual) return true;
  if (constraint.endsWith('/*')) {
    final prefix = constraint.substring(0, constraint.length - 1);
    return actual.startsWith(prefix);
  }
  if (constraint == '*/*' || constraint == '*') return true;
  return false;
}

/// 派生表示：kitx-tmpfs://<owner.account>/<owner.device>/<fileId>@<revision>。
/// 调用方应传入已校验的 ResourceRef；URI 不是授权凭证。
String kitxResourceRefUri(JsonNode node) {
  final owner = node.getField('owner')!;
  return 'kitx-tmpfs://' + owner.getField('account')!.text! + '/' + owner.getField('device')!.text! + '/' +
      node.getField('fileId')!.text! + '@' + node.getField('revision')!.text!;
}
