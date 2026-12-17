// KitX Standard · Dart SDK
// Principal / Grant 校验与 spec/09 §5 的纯函数授权判定（不访问文件系统、不弹审批）。

import 'dart:io' show Platform;

import 'errors.dart';
import 'json.dart';
import 'scalars.dart';

final RegExp _grantIdPattern = RegExp(r'^grant-[A-Za-z0-9._-]{1,64}$');
final RegExp _capPatternInGrant = RegExp(r'^(\*|[a-z]([a-z0-9-]*[a-z0-9])?)(\.([a-z]([a-z0-9-]*[a-z0-9])?|\*))*(@([1-9][0-9]*|\*))?$');
final RegExp _timePattern = RegExp(r'^([01][0-9]|2[0-3]):[0-5][0-9]$');
const Set<String> _principalKinds = {
  'account', 'device', 'local_user', 'provider_instance', 'workflow_instance', 'agent_session',
};

void _grantOnlyKeys(JsonNode obj, Set<String> allowed) {
  for (final e in obj.entries!) {
    if (!allowed.contains(e.name)) throw kitxUnknownField(e.name);
  }
}

int _grantInt(JsonNode obj, String name, {int? fallback, int min = 0}) {
  final v = obj.getField(name);
  if (v == null) {
    if (fallback != null) return fallback;
    throw kitxMissing(name + ' is required', field: name);
  }
  if (!v.isNumber || !isPlainJsonIntegerLexeme(v.text!)) {
    throw kitxTypeMismatch(name + ' must be an integer');
  }
  final n = int.tryParse(v.text!);
  if (n == null || n < min) throw kitxTypeMismatch(name + ' is out of range');
  return n;
}

class GrantPrincipal {
  final String kind;
  final String id;
  final GrantPrincipal? onBehalfOf;
  const GrantPrincipal(this.kind, this.id, {this.onBehalfOf});

  static GrantPrincipal parse(JsonNode node, {String where = 'principal'}) {
    if (!node.isObject) throw kitxTypeMismatch(where + ' must be an object');
    _grantOnlyKeys(node, const {'kind', 'id', 'accountId', 'deviceId', 'onBehalfOf'});
    final kind = node.getField('kind');
    final id = node.getField('id');
    if (kind == null || !kind.isString || !_principalKinds.contains(kind.text)) {
      throw kitxTypeMismatch(where + '.kind is invalid');
    }
    if (id == null || !id.isString || id.text!.isEmpty || id.text!.length > 128) {
      throw kitxTypeMismatch(where + '.id must be 1..128 characters');
    }
    for (final name in const ['accountId', 'deviceId']) {
      final v = node.getField(name);
      if (v != null && (!v.isString || v.text!.length > 128)) {
        throw kitxTypeMismatch(where + '.' + name + ' must be a string <= 128');
      }
    }
    final beh = node.getField('onBehalfOf');
    GrantPrincipal? parent;
    if (beh != null) {
      if (beh.isNull) throw kitxNullNotAllowed(where + '.onBehalfOf must not be null');
      parent = GrantPrincipal.parse(beh, where: where + '.onBehalfOf');
    }
    return GrantPrincipal(kind.text!, id.text!, onBehalfOf: parent);
  }

  bool sameAs(GrantPrincipal other) => kind == other.kind && id == other.id;
}

class GrantResourcePattern {
  final String kind;
  final String pattern;
  const GrantResourcePattern(this.kind, this.pattern);

  static GrantResourcePattern parse(JsonNode node, {String where = 'resource'}) {
    if (!node.isObject) throw kitxTypeMismatch(where + ' must be an object');
    _grantOnlyKeys(node, const {'kind', 'pattern'});
    final kind = node.getField('kind');
    final pattern = node.getField('pattern');
    if (kind == null || !kind.isString || !const {'path', 'display', 'media', 'device', 'resource', 'network'}.contains(kind.text)) {
      throw kitxTypeMismatch(where + '.kind is invalid');
    }
    if (pattern == null || !pattern.isString || pattern.text!.isEmpty || pattern.text!.length > 512) {
      throw kitxTypeMismatch(where + '.pattern must be a string of 1..512');
    }
    return GrantResourcePattern(kind.text!, pattern.text!);
  }
}

class GrantTimeWindow {
  final int fromMinutes;
  final int toMinutes;
  final String? timeZone;
  const GrantTimeWindow(this.fromMinutes, this.toMinutes, this.timeZone);
}

