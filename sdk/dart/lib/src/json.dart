// KitX Standard · Dart SDK
// standard: 1.0.0-draft.1
// 严格 JSON（保留数字字面量）、KCJ/JCS 规范化、SHA-256 摘要（零外部依赖）。

import 'dart:convert' show utf8, base64Decode, base64Encode;
import 'dart:typed_data';

import 'errors.dart';

enum JsonKind { nullValue, boolean, number, string, array, object }

final class JsonEntry {
  final String name;
  final JsonNode value;
  const JsonEntry(this.name, this.value);
}

/// 保留数字原始词法（text）的 JSON AST；对象成员保持输入顺序但查找按名进行。
final class JsonNode {
  final JsonKind kind;
  final bool booleanValue;
  final String? text;
  final List<JsonNode>? items;
  final List<JsonEntry>? entries;

  const JsonNode._(this.kind, this.booleanValue, this.text, this.items, this.entries);

  factory JsonNode.nullValue() => const JsonNode._(JsonKind.nullValue, false, null, null, null);
  factory JsonNode.boolean(bool value) => JsonNode._(JsonKind.boolean, value, null, null, null);
  factory JsonNode.string(String value) => JsonNode._(JsonKind.string, false, value, null, null);
  factory JsonNode.number(String lexeme) => JsonNode._(JsonKind.number, false, lexeme, null, null);
  factory JsonNode.array(List<JsonNode> items) => JsonNode._(JsonKind.array, false, null, items, null);
  factory JsonNode.object(List<JsonEntry> entries) => JsonNode._(JsonKind.object, false, null, null, entries);

  bool get isNull => kind == JsonKind.nullValue;
  bool get isBool => kind == JsonKind.boolean;
  bool get isNumber => kind == JsonKind.number;
  bool get isString => kind == JsonKind.string;
  bool get isArray => kind == JsonKind.array;
  bool get isObject => kind == JsonKind.object;

  JsonNode? getField(String name) {
    final e = entries;
    if (e == null) return null;
    for (final entry in e) {
      if (entry.name == name) return entry.value;
    }
    return null;
  }

  bool hasField(String name) => getField(name) != null;

  List<String> get fieldNames {
    final e = entries;
    if (e == null) return const [];
    return [for (final entry in e) entry.name];
  }

  /// 以 Dart 普通对象还原（数字保留 double/int；仅供工具/测试使用，不用于线协议）。
  Object? toDart() {
    switch (kind) {
      case JsonKind.nullValue:
        return null;
      case JsonKind.boolean:
        return booleanValue;
      case JsonKind.number:
        final s = text!;
        if (isPlainJsonIntegerLexeme(s)) {
          final i = int.tryParse(s);
          if (i != null) return i;
          return BigInt.tryParse(s) ?? double.parse(s);
        }
        return double.parse(s);
      case JsonKind.string:
        return text;
      case JsonKind.array:
        return [for (final item in items!) item.toDart()];
      case JsonKind.object:
        return <String, Object?>{for (final entry in entries!) entry.name: entry.value.toDart()};
    }
  }
}

/// 把普通 Dart 对象转成 JsonNode（供程序化构造请求/测试；数字不能是 double 的 NaN/Inf）。
JsonNode kitxJsonFromDart(Object? value) {
  if (value == null) return JsonNode.nullValue();
  if (value is bool) return JsonNode.boolean(value);
  if (value is String) return JsonNode.string(value);
  if (value is int) return JsonNode.number(value.toString());
  if (value is BigInt) return JsonNode.number(value.toString());
  if (value is double) {
    if (value.isNaN || value.isInfinite) {
      throw kitxOutOfRange('NaN/Infinity cannot be represented in JSON');
    }
    if (value == 0 && value.isNegative) {
      throw KitxException('invalid_argument', reason: 'negative_zero', message: 'negative zero is not allowed');
    }
    return JsonNode.number(value.toString());
  }
  if (value is List) {
    return JsonNode.array([for (final item in value) kitxJsonFromDart(item)]);
  }
  if (value is Map) {
    return JsonNode.object([
      for (final entry in value.entries) JsonEntry(entry.key.toString(), kitxJsonFromDart(entry.value)),
    ]);
  }
  throw kitxTypeMismatch('value of type ' + value.runtimeType.toString() + ' is not JSON-representable');
}

