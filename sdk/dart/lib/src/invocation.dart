// KitX Standard · Dart SDK
// Invocation 请求/结果信封校验（spec/06 + spec/03 §7.1 检查顺序 + spec/12 三态契约解析）。

import 'errors.dart';
import 'json.dart';
import 'ktm.dart';
import 'contract.dart';
import 'error_object.dart';
import 'resource_ref.dart';
import 'scalars.dart';

final RegExp _capabilityIdPattern = RegExp(r'^kitx(\.[a-z]([a-z0-9-]*[a-z0-9])?)+$');
final RegExp _invocationIdPattern = RegExp(r'^inv-[0-9A-HJKMNP-TV-Z]{26}$');
final RegExp _sha256Pattern = RegExp(r'^sha256:[0-9a-f]{64}$');
final RegExp _providerIdPattern = RegExp(r'^kitx(\.[a-z]([a-z0-9-]*[a-z0-9])?)+$');

void _checkProtocolVersion(JsonNode doc) {
  final p = doc.getField('protocol');
  if (p == null) {
    throw kitxProtocol('protocol.error', null, 'frame is missing protocol');
  }
  if (!p.isNumber || !isPlainJsonIntegerLexeme(p.text!)) {
    throw kitxProtocol('protocol.error', null, 'protocol must be the integer 1');
  }
  if (p.text != '1') {
    throw kitxProtocol('protocol.version_unsupported', null, 'protocol version is not supported; this node speaks protocol 1');
  }
}

bool _isIntNode(JsonNode v) => v.isNumber && isPlainJsonIntegerLexeme(v.text!);

int _requirePositiveInt(JsonNode obj, String name, String where) {
  final v = obj.getField(name);
  if (v == null) throw KitxException('invalid_argument', reason: 'missing', message: where + '.' + name + ' is required');
  if (!_isIntNode(v)) throw kitxTypeMismatch(where + '.' + name + ' must be an integer');
  final n = int.tryParse(v.text!);
  if (n == null || n < 1) throw kitxOutOfRange(where + '.' + name + ' must be >= 1');
  return n;
}

int? _optNonNegativeInt(JsonNode obj, String name, String where) {
  final v = obj.getField(name);
  if (v == null) return null;
  if (!_isIntNode(v)) throw kitxTypeMismatch(where + '.' + name + ' must be an integer');
  final n = int.tryParse(v.text!);
  if (n == null || n < 0) throw kitxOutOfRange(where + '.' + name + ' must be >= 0');
  return n;
}

void _validatePrincipal(JsonNode node, {String where = 'principal'}) {
  if (!node.isObject) throw kitxTypeMismatch(where + ' must be an object');
  for (final e in node.entries!) {
    if (!const {'kind', 'id', 'accountId', 'deviceId', 'onBehalfOf'}.contains(e.name)) {
      throw kitxUnknownField(e.name);
    }
  }
  final kind = node.getField('kind');
  final id = node.getField('id');
  if (kind == null) throw kitxMissing(where + '.kind is required', field: 'kind');
  if (id == null) throw kitxMissing(where + '.id is required', field: 'id');
  if (!kind.isString || !const [
    'account', 'device', 'local_user', 'provider_instance', 'workflow_instance', 'agent_session',
  ].contains(kind.text)) {
    throw kitxTypeMismatch(where + '.kind is invalid');
  }
  if (!id.isString || id.text!.isEmpty || id.text!.length > 128) {
    throw kitxTypeMismatch(where + '.id must be 1..128 characters');
  }
  for (final name in const ['accountId', 'deviceId']) {
    final v = node.getField(name);
    if (v != null && (!v.isString || v.text!.length > 128)) {
      throw kitxTypeMismatch(where + '.' + name + ' must be a string <= 128');
    }
  }
  final beh = node.getField('onBehalfOf');
  if (beh != null) {
    if (beh.isNull) throw kitxNullNotAllowed(where + '.onBehalfOf must not be null');
    _validatePrincipal(beh, where: where + '.onBehalfOf');
  }
}

