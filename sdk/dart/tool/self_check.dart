// KitX Standard · Dart SDK · 轻量自检（不是 conformance runner 的替代）。
// 运行：dart run tool/self_check.dart --standard <standard-dir>

import 'dart:convert' show utf8;
import 'dart:io';

import '../lib/kitx_standard.dart';

void _expect(bool condition, String message) {
  if (!condition) throw StateError('self-check failed: ' + message);
}

void main(List<String> args) {
  String? standard;
  for (var i = 0; i < args.length; i++) {
    if (args[i] == '--standard' && i + 1 < args.length) standard = args[++i];
  }
  standard ??= Platform.environment['KITX_STANDARD'] ?? Platform.environment['KITX_STANDARD_DIR'];

  // 1) 已知答案：KCJ + SHA-256
  final known = parseKitxJson('{"message":"Hello, Dynesshely!"}');
  _expect(kitxCanonicalize(known) == '{"message":"Hello, Dynesshely!"}', 'canonical known answer');
  _expect(kitxDocumentDigest(known) == 'sha256:2b58efe8f8a3130bc93593660ef5dbd57aa8bfc9894609331cbf90917d289f7b', 'digest known answer');

  // 2) UInt64 → BigInt / DateTime 微秒 / Duration 符号（通过 KTM 类型校验）
  const uint64Type = KtmPrimitive('UInt64', {});
  validateKtmValue(uint64Type, JsonNode.string('18446744073709551615'), registry: kitxCoreTypeRegistry());
  final parsedU64 = kitxParseUInt64String('18446744073709551615');
  _expect(parsedU64 == BigInt.parse('18446744073709551615'), 'UInt64 BigInt');
  final dt = kitxParseDateTimeString('2026-12-18T00:00:00.123456Z', granularity: 'us');
  final nativeDt = dt.toDartUtc();
  _expect(nativeDt.millisecond == 123 && nativeDt.microsecond == 456, 'DateTime microseconds');
  const durType = KtmPrimitive('Duration', {});
  validateKtmValue(durType, parseKitxJson('{"seconds":"-3","nanos":-500000000}'), registry: kitxCoreTypeRegistry());
  var signRejected = false;
  try {
    validateKtmValue(durType, parseKitxJson('{"seconds":"-3","nanos":500000000}'), registry: kitxCoreTypeRegistry());
  } on KitxException catch (e) {
    signRejected = e.reason == 'duration_sign_mismatch';
  }
  _expect(signRejected, 'Duration sign mismatch rejected');

  if (standard != null && standard.isNotEmpty) {
    // 3) 样例契约：加载、摘要、生成绑定往返
    final repo = ContractRepository(standard);
    final greet = repo.resolve('kitx.example.greet', 1);
    _expect(greet.digest == 'sha256:9ce5af44123010a52228c7ec0d94ec74e918ebaea501be4a930d8eec2cce8f81', 'greet digest');
    final resize = repo.resolve('kitx.image.resize', 1);
    _expect(resize.digest == 'sha256:0cb4ee54a5c2d3ef3131fcce270183b2da4eeaee74536c315ffe4f00c6f2bc19', 'resize digest');
    final greetDoc = greet.document;
    final examples = greetDoc.getField('examples')!.items!;
    final req = GreetRequest.fromJson(Map<String, Object?>.from(examples.first.getField('request')!.toDart() as Map));
    _expect(req.name == 'Alice', 'GreetRequest.fromJson');
    _expect(kitxCanonicalize(kitxJsonFromDart(req.toJson())) == '{"name":"Alice"}', 'GreetRequest.toJson');
    final resizeExamples = resize.document.getField('examples')!.items!;
    final resizeReq = ResizeRequest.fromJson(Map<String, Object?>.from(resizeExamples.first.getField('request')!.toDart() as Map));
    _expect(resizeReq.size.width == 1024 && resizeReq.size.height == 768, 'ResizeRequest.fromJson');
    final back = kitxCanonicalize(kitxJsonFromDart(resizeReq.toJson()));
    final expected = kitxCanonicalize(resizeExamples.first.getField('request')!);
    _expect(back == expected, 'ResizeRequest roundtrip');
    _expect(kitxGeneratedContracts.length == 2, 'generated contract registry');
  }
  stdout.writeln('self-check OK; utf8 of known answer length=' + utf8.encode(kitxCanonicalize(known)).length.toString());
}
