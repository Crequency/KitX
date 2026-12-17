// KitX Standard · Dart SDK
// 最小绑定生成器：从 standard/samples/contracts/*.contract.json 生成强类型 Dart 数据类。
// 用法：dart run tool/generate_bindings.dart --standard <standard-dir> [--out lib/src/generated]
// 说明：这是 M1 的最小生成器（确定性、幂等、失败即失败）；完整 codec/validator/tool-schema 生成留 M2。

import 'dart:io';

import '../lib/kitx_standard.dart';

String _pascal(String segment) {
  final pieces = segment.split(RegExp(r'[^A-Za-z0-9]+')).where((p) => p.isNotEmpty);
  final out = StringBuffer();
  for (final p in pieces) {
    out.write(p[0].toUpperCase());
    if (p.length > 1) out.write(p.substring(1));
  }
  return out.toString();
}

String _pascalAll(List<String> parts) => parts.map(_pascal).join();

String _fileNameFor(CapabilityContract c) => c.capability.replaceAll('.', '_') + '_v' + c.major.toString() + '.g.dart';

class _Names {
  final Map<String, String> named = {};
  final Set<String> used = {};
  late final String requestName;
  late final String responseName;

  String _reserve(String candidate, {List<String> morePrefix = const []}) {
    var name = candidate;
    var i = 0;
    while (!used.add(name)) {
      if (i >= morePrefix.length) {
        throw StateError('generated type name collision: ' + name);
      }
      name = _pascal(morePrefix[i]) + name;
      i++;
    }
    return name;
  }

  void build(CapabilityContract contract) {
    final caps = contract.capability.split('.');
    final capLast = caps.isEmpty ? 'Kitx' : _pascal(caps.last);
    requestName = _reserve(capLast + 'Request', morePrefix: caps);
    responseName = _reserve(capLast + 'Response', morePrefix: caps);
    for (final entry in contract.namedTypes.entries) {
      if (entry.value is! KtmRecord) continue;
      final parts = entry.key.split('.');
      final two = parts.length >= 2 ? parts.sublist(parts.length - 2) : parts;
      final candidate = _pascalAll(two);
      named[entry.key] = _reserve(candidate, morePrefix: parts.reversed.toList());
    }
  }
}

class _Unsupported implements Exception {
  final String message;
  _Unsupported(this.message);
  @override
  String toString() => message;
}

class _Generator {
  final CapabilityContract contract;
  final _Names names = _Names();

  _Generator(this.contract) {
    names.build(contract);
  }

  String _dartType(KtmType type) {
    if (type is KtmOptional) return _dartType(type.inner) + '?';
    if (type is KtmRef) {
      if (type.name == 'kitx.core.ResourceRef') return 'Map<String, Object?>';
      final n = names.named[type.name];
      if (n == null) throw _Unsupported('unsupported ref ' + type.name + ' in generated bindings');
      return n;
    }
    if (type is KtmResourceRefType) return 'Map<String, Object?>';
    if (type is KtmEnum) return 'String';
    if (type is KtmList) return 'List<' + _dartType(type.items) + '>';
    if (type is KtmMap) return 'Map<String, ' + _dartType(type.values) + '>';
    if (type is KtmPrimitive) {
      switch (type.name) {
        case 'String':
          return 'String';
        case 'Bool':
          return 'bool';
        case 'Int32':
        case 'Int64':
        case 'UInt32':
          return 'int';
        case 'UInt64':
          return 'BigInt';
        case 'Float32':
        case 'Float64':
          return 'double';
        default:
          throw _Unsupported('primitive ' + type.name + ' is not supported by the minimal Dart binding generator');
      }
    }
    throw _Unsupported('type kind ' + type.runtimeType.toString() + ' is not supported by the minimal Dart binding generator');
  }