void _validateBudget(JsonNode node, {String where = 'params.budget'}) {
  if (!node.isObject) throw kitxTypeMismatch(where + ' must be an object');
  for (final e in node.entries!) {
    if (!const {'maxCalls', 'maxDepth', 'maxBytes', 'costUnits'}.contains(e.name)) {
      throw kitxUnknownField(e.name);
    }
  }
  final maxCalls = _optNonNegativeInt(node, 'maxCalls', where);
  if (maxCalls == null) {
    // 可选，缺省 0。
  }
  final maxDepthNode = node.getField('maxDepth');
  if (maxDepthNode != null) {
    if (!_isIntNode(maxDepthNode)) throw kitxTypeMismatch(where + '.maxDepth must be an integer');
    final n = int.tryParse(maxDepthNode.text!);
    if (n == null || n < 1) throw kitxOutOfRange(where + '.maxDepth must be >= 1');
  }
  _optNonNegativeInt(node, 'maxBytes', where);
  _optNonNegativeInt(node, 'costUnits', where);
}

void _validateBindingRequest(JsonNode node, {String where = 'params.binding'}) {
  if (!node.isObject) throw kitxTypeMismatch(where + ' must be an object');
  for (final e in node.entries!) {
    if (!const {'policy', 'providerId', 'providerVersion', 'contractDigest'}.contains(e.name)) {
      throw kitxUnknownField(e.name);
    }
  }
  final policy = node.getField('policy');
  if (policy != null && (!policy.isString || !const {'pinned', 'compatible', 'dynamic'}.contains(policy.text))) {
    throw kitxTypeMismatch(where + '.policy is invalid');
  }
  final providerId = node.getField('providerId');
  if (providerId != null && (!providerId.isString || !_providerIdPattern.hasMatch(providerId.text!))) {
    throw kitxTypeMismatch(where + '.providerId is invalid');
  }
  final providerVersion = node.getField('providerVersion');
  if (providerVersion != null && !providerVersion.isString) {
    throw kitxTypeMismatch(where + '.providerVersion must be a string');
  }
  final contractDigest = node.getField('contractDigest');
  if (contractDigest != null && (!contractDigest.isString || !_sha256Pattern.hasMatch(contractDigest.text!))) {
    throw kitxTypeMismatch(where + '.contractDigest must be sha256:<64 hex>');
  }
}