class GrantConstraints {
  final String? expiresAt;
  final int? maxCalls;
  final int? maxConcurrency;
  final int? maxBytes;
  final int? costUnits;
  final GrantTimeWindow? timeWindow;
  final bool requireApproval;
  const GrantConstraints({
    this.expiresAt,
    this.maxCalls,
    this.maxConcurrency,
    this.maxBytes,
    this.costUnits,
    this.timeWindow,
    this.requireApproval = false,
  });
}

class KitxGrant {
  final String grantId;
  final GrantPrincipal issuer;
  final GrantPrincipal subject;
  final List<String> capabilities;
  final List<GrantResourcePattern> resources;
  final GrantConstraints constraints;
  final bool delegable;
  final List<String> delegationChain;
  final String? revokedAt;

  const KitxGrant({
    required this.grantId,
    required this.issuer,
    required this.subject,
    required this.capabilities,
    required this.resources,
    required this.constraints,
    required this.delegable,
    required this.delegationChain,
    this.revokedAt,
  });

  static KitxGrant parse(JsonNode node) {
    if (!node.isObject) throw kitxTypeMismatch('grant must be an object');
    _grantOnlyKeys(node, const {
      'grantId', 'issuer', 'subject', 'capabilities', 'resources', 'constraints',
      'delegable', 'delegationChain', 'revokedAt',
    });
    final grantIdNode = node.getField('grantId');
    if (grantIdNode == null || !grantIdNode.isString || !_grantIdPattern.hasMatch(grantIdNode.text!)) {
      throw kitxTypeMismatch('grant.grantId is missing or invalid');
    }
    final issuerNode = node.getField('issuer');
    final subjectNode = node.getField('subject');
    if (issuerNode == null || subjectNode == null) throw kitxMissing('grant requires issuer and subject');
    final issuer = GrantPrincipal.parse(issuerNode, where: 'grant.issuer');
    final subject = GrantPrincipal.parse(subjectNode, where: 'grant.subject');

    final capsNode = node.getField('capabilities');
    if (capsNode == null || !capsNode.isArray || capsNode.items!.isEmpty) {
      throw kitxTypeMismatch('grant.capabilities must be a non-empty array');
    }
    final capabilities = <String>[];
    for (final c in capsNode.items!) {
      if (!c.isString || !_capPatternInGrant.hasMatch(c.text!)) {
        throw kitxTypeMismatch('grant.capabilities contains an invalid capability pattern');
      }
      capabilities.add(c.text!);
    }

    final resNode = node.getField('resources');
    if (resNode == null || !resNode.isArray) {
      throw kitxTypeMismatch('grant.resources must be an array');
    }
    final resources = <GrantResourcePattern>[];
    for (final r in resNode.items!) {
      resources.add(GrantResourcePattern.parse(r, where: 'grant.resources[]'));
    }

    var constraints = const GrantConstraints();
    final cNode = node.getField('constraints');
    if (cNode != null) {
      if (!cNode.isObject) throw kitxTypeMismatch('grant.constraints must be an object');
      _grantOnlyKeys(cNode, const {
        'expiresAt', 'maxCalls', 'maxConcurrency', 'maxBytes', 'costUnits', 'timeWindow', 'requireApproval',
      });
      final expires = cNode.getField('expiresAt');
      if (expires != null) {
        if (!expires.isString) throw kitxTypeMismatch('grant.constraints.expiresAt must be a DateTime string');
        kitxParseDateTimeString(expires.text!, granularity: 'ns', path: 'grant.constraints.expiresAt');
      }
      int? optInt(String name, {int min = 0}) {
        final v = cNode.getField(name);
        if (v == null) return null;
        if (!v.isNumber || !isPlainJsonIntegerLexeme(v.text!)) {
          throw kitxTypeMismatch('grant.constraints.' + name + ' must be an integer');
        }
        final n = int.tryParse(v.text!);
        if (n == null || n < min) throw kitxTypeMismatch('grant.constraints.' + name + ' is out of range');
        return n;
      }
      GrantTimeWindow? window;
      final tw = cNode.getField('timeWindow');
      if (tw != null) {
        if (!tw.isObject) throw kitxTypeMismatch('grant.constraints.timeWindow must be an object');
        _grantOnlyKeys(tw, const {'from', 'to', 'timeZone'});
        final from = tw.getField('from');
        final to = tw.getField('to');
        if (from == null || !from.isString || !_timePattern.hasMatch(from.text!)) {
          throw kitxTypeMismatch('timeWindow.from must be HH:MM');
        }
        if (to == null || !to.isString || !_timePattern.hasMatch(to.text!)) {
          throw kitxTypeMismatch('timeWindow.to must be HH:MM');
        }
        final tz = tw.getField('timeZone');
        if (tz != null && !tz.isString) throw kitxTypeMismatch('timeWindow.timeZone must be a string');
        int minutes(String s) => int.parse(s.substring(0, 2)) * 60 + int.parse(s.substring(3, 5));
        window = GrantTimeWindow(minutes(from.text!), minutes(to.text!), tz?.text);
      }
      final approval = cNode.getField('requireApproval');
      if (approval != null && !approval.isBool) {
        throw kitxTypeMismatch('grant.constraints.requireApproval must be boolean');
      }
      constraints = GrantConstraints(
        expiresAt: expires?.text,
        maxCalls: optInt('maxCalls'),
        maxConcurrency: optInt('maxConcurrency', min: 1),
        maxBytes: optInt('maxBytes'),
        costUnits: optInt('costUnits'),
        timeWindow: window,
        requireApproval: approval?.booleanValue ?? false,
      );
    }

    final delegable = node.getField('delegable');
    if (delegable == null || !delegable.isBool) {
      throw kitxTypeMismatch('grant.delegable must be explicitly present as boolean');
    }
    final chainNode = node.getField('delegationChain');
    final chain = <String>[];
    if (chainNode != null) {
      if (!chainNode.isArray) throw kitxTypeMismatch('grant.delegationChain must be an array');
      for (final item in chainNode.items!) {
        if (!item.isString) throw kitxTypeMismatch('grant.delegationChain items must be strings');
        chain.add(item.text!);
      }
    }
    final revoked = node.getField('revokedAt');
    if (revoked != null && !revoked.isString) {
      throw kitxTypeMismatch('grant.revokedAt must be a string');
    }
    return KitxGrant(
      grantId: grantIdNode.text!,
      issuer: issuer,
      subject: subject,
      capabilities: capabilities,
      resources: resources,
      constraints: constraints,
      delegable: delegable.booleanValue,
      delegationChain: chain,
      revokedAt: revoked?.text,
    );
  }
}

