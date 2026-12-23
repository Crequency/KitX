// KitX Standard · Dart SDK
// Capability Contract 校验（spec/04 + spec/03 §7.3 顺序）与本地契约仓库（三态解析）。

import 'dart:io';

import 'errors.dart';
import 'json.dart';
import 'ktm.dart';

final RegExp _capabilityPattern = RegExp(r'^kitx(\.[a-z]([a-z0-9-]*[a-z0-9])?)+$');
final RegExp _nameRefPattern = RegExp(r'^kitx(\.[A-Za-z][A-Za-z0-9]*)+$');

class ContractSemantics {
  final String effects;
  final String idempotency;
  final String cancellation;
  final String concurrency;
  final String approval;
  final String cost;
  final String restore;
  final bool deterministic;
  final int defaultDeadlineMs;
  final int maxDeadlineMs;

  const ContractSemantics({
    required this.effects,
    required this.idempotency,
    required this.cancellation,
    required this.concurrency,
    required this.approval,
    required this.cost,
    required this.restore,
    required this.deterministic,
    required this.defaultDeadlineMs,
    required this.maxDeadlineMs,
  });
}

class CapabilityContract {
  final JsonNode document;
  final String capability;
  final int major;
  final int minor;
  final String status;
  final String summary;
  final KtmRecord request;
  final KtmRecord response;
  final KtmTypeRegistry registry;
  final Map<String, KtmType> namedTypes;
  final List<String> errors;
  final ContractSemantics semantics;
  final String digest;

  const CapabilityContract({
    required this.document,
    required this.capability,
    required this.major,
    required this.minor,
    required this.status,
    required this.summary,
    required this.request,
    required this.response,
    required this.registry,
    required this.namedTypes,
    required this.errors,
    required this.semantics,
    required this.digest,
  });

  String get capabilityRef => capability + '@' + major.toString();
}

String _reqString(JsonNode obj, String name) {
  final v = obj.getField(name);
  if (v == null) throw KitxException('invalid_argument', message: 'contract is missing required field: ' + name);
  if (!v.isString) throw KitxException('invalid_argument', message: 'contract.' + name + ' must be a string');
  return v.text!;
}

String? _optString(JsonNode obj, String name) {
  final v = obj.getField(name);
  if (v == null) return null;
  if (!v.isString) throw KitxException('invalid_argument', message: 'contract.' + name + ' must be a string');
  return v.text!;
}

int _reqInt(JsonNode obj, String name, {int min = 0}) {
  final v = obj.getField(name);
  if (v == null) throw KitxException('invalid_argument', message: 'contract is missing required field: ' + name);
  if (!v.isNumber || !isPlainJsonIntegerLexeme(v.text!)) {
    throw KitxException('invalid_argument', message: 'contract.' + name + ' must be an integer');
  }
  final n = int.tryParse(v.text!);
  if (n == null || n < min) {
    throw KitxException('invalid_argument', message: 'contract.' + name + ' is out of range');
  }
  return n;
}

bool _hasOnlyKeys(JsonNode obj, Set<String> allowed) {
  for (final entry in obj.entries!) {
    if (!allowed.contains(entry.name)) return false;
  }
  return true;
}

