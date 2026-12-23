// KitX Standard · Dart SDK
// conformance/runner-contract.md 的 Dart console 适配器：
// stdin NDJSON 请求 → stdout 每行一个判定；EOF 后退出 0；诊断只走 stderr。

import 'dart:async';
import 'dart:io';
import 'dart:typed_data';

import '../lib/kitx_standard.dart';

Future<void> main(List<String> args) async {
  String? standardArgument;
  var verbose = false;
  for (var i = 0; i < args.length; i++) {
    final a = args[i];
    if (a == '--standard') {
      if (i + 1 >= args.length) {
        stderr.writeln('error: --standard requires a directory argument');
        exit(2);
      }
      standardArgument = args[++i];
    } else if (a == '--verbose') {
      verbose = true;
    } else if (a == '--help' || a == '-h') {
      stderr.writeln('usage: dart tool/kitx_conformance_adapter.dart [--standard <standard-dir>] [--verbose]');
      stderr.writeln('env: KITX_STANDARD / KITX_STANDARD_DIR are used when --standard is absent');
      return;
    } else {
      stderr.writeln("warning: ignoring unknown argument '" + a + "'");
    }
  }

  String? standardDir = standardArgument;
  standardDir ??= Platform.environment['KITX_STANDARD'];
  standardDir ??= Platform.environment['KITX_STANDARD_DIR'];
  if (standardDir == null || standardDir.isEmpty) {
    final cwd = Directory.current.path;
    if (File(cwd + '/samples/contracts/kitx.example.greet@1.contract.json').existsSync()) {
      standardDir = cwd;
    } else {
      standardDir = '';
      stderr.writeln('warning: standard directory not found; contract-dependent subjects will fail');
    }
  } else {
    stderr.writeln('[kitx-adapter] standard: ' + standardDir);
  }

  final contracts = ContractRepository(standardDir);
  final adapter = StandardAdapter(contracts, log: verbose ? (m) => stderr.writeln('[kitx-adapter] ' + m) : null);

  // 读取全部 stdin 字节后按 \n 切帧（容忍 \r\n；空行忽略）。
  final builder = BytesBuilder(copy: false);
  await for (final chunk in stdin) {
    builder.add(chunk);
  }
  final all = builder.takeBytes();

  var start = 0;
  for (var i = 0; i <= all.length; i++) {
    final isEnd = i == all.length;
    if (!isEnd && all[i] != 0x0A) continue;
    var end = i;
    if (end > start && all[end - 1] == 0x0D) end--;
    final frame = Uint8List.sublistView(all, start, end);
    start = i + 1;
    if (frame.isEmpty) continue;

    String line;
    if (frame.length > KitxLimits.frameBytes) {
      line = Verdict.reject('protocol-error', 'protocol.frame_too_large', 'frame_too_large').toJsonLine();
      stdout.writeln(line);
      await stdout.flush();
      continue;
    }
    try {
      line = _processFrame(frame, adapter, verbose ? (m) => stderr.writeln('[kitx-adapter] ' + m) : null);
    } catch (e) {
      line = Verdict.reject('protocol-error', 'protocol.error', 'invalid_utf8').toJsonLine();
    }
    stdout.writeln(line);
    await stdout.flush();
  }
  await stdout.flush();
}

String _processFrame(Uint8List frame, StandardAdapter adapter, void Function(String)? log) {
  String text;
  try {
    text = kitxDecodeUtf8Strict(frame);
  } on JsonParseFailure catch (e) {
    return Verdict.reject('protocol-error', e.code, e.reason).toJsonLine();
  }

  JsonNode envelope;
  try {
    envelope = parseKitxJson(text);
  } on JsonParseFailure catch (e) {
    log?.call('unparsable stdin frame: ' + e.code + ' ' + (e.reason ?? ''));
    return Verdict.reject('protocol-error', e.code, e.reason).toJsonLine();
  } on KitxException catch (e) {
    return Verdict.reject('protocol-error', e.code, e.reason).toJsonLine();
  }

  if (!envelope.isObject) {
    return Verdict.reject('protocol-error', 'protocol.error', 'envelope_not_object').toJsonLine();
  }
  final caseIdNode = envelope.getField('caseId');
  if (caseIdNode == null || !caseIdNode.isString) {
    return Verdict.reject('protocol-error', 'protocol.error', 'missing_case_id').toJsonLine();
  }
  final caseId = caseIdNode.text!;
  final subjectNode = envelope.getField('subject');
  if (subjectNode == null || !subjectNode.isString) {
    return Verdict.reject(caseId, 'protocol.error', 'missing_subject').toJsonLine();
  }
  final inputNode = envelope.getField('input');
  if (inputNode == null) {
    return Verdict.reject(caseId, 'protocol.error', 'missing_input').toJsonLine();
  }

  try {
    final input = CaseInput.fromJson(inputNode);
    final type = envelope.getField('type');
    return adapter.handle(caseId, subjectNode.text!, type, input).toJsonLine();
  } on KitxException catch (e) {
    return Verdict.reject(caseId, e.code, e.reason).toJsonLine();
  } on JsonParseFailure catch (e) {
    return Verdict.reject(caseId, e.code, e.reason).toJsonLine();
  } catch (e) {
    log?.call('case ' + caseId + ': unhandled error: ' + e.toString());
    return Verdict.reject(caseId, 'internal').toJsonLine();
  }
}