void _validateInvokeParams(JsonNode params, ContractRepository contracts) {
  if (!params.isObject) throw kitxProtocol('protocol.error', null, 'invoke.params must be an object');

  // 0.6 别名：内联 @major 与独立 major 的一致性。
  final capNode = params.getField('capability');
  if (capNode == null) throw kitxMissing('params.capability is required', field: 'capability');
  if (!capNode.isString) throw kitxTypeMismatch('params.capability must be a string');
  var capability = capNode.text!;
  final at = capability.lastIndexOf('@');
  String? inlineMajor;
  if (at >= 0) {
    inlineMajor = capability.substring(at + 1);
    capability = capability.substring(0, at);
    if (!RegExp(r'^[1-9][0-9]*$').hasMatch(inlineMajor)) {
      throw kitxTypeMismatch('inline @major must be a positive decimal integer');
    }
  }
  final majorNode = params.getField('major');
  String? majorText;
  if (majorNode != null) {
    if (!_isIntNode(majorNode)) throw kitxTypeMismatch('params.major must be an integer');
    majorText = majorNode.text!;
    if (inlineMajor != null && inlineMajor != majorText) {
      throw kitxProtocol('protocol.error', null, 'inline @major conflicts with params.major');
    }
  } else if (inlineMajor != null) {
    majorText = inlineMajor;
  } else {
    throw kitxMissing('params.major is required', field: 'major');
  }
  if (!_capabilityIdPattern.hasMatch(capability)) {
    throw kitxTypeMismatch('params.capability is not a valid capability id');
  }
  final major = int.tryParse(majorText);
  if (major == null || major < 1) throw kitxOutOfRange('params.major must be a positive integer');

  // 0.6 别名：input 与 params 同时出现必须 protocol.error。
  final hasInput = params.hasField('input');
  final hasParamsAlias = params.hasField('params');
  if (hasInput && hasParamsAlias) {
    throw kitxProtocol('protocol.error', null, 'params.input and legacy params.params must not both be present');
  }
  final JsonNode? input = hasInput ? params.getField('input') : (hasParamsAlias ? params.getField('params') : null);
  if (input == null) throw kitxMissing('params.input is required', field: 'input');

  // 0.7 信封参数冲突：timeoutMs 与 deadline 同时出现即拒绝（不判断是否等价）。
  if (params.hasField('timeoutMs') && params.hasField('deadline')) {
    throw kitxInvalid('constraint_violation', 'params.timeoutMs and params.deadline are mutually exclusive');
  }

  // 0.8–0.9 契约三态解析；0.10 期望摘要比对。
  final contract = contracts.resolve(capability, major);
  final expected = params.getField('expectedContractDigest');
  if (expected != null) {
    if (!expected.isString || !_sha256Pattern.hasMatch(expected.text!)) {
      throw kitxTypeMismatch('params.expectedContractDigest must be sha256:<64 lowercase hex>');
    }
    if (expected.text != contract.digest) {
      throw kitxContractMismatch('expectedContractDigest does not match the resolved contract');
    }
  }

  // 信封其余字段（open：忽略未声明参数）。
  final timeoutMs = params.getField('timeoutMs');
  if (timeoutMs != null) {
    if (!_isIntNode(timeoutMs)) throw kitxTypeMismatch('params.timeoutMs must be an integer');
    final n = int.tryParse(timeoutMs.text!);
    if (n == null || n < 1) throw kitxOutOfRange('params.timeoutMs must be >= 1');
  }
  final deadline = params.getField('deadline');
  if (deadline != null) {
    if (!deadline.isString) throw kitxTypeMismatch('params.deadline must be a DateTime string');
    kitxParseDateTimeString(deadline.text!, granularity: 'ns', path: 'params.deadline');
  }
  final principal = params.getField('principal');
  if (principal != null) {
    if (principal.isNull) throw kitxNullNotAllowed('params.principal must not be null');
    _validatePrincipal(principal, where: 'params.principal');
  }
  final budget = params.getField('budget');
  if (budget != null) {
    if (budget.isNull) throw kitxNullNotAllowed('params.budget must not be null');
    _validateBudget(budget);
  }
  final binding = params.getField('binding');
  if (binding != null) {
    if (binding.isNull) throw kitxNullNotAllowed('params.binding must not be null');
    _validateBindingRequest(binding);
  }
  final idempotencyKey = params.getField('idempotencyKey');
  if (idempotencyKey != null) {
    if (!idempotencyKey.isString) throw kitxTypeMismatch('params.idempotencyKey must be a string');
    if (idempotencyKey.text!.isEmpty || idempotencyKey.text!.length > 128) {
      throw kitxTypeMismatch('params.idempotencyKey must be 1..128 characters');
    }
  }
  final traceId = params.getField('traceId');
  if (traceId != null) {
    if (!traceId.isString || traceId.text!.isEmpty || traceId.text!.length > 128) {
      throw kitxTypeMismatch('params.traceId must be a string of 1..128 characters');
    }
  }
  final parent = params.getField('parentInvocationId');
  if (parent != null) {
    if (parent.isNull) {
      // 信封示例允许 null，表示没有父调用。
    } else if (!parent.isString || parent.text!.isEmpty) {
      throw kitxTypeMismatch('params.parentInvocationId must be a string or null');
    }
  }

  // 载荷按契约 request 校验（先形态后范围；null 在阶段 2）。
  validateKtmValue(contract.request, input, registry: contract.registry, path: 'params.input');

  // 幂等键合法性由契约 semantics 决定。
  if (idempotencyKey != null && contract.semantics.idempotency == 'none') {
    throw kitxInvalid('idempotency_unsupported', 'contract idempotency=none does not allow idempotencyKey');
  }
  if (contract.semantics.idempotency == 'caller_key' &&
      (contract.semantics.effects == 'external' || contract.semantics.effects == 'destructive') &&
      idempotencyKey == null) {
    throw kitxInvalid('idempotency_unsupported', 'caller_key idempotency for external/destructive effects requires idempotencyKey');
  }
}

void _requireExactlyOne(JsonNode params, String a, String b) {
  final hasA = params.hasField(a);
  final hasB = params.hasField(b);
  if (hasA == hasB) {
    throw kitxInvalid('constraint_violation', 'exactly one of ' + a + ' and ' + b + ' must be present');
  }
}