class JsonParseFailure implements Exception {
  final String code;
  final String? reason;
  final String message;
  final int offset;

  const JsonParseFailure(this.code, this.reason, this.message, this.offset);

  @override
  String toString() => 'JsonParseFailure(' + code + ': ' + message + ' @ ' + offset.toString() + ')';
}

/// 严格 UTF-8 解码：拒绝 BOM（EF BB BF 字节序列）与非法序列；不静默替换。
String kitxDecodeUtf8Strict(List<int> bytes) {
  if (bytes.length >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF) {
    throw const JsonParseFailure('protocol.error', 'bom', 'UTF-8 BOM is not allowed', 0);
  }
  try {
    return utf8.decode(bytes, allowMalformed: false);
  } on FormatException catch (e) {
    throw JsonParseFailure('protocol.error', 'invalid_utf8', 'invalid UTF-8: ' + e.message, -1);
  }
}

/// 解析严格 JSON（RFC 8259）。重复键抛 protocol.duplicate_key；其它语法错误抛 protocol.error。
JsonNode parseKitxJson(String input, {int maxParseDepth = 256}) {
  if (input.isNotEmpty && input.codeUnitAt(0) == 0xFEFF) {
    throw const JsonParseFailure('protocol.error', 'bom', 'a leading U+FEFF is not allowed', 0);
  }
  final parser = _JsonParser(input, maxParseDepth);
  final value = parser.parseDocument();
  return value;
}

final RegExp _jsonIntegerLexeme = RegExp(r'^-?(0|[1-9][0-9]*)$');

bool isPlainJsonIntegerLexeme(String raw) => _jsonIntegerLexeme.hasMatch(raw);

/// 只要数值为零且带负号（-0、-0.0、-0e3 …）就成立。
bool isNegativeZeroLexeme(String raw) {
  if (!raw.startsWith('-')) return false;
  var s = raw.substring(1);
  final e = s.indexOf(RegExp('[eE]'));
  if (e >= 0) s = s.substring(0, e);
  s = s.replaceAll('.', '');
  if (s.isEmpty) return false;
  for (var i = 0; i < s.length; i++) {
    if (s.codeUnitAt(i) != 0x30) return false;
  }
  return true;
}

class _JsonParser {
  final String s;
  final int maxDepth;
  int pos = 0;

  _JsonParser(this.s, this.maxDepth);

  JsonNode parseDocument() {
    _skipWhitespace();
    final value = _parseValue(0);
    _skipWhitespace();
    if (pos != s.length) {
      _fail('unexpected trailing content');
    }
    return value;
  }

  Never _fail(String message, {String code = 'protocol.error', String? reason}) {
    throw JsonParseFailure(code, reason, message, pos);
  }

  void _skipWhitespace() {
    while (pos < s.length) {
      final c = s.codeUnitAt(pos);
      if (c == 0x20 || c == 0x09 || c == 0x0A || c == 0x0D) {
        pos++;
      } else {
        break;
      }
    }
  }

  JsonNode _parseValue(int depth) {
    if (depth > maxDepth) {
      _fail('nesting too deep');
    }
    _skipWhitespace();
    if (pos >= s.length) _fail('unexpected end of input');
    final c = s.codeUnitAt(pos);
    if (c == 0x7B) return _parseObject(depth); // {
    if (c == 0x5B) return _parseArray(depth); // [
    if (c == 0x22) return JsonNode.string(_parseString()); // "
    if (c == 0x74) {
      _expectLiteral('true');
      return JsonNode.boolean(true);
    }
    if (c == 0x66) {
      _expectLiteral('false');
      return JsonNode.boolean(false);
    }
    if (c == 0x6E) {
      _expectLiteral('null');
      return JsonNode.nullValue();
    }
    if (c == 0x2D || (c >= 0x30 && c <= 0x39)) {
      return JsonNode.number(_parseNumber());
    }
    _fail('unexpected character in JSON');
  }

  void _expectLiteral(String literal) {
    if (!s.startsWith(literal, pos)) {
      _fail('invalid literal');
    }
    pos += literal.length;
  }