  String _fromJsonRequired(KtmType type, String rawExpr, String pathExpr) {
    if (type is KtmOptional) return _fromJsonRequired(type.inner, rawExpr, pathExpr);
    if (type is KtmPrimitive) {
      switch (type.name) {
        case 'String':
          return '_reqCast<String>(' + rawExpr + ', ' + pathExpr + ')';
        case 'Bool':
          return '_reqCast<bool>(' + rawExpr + ', ' + pathExpr + ')';
        case 'Int32':
        case 'Int64':
        case 'UInt32':
          return '_reqCast<int>(' + rawExpr + ', ' + pathExpr + ')';
        case 'Float32':
        case 'Float64':
          return '_reqCast<num>(' + rawExpr + ', ' + pathExpr + ').toDouble()';
        case 'UInt64':
          return 'BigInt.parse(_reqCast<String>(' + rawExpr + ', ' + pathExpr + '))';
        default:
          throw _Unsupported('primitive ' + type.name + ' not supported in fromJson');
      }
    }
    if (type is KtmEnum) {
      return '_reqCast<String>(' + rawExpr + ', ' + pathExpr + ')';
    }
    if (type is KtmRef) {
      if (type.name == 'kitx.core.ResourceRef') {
        return 'Map<String, Object?>.from(_reqCast<Map>(' + rawExpr + ', ' + pathExpr + '))';
      }
      final n = names.named[type.name];
      if (n == null) throw _Unsupported('unsupported ref ' + type.name + ' in fromJson');
      return n + '.fromJson(Map<String, Object?>.from(_reqCast<Map>(' + rawExpr + ', ' + pathExpr + ')))';
    }
    if (type is KtmResourceRefType) {
      return 'Map<String, Object?>.from(_reqCast<Map>(' + rawExpr + ', ' + pathExpr + '))';
    }
    throw _Unsupported('field type ' + type.runtimeType.toString() + ' not supported in fromJson');
  }

  String _toJsonExpr(KtmType type, String varExpr) {
    if (type is KtmOptional) return _toJsonExpr(type.inner, varExpr);
    if (type is KtmPrimitive) {
      if (type.name == 'UInt64') return varExpr + '.toString()';
      if (const {'String', 'Bool', 'Int32', 'Int64', 'UInt32', 'Float32', 'Float64'}.contains(type.name)) return varExpr;
      throw _Unsupported('primitive ' + type.name + ' not supported in toJson');
    }
    if (type is KtmEnum) return varExpr;
    if (type is KtmRef) {
      if (type.name == 'kitx.core.ResourceRef') return varExpr;
      final n = names.named[type.name];
      if (n == null) throw _Unsupported('unsupported ref ' + type.name + ' in toJson');
      return varExpr + '.toJson()';
    }
    if (type is KtmResourceRefType) return varExpr;
    throw _Unsupported('field type ' + type.runtimeType.toString() + ' not supported in toJson');
  }

  String _genClass(String className, KtmRecord record) {
    final b = StringBuffer();
    b.writeln('final class ' + className + ' {');
    for (final f in record.fields) {
      final nullable = !f.required;
      var t = _dartType(f.type);
      if (nullable && !t.endsWith('?')) t = t + '?';
      b.writeln('  final ' + t + ' ' + f.name + ';');
    }
    b.writeln();
    final params = <String>[];
    for (final f in record.fields) {
      params.add((f.required ? 'required ' : '') + 'this.' + f.name);
    }
    b.writeln('  const ' + className + '({' + params.join(', ') + '});');
    b.writeln();
    b.writeln('  factory ' + className + '.fromJson(Map<String, Object?> json) {');
    for (final f in record.fields) {
      final rawName = f.name + 'Raw';
      final path = className + '.' + f.name;
      b.writeln("    final Object? " + rawName + " = json['" + f.name + "'];");
      if (!f.required) {
        final t = _dartType(f.type);
        b.writeln('    final ' + t + ' ' + f.name + ' = ' + rawName + " == null ? null : " +
            _fromJsonRequired(f.type, rawName, "'$path'") + ';');
      } else {
        final t = _dartType(f.type).endsWith('?') ? _dartType(f.type) : _dartType(f.type) + '';
        b.writeln('    final ' + t + ' ' + f.name + ' = ' + _fromJsonRequired(f.type, rawName, "'$path'") + ';');
      }
    }
    b.writeln('    return ' + className + '(' + record.fields.map((f) => f.name + ': ' + f.name).join(', ') + ');');
    b.writeln('  }');
    b.writeln();
    b.writeln('  Map<String, Object?> toJson() => <String, Object?>{');
    for (final f in record.fields) {
      final expr = _toJsonExpr(f.type, f.name);
      final optionalType = !f.required || f.type is KtmOptional;
      if (optionalType) {
        b.writeln("    if (" + f.name + " != null) '" + f.name + "': " + expr + ',');
      } else {
        b.writeln("    '" + f.name + "': " + expr + ',');
      }
    }
    b.writeln('  };');
    b.writeln('}');
    return b.toString();
  }