class GrantUsage {
  final int calls;
  final int concurrency;
  final int bytes;
  final int costUnits;
  const GrantUsage({this.calls = 0, this.concurrency = 0, this.bytes = 0, this.costUnits = 0});
}

class KitxGrantRequest {
  final String capability;
  final int major;
  final List<GrantResourcePattern> resources;
  final GrantPrincipal? principal;
  final GrantUsage usage;
  final DateTime? now;
  const KitxGrantRequest({
    required this.capability,
    required this.major,
    required this.resources,
    this.principal,
    this.usage = const GrantUsage(),
    this.now,
  });

  static KitxGrantRequest parse(JsonNode node) {
    if (!node.isObject) throw kitxTypeMismatch('grant request must be an object');
    final cap = node.getField('capability');
    if (cap == null || !cap.isString) throw kitxTypeMismatch('request.capability must be a string');
    final majorNode = node.getField('major');
    if (majorNode == null || !majorNode.isNumber || !isPlainJsonIntegerLexeme(majorNode.text!)) {
      throw kitxTypeMismatch('request.major must be a positive integer');
    }
    final major = int.tryParse(majorNode.text!);
    if (major == null || major < 1) throw kitxTypeMismatch('request.major must be a positive integer');
    final resNode = node.getField('resources');
    final resources = <GrantResourcePattern>[];
    if (resNode != null) {
      if (!resNode.isArray) throw kitxTypeMismatch('request.resources must be an array');
      for (final r in resNode.items!) {
        resources.add(GrantResourcePattern.parse(r, where: 'request.resources[]'));
      }
    }
    GrantPrincipal? principal;
    final pNode = node.getField('principal');
    if (pNode != null) principal = GrantPrincipal.parse(pNode, where: 'request.principal');
    var usage = const GrantUsage();
    final uNode = node.getField('usage');
    if (uNode != null) {
      if (!uNode.isObject) throw kitxTypeMismatch('request.usage must be an object');
      int read(String name) {
        final v = uNode.getField(name);
        if (v == null) return 0;
        if (!v.isNumber || !isPlainJsonIntegerLexeme(v.text!) || (int.tryParse(v.text!) ?? -1) < 0) {
          throw kitxTypeMismatch('request.usage.' + name + ' must be a non-negative integer');
        }
        return int.parse(v.text!);
      }
      usage = GrantUsage(calls: read('calls'), concurrency: read('concurrency'), bytes: read('bytes'), costUnits: read('costUnits'));
    }
    DateTime? now;
    final nowNode = node.getField('now');
    if (nowNode != null) {
      if (!nowNode.isString) throw kitxTypeMismatch('request.now must be a UTC timestamp string');
      now = kitxParseDateTimeString(nowNode.text!, granularity: 'ns', path: 'request.now').toDartUtc();
    }
    return KitxGrantRequest(
      capability: cap.text!,
      major: major,
      resources: resources,
      principal: principal,
      usage: usage,
      now: now,
    );
  }
}