  JsonNode _parseObject(int depth) {
    pos++; // {
    final entries = <JsonEntry>[];
    final seen = <String>{};
    _skipWhitespace();
    if (pos < s.length && s.codeUnitAt(pos) == 0x7D) {
      pos++;
      return JsonNode.object(entries);
    }
    while (true) {
      _skipWhitespace();
      if (pos >= s.length || s.codeUnitAt(pos) != 0x22) {
        _fail('object key must be a string');
      }
      final keyPos = pos;
      final key = _parseString();
      if (!seen.add(key)) {
        throw JsonParseFailure('protocol.duplicate_key', null, 'duplicate object key', keyPos);
      }
      _skipWhitespace();
      if (pos >= s.length || s.codeUnitAt(pos) != 0x3A) {
        _fail('expected colon after object key');
      }
      pos++;
      final value = _parseValue(depth + 1);
      entries.add(JsonEntry(key, value));
      _skipWhitespace();
      if (pos >= s.length) _fail('unterminated object');
      final c = s.codeUnitAt(pos);
      if (c == 0x2C) {
        pos++;
        continue;
      }
      if (c == 0x7D) {
        pos++;
        return JsonNode.object(entries);
      }
      _fail('expected comma or closing brace');
    }
  }

  JsonNode _parseArray(int depth) {
    pos++; // [
    final items = <JsonNode>[];
    _skipWhitespace();
    if (pos < s.length && s.codeUnitAt(pos) == 0x5D) {
      pos++;
      return JsonNode.array(items);
    }
    while (true) {
      items.add(_parseValue(depth + 1));
      _skipWhitespace();
      if (pos >= s.length) _fail('unterminated array');
      final c = s.codeUnitAt(pos);
      if (c == 0x2C) {
        pos++;
        continue;
      }
      if (c == 0x5D) {
        pos++;
        return JsonNode.array(items);
      }
      _fail('expected comma or closing bracket');
    }
  }

  String _parseString() {
    pos++; // opening quote
    final out = StringBuffer();
    while (true) {
      if (pos >= s.length) _fail('unterminated string');
      final c = s.codeUnitAt(pos++);
      if (c == 0x22) break;
      if (c == 0x5C) {
        if (pos >= s.length) _fail('unterminated escape');
        final esc = s.codeUnitAt(pos++);
        switch (esc) {
          case 0x22:
            out.writeCharCode(0x22);
            break;
          case 0x5C:
            out.writeCharCode(0x5C);
            break;
          case 0x2F:
            out.writeCharCode(0x2F);
            break;
          case 0x62:
            out.writeCharCode(0x08);
            break;
          case 0x66:
            out.writeCharCode(0x0C);
            break;
          case 0x6E:
            out.writeCharCode(0x0A);
            break;
          case 0x72:
            out.writeCharCode(0x0D);
            break;
          case 0x74:
            out.writeCharCode(0x09);
            break;
          case 0x75:
            final u1 = _readHex4();
            if (u1 >= 0xD800 && u1 <= 0xDBFF) {
              // 高代理必须紧跟 \u 低代理。
              if (pos + 1 >= s.length || s.codeUnitAt(pos) != 0x5C || s.codeUnitAt(pos + 1) != 0x75) {
                _fail('lone high surrogate escape');
              }
              pos += 2;
              final u2 = _readHex4();
              if (u2 < 0xDC00 || u2 > 0xDFFF) {
                _fail('high surrogate escape is not followed by a low surrogate');
              }
              out.writeCharCode(u1);
              out.writeCharCode(u2);
            } else if (u1 >= 0xDC00 && u1 <= 0xDFFF) {
              _fail('lone low surrogate escape');
            } else {
              out.writeCharCode(u1);
            }
            break;
          default:
            _fail('invalid string escape');
        }
        continue;
      }
      if (c < 0x20) _fail('unescaped control character in string');
      if (c >= 0xD800 && c <= 0xDBFF) {
        if (pos >= s.length) _fail('lone high surrogate in string');
        final c2 = s.codeUnitAt(pos);
        if (c2 < 0xDC00 || c2 > 0xDFFF) _fail('lone high surrogate in string');
        out.writeCharCode(c);
        out.writeCharCode(c2);
        pos++;
      } else if (c >= 0xDC00 && c <= 0xDFFF) {
        _fail('lone low surrogate in string');
      } else {
        out.writeCharCode(c);
      }
    }
    return out.toString();
  }