  String generate(String standardVersion, String sourcePath) {
    final file = StringBuffer();
    file.writeln('// 由 kitx-standard 生成，勿手改。');
    file.writeln('// standard: ' + standardVersion);
    file.writeln('// source: ' + sourcePath + ' @ ' + contract.digest);
    file.writeln();
    file.writeln('T _reqCast<T>(Object? value, String path) {');
    file.writeln("  if (value is! T) throw FormatException('invalid ' + path + ': expected ' + T.toString());");
    file.writeln('  return value;');
    file.writeln('}');
    file.writeln();

    for (final entry in contract.namedTypes.entries) {
      final t = entry.value;
      if (t is KtmRecord) {
        file.writeln(_genClass(names.named[entry.key]!, t));
        file.writeln();
      }
    }
    file.writeln(_genClass(names.requestName, contract.request));
    file.writeln();
    file.writeln(_genClass(names.responseName, contract.response));
    // 文件必须以恰好一个换行结尾（避免 git diff --check 报 new blank line at EOF）。
    return file.toString().trimRight() + '\n';
  }
}

void main(List<String> args) {
  String? standard;
  String? out;
  for (var i = 0; i < args.length; i++) {
    if (args[i] == '--standard' && i + 1 < args.length) {
      standard = args[++i];
    } else if (args[i] == '--out' && i + 1 < args.length) {
      out = args[++i];
    } else if (args[i] == '--help' || args[i] == '-h') {
      stdout.writeln('usage: dart run tool/generate_bindings.dart --standard <standard-dir> [--out <dir>]');
      return;
    } else {
      stderr.writeln('error: unknown or incomplete argument: ' + args[i]);
      exitCode = 2;
      return;
    }
  }
  standard ??= Platform.environment['KITX_STANDARD'] ?? Platform.environment['KITX_STANDARD_DIR'];
  if (standard == null || standard.isEmpty) {
    stderr.writeln('error: --standard <dir> is required (or set KITX_STANDARD)');
    exitCode = 2;
    return;
  }
  var sd = standard;
  if (sd.startsWith(r'\\?\')) sd = sd.substring(4);
  out ??= Directory.current.path + '/lib/src/generated';

  final versionFile = File(sd + '/VERSION.json');
  if (!versionFile.existsSync()) {
    stderr.writeln('error: VERSION.json not found under ' + sd);
    exitCode = 1;
    return;
  }
  String standardVersion;
  try {
    final vdoc = parseKitxJson(versionFile.readAsStringSync());
    standardVersion = vdoc.getField('standard')!.getField('version')!.text!;
  } catch (e) {
    stderr.writeln('error: cannot parse VERSION.json: ' + e.toString());
    exitCode = 1;
    return;
  }

  final contractsDir = Directory(sd + '/samples/contracts');
  if (!contractsDir.existsSync()) {
    stderr.writeln('error: samples/contracts not found under ' + sd);
    exitCode = 1;
    return;
  }
  final files = contractsDir.listSync().whereType<File>().where((f) => f.path.endsWith('.contract.json')).toList()
    ..sort((a, b) => a.path.compareTo(b.path));
  if (files.isEmpty) {
    stderr.writeln('error: no contract files found');
    exitCode = 1;
    return;
  }

  final outDir = Directory(out);
  outDir.createSync(recursive: true);
  // 清理旧生成物（只清理本生成器命名空间内的 .g.dart 与聚合文件）。
  for (final e in outDir.listSync()) {
    if (e is File) {
      final n = e.uri.pathSegments.isNotEmpty ? e.uri.pathSegments.last : '';
      if (n == 'kitx_generated.dart' || (n.startsWith('kitx_') && n.endsWith('.g.dart'))) {
        e.deleteSync();
      }
    }
  }

  final exports = <String>[];
  final infos = <String>[];
  var failed = false;
  for (final f in files) {
    final rel = 'samples/contracts/' + f.uri.pathSegments.last;
    try {
      final doc = parseKitxJson(f.readAsStringSync());
      final contract = parseCapabilityContract(doc);
      final gen = _Generator(contract);
      final code = gen.generate(standardVersion, rel);
      final name = _fileNameFor(contract);
      File(outDir.path + '/' + name).writeAsStringSync(code);
      exports.add(name);
      infos.add('  KitxGeneratedContractInfo(capability: ' + "'" + contract.capability + "', major: " + contract.major.toString() +
          ', digest: ' + "'" + contract.digest + "', source: '" + rel + "', requestType: '" + gen.names.requestName +
          "', responseType: '" + gen.names.responseName + "'),");
    } on KitxException catch (e) {
      stderr.writeln('error: ' + rel + ': ' + e.code + (e.reason == null ? '' : '/' + e.reason!) + ': ' + e.message);
      failed = true;
    } on _Unsupported catch (e) {
      stderr.writeln('error: ' + rel + ': ' + e.toString());
      failed = true;
    } catch (e) {
      stderr.writeln('error: ' + rel + ': ' + e.toString());
      failed = true;
    }
  }
  if (failed) {
    exitCode = 1;
    return;
  }

  final agg = StringBuffer();
  agg.writeln('// 由 kitx-standard 生成，勿手改。');
  agg.writeln('// standard: ' + standardVersion);
  agg.writeln('// source: samples/contracts/*.contract.json (aggregate)');
  agg.writeln();
  for (final e in exports) {
    agg.writeln("export '" + e + "';");
  }
  agg.writeln();
  agg.writeln('final class KitxGeneratedContractInfo {');
  agg.writeln('  final String capability;');
  agg.writeln('  final int major;');
  agg.writeln('  final String digest;');
  agg.writeln('  final String source;');
  agg.writeln('  final String requestType;');
  agg.writeln('  final String responseType;');
  agg.writeln('  const KitxGeneratedContractInfo({');
  agg.writeln('    required this.capability,');
  agg.writeln('    required this.major,');
  agg.writeln('    required this.digest,');
  agg.writeln('    required this.source,');
  agg.writeln('    required this.requestType,');
  agg.writeln('    required this.responseType,');
  agg.writeln('  });');
  agg.writeln('}');
  agg.writeln();
  agg.writeln('const List<KitxGeneratedContractInfo> kitxGeneratedContracts = <KitxGeneratedContractInfo>[');
  for (final i in infos) {
    agg.writeln(i);
  }
  agg.writeln('];');
  File(outDir.path + '/kitx_generated.dart').writeAsStringSync(agg.toString().trimRight() + '\n');

  stdout.writeln('generated ' + exports.length.toString() + ' contract binding file(s) under ' + outDir.path);
  for (final e in exports) {
    stdout.writeln('  ' + e);
  }
}
