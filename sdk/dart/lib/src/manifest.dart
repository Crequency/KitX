// KitX Standard · Dart SDK
// Provider Manifest 校验（spec/05）：schema 结构 + provides.contractDigest 与本地契约库比对。

import 'errors.dart';
import 'json.dart';
import 'contract.dart';

final RegExp _providerIdPattern = RegExp(r'^kitx(\.[a-z]([a-z0-9-]*[a-z0-9])?)+$');
final RegExp _semverPattern = RegExp(r'^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$');
final RegExp _capRefPattern = RegExp(r'^kitx(\.[a-z]([a-z0-9-]*[a-z0-9])?)+@[1-9][0-9]*$');

void _expectObject(JsonNode v, String what) {
  if (!v.isObject) throw KitxException('invalid_argument', message: what + ' must be an object');
}

void _only(JsonNode obj, Set<String> allowed, String what) {
  for (final e in obj.entries!) {
    if (!allowed.contains(e.name)) {
      throw KitxException('invalid_argument', message: what + ' has unexpected field: ' + e.name);
    }
  }
}

void _required(JsonNode obj, List<String> names, String what) {
  for (final name in names) {
    if (!obj.hasField(name)) {
      throw KitxException('invalid_argument', message: what + ' is missing required field: ' + name);
    }
  }
}

String _str(JsonNode obj, String name, String what) {
  final v = obj.getField(name);
  if (v == null || !v.isString) {
    throw KitxException('invalid_argument', message: what + '.' + name + ' must be a string');
  }
  return v.text!;
}

String? _optStr(JsonNode obj, String name, String what, {int? maxLength}) {
  final v = obj.getField(name);
  if (v == null) return null;
  if (!v.isString) throw KitxException('invalid_argument', message: what + '.' + name + ' must be a string');
  if (maxLength != null && v.text!.length > maxLength) {
    throw KitxException('invalid_argument', message: what + '.' + name + ' exceeds maxLength');
  }
  return v.text!;
}

int _int(JsonNode obj, String name, String what, {int min = 1}) {
  final v = obj.getField(name);
  if (v == null) throw KitxException('invalid_argument', message: what + ' is missing required field: ' + name);
  if (!v.isNumber || !isPlainJsonIntegerLexeme(v.text!)) {
    throw KitxException('invalid_argument', message: what + '.' + name + ' must be an integer');
  }
  final n = int.tryParse(v.text!);
  if (n == null || n < min) {
    throw KitxException('invalid_argument', message: what + '.' + name + ' is out of range');
  }
  return n;
}

int? _optInt(JsonNode obj, String name, String what, {int min = 0}) {
  final v = obj.getField(name);
  if (v == null) return null;
  if (!v.isNumber || !isPlainJsonIntegerLexeme(v.text!)) {
    throw KitxException('invalid_argument', message: what + '.' + name + ' must be an integer');
  }
  final n = int.tryParse(v.text!);
  if (n == null || n < min) {
    throw KitxException('invalid_argument', message: what + '.' + name + ' is out of range');
  }
  return n;
}