ContractSemantics _parseSemantics(JsonNode node) {
  if (!node.isObject) {
    throw KitxException('invalid_argument', message: 'contract.semantics must be an object');
  }
  String enumValue(String name, List<String> allowed, String fallback) {
    final v = node.getField(name);
    if (v == null) return fallback;
    if (!v.isString || !allowed.contains(v.text)) {
      throw KitxException('invalid_argument', message: 'contract.semantics.' + name + ' has an invalid value');
    }
    return v.text!;
  }

  int intValue(String name, int fallback) {
    final v = node.getField(name);
    if (v == null) return fallback;
    if (!v.isNumber || !isPlainJsonIntegerLexeme(v.text!)) {
      throw KitxException('invalid_argument', message: 'contract.semantics.' + name + ' must be an integer');
    }
    final n = int.tryParse(v.text!);
    if (n == null || n < 1) {
      throw KitxException('invalid_argument', message: 'contract.semantics.' + name + ' must be a positive integer');
    }
    return n;
  }

  bool boolValue(String name, bool fallback) {
    final v = node.getField(name);
    if (v == null) return fallback;
    if (!v.isBool) {
      throw KitxException('invalid_argument', message: 'contract.semantics.' + name + ' must be a boolean');
    }
    return v.booleanValue;
  }

  final effects = enumValue('effects', const ['pure', 'reads', 'writes', 'external', 'destructive'], 'pure');
  final idempotency = enumValue('idempotency', const ['natural', 'caller_key', 'none'], 'none');
  final cancellation = enumValue('cancellation', const ['immediate', 'cooperative', 'none'], 'cooperative');
  final concurrency = enumValue('concurrency', const ['any', 'single_per_subject', 'single_per_resource'], 'any');
  final approval = enumValue('approval', const ['never', 'optional', 'required'], 'never');
  final cost = enumValue('cost', const ['free', 'metered'], 'free');
  final restore = enumValue('restore', const ['none', 'snapshot', 'trash', 'compensate'], 'none');
  final deterministic = boolValue('deterministic', true);
  final defaultDeadlineMs = intValue('defaultDeadlineMs', 10000);
  final maxDeadlineMs = intValue('maxDeadlineMs', 300000);
  if (defaultDeadlineMs > maxDeadlineMs) {
    throw KitxException('invalid_argument', message: 'semantics.defaultDeadlineMs exceeds maxDeadlineMs');
  }
  return ContractSemantics(
    effects: effects,
    idempotency: idempotency,
    cancellation: cancellation,
    concurrency: concurrency,
    approval: approval,
    cost: cost,
    restore: restore,
    deterministic: deterministic,
    defaultDeadlineMs: defaultDeadlineMs,
    maxDeadlineMs: maxDeadlineMs,
  );
}

