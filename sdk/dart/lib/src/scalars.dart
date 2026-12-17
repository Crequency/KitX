// KitX Standard · Dart SDK
// 标量语义包装：Int64/UInt64 → BigInt；DateTime → 微秒原生 DateTime + 完整纳秒；Duration 保留 (seconds, nanos)。

import 'errors.dart';
import 'json.dart';

final RegExp _int64Lexeme = RegExp(r'^-?(0|[1-9][0-9]*)$');
final RegExp _uint64Lexeme = RegExp(r'^(0|[1-9][0-9]*)$');
final BigInt _i64Min = BigInt.parse('-9223372036854775808');
final BigInt _i64Max = BigInt.parse('9223372036854775807');
final BigInt _u64Max = BigInt.parse('18446744073709551615');

/// 解析 Int64 规范十进制字符串（范围 i64）。用于 seconds 等。
BigInt kitxParseInt64String(String raw) {
  if (raw == '-0') {
    throw KitxException('invalid_argument', reason: 'negative_zero', message: 'negative zero is not allowed');
  }
  if (!_int64Lexeme.hasMatch(raw)) {
    throw kitxTypeMismatch('not a canonical Int64 decimal string');
  }
  final value = BigInt.parse(raw);
  if (value < _i64Min || value > _i64Max) {
    throw kitxOutOfRange('Int64 out of range');
  }
  return value;
}

/// 解析 UInt64 规范十进制字符串（0..2^64-1）。Dart 侧以 BigInt 承载，避免有符号 int64 溢出。
BigInt kitxParseUInt64String(String raw) {
  if (raw == '-0') {
    throw KitxException('invalid_argument', reason: 'negative_zero', message: 'negative zero is not allowed');
  }
  if (!_uint64Lexeme.hasMatch(raw)) {
    throw kitxTypeMismatch('not a canonical UInt64 decimal string');
  }
  final value = BigInt.parse(raw);
  if (value > _u64Max) {
    throw kitxOutOfRange('UInt64 out of range');
  }
  return value;
}

/// 规范十进制字符串（无范围限制），给 constraints.minimum/maximum 等使用。
BigInt? kitxTryParseCanonicalInteger(String raw) {
  if (raw == '-0') return null;
  if (!_int64Lexeme.hasMatch(raw)) return null;
  return BigInt.tryParse(raw);
}

class KitxDateTime {
  final int year;
  final int month;
  final int day;
  final int hour;
  final int minute;
  final int second;
  /// 秒内纳秒数 0..999999999。
  final int nanosecond;
  final String raw;

  const KitxDateTime({
    required this.year,
    required this.month,
    required this.day,
    required this.hour,
    required this.minute,
    required this.second,
    required this.nanosecond,
    required this.raw,
  });

  /// Dart 原生 DateTime 只有微秒；纳秒部分被保留在 nanosecond 中，不静默改写 raw。
  DateTime toDartUtc() {
    final ms = nanosecond ~/ 1000000;
    final us = (nanosecond ~/ 1000) % 1000;
    return DateTime.utc(year, month, day, hour, minute, second, ms, us);
  }

  int get microsecond => (nanosecond ~/ 1000) % 1000000;
  int get millisecond => nanosecond ~/ 1000000;
}

final RegExp _dateTimeZ = RegExp(r'^([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2}):([0-9]{2})(?:\.([0-9]{1,9}))?Z$');
final RegExp _offsetLike = RegExp(r'^([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2}):([0-9]{2})(?:\.[0-9]{1,9})?(?:[+-][0-9]{2}:[0-9]{2}|\+[0-9]{2}:[0-9]{2}(?::[0-9]{2})?)$');

int _daysInMonth(int year, int month) {
  const days = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
  if (month == 2) {
    final leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    return leap ? 29 : 28;
  }
  return days[month - 1];
}

int _precisionLimit(String granularity) {
  switch (granularity) {
    case 'ms':
      return 3;
    case 'us':
      return 6;
    case 'ns':
      return 9;
    default:
      throw kitxTypeMismatch('unknown DateTime granularity: ' + granularity);
  }
}