  int _readHex4() {
    if (pos + 4 > s.length) _fail('truncated \\u escape');
    var value = 0;
    for (var i = 0; i < 4; i++) {
      final c = s.codeUnitAt(pos++);
      int d;
      if (c >= 0x30 && c <= 0x39) {
        d = c - 0x30;
      } else if (c >= 0x41 && c <= 0x46) {
        d = c - 0x41 + 10;
      } else if (c >= 0x61 && c <= 0x66) {
        d = c - 0x61 + 10;
      } else {
        _fail('invalid hex digit in \\u escape');
      }
      value = value * 16 + d;
    }
    return value;
  }

  String _parseNumber() {
    final start = pos;
    if (pos < s.length && s.codeUnitAt(pos) == 0x2D) pos++;
    if (pos >= s.length) _fail('truncated number');
    final first = s.codeUnitAt(pos);
    if (first == 0x30) {
      pos++;
      if (pos < s.length) {
        final c = s.codeUnitAt(pos);
        if (c >= 0x30 && c <= 0x39) _fail('leading zeros are not allowed');
      }
    } else if (first >= 0x31 && first <= 0x39) {
      pos++;
      while (pos < s.length) {
        final c = s.codeUnitAt(pos);
        if (c < 0x30 || c > 0x39) break;
        pos++;
      }
    } else {
      _fail('invalid number');
    }
    if (pos < s.length && s.codeUnitAt(pos) == 0x2E) {
      pos++;
      if (pos >= s.length) _fail('fractional part is empty');
      var count = 0;
      while (pos < s.length) {
        final c = s.codeUnitAt(pos);
        if (c < 0x30 || c > 0x39) break;
        pos++;
        count++;
      }
      if (count == 0) _fail('fractional part is empty');
    }
    if (pos < s.length) {
      final e = s.codeUnitAt(pos);
      if (e == 0x65 || e == 0x45) {
        pos++;
        if (pos < s.length) {
          final sign = s.codeUnitAt(pos);
          if (sign == 0x2B || sign == 0x2D) pos++;
        }
        var count = 0;
        while (pos < s.length) {
          final c = s.codeUnitAt(pos);
          if (c < 0x30 || c > 0x39) break;
          pos++;
          count++;
        }
        if (count == 0) _fail('exponent has no digits');
      }
    }
    return s.substring(start, pos);
  }
}

// ---------------------------------------------------------------------------
// KCJ (RFC 8785 JCS)
// ---------------------------------------------------------------------------

/// 按 UTF-16 码元序比较（JCS 的键排序规则；不依赖 String.compareTo 的实现语义）。
int kitxCompareUtf16(String a, String b) {
  final n = a.length < b.length ? a.length : b.length;
  for (var i = 0; i < n; i++) {
    final ca = a.codeUnitAt(i);
    final cb = b.codeUnitAt(i);
    if (ca != cb) return ca < cb ? -1 : 1;
  }
  if (a.length == b.length) return 0;
  return a.length < b.length ? -1 : 1;
}

String kitxCanonicalize(JsonNode value) {
  final out = StringBuffer();
  _writeCanonical(value, out);
  return out.toString();
}

void _writeCanonical(JsonNode node, StringBuffer out) {
  switch (node.kind) {
    case JsonKind.nullValue:
      out.write('null');
      return;
    case JsonKind.boolean:
      out.write(node.booleanValue ? 'true' : 'false');
      return;
    case JsonKind.number:
      out.write(_canonicalNumber(node.text!));
      return;
    case JsonKind.string:
      _writeCanonicalString(node.text!, out);
      return;
    case JsonKind.array:
      out.write('[');
      final items = node.items!;
      for (var i = 0; i < items.length; i++) {
        if (i > 0) out.write(',');
        _writeCanonical(items[i], out);
      }
      out.write(']');
      return;
    case JsonKind.object:
      out.write('{');
      final sorted = List<JsonEntry>.from(node.entries!)..sort((a, b) => kitxCompareUtf16(a.name, b.name));
      for (var i = 0; i < sorted.length; i++) {
        if (i > 0) out.write(',');
        _writeCanonicalString(sorted[i].name, out);
        out.write(':');
        _writeCanonical(sorted[i].value, out);
      }
      out.write('}');
      return;
  }
}