/// 解析并校验一份 Capability Contract 文档（subject=contract 的唯一入口，不做外部文件解析）。
CapabilityContract parseCapabilityContract(JsonNode doc) {
  if (!doc.isObject) {
    throw KitxException('invalid_argument', message: 'contract document must be an object');
  }

  // §7.3 1：保留类型识别先于 schema 与摘要。仅扫描类型表达式位点，避免误伤 examples 数据。
  final reqRaw = doc.getField('request');
  final respRaw = doc.getField('response');
  final typesRaw = doc.getField('types');
  if (reqRaw != null) kitxScanReservedTypes(reqRaw);
  if (respRaw != null) kitxScanReservedTypes(respRaw);
  if (typesRaw != null && typesRaw.isArray) {
    for (final t in typesRaw.items!) {
      if (t.isObject) {
        final tt = t.getField('type');
        if (tt != null) kitxScanReservedTypes(tt);
      }
    }
  }

  // §7.3 2：契约 schema（open 顶层：忽略未知字段）。
  for (final name in const [
    'schema', 'capability', 'major', 'minor', 'status', 'summary', 'request', 'response',
    'errors', 'semantics', 'examples', 'digest',
  ]) {
    if (!doc.hasField(name)) {
      throw KitxException('invalid_argument', message: 'contract is missing required field: ' + name);
    }
  }
  final schema = doc.getField('schema')!;
  if (!schema.isString || schema.text != 'kitx.capability-contract/1') {
    throw KitxException('invalid_argument', message: 'contract.schema must be kitx.capability-contract/1');
  }
  final capability = _reqString(doc, 'capability');
  if (!_capabilityPattern.hasMatch(capability)) {
    throw KitxException('invalid_argument', message: 'contract.capability is not a valid capability id');
  }
  final major = _reqInt(doc, 'major', min: 1);
  final minor = _reqInt(doc, 'minor', min: 0);
  final status = _reqString(doc, 'status');
  if (!const ['draft', 'stable', 'deprecated', 'removed'].contains(status)) {
    throw KitxException('invalid_argument', message: 'contract.status is invalid');
  }
  final summary = _reqString(doc, 'summary');
  if (summary.isEmpty || summary.length > 200) {
    throw KitxException('invalid_argument', message: 'contract.summary must be 1..200 characters');
  }
  final description = _optString(doc, 'description');
  if (description != null && description.length > 8192) {
    throw KitxException('invalid_argument', message: 'contract.description exceeds 8192 characters');
  }

  // 先解析全部 types（命名类型表）。
  final registry = kitxCoreTypeRegistry();
  final namedTypes = <String, KtmType>{};
  final parser = KtmTypeParser(registry);
  if (typesRaw != null) {
    if (!typesRaw.isArray) {
      throw KitxException('invalid_argument', message: 'contract.types must be an array');
    }
    for (final tNode in typesRaw.items!) {
      if (!tNode.isObject) {
        throw KitxException('invalid_argument', message: 'contract.types entries must be objects');
      }
      if (!_hasOnlyKeys(tNode, const {'name', 'type'})) {
        throw KitxException('invalid_argument', message: 'contract.types entry has unexpected fields');
      }
      final nameNode = tNode.getField('name');
      final typeNode = tNode.getField('type');
      if (nameNode == null || !nameNode.isString || typeNode == null) {
        throw KitxException('invalid_argument', message: 'contract.types entry requires name and type');
      }
      final name = nameNode.text!;
      if (!_nameRefPattern.hasMatch(name) ||
          !(name.startsWith(capability + '.') || name.startsWith('kitx.core.'))) {
        throw KitxException('invalid_argument', message: 'contract type name is invalid or outside its capability: ' + name);
      }
      if (namedTypes.containsKey(name)) {
        throw KitxException('invalid_argument', message: 'duplicate named type: ' + name);
      }
      final parsed = parser.parse(typeNode);
      namedTypes[name] = parsed;
      registry.namedTypes[name] = parsed;
    }
  }

  // request / response 必须是 record（可经 ref 指向 record；optional 包 record 不算根 record）。
  KtmRecord resolveRootRecord(KtmType t) {
    var x = t;
    while (x is KtmRef) {
      final next = registry.lookup(x.name);
      if (next == null) {
        throw KitxException('invalid_argument', message: 'unresolved type reference: ' + x.name);
      }
      x = next;
    }
    if (x is KtmRecord) return x;
    throw KitxException('invalid_argument', message: 'contract request/response root must be a record type');
  }

  if (reqRaw == null || respRaw == null) {
    throw KitxException('invalid_argument', message: 'contract requires request and response');
  }
  final requestType = parser.parse(reqRaw);
  final responseType = parser.parse(respRaw);
  final requestRecord = resolveRootRecord(requestType);
  final responseRecord = resolveRootRecord(responseType);

  // errors：只允许两项。
  final errorsNode = doc.getField('errors')!;
  if (!errorsNode.isArray) {
    throw KitxException('invalid_argument', message: 'contract.errors must be an array');
  }
  final errors = <String>[];
  final errorSeen = <String>{};
  for (final item in errorsNode.items!) {
    if (!item.isString || !kitxDeclarableInContract.contains(item.text)) {
      throw KitxException('invalid_argument', message: 'contract.errors may only declare invalid_argument and execution_failed');
    }
    if (!errorSeen.add(item.text!)) {
      throw KitxException('invalid_argument', message: 'contract.errors contains duplicates');
    }
    errors.add(item.text!);
  }

  // semantics：必填对象；缺字段按默认值；按 schema 收紧值域。
  final semantics = _parseSemantics(doc.getField('semantics')!);

  // permissions
  final permissionsNode = doc.getField('permissions');
  if (permissionsNode != null) {
    if (!permissionsNode.isArray) {
      throw KitxException('invalid_argument', message: 'contract.permissions must be an array');
    }
    for (final p in permissionsNode.items!) {
      if (!p.isObject || !_hasOnlyKeys(p, const {'scope', 'resource', 'reason'})) {
        throw KitxException('invalid_argument', message: 'contract.permissions item has invalid shape');
      }
      final scope = p.getField('scope');
      if (scope == null || !scope.isString || !RegExp(r'^[a-z][a-z0-9]*(\.[a-z][a-z0-9]*)+$').hasMatch(scope.text!)) {
        throw KitxException('invalid_argument', message: 'contract.permissions[].scope is invalid');
      }
      final resource = p.getField('resource');
      if (resource != null && (!resource.isString || resource.text!.length > 512)) {
        throw KitxException('invalid_argument', message: 'contract.permissions[].resource is invalid');
      }
      final reason = p.getField('reason');
      if (reason != null && (!reason.isString || reason.text!.length > 200)) {
        throw KitxException('invalid_argument', message: 'contract.permissions[].reason is invalid');
      }
    }
  }

  // resources
  final resourcesNode = doc.getField('resources');
  if (resourcesNode != null) {
    if (!resourcesNode.isArray) {
      throw KitxException('invalid_argument', message: 'contract.resources must be an array');
    }
    for (final r in resourcesNode.items!) {
      if (!r.isObject || !_hasOnlyKeys(r, const {'role', 'kind', 'mediaType', 'immutable', 'ttlMs'})) {
        throw KitxException('invalid_argument', message: 'contract.resources item has invalid shape');
      }
      final role = r.getField('role');
      if (role == null || !role.isString || !const ['consumes', 'produces'].contains(role.text)) {
        throw KitxException('invalid_argument', message: 'contract.resources[].role is invalid');
      }
      final kind = r.getField('kind');
      if (kind == null || !kind.isString || !RegExp(r'^[a-z][a-z0-9_]*$').hasMatch(kind.text!)) {
        throw KitxException('invalid_argument', message: 'contract.resources[].kind is invalid');
      }
      final mediaType = r.getField('mediaType');
      if (mediaType == null || !mediaType.isString || mediaType.text!.length > 255) {
        throw KitxException('invalid_argument', message: 'contract.resources[].mediaType is invalid');
      }
      final immutable = r.getField('immutable');
      if (immutable != null && !immutable.isBool) {
        throw KitxException('invalid_argument', message: 'contract.resources[].immutable must be boolean');
      }
      final ttl = r.getField('ttlMs');
      if (ttl != null && (!ttl.isNumber || !isPlainJsonIntegerLexeme(ttl.text!) || BigInt.parse(ttl.text!) < BigInt.zero)) {
        throw KitxException('invalid_argument', message: 'contract.resources[].ttlMs must be a non-negative integer');
      }
    }
  }

  // examples：schema 形状（minItems 2；每项恰有 response xor error）。
  final examplesNode = doc.getField('examples')!;
  if (!examplesNode.isArray || examplesNode.items!.length < 2) {
    throw KitxException('invalid_argument', message: 'contract.examples must have at least 2 entries');
  }
  var successCount = 0;
  var failureCount = 0;
  for (final ex in examplesNode.items!) {
    if (!ex.isObject || !_hasOnlyKeys(ex, const {'name', 'request', 'response', 'error', 'description'})) {
      throw KitxException('invalid_argument', message: 'contract.examples item has invalid shape');
    }
    final name = ex.getField('name');
    if (name == null || !name.isString || !RegExp(r'^[a-z0-9][a-z0-9-]{0,63}$').hasMatch(name.text!)) {
      throw KitxException('invalid_argument', message: 'contract.examples[].name is invalid');
    }
    final request = ex.getField('request');
    if (request == null || !request.isObject) {
      throw KitxException('invalid_argument', message: 'contract.examples[].request must be an object');
    }
    final hasResponse = ex.hasField('response');
    final hasError = ex.hasField('error');
    if (hasResponse == hasError) {
      throw KitxException('invalid_argument', message: 'each example must have exactly one of response or error');
    }
    final description = ex.getField('description');
    if (description != null && (!description.isString || description.text!.length > 500)) {
      throw KitxException('invalid_argument', message: 'contract.examples[].description is invalid');
    }
    if (hasResponse) {
      successCount++;
      final response = ex.getField('response')!;
      if (!response.isObject) {
        throw KitxException('invalid_argument', message: 'contract.examples[].response must be an object');
      }
    } else {
      failureCount++;
      final err = ex.getField('error')!;
      if (!err.isObject) {
        throw KitxException('invalid_argument', message: 'contract.examples[].error must be an object');
      }
      final code = err.getField('code');
      if (code == null || !code.isString) {
        throw KitxException('invalid_argument', message: 'contract.examples[].error.code is required');
      }
      for (final key in const ['layer', 'message']) {
        final v = err.getField(key);
        if (v != null && !v.isString) {
          throw KitxException('invalid_argument', message: 'contract.examples[].error.' + key + ' must be a string');
        }
      }
      final codeText = code.text!;
      final allowed = errors.contains(codeText) || kitxHostProducedContractCodes.contains(codeText);
      if (!allowed) {
        throw KitxException('invalid_argument', message: 'failure example error.code is not declared or host-produced: ' + codeText);
      }
    }
  }
  if (successCount < 1 || failureCount < 1) {
    throw KitxException('invalid_argument', message: 'contract.examples requires at least one success and one failure');
  }

  final digestNode = doc.getField('digest')!;
  if (!digestNode.isString || !kitxIsSha256Digest(digestNode.text!)) {
    throw KitxException('invalid_argument', message: 'contract.digest must be sha256:<64 lowercase hex>');
  }

  // §7.3 3：摘要重算比对（文档自带的 digest 是声明值）。
  final computedDigest = kitxDocumentDigest(doc);
  if (digestNode.text != computedDigest) {
    throw kitxContractMismatch('contract.digest does not match the recomputed contract digest');
  }

  // §7.3 4：语义检查（ref 完整性、union 标签、Json 位置、循环引用）。
  _validateContractTypeSemantics(requestType, registry, namedTypes, true);
  _validateContractTypeSemantics(responseType, registry, namedTypes, true);
  var unionTags = <String>{};
  for (final t in namedTypes.values) {
    _validateContractTypeSemantics(t, registry, namedTypes, true, unionTags: unionTags);
  }
  // request/response 内联的 union 也要收集 tag 唯一性。
  unionTags = <String>{};
  _validateContractTypeSemantics(requestType, registry, namedTypes, true, unionTags: unionTags);
  _validateContractTypeSemantics(responseType, registry, namedTypes, true, unionTags: unionTags);
  for (final t in namedTypes.values) {
    _validateContractTypeSemantics(t, registry, namedTypes, true, unionTags: unionTags);
  }
  for (final name in namedTypes.keys) {
    final stack = <String>{name};
    if (_hasHardCycle(namedTypes[name]!, namedTypes, stack)) {
      throw KitxException('invalid_argument', message: 'named types contain a non-optional reference cycle involving ' + name);
    }
  }

  // 样例作为可执行文档：成功样例的 request/response 必须通过 KTM；失败样例的 request 允许不合法。
  for (final ex in examplesNode.items!) {
    final request = ex.getField('request')!;
    if (ex.hasField('response')) {
      validateKtmValue(requestType, request, registry: registry);
      validateKtmValue(responseType, ex.getField('response')!, registry: registry);
    }
  }

  return CapabilityContract(
    document: doc,
    capability: capability,
    major: major,
    minor: minor,
    status: status,
    summary: summary,
    request: requestRecord,
    response: responseRecord,
    registry: registry,
    namedTypes: namedTypes,
    errors: errors,
    semantics: semantics,
    digest: computedDigest,
  );
}