// ---- matching helpers ------------------------------------------------------

bool kitxGrantCapabilityMatches(String pattern, String capability, int major) {
  final at = pattern.indexOf('@');
  final basePattern = at >= 0 ? pattern.substring(0, at) : pattern;
  final majorPattern = at >= 0 ? pattern.substring(at + 1) : '*';
  if (majorPattern != '*' && majorPattern != major.toString()) return false;
  if (basePattern == '*') return true;
  final patternSegments = basePattern.split('.');
  final capabilitySegments = capability.split('.');
  if (patternSegments.length != capabilitySegments.length) return false;
  for (var i = 0; i < patternSegments.length; i++) {
    if (patternSegments[i] == '*') continue;
    if (patternSegments[i] != capabilitySegments[i]) return false;
  }
  return true;
}

bool _mediaCovers(String grantPattern, String requestPattern) {
  if (grantPattern == '*' || grantPattern == requestPattern) return true;
  if (grantPattern.endsWith('/*')) {
    final prefix = grantPattern.substring(0, grantPattern.length - 1);
    return requestPattern.startsWith(prefix);
  }
  return false;
}

bool _pathCovers(String grantPattern, String requestPattern) {
  final ignoreCase = Platform.isWindows;
  final a = ignoreCase ? grantPattern.toLowerCase() : grantPattern;
  final b = ignoreCase ? requestPattern.toLowerCase() : requestPattern;
  if (a == b) return true;
  if (a.endsWith('/**')) return b.startsWith(a.substring(0, a.length - 2));
  if (a.endsWith('/*')) {
    final prefix = a.substring(0, a.length - 1);
    return b.startsWith(prefix) && !b.substring(prefix.length).contains('/');
  }
  return false;
}

bool _networkCovers(String grantPattern, String requestPattern) {
  if (grantPattern == '*') return true;
  if (grantPattern.toLowerCase() == requestPattern.toLowerCase()) return true;
  if (!grantPattern.startsWith('*.')) return false;
  final suffix = grantPattern.substring(1);
  return requestPattern.toLowerCase().endsWith(suffix.toLowerCase());
}

bool kitxGrantResourceCovers(GrantResourcePattern grant, GrantResourcePattern request) {
  if (grant.kind != request.kind) return false;
  switch (grant.kind) {
    case 'display':
    case 'device':
    case 'resource':
      return grant.pattern == '*' || grant.pattern == request.pattern;
    case 'media':
      return _mediaCovers(grant.pattern, request.pattern);
    case 'path':
      return _pathCovers(grant.pattern, request.pattern);
    case 'network':
      return _networkCovers(grant.pattern, request.pattern);
    default:
      return grant.pattern == request.pattern;
  }
}

bool _subjectMatches(GrantPrincipal subject, GrantPrincipal caller) {
  if (subject.sameAs(caller)) return true;
  for (var p = caller.onBehalfOf; p != null; p = p.onBehalfOf) {
    if (subject.sameAs(p)) return true;
  }
  return false;
}

bool _withinTimeWindow(GrantTimeWindow window, DateTime now) {
  // Dart 核心库没有 IANA 时区数据库；这里只能对 UTC/本地时间做纯函数判定。
  // 其它时区名（如 Asia/Hong_Kong）保守地按 UTC 处理，完整 IANA 支持记为 M2 缺口。
  DateTime local;
  final tz = window.timeZone;
  if (tz == null || tz.isEmpty) {
    local = now.toLocal();
  } else if (tz == 'UTC' || tz == 'Etc/UTC' || tz == 'Z') {
    local = now.toUtc();
  } else {
    local = now.toLocal(); // 无 IANA 数据库：退化为宿主本地时区。
  }
  final current = local.hour * 60 + local.minute;
  if (window.fromMinutes == window.toMinutes) return true;
  if (window.fromMinutes < window.toMinutes) {
    return current >= window.fromMinutes && current < window.toMinutes;
  }
  return current >= window.fromMinutes || current < window.toMinutes;
}