void _writeCanonicalString(String value, StringBuffer out) {
  out.writeCharCode(0x22);
  for (var i = 0; i < value.length; i++) {
    final c = value.codeUnitAt(i);
    switch (c) {
      case 0x22:
        out.write(r'\"');
        break;
      case 0x5C:
        out.write(r'\\');
        break;
      case 0x08:
        out.write(r'\b');
        break;
      case 0x0C:
        out.write(r'\f');
        break;
      case 0x0A:
        out.write(r'\n');
        break;
      case 0x0D:
        out.write(r'\r');
        break;
      case 0x09:
        out.write(r'\t');
        break;
      default:
        if (c < 0x20) {
          out.write(r'\u00');
          out.write(c.toRadixString(16).padLeft(2, '0'));
        } else {
          out.writeCharCode(c);
        }
    }
  }
  out.writeCharCode(0x22);
}

String _canonicalNumber(String raw) {
  if (isNegativeZeroLexeme(raw)) {
    throw KitxException('invalid_argument', reason: 'negative_zero', message: 'negative zero is not allowed');
  }
  if (isPlainJsonIntegerLexeme(raw)) {
    return raw;
  }
  final value = double.tryParse(raw);
  if (value == null || value.isNaN || value.isInfinite) {
    throw kitxOutOfRange('number is not representable as a finite Float64');
  }
  if (value == 0) return '0';
  return _formatDoubleEcma(value);
}

/// 近似 ECMAScript Number::toString 的输出（最短往返由 Dart double.toString 提供，
/// 再按 ES 的 1e-6 / 1e21 阈值与 e+/e- 形式整理）。
String _formatDoubleEcma(double value) {
  if (value == 0) return '0';
  final negative = value < 0;
  final abs = negative ? -value : value;
  final s = abs.toString();
  String mantissa;
  int exponent;
  final eAt = s.indexOf(RegExp('[eE]'));
  if (eAt >= 0) {
    mantissa = s.substring(0, eAt);
    exponent = int.parse(s.substring(eAt + 1));
  } else {
    mantissa = s;
    exponent = 0;
  }
  final dot = mantissa.indexOf('.');
  String digits;
  int sciExp;
  if (dot >= 0) {
    digits = mantissa.substring(0, dot) + mantissa.substring(dot + 1);
    sciExp = exponent + dot - 1;
  } else {
    digits = mantissa;
    sciExp = exponent + digits.length - 1;
  }
  var lead = 0;
  while (lead < digits.length - 1 && digits.codeUnitAt(lead) == 0x30) {
    lead++;
  }
  if (lead > 0) {
    digits = digits.substring(lead);
    sciExp -= lead;
  }
  var end = digits.length;
  while (end > 1 && digits.codeUnitAt(end - 1) == 0x30) {
    end--;
  }
  digits = digits.substring(0, end);

  String body;
  if (sciExp >= -6 && sciExp < 21) {
    if (sciExp >= digits.length - 1) {
      body = digits + '0' * (sciExp - (digits.length - 1));
    } else if (sciExp >= 0) {
      body = digits.substring(0, sciExp + 1) + '.' + digits.substring(sciExp + 1);
    } else {
      body = '0.' + '0' * (-sciExp - 1) + digits;
    }
  } else {
    final expText = (sciExp >= 0 ? '+' : '-') + sciExp.abs().toString();
    body = digits.length == 1
        ? digits + 'e' + expText
        : digits.substring(0, 1) + '.' + digits.substring(1) + 'e' + expText;
  }
  return negative ? '-' + body : body;
}

// ---------------------------------------------------------------------------
// SHA-256 (FIPS 180-4) —— 零外部依赖
// ---------------------------------------------------------------------------