void _validateContractTypeSemantics(
  KtmType type,
  KtmTypeRegistry registry,
  Map<String, KtmType> namedTypes,
  bool allowJson,
  {Set<String>? unionTags}
) {
  if (type is KtmJsonType) {
    if (!allowJson) throw kitxInvalid('json_not_allowed', 'Json is not allowed in this contract position');
    throw kitxInvalid('json_not_allowed', 'Json type is only allowed in ext/metadata/details, not contract payload types');
  }
  if (type is KtmRef) {
    if (registry.lookup(type.name) == null) {
      throw KitxException('invalid_argument', message: 'dangling type reference: ' + type.name);
    }
    return;
  }
  if (type is KtmPrimitive) return;
  if (type is KtmList) {
    _validateContractTypeSemantics(type.items, registry, namedTypes, allowJson, unionTags: unionTags);
    return;
  }
  if (type is KtmMap) {
    _validateContractTypeSemantics(type.values, registry, namedTypes, allowJson, unionTags: unionTags);
    return;
  }
  if (type is KtmOptional) {
    _validateContractTypeSemantics(type.inner, registry, namedTypes, allowJson, unionTags: unionTags);
    return;
  }
  if (type is KtmRecord) {
    for (final f in type.fields) {
      _validateContractTypeSemantics(f.type, registry, namedTypes, allowJson, unionTags: unionTags);
    }
    return;
  }
  if (type is KtmEnum) return;
  if (type is KtmResourceRefType) return;
  if (type is KtmUnion) {
    if (unionTags != null && !unionTags.add(type.tag)) {
      throw KitxException('invalid_argument', message: 'union tag field name is not unique in the contract: ' + type.tag);
    }
    for (final v in type.variants) {
      var vt = v.type;
      if (vt is KtmOptional) vt = vt.inner;
      while (vt is KtmRef) {
        final resolved = registry.lookup(vt.name);
        if (resolved == null) {
          throw KitxException('invalid_argument', message: 'dangling type reference: ' + vt.name);
        }
        vt = resolved;
        if (vt is KtmOptional) vt = vt.inner;
      }
      if (vt is! KtmRecord) {
        throw KitxException('invalid_argument', message: 'union variant must resolve to a record: ' + v.tag);
      }
      for (final f in vt.fields) {
        if (f.name == type.tag) {
          throw KitxException('invalid_argument', message: 'union tag collides with a variant field: ' + type.tag);
        }
      }
      _validateContractTypeSemantics(v.type, registry, namedTypes, allowJson, unionTags: unionTags);
    }
    return;
  }
}