void _validateNonInvokeMethod(JsonNode doc, String method) {
  final params = doc.getField('params');
  switch (method) {
    case 'cancel':
      if (params == null || !params.isObject) throw kitxTypeMismatch('params must be an object');
      for (final e in params.entries!) {
        if (e.name != 'requestId' && e.name != 'invocationId') throw kitxUnknownField(e.name);
      }
      _requireExactlyOne(params, 'requestId', 'invocationId');
      final requestId = params.getField('requestId');
      if (requestId != null && (!requestId.isString || requestId.text!.isEmpty || requestId.text!.length > 128)) {
        throw kitxTypeMismatch('params.requestId must be 1..128 characters');
      }
      final invocationId = params.getField('invocationId');
      if (invocationId != null && (!invocationId.isString || !_invocationIdPattern.hasMatch(invocationId.text!))) {
        throw kitxTypeMismatch('params.invocationId is not inv-<26 Crockford Base32>');
      }
      return;
    case 'status':
      if (params == null || !params.isObject) throw kitxTypeMismatch('params must be an object');
      for (final e in params.entries!) {
        if (e.name != 'invocationId' && e.name != 'idempotencyKey') throw kitxUnknownField(e.name);
      }
      _requireExactlyOne(params, 'invocationId', 'idempotencyKey');
      final invocationId = params.getField('invocationId');
      if (invocationId != null && (!invocationId.isString || !_invocationIdPattern.hasMatch(invocationId.text!))) {
        throw kitxTypeMismatch('params.invocationId is invalid');
      }
      final idem = params.getField('idempotencyKey');
      if (idem != null && (!idem.isString || idem.text!.isEmpty || idem.text!.length > 128)) {
        throw kitxTypeMismatch('params.idempotencyKey must be 1..128 characters');
      }
      return;
    case 'resolve_approval':
      if (params == null || !params.isObject) throw kitxTypeMismatch('params must be an object');
      for (final e in params.entries!) {
        if (e.name != 'requestId' && e.name != 'approved') throw kitxUnknownField(e.name);
      }
      final requestId = params.getField('requestId');
      if (requestId == null || !requestId.isString || requestId.text!.isEmpty || requestId.text!.length > 128) {
        throw kitxTypeMismatch('params.requestId must be 1..128 characters');
      }
      final approved = params.getField('approved');
      if (approved == null || !approved.isBool) throw kitxTypeMismatch('params.approved must be boolean');
      return;
    case 'resource.lease':
      if (params == null || !params.isObject) throw kitxTypeMismatch('params must be an object');
      for (final e in params.entries!) {
        if (!const {'resource', 'ttlMs', 'holder'}.contains(e.name)) throw kitxUnknownField(e.name);
      }
      final resource = params.getField('resource');
      if (resource == null || !resource.isObject) throw kitxTypeMismatch('params.resource must be an object');
      validateResourceRef(resource);
      final ttl = params.getField('ttlMs');
      if (ttl == null || !_isIntNode(ttl) || (int.tryParse(ttl.text!) ?? 0) < 1) {
        throw kitxTypeMismatch('params.ttlMs must be an integer >= 1');
      }
      final holder = params.getField('holder');
      if (holder != null && (!holder.isString || holder.text!.length > 128)) {
        throw kitxTypeMismatch('params.holder must be a string <= 128');
      }
      return;
    case 'resource.release':
      if (params == null || !params.isObject) throw kitxTypeMismatch('params must be an object');
      for (final e in params.entries!) {
        if (e.name != 'leaseId') throw kitxUnknownField(e.name);
      }
      final leaseId = params.getField('leaseId');
      if (leaseId == null || !leaseId.isString || leaseId.text!.length > 128) {
        throw kitxTypeMismatch('params.leaseId must be a string <= 128');
      }
      return;
    case 'ping':
    case 'shutdown':
      return;
    default:
      throw kitxInvalid('constraint_violation', 'unknown invocation method: ' + method);
  }
}