const List<int> _sha256K = [
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5,
  0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
  0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc,
  0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
  0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
  0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3,
  0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5,
  0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
  0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

int _rotr32(int x, int n) => ((x >>> n) | ((x << (32 - n)) & 0xffffffff)) & 0xffffffff;

/// SHA-256，返回小写 64 位十六进制。
String kitxSha256Hex(List<int> data) {
  final h = <int>[
    0x6a09e667,
    0xbb67ae85,
    0x3c6ef372,
    0xa54ff53a,
    0x510e527f,
    0x9b05688c,
    0x1f83d9ab,
    0x5be0cd19,
  ];

  final bitLength = data.length * 8;
  final paddedLength = ((data.length + 9 + 63) ~/ 64) * 64;
  final padded = Uint8List(paddedLength);
  padded.setRange(0, data.length, data);
  padded[data.length] = 0x80;
  final view = ByteData.sublistView(padded);
  final highBits = bitLength ~/ 0x100000000;
  final lowBits = bitLength % 0x100000000;
  view.setUint32(paddedLength - 8, highBits, Endian.big);
  view.setUint32(paddedLength - 4, lowBits, Endian.big);

  final w = Uint32List(64);
  for (var chunk = 0; chunk < paddedLength; chunk += 64) {
    for (var i = 0; i < 16; i++) {
      w[i] = view.getUint32(chunk + i * 4, Endian.big);
    }
    for (var i = 16; i < 64; i++) {
      final x = w[i - 15];
      final y = w[i - 2];
      final s0 = _rotr32(x, 7) ^ _rotr32(x, 18) ^ (x >>> 3);
      final s1 = _rotr32(y, 17) ^ _rotr32(y, 19) ^ (y >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) & 0xffffffff;
    }

    var a = h[0], b = h[1], c = h[2], d = h[3];
    var e = h[4], f = h[5], g = h[6], hh = h[7];
    for (var i = 0; i < 64; i++) {
      final s1 = _rotr32(e, 6) ^ _rotr32(e, 11) ^ _rotr32(e, 25);
      final ch = (e & f) ^ ((~e & 0xffffffff) & g);
      final temp1 = (hh + s1 + ch + _sha256K[i] + w[i]) & 0xffffffff;
      final s0 = _rotr32(a, 2) ^ _rotr32(a, 13) ^ _rotr32(a, 22);
      final maj = (a & b) ^ (a & c) ^ (b & c);
      final temp2 = (s0 + maj) & 0xffffffff;
      hh = g;
      g = f;
      f = e;
      e = (d + temp1) & 0xffffffff;
      d = c;
      c = b;
      b = a;
      a = (temp1 + temp2) & 0xffffffff;
    }

    h[0] = (h[0] + a) & 0xffffffff;
    h[1] = (h[1] + b) & 0xffffffff;
    h[2] = (h[2] + c) & 0xffffffff;
    h[3] = (h[3] + d) & 0xffffffff;
    h[4] = (h[4] + e) & 0xffffffff;
    h[5] = (h[5] + f) & 0xffffffff;
    h[6] = (h[6] + g) & 0xffffffff;
    h[7] = (h[7] + hh) & 0xffffffff;
  }

  final out = StringBuffer();
  for (final word in h) {
    out.write((word >>> 24 & 0xff).toRadixString(16).padLeft(2, '0'));
    out.write((word >>> 16 & 0xff).toRadixString(16).padLeft(2, '0'));
    out.write((word >>> 8 & 0xff).toRadixString(16).padLeft(2, '0'));
    out.write((word & 0xff).toRadixString(16).padLeft(2, '0'));
  }
  return out.toString();
}

/// digest(文档) = "sha256:" + sha256(UTF8(KCJ(去掉顶层 digest 字段的文档)))。
String kitxDocumentDigest(JsonNode document) {
  JsonNode stripped = document;
  if (document.isObject) {
    stripped = JsonNode.object([
      for (final entry in document.entries!)
        if (entry.name != 'digest') entry,
    ]);
  }
  final canonical = kitxCanonicalize(stripped);
  return 'sha256:' + kitxSha256Hex(utf8.encode(canonical));
}

bool kitxIsSha256Digest(String value) => RegExp(r'^sha256:[0-9a-f]{64}$').hasMatch(value);

/// 标准 base64（带 = 填充、无空白）校验并解码；非法返回 null。
List<int>? kitxDecodeBase64Strict(String value) {
  if (value.isEmpty) return <int>[];
  final re = RegExp(r'^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$');
  if (!re.hasMatch(value)) return null;
  try {
    final bytes = base64Decode(value);
    // 再编码应与原文逐字相同（排除非零填充位等非规范形态）。
    if (base64Encode(bytes) != value) return null;
    return bytes;
  } on FormatException {
    return null;
  }
}
