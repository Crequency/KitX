// KitX Standard · Dart SDK
// conformance/runner-contract.md 的 subject 路由：不读取 expect，只依赖输入与标准目录。

import 'dart:convert' show jsonEncode;

import 'errors.dart';
import 'json.dart';
import 'ktm.dart';
import 'contract.dart';
import 'manifest.dart';
import 'invocation.dart';
import 'error_object.dart';
import 'resource_ref.dart';
import 'grant.dart';

class Verdict {
  final String caseId;
  final bool accepted;
  final String? code;
  final String? reason;
  final String? canonical;
  final String? digest;

  const Verdict({
    required this.caseId,
    required this.accepted,
    this.code,
    this.reason,
    this.canonical,
    this.digest,
  });

  factory Verdict.accept(String caseId, {String? canonical, String? digest}) =>
      Verdict(caseId: caseId, accepted: true, canonical: canonical, digest: digest);

  factory Verdict.reject(String caseId, String code, [String? reason]) =>
      Verdict(caseId: caseId, accepted: false, code: code, reason: reason);

  String toJsonLine() {
    final map = <String, Object?>{'caseId': caseId, 'accepted': accepted};
    if (!accepted) {
      map['code'] = code ?? 'internal';
      if (reason != null && reason!.isNotEmpty) map['reason'] = reason;
    } else {
      if (canonical != null) map['canonical'] = canonical;
      if (digest != null) map['digest'] = digest;
    }
    return jsonEncode(map);
  }
}

class CaseInput {
  final String kind; // value | text
  final JsonNode? value;
  final String? text;
  const CaseInput.value(this.value)
      : kind = 'value',
        text = null;
  const CaseInput.text(this.text)
      : kind = 'text',
        value = null;

  static CaseInput fromJson(JsonNode node) {
    if (!node.isObject) throw kitxProtocol('protocol.error', 'input_not_object', 'case input must be an object');
    final kindNode = node.getField('kind');
    if (kindNode == null || !kindNode.isString) {
      throw kitxProtocol('protocol.error', 'missing_input_kind', 'case input.kind is required');
    }
    final kind = kindNode.text!;
    if (kind == 'value') {
      final v = node.getField('value');
      if (v == null) throw kitxProtocol('protocol.error', 'missing_input_value', 'case input.value is missing');
      return CaseInput.value(v);
    }
    if (kind == 'text') {
      final t = node.getField('text');
      if (t == null || !t.isString) {
        throw kitxProtocol('protocol.error', 'missing_input_text', 'case input.text must be a string');
      }
      return CaseInput.text(t.text!);
    }
    throw kitxProtocol('protocol.error', 'unknown_input_kind', 'case input.kind must be value or text');
  }
}

class StandardAdapter {
  final ContractRepository contracts;
  final void Function(String)? log;

  StandardAdapter(this.contracts, {this.log});

  Verdict handle(String caseId, String subject, JsonNode? type, CaseInput input) {
    try {
      return _route(caseId, subject, type, input);
    } on KitxException catch (e) {
      return Verdict.reject(caseId, e.code, e.reason);
    } on JsonParseFailure catch (e) {
      return Verdict.reject(caseId, e.code, e.reason);
    } catch (e) {
      log?.call('case ' + caseId + ': internal error: ' + e.toString());
      return Verdict.reject(caseId, 'internal');
    }
  }

  Verdict _route(String caseId, String subject, JsonNode? type, CaseInput input) {
    switch (subject) {
      case 'encoding':
        return _handleEncoding(caseId, type, input, withDigest: false);
      case 'digest':
        return _handleEncoding(caseId, type, input, withDigest: true);
      case 'contract':
        parseCapabilityContract(_loadDocument(input));
        return Verdict.accept(caseId);
      case 'manifest':
        validateProviderManifest(_loadDocument(input), contracts);
        return Verdict.accept(caseId);
      case 'invocation':
        validateInvocationFrame(_loadDocument(input), contracts);
        return Verdict.accept(caseId);
      case 'result':
        validateResultEnvelope(_loadDocument(input), contracts);
        return Verdict.accept(caseId);
      case 'error':
        validateKitxErrorObject(_loadDocument(input));
        return Verdict.accept(caseId);
      case 'resourceRef':
        validateResourceRef(_loadDocument(input));
        return Verdict.accept(caseId);
      case 'grant':
        final decision = evaluateGrantCase(_loadDocument(input));
        if (decision.allowed) return Verdict.accept(caseId);
        return Verdict.reject(caseId, decision.code ?? 'permission.denied', decision.reason);
      default:
        log?.call('case ' + caseId + ': unknown subject ' + subject);
        return Verdict.reject(caseId, 'internal');
    }
  }

  JsonNode _loadDocument(CaseInput input) {
    if (input.kind == 'text') {
      final text = input.text;
      if (text == null) throw kitxProtocol('protocol.error', null, 'case input.text is missing');
      return parseKitxJson(text);
    }
    final v = input.value;
    if (v == null) throw kitxProtocol('protocol.error', null, 'case input.value is missing');
    return v;
  }

  Verdict _handleEncoding(String caseId, JsonNode? type, CaseInput input, {required bool withDigest}) {
    final document = _loadDocument(input);

    // 帧层：根值必须是对象（M1 只定义对象根，protocol.error）。
    if (!document.isObject) {
      throw kitxProtocol('protocol.error', null, 'M1 only defines object roots; arrays/scalars are rejected');
    }

    if (type != null && !type.isNull) {
      // 值层（带 type）：spec/03 §7.2 逐阶段。保留类型识别先于任何值形态判定。
      final parser = KtmTypeParser(kitxCoreTypeRegistry());
      final ktmType = parser.parse(type);
      validateKtmValue(ktmType, document, registry: parser.registry, path: '\$');
    } else {
      // 帧层（无 type）：只按 spec/03 §7.1 做通用的 protocol 版本检查。
      final protocol = document.getField('protocol');
      if (protocol != null) {
        if (!protocol.isNumber || !isPlainJsonIntegerLexeme(protocol.text!)) {
          throw kitxTypeMismatch('frame.protocol must be the integer 1');
        }
        if (protocol.text != '1') {
          throw kitxProtocol('protocol.version_unsupported', null, 'protocol version is not supported; this node speaks protocol 1');
        }
      }
    }

    final canonical = kitxCanonicalize(document);
    final digest = withDigest ? kitxDocumentDigest(document) : null;
    return Verdict.accept(caseId, canonical: canonical, digest: digest);
  }
}