/// subject=invocation：请求信封校验。protocol 版本先于一切。
void validateInvocationFrame(JsonNode doc, ContractRepository contracts) {
  if (!doc.isObject) throw kitxProtocol('protocol.error', null, 'frame root must be an object');
  _checkProtocolVersion(doc);

  final id = doc.getField('id');
  if (id == null) throw kitxMissing('frame.id is required', field: 'id');
  if (!id.isString || id.text!.isEmpty || id.text!.length > 128) {
    throw kitxTypeMismatch('frame.id must be 1..128 characters');
  }
  final method = doc.getField('method');
  if (method == null || !method.isString) {
    throw kitxProtocol('protocol.error', null, 'frame is missing method');
  }
  final methodText = method.text!;
  if (methodText == 'invoke') {
    final params = doc.getField('params');
    if (params == null) throw kitxMissing('invoke frame is missing params', field: 'params');
    _validateInvokeParams(params, contracts);
    return;
  }
  _validateNonInvokeMethod(doc, methodText);
}

void _validateBindingResult(JsonNode binding, CapabilityContract contract) {
  if (!binding.isObject) throw kitxTypeMismatch('result.binding must be an object');
  for (final name in const ['capability', 'major', 'contractDigest', 'providerId', 'providerVersion']) {
    if (!binding.hasField(name)) {
      throw kitxMissing('result.binding.' + name + ' is required', field: name);
    }
  }
  final cap = binding.getField('capability')!;
  if (!cap.isString || !_capabilityIdPattern.hasMatch(cap.text!)) {
    throw kitxTypeMismatch('result.binding.capability is invalid');
  }
  final majorNode = binding.getField('major')!;
  if (!_isIntNode(majorNode) || (int.tryParse(majorNode.text!) ?? 0) < 1) {
    throw kitxTypeMismatch('result.binding.major must be a positive integer');
  }
  final digest = binding.getField('contractDigest')!;
  if (!digest.isString || !_sha256Pattern.hasMatch(digest.text!)) {
    throw kitxTypeMismatch('result.binding.contractDigest is invalid');
  }
  final providerId = binding.getField('providerId')!;
  if (!providerId.isString || providerId.text!.isEmpty) {
    throw kitxTypeMismatch('result.binding.providerId must be a non-empty string');
  }
  final providerVersion = binding.getField('providerVersion')!;
  if (!providerVersion.isString || providerVersion.text!.isEmpty) {
    throw kitxTypeMismatch('result.binding.providerVersion must be a non-empty string');
  }
  final packageDigest = binding.getField('packageDigest');
  if (packageDigest != null && !packageDigest.isString) {
    throw kitxTypeMismatch('result.binding.packageDigest must be a string');
  }
  final node = binding.getField('node');
  if (node != null && (!node.isString || node.text!.length > 128)) {
    throw kitxTypeMismatch('result.binding.node must be a string <= 128');
  }
  // 0.10：实际绑定摘要必须与解析出的契约摘要逐字一致。
  if (digest.text != contract.digest) {
    throw kitxContractMismatch('binding.contractDigest does not match the resolved contract');
  }
}