class GrantDecision {
  final bool allowed;
  final String? code;
  final String? reason;
  final List<String> missing;
  const GrantDecision({required this.allowed, this.code, this.reason, this.missing = const []});

  factory GrantDecision.allow() => const GrantDecision(allowed: true);
  factory GrantDecision.deny(String code, {String? reason, List<String> missing = const []}) =>
      GrantDecision(allowed: false, code: code, reason: reason, missing: missing);
}

/// spec/09 §5 第 1–6 步的纯函数部分。
GrantDecision evaluateKitxGrant(KitxGrant grant, KitxGrantRequest request) {
  // 1. 解析主体：Grant 的 subject 必须是调用主体（或其 onBehalfOf 链上主体）。
  if (request.principal != null && !_subjectMatches(grant.subject, request.principal!)) {
    return GrantDecision.deny('permission.denied', reason: 'principal_disabled');
  }
  // 2. 定位 Grant：已撤销 / 已过期。
  if (grant.revokedAt != null && grant.revokedAt!.isNotEmpty) {
    return GrantDecision.deny('permission.revoked');
  }
  final now = request.now ?? DateTime.now().toUtc();
  if (grant.constraints.expiresAt != null) {
    final expires = kitxParseDateTimeString(grant.constraints.expiresAt!, granularity: 'ns').toDartUtc();
    if (now.isAfter(expires)) {
      return GrantDecision.deny('permission.denied');
    }
  }
  // 3. 能力匹配。
  var capMatched = false;
  for (final pattern in grant.capabilities) {
    if (kitxGrantCapabilityMatches(pattern, request.capability, request.major)) {
      capMatched = true;
      break;
    }
  }
  if (!capMatched) {
    return GrantDecision.deny('permission.denied',
        missing: [request.capability + '@' + request.major.toString()]);
  }
  // 4. 资源匹配。
  final missing = <String>[];
  for (final required in request.resources) {
    var covered = false;
    for (final candidate in grant.resources) {
      if (kitxGrantResourceCovers(candidate, required)) {
        covered = true;
        break;
      }
    }
    if (!covered) missing.add(required.kind + ':' + required.pattern);
  }
  if (missing.isNotEmpty) {
    return GrantDecision.deny('permission.denied', missing: missing);
  }
  // 5. 约束判定（调用/并发/字节/费用配额为请求自带的可选用量）。
  final c = grant.constraints;
  final u = request.usage;
  if (c.maxCalls != null && u.calls >= c.maxCalls!) {
    return GrantDecision.deny('permission.denied', reason: 'quota_exceeded');
  }
  if (c.maxConcurrency != null && u.concurrency >= c.maxConcurrency!) {
    return GrantDecision.deny('permission.denied', reason: 'quota_exceeded');
  }
  if (c.maxBytes != null && u.bytes > c.maxBytes!) {
    return GrantDecision.deny('permission.denied', reason: 'quota_exceeded');
  }
  if (c.costUnits != null && u.costUnits > c.costUnits!) {
    return GrantDecision.deny('permission.denied', reason: 'quota_exceeded');
  }
  if (c.timeWindow != null && !_withinTimeWindow(c.timeWindow!, now)) {
    return GrantDecision.deny('permission.denied', reason: 'outside_time_window');
  }
  // 6. 审批：requireApproval 不是拒绝——宿主进入 waiting_for_approval；M1 适配器视作可继续。
  return GrantDecision.allow();
}

/// grant subject 的入口校验：{grant, request}，只运行 §5 算法，不访问文件系统。
GrantDecision evaluateGrantCase(JsonNode input) {
  if (!input.isObject) throw kitxTypeMismatch('grant case input must be an object {grant, request}');
  final grantNode = input.getField('grant');
  final requestNode = input.getField('request');
  if (grantNode == null) throw kitxMissing('grant case input requires grant', field: 'grant');
  if (requestNode == null) throw kitxMissing('grant case input requires request', field: 'request');
  final grant = KitxGrant.parse(grantNode);
  final request = KitxGrantRequest.parse(requestNode);
  return evaluateKitxGrant(grant, request);
}