bool _hasHardCycle(KtmType type, Map<String, KtmType> namedTypes, Set<String> stack) {
  if (type is KtmRef) {
    final target = namedTypes[type.name];
    if (target == null) return false; // core 类型或悬空（悬空已由语义检查处理）
    if (stack.contains(type.name)) return true;
    stack.add(type.name);
    final cyclic = _hasHardCycle(target, namedTypes, stack);
    stack.remove(type.name);
    return cyclic;
  }
  if (type is KtmOptional || type is KtmResourceRefType) return false;
  if (type is KtmRecord) {
    for (final f in type.fields) {
      if (_hasHardCycle(f.type, namedTypes, stack)) return true;
    }
    return false;
  }
  if (type is KtmList) return _hasHardCycle(type.items, namedTypes, stack);
  if (type is KtmMap) return _hasHardCycle(type.values, namedTypes, stack);
  if (type is KtmUnion) {
    for (final v in type.variants) {
      if (_hasHardCycle(v.type, namedTypes, stack)) return true;
    }
  }
  return false;
}

/// 本地契约仓库：<standard>/samples/contracts/<capability>@<major>.contract.json。
/// 三态解析只用于 invocation/result；contract 文档本身不经过这里。
class ContractRepository {
  final String standardDir;
  final Map<String, CapabilityContract> _cache = {};