/// subject=result：结果信封校验。三态解析来源：顶层 capability+major 优先，缺失回落 binding.*。
void validateResultEnvelope(JsonNode doc, ContractRepository contracts) {
  if (!doc.isObject) throw kitxProtocol('protocol.error', null, 'frame root must be an object');
  _checkProtocolVersion(doc);

  // 先看 id/method 等基本外观？协议检查已经先行；其余按信封要求。
  final id = doc.getField('id');
  if (id == null) throw kitxMissing('result.id is required', field: 'id');
  if (!id.isString || id.text!.isEmpty || id.text!.length > 128) {
    throw kitxTypeMismatch('result.id must be 1..128 characters');
  }

  final bindingNode = doc.getField('binding');
  if (bindingNode == null) throw kitxMissing('result.binding is required', field: 'binding');
  if (!bindingNode.isObject) throw kitxTypeMismatch('result.binding must be an object');

  // 契约定位：顶层 capability + major 优先。
  String? cap;
  int? major;
  final topCap = doc.getField('capability');
  final topMajor = doc.getField('major');
  if (topCap != null && topMajor != null) {
    if (!topCap.isString || !_capabilityIdPattern.hasMatch(topCap.text!)) {
      throw kitxTypeMismatch('result.capability is invalid');
    }
    if (!_isIntNode(topMajor) || (int.tryParse(topMajor.text!) ?? 0) < 1) {
      throw kitxTypeMismatch('result.major must be a positive integer');
    }
    cap = topCap.text!;
    major = int.parse(topMajor.text!);
  } else {
    final bCap = bindingNode.getField('capability');
    final bMajor = bindingNode.getField('major');
    if (bCap == null || bMajor == null) {
      throw kitxMissing('result requires capability and major (top-level or in binding)', field: 'capability');
    }
    if (!bCap.isString || !_capabilityIdPattern.hasMatch(bCap.text!)) {
      throw kitxTypeMismatch('result.binding.capability is invalid');
    }
    if (!_isIntNode(bMajor) || (int.tryParse(bMajor.text!) ?? 0) < 1) {
      throw kitxTypeMismatch('result.binding.major must be a positive integer');
    }
    cap = bCap.text!;
    major = int.parse(bMajor.text!);
  }

  final contract = contracts.resolve(cap, major);
  _validateBindingResult(bindingNode, contract);

  final invocationId = doc.getField('invocationId');
  if (invocationId == null) throw kitxMissing('result.invocationId is required', field: 'invocationId');
  if (!invocationId.isString || !_invocationIdPattern.hasMatch(invocationId.text!)) {
    throw kitxTypeMismatch('result.invocationId is not inv-<26 Crockford Base32>');
  }
  final statusNode = doc.getField('status');
  if (statusNode == null) throw kitxMissing('result.status is required', field: 'status');
  if (!statusNode.isString || !const ['succeeded', 'failed', 'cancelled', 'timed_out', 'unknown'].contains(statusNode.text)) {
    throw kitxTypeMismatch('result.status is invalid');
  }
  final status = statusNode.text!;
  final replayed = doc.getField('replayed');
  if (replayed == null) throw kitxMissing('result.replayed is required', field: 'replayed');
  if (!replayed.isBool) throw kitxTypeMismatch('result.replayed must be a boolean');

  final errorNode = doc.getField('error');
  final outputNode = doc.getField('output');
  if (status == 'succeeded') {
    if (errorNode != null) {
      throw kitxInvalid('constraint_violation', 'a succeeded result must not carry error');
    }
    if (outputNode == null) throw kitxMissing('a succeeded result requires output', field: 'output');
    if (!outputNode.isObject) throw kitxTypeMismatch('result.output must be an object');
    validateKtmValue(contract.response, outputNode, registry: contract.registry, path: 'result.output');
  } else {
    if (errorNode == null) throw kitxMissing('a non-succeeded result requires error', field: 'error');
    final code = validateKitxErrorObject(errorNode);
    final layer = errorNode.getField('layer')!.text!;
    if (layer != 'contract') {
      throw kitxTypeMismatch('result.error.layer must be contract');
    }
    if (status == 'unknown' && code != 'outcome_unknown') {
      throw kitxInvalid('constraint_violation', 'status=unknown requires error.code=outcome_unknown');
    }
    if (status == 'cancelled' && code != 'cancelled') {
      throw kitxInvalid('constraint_violation', 'status=cancelled requires error.code=cancelled');
    }
    if (status == 'timed_out' && code != 'timed_out') {
      throw kitxInvalid('constraint_violation', 'status=timed_out requires error.code=timed_out');
    }
    if (status == 'failed' && const {'cancelled', 'timed_out', 'outcome_unknown'}.contains(code)) {
      throw kitxInvalid('constraint_violation', 'status=failed cannot carry cancelled/timed_out/outcome_unknown');
    }
  }

  final traceId = doc.getField('traceId');
  if (traceId != null && (!traceId.isString || traceId.text!.length > 128)) {
    throw kitxTypeMismatch('result.traceId must be a string <= 128');
  }
  final timing = doc.getField('timing');
  if (timing != null) {
    if (!timing.isObject) throw kitxTypeMismatch('result.timing must be an object');
    for (final e in timing.entries!) {
      if (!const {'startedAt', 'endedAt', 'durationMs'}.contains(e.name)) throw kitxUnknownField(e.name);
    }
    for (final name in const ['startedAt', 'endedAt']) {
      final v = timing.getField(name);
      if (v != null) {
        if (!v.isString) throw kitxTypeMismatch('result.timing.' + name + ' must be a string');
        kitxParseDateTimeString(v.text!, granularity: 'ns', path: 'result.timing.' + name);
      }
    }
    _optNonNegativeInt(timing, 'durationMs', 'result.timing');
  }
}