/// 校验 provider manifest；provides[].contractDigest 必须与本地契约库一致（否则 invalid_argument）。
void validateProviderManifest(JsonNode doc, ContractRepository contracts) {
  if (!doc.isObject) throw KitxException('invalid_argument', message: 'manifest must be an object');
  _required(doc, const ['schema', 'provider', 'provides', 'requires', 'runtime', 'platform', 'trust', 'limits', 'flags'], 'manifest');
  final schema = doc.getField('schema')!;
  if (!schema.isString || schema.text != 'kitx.provider-manifest/1') {
    throw KitxException('invalid_argument', message: 'manifest.schema must be kitx.provider-manifest/1');
  }

  // provider
  final provider = doc.getField('provider')!;
  _expectObject(provider, 'manifest.provider');
  _only(provider, const {'id', 'version', 'publisher', 'distribution'}, 'manifest.provider');
  _required(provider, const ['id', 'version', 'publisher', 'distribution'], 'manifest.provider');
  final providerId = _str(provider, 'id', 'manifest.provider');
  if (!_providerIdPattern.hasMatch(providerId)) {
    throw KitxException('invalid_argument', message: 'manifest.provider.id is not a valid provider id');
  }
  final providerVersion = _str(provider, 'version', 'manifest.provider');
  if (!_semverPattern.hasMatch(providerVersion)) {
    throw KitxException('invalid_argument', message: 'manifest.provider.version is not SemVer 2.0.0');
  }

  final publisher = provider.getField('publisher')!;
  _expectObject(publisher, 'manifest.provider.publisher');
  _only(publisher, const {'kind', 'id'}, 'manifest.provider.publisher');
  _required(publisher, const ['kind', 'id'], 'manifest.provider.publisher');
  final pubKind = _str(publisher, 'kind', 'manifest.provider.publisher');
  if (!const ['repository', 'account', 'organization', 'builtin'].contains(pubKind)) {
    throw KitxException('invalid_argument', message: 'manifest.provider.publisher.kind is invalid');
  }
  final pubId = _str(publisher, 'id', 'manifest.provider.publisher');
  if (pubId.isEmpty || pubId.length > 128) {
    throw KitxException('invalid_argument', message: 'manifest.provider.publisher.id must be 1..128 characters');
  }

  final distribution = provider.getField('distribution')!;
  _expectObject(distribution, 'manifest.provider.distribution');
  _only(distribution, const {'kind', 'path', 'packageDigest'}, 'manifest.provider.distribution');
  _required(distribution, const ['kind'], 'manifest.provider.distribution');
  final distKind = _str(distribution, 'kind', 'manifest.provider.distribution');
  if (!const ['in_repo', 'kxp', 'builtin'].contains(distKind)) {
    throw KitxException('invalid_argument', message: 'manifest.provider.distribution.kind is invalid');
  }
  _optStr(distribution, 'path', 'manifest.provider.distribution', maxLength: 512);
  final packageDigest = _optStr(distribution, 'packageDigest', 'manifest.provider.distribution');
  if (packageDigest != null && !kitxIsSha256Digest(packageDigest)) {
    throw KitxException('invalid_argument', message: 'manifest.provider.distribution.packageDigest must be sha256:<64 hex>');
  }
  if (distKind == 'kxp' && packageDigest == null) {
    throw KitxException('invalid_argument', message: 'kxp distribution requires packageDigest');
  }

  // provides
  final provides = doc.getField('provides')!;
  if (!provides.isArray || provides.items!.isEmpty) {
    throw KitxException('invalid_argument', message: 'manifest.provides must be a non-empty array');
  }
  final providedKeys = <String>{};
  for (final p in provides.items!) {
    _expectObject(p, 'manifest.provides[]');
    _only(p, const {'capability', 'major', 'minor', 'contractDigest'}, 'manifest.provides[]');
    _required(p, const ['capability', 'major', 'contractDigest'], 'manifest.provides[]');
    final cap = _str(p, 'capability', 'manifest.provides[]');
    if (!_providerIdPattern.hasMatch(cap)) {
      throw KitxException('invalid_argument', message: 'manifest.provides[].capability is invalid');
    }
    final major = _int(p, 'major', 'manifest.provides[]', min: 1);
    _optInt(p, 'minor', 'manifest.provides[]', min: 0);
    final digest = _str(p, 'contractDigest', 'manifest.provides[]');
    if (!kitxIsSha256Digest(digest)) {
      throw KitxException('invalid_argument', message: 'manifest.provides[].contractDigest must be sha256:<64 lowercase hex>');
    }
    final key = cap + '@' + major.toString();
    if (!providedKeys.add(key)) {
      throw KitxException('invalid_argument', message: 'manifest.provides repeats capability@major: ' + key);
    }
    final contract = contracts.lookupExact(cap, major);
    if (contract == null) {
      throw KitxException('invalid_argument', message: 'manifest.provides references an unknown local contract: ' + key);
    }
    if (contract.digest != digest) {
      throw KitxException('invalid_argument', message: 'contractDigest mismatch for ' + key);
    }
  }

  // requires
  final requires = doc.getField('requires')!;
  _expectObject(requires, 'manifest.requires');
  _only(requires, const {'capabilities', 'permissions'}, 'manifest.requires');
  final reqCaps = requires.getField('capabilities');
  if (reqCaps != null) {
    if (!reqCaps.isArray) throw KitxException('invalid_argument', message: 'manifest.requires.capabilities must be an array');
    for (final c in reqCaps.items!) {
      if (!c.isString || !_capRefPattern.hasMatch(c.text!)) {
        throw KitxException('invalid_argument', message: 'manifest.requires.capabilities item is not <capability>@<major>');
      }
    }
  }
  final reqPerms = requires.getField('permissions');
  if (reqPerms != null) {
    if (!reqPerms.isArray) throw KitxException('invalid_argument', message: 'manifest.requires.permissions must be an array');
    for (final p in reqPerms.items!) {
      _expectObject(p, 'manifest.requires.permissions[]');
      _only(p, const {'scope', 'resource'}, 'manifest.requires.permissions[]');
      _required(p, const ['scope'], 'manifest.requires.permissions[]');
      _str(p, 'scope', 'manifest.requires.permissions[]');
      _optStr(p, 'resource', 'manifest.requires.permissions[]', maxLength: 512);
    }
  }

  // runtime
  final runtime = doc.getField('runtime')!;
  _expectObject(runtime, 'manifest.runtime');
  _only(runtime, const {'kind', 'entry', 'adapterVersion'}, 'manifest.runtime');
  _required(runtime, const ['kind', 'adapterVersion'], 'manifest.runtime');
  final runtimeKind = _str(runtime, 'kind', 'manifest.runtime');
  if (!const ['rust-native', 'dotnet', 'python', 'wasm'].contains(runtimeKind)) {
    throw KitxException('lifecycle.unsupported_operation', message: 'manifest.runtime.kind is not supported: ' + runtimeKind);
  }
  _optStr(runtime, 'entry', 'manifest.runtime', maxLength: 512);
  final adapterVersion = _str(runtime, 'adapterVersion', 'manifest.runtime');
  if (!RegExp(r'^[1-9][0-9]*$').hasMatch(adapterVersion)) {
    throw KitxException('invalid_argument', message: 'manifest.runtime.adapterVersion must be a positive integer string');
  }

  // platform
  final platform = doc.getField('platform')!;
  _expectObject(platform, 'manifest.platform');
  _only(platform, const {'os', 'arch'}, 'manifest.platform');
  _required(platform, const ['os', 'arch'], 'manifest.platform');
  void checkEnumArray(String field, List<String> allowed) {
    final v = platform.getField(field)!;
    if (!v.isArray || v.items!.isEmpty) {
      throw KitxException('invalid_argument', message: 'manifest.platform.' + field + ' must be a non-empty array');
    }
    final seen = <String>{};
    for (final item in v.items!) {
      if (!item.isString || !allowed.contains(item.text)) {
        throw KitxException('invalid_argument', message: 'manifest.platform.' + field + ' contains an invalid value');
      }
      if (!seen.add(item.text!)) {
        throw KitxException('invalid_argument', message: 'manifest.platform.' + field + ' contains duplicates');
      }
    }
  }
  checkEnumArray('os', const ['windows', 'linux', 'macos', 'android', 'ios']);
  checkEnumArray('arch', const ['x86_64', 'aarch64', 'x86', 'armv7']);

  // trust
  final trust = doc.getField('trust')!;
  _expectObject(trust, 'manifest.trust');
  _only(trust, const {'level', 'justification'}, 'manifest.trust');
  _required(trust, const ['level'], 'manifest.trust');
  final trustLevel = _str(trust, 'level', 'manifest.trust');
  if (!const ['restricted', 'isolated', 'trusted'].contains(trustLevel)) {
    throw KitxException('invalid_argument', message: 'manifest.trust.level is invalid');
  }
  final justification = _optStr(trust, 'justification', 'manifest.trust', maxLength: 1024);
  if (trustLevel == 'trusted' && (justification == null || justification.isEmpty)) {
    throw KitxException('invalid_argument', message: 'trusted trust level requires a justification');
  }

  // limits
  final limits = doc.getField('limits')!;
  _expectObject(limits, 'manifest.limits');
  _only(limits, const {'maxConcurrency', 'memoryMiB', 'cpuMs', 'gpuMemoryMiB'}, 'manifest.limits');
  _optInt(limits, 'maxConcurrency', 'manifest.limits', min: 1);
  _optInt(limits, 'memoryMiB', 'manifest.limits', min: 1);
  _optInt(limits, 'cpuMs', 'manifest.limits', min: 1);
  _optInt(limits, 'gpuMemoryMiB', 'manifest.limits', min: 1);

  // lifecycle（可选）
  final lifecycle = doc.getField('lifecycle');
  if (lifecycle != null) {
    _expectObject(lifecycle, 'manifest.lifecycle');
    _only(lifecycle, const {'startMode', 'readyTimeoutMs', 'stopTimeoutMs', 'healthCheck'}, 'manifest.lifecycle');
    final sm = lifecycle.getField('startMode');
    if (sm != null && (!sm.isString || !const ['in_process', 'child_process'].contains(sm.text))) {
      throw KitxException('invalid_argument', message: 'manifest.lifecycle.startMode is invalid');
    }
    _optInt(lifecycle, 'readyTimeoutMs', 'manifest.lifecycle', min: 1);
    _optInt(lifecycle, 'stopTimeoutMs', 'manifest.lifecycle', min: 0);
    final hc = lifecycle.getField('healthCheck');
    if (hc != null) {
      _expectObject(hc, 'manifest.lifecycle.healthCheck');
      _only(hc, const {'capability', 'intervalMs'}, 'manifest.lifecycle.healthCheck');
      final cap = hc.getField('capability');
      if (cap != null && !cap.isString) throw KitxException('invalid_argument', message: 'healthCheck.capability must be a string');
      _optInt(hc, 'intervalMs', 'manifest.lifecycle.healthCheck', min: 100);
    }
  }

  // flags（schema 要求存在，但内部字段都可选）
  final flags = doc.getField('flags')!;
  _expectObject(flags, 'manifest.flags');
  _only(flags, const {'testOnly', 'deprecated', 'experimental', 'replacedBy'}, 'manifest.flags');
  for (final name in const ['testOnly', 'deprecated', 'experimental']) {
    final v = flags.getField(name);
    if (v != null && !v.isBool) {
      throw KitxException('invalid_argument', message: 'manifest.flags.' + name + ' must be a boolean');
    }
  }
  _optStr(flags, 'replacedBy', 'manifest.flags', maxLength: 256);
}