  ContractRepository(String standardDir) : standardDir = _stripExtendedPrefix(standardDir);

  /// Windows runner 可能传 \\?\ 扩展路径前缀，需要剥离：该前缀会禁用分隔符归一化，
  /// 这里统一剥掉，后续拼接 /samples/contracts 才能被 Directory 正常枚举。
  static String _stripExtendedPrefix(String value) {
    if (value.startsWith(r'\\?\UNC\')) return r'\\' + value.substring(8);
    if (value.startsWith(r'\\?\')) return value.substring(4);
    return value;
  }

  String get contractsDirPath {
    var d = standardDir;
    while (d.endsWith('/') || d.endsWith('\\')) {
      d = d.substring(0, d.length - 1);
    }
    return d + '/samples/contracts';
  }

  static final RegExp _contractFileName = RegExp(r'^(.+)@([1-9][0-9]*)\.contract\.json$');

  List<File> _listContractFiles() {
    final dir = Directory(contractsDirPath);
    try {
      if (!dir.existsSync()) return const [];
      final result = <File>[];
      for (final e in dir.listSync()) {
        if (e is File) result.add(e);
      }
      result.sort((a, b) => a.path.compareTo(b.path));
      return result;
    } on FileSystemException {
      return const [];
    }
  }

  /// 精确查找；文件不存在返回 null。存在但解析/校验失败会抛出对应 KitxException。
  CapabilityContract? lookupExact(String capability, int major) {
    final key = capability + '@' + major.toString();
    final cached = _cache[key];
    if (cached != null) return cached;
    final path = contractsDirPath + '/' + capability + '@' + major.toString() + '.contract.json';
    final file = File(path);
    if (!file.existsSync()) return null;
    JsonNode doc;
    try {
      doc = parseKitxJson(file.readAsStringSync());
    } on JsonParseFailure catch (e) {
      throw KitxException(e.code, reason: e.reason, message: e.message);
    } on FileSystemException catch (e) {
      throw KitxException('internal', message: 'cannot read contract file: ' + e.message);
    }
    final contract = parseCapabilityContract(doc);
    _cache[key] = contract;
    return contract;
  }

  /// 三态解析：精确存在 → 校验；同 capability 的其它 major 存在 → version_not_supported(major_not_supported)；
  /// 该 capability 完全不存在 → capability_unavailable。
  CapabilityContract resolve(String capability, int major) {
    if (!_capabilityPattern.hasMatch(capability)) {
      throw KitxException('invalid_argument', reason: 'constraint_violation', message: 'invalid capability id: ' + capability);
    }
    final exact = lookupExact(capability, major);
    if (exact != null) return exact;
    var otherMajorExists = false;
    for (final file in _listContractFiles()) {
      // 不依赖 File.uri：Windows 的 \\?\ 扩展路径在前缀下 pathSegments 可能为空。
      final full = file.path;
      final slash = full.lastIndexOf(RegExp(r'[\\/]'));
      final name = slash >= 0 ? full.substring(slash + 1) : full;
      final m = _contractFileName.firstMatch(name);
      if (m != null && m.group(1) == capability) {
        otherMajorExists = true;
        break;
      }
    }
    if (otherMajorExists) {
      throw kitxVersionNotSupported('major_not_supported', 'capability exists but requested major is not available: ' + capability + '@' + major.toString());
    }
    throw kitxCapabilityUnavailable('capability is not available: ' + capability + '@' + major.toString());
  }
}