/// 严格 RFC 3339 UTC 'Z'。非 UTC 偏移（+08:00 等）优先报 not_utc；其它格式错报 type_mismatch。
KitxDateTime kitxParseDateTimeString(String raw, {String granularity = 'ms', String path = '\$'}) {
  final m = _dateTimeZ.firstMatch(raw);
  if (m == null) {
    if (_offsetLike.hasMatch(raw)) {
      throw KitxException('invalid_argument', reason: 'not_utc', message: 'DateTime must be UTC with a trailing Z: ' + path);
    }
    throw kitxTypeMismatch('DateTime is not in RFC 3339 UTC Z form: ' + path);
  }
  final year = int.parse(m.group(1)!);
  final month = int.parse(m.group(2)!);
  final day = int.parse(m.group(3)!);
  final hour = int.parse(m.group(4)!);
  final minute = int.parse(m.group(5)!);
  final second = int.parse(m.group(6)!);
  final frac = m.group(7);
  if (year < 1 || year > 9999) throw kitxTypeMismatch('DateTime year out of range: ' + path);
  if (month < 1 || month > 12) throw kitxTypeMismatch('DateTime month out of range: ' + path);
  if (day < 1 || day > _daysInMonth(year, month)) throw kitxTypeMismatch('DateTime day out of range: ' + path);
  if (hour > 23 || minute > 59 || second > 59) throw kitxTypeMismatch('DateTime time component out of range: ' + path);
  final digits = frac?.length ?? 0;
  if (digits > _precisionLimit(granularity)) {
    throw kitxConstraintViolation('DateTime precision exceeds declared granularity ' + granularity + ': ' + path);
  }
  var nanos = 0;
  if (frac != null) {
    final padded = frac.padRight(9, '0');
    nanos = int.parse(padded);
  }
  return KitxDateTime(
    year: year,
    month: month,
    day: day,
    hour: hour,
    minute: minute,
    second: second,
    nanosecond: nanos,
    raw: raw,
  );
}

class KitxDuration {
  /// seconds 在 Int64 范围内；nanos 在 [-999999999, 999999999] 且符号规则由解析器保证。
  final int seconds;
  final int nanos;
  final String rawSeconds;

  const KitxDuration(this.seconds, this.nanos, this.rawSeconds);

  bool get isZero => seconds == 0 && nanos == 0;

  /// Dart 原生 Duration 只有微秒精度：纳秒部分被截断到微秒（向零），原文仍在 rawSeconds。
  Duration toDartDuration() => Duration(seconds: seconds, microseconds: nanos ~/ 1000);

  /// 总纳秒数（BigInt，避免溢出）。
  BigInt get totalNanoseconds => BigInt.from(seconds) * BigInt.from(1000000000) + BigInt.from(nanos);
}

/// Duration 唯一规范形：{seconds: Int64 字符串, nanos: 有符号 Int32}，closed，二者恰为两键。
/// 规则：|nanos| < 1e9 且 (nanos == 0 || sign(nanos) == sign(seconds))。
KitxDuration kitxParseDuration(JsonNode node, {String path = '\$'}) {
  if (!node.isObject) {
    throw kitxTypeMismatch('Duration must be an object {seconds,nanos}: ' + path);
  }
  final secondsNode = node.getField('seconds');
  final nanosNode = node.getField('nanos');
  if (secondsNode == null) throw kitxMissing('Duration.seconds is required: ' + path, field: 'seconds');
  if (nanosNode == null) throw kitxMissing('Duration.nanos is required: ' + path, field: 'nanos');
  for (final entry in node.entries!) {
    if (entry.name != 'seconds' && entry.name != 'nanos') {
      throw kitxUnknownField(entry.name);
    }
  }

  // seconds：Int64 线形状（字符串）。
  if (secondsNode.isNumber) {
    throw KitxException('invalid_argument', reason: 'int64_must_be_string', message: 'Duration.seconds must be a string');
  }
  if (!secondsNode.isString) {
    throw kitxTypeMismatch('Duration.seconds must be a string');
  }
  final secondsBig = kitxParseInt64String(secondsNode.text!);
  final seconds = secondsBig.toInt();

  // nanos：JSON 整数（禁指数/小数点/字符串），有符号 Int32 范围 [-999999999, 999999999]。
  if (!nanosNode.isNumber) {
    throw kitxTypeMismatch('Duration.nanos must be a JSON integer');
  }
  final rawNanos = nanosNode.text!;
  if (isNegativeZeroLexeme(rawNanos)) {
    throw KitxException('invalid_argument', reason: 'negative_zero', message: 'Duration.nanos must not be -0');
  }
  if (!isPlainJsonIntegerLexeme(rawNanos)) {
    throw kitxTypeMismatch('Duration.nanos must be a JSON integer without fraction or exponent');
  }
  final nanosBig = BigInt.parse(rawNanos);
  if (nanosBig < BigInt.from(-999999999) || nanosBig > BigInt.from(999999999)) {
    throw kitxOutOfRange('Duration.nanos must be within [-999999999, 999999999]');
  }
  final nanos = nanosBig.toInt();
  if (nanos != 0 && seconds != 0 && ((nanos > 0) != (seconds > 0))) {
    throw KitxException('invalid_argument', reason: 'duration_sign_mismatch', message: 'Duration.nanos and Duration.seconds must have the same sign');
  }
  return KitxDuration(seconds, nanos, secondsNode.text!);
}
