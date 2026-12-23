// KitX Standard · Dart SDK
// KTM 类型表达式解析（spec/02）与值校验（spec/03 §7.2 的检查顺序）。

import 'dart:typed_data';

import 'errors.dart';
import 'json.dart';
import 'limits.dart';
import 'resource_ref.dart';
import 'scalars.dart';

sealed class KtmType {
  final String? description;
  const KtmType(this.description);
}

final class KtmPrimitive extends KtmType {
  final String name;
  final Map<String, JsonNode> constraints;
  const KtmPrimitive(this.name, this.constraints, {String? description}) : super(description);
}

final class KtmList extends KtmType {
  final KtmType items;
  final int? minItems;
  final int? maxItems;
  const KtmList(this.items, {this.minItems, this.maxItems, String? description}) : super(description);
}

final class KtmMap extends KtmType {
  final KtmType values;
  final int? maxEntries;
  const KtmMap(this.values, {this.maxEntries, String? description}) : super(description);
}

final class KtmOptional extends KtmType {
  final KtmType inner;
  const KtmOptional(this.inner, {String? description}) : super(description);
}

final class KtmRecordField {
  final String name;
  final KtmType type;
  final bool required;
  final String? description;
  final JsonNode? defaultValue;
  const KtmRecordField(this.name, this.type, this.required, {this.description, this.defaultValue});
}

final class KtmRecord extends KtmType {
  final List<KtmRecordField> fields;
  final bool closed;
  const KtmRecord(this.fields, {this.closed = true, String? description}) : super(description);
}

final class KtmEnum extends KtmType {
  final List<String> values;
  final Set<String> _valueSet;
  KtmEnum(this.values, {String? description})
      : _valueSet = values.toSet(),
        super(description);
  bool contains(String value) => _valueSet.contains(value);
}

final class KtmUnionVariant {
  final String tag;
  final KtmType type;
  const KtmUnionVariant(this.tag, this.type);
}

final class KtmUnion extends KtmType {
  final String tag;
  final List<KtmUnionVariant> variants;
  const KtmUnion(this.variants, {this.tag = 'kind', String? description}) : super(description);
}

final class KtmRef extends KtmType {
  final String name;
  const KtmRef(this.name, {String? description}) : super(description);
}

final class KtmResourceRefType extends KtmType {
  final String? mediaType;
  final bool? immutable;
  final bool? digestRequired;
  const KtmResourceRefType({this.mediaType, this.immutable, this.digestRequired, String? description})
      : super(description);
}

final class KtmJsonType extends KtmType {
  const KtmJsonType({String? description}) : super(description);
}

class KtmTypeRegistry {
  final Map<String, KtmType> namedTypes;
  KtmTypeRegistry([Map<String, KtmType>? namedTypes]) : namedTypes = namedTypes ?? <String, KtmType>{};

  KtmType? lookup(String name) => namedTypes[name];
}

KtmTypeRegistry kitxCoreTypeRegistry() {
  return KtmTypeRegistry(<String, KtmType>{
    'kitx.core.ResourceRef': const KtmResourceRefType(digestRequired: true),
  });
}

const Set<String> _primitiveNames = {
  'Bool', 'Int32', 'Int64', 'UInt32', 'UInt64', 'Float32', 'Float64', 'Decimal',
  'String', 'Bytes', 'DateTime', 'Duration', 'Uuid', 'Url', 'FsPath', 'Json',
};

const Set<String> _reservedKinds = {'result', 'stream', 'handle'};

const Set<String> _constraintKeys = {
  'minLength', 'maxLength', 'pattern', 'minSize', 'maxSize', 'mediaType', 'minimum', 'maximum',
  'multipleOf', 'scale', 'precision', 'granularity', 'schemes', 'scope', 'minItems', 'maxItems',
  'maxEntries', 'digestRequired', 'immutable',
};

final RegExp _fieldNamePattern = RegExp(r'^[a-z][a-zA-Z0-9]{0,63}$');
final RegExp _enumValuePattern = RegExp(r'^[a-z][a-z0-9_]{0,63}$');
final RegExp _typeRefPattern = RegExp(r'^kitx(\.[A-Za-z][A-Za-z0-9]*)+$');
final RegExp _capabilityPattern = RegExp(r'^kitx(\.[a-z]([a-z0-9-]*[a-z0-9])?)+$');

String _kindOf(JsonNode node) {
  if (!node.isObject) {
    throw KitxException('invalid_argument', message: 'type expression must be an object');
  }
  final k = node.getField('kind');
  if (k == null || !k.isString) {
    throw KitxException('invalid_argument', message: 'type expression requires a string kind');
  }
  return k.text!;
}

/// 第 1 阶段（spec/03 §7.2 1.1）：保留类型识别先于 schema 校验。
void kitxScanReservedTypes(JsonNode node) {
  if (node.isArray) {
    for (final item in node.items!) {
      kitxScanReservedTypes(item);
    }
    return;
  }
  if (!node.isObject) return;
  final kindNode = node.getField('kind');
  if (kindNode != null && kindNode.isString && _reservedKinds.contains(kindNode.text)) {
    final kind = kindNode.text!;
    throw kitxVersionNotSupported(kind + '_not_supported', 'reserved type kind is not supported in M1: ' + kind);
  }
  for (final entry in node.entries!) {
    // default 是文档便捷值，不是类型表达式的一部分。
    if (entry.name == 'default') continue;
    kitxScanReservedTypes(entry.value);
  }
}

class KtmTypeParser {
  final KtmTypeRegistry registry;

  KtmTypeParser([KtmTypeRegistry? registry]) : registry = registry ?? kitxCoreTypeRegistry();

  /// 完整阶段 1：保留类型 → 形状 → 未知 kind。
  KtmType parse(JsonNode node) {
    kitxScanReservedTypes(node);
    return parseExpression(node);
  }

  /// 已知已经过保留类型扫描后的表达式解析。
  KtmType parseExpression(JsonNode node) {
    final kind = _kindOf(node);
    switch (kind) {
      case 'primitive':
        return _parsePrimitive(node);
      case 'list':
        return _parseList(node);
      case 'map':
        return _parseMap(node);
      case 'optional':
        return _parseOptional(node);
      case 'record':
        return _parseRecord(node);
      case 'enum':
        return _parseEnum(node);
      case 'union':
        return _parseUnion(node);
      case 'ref':
        return _parseRef(node);
      case 'resourceRef':
        return _parseResourceRefType(node);
      case 'json':
        _allowKeys(node, {'kind', 'description'});
        return KtmJsonType(description: _parseDescription(node));
      default:
        throw kitxInvalid('unknown_type_kind', 'unknown KTM type kind: ' + kind);
    }
  }

  void _allowKeys(JsonNode node, Set<String> allowed) {
    for (final entry in node.entries!) {
      if (!allowed.contains(entry.name)) {
        throw KitxException('invalid_argument', message: 'unexpected key in KTM type expression: ' + entry.name);
      }
    }
  }

  String? _parseDescription(JsonNode node) {
    final d = node.getField('description');
    if (d == null) return null;
    if (!d.isString) {
      throw KitxException('invalid_argument', message: 'description must be a string');
    }
    if (d.text!.length > 2048) {
      throw KitxException('invalid_argument', message: 'description exceeds 2048 characters');
    }
    return d.text!;
  }

  int? _optionalInt(JsonNode node, String name, {int min = 0, int? max}) {
    final v = node.getField(name);
    if (v == null) return null;
    if (!v.isNumber || !isPlainJsonIntegerLexeme(v.text!)) {
      throw KitxException('invalid_argument', message: name + ' must be an integer');
    }
    final value = int.tryParse(v.text!);
    if (value == null) throw KitxException('invalid_argument', message: name + ' is out of range');
    if (value < min || (max != null && value > max)) {
      throw KitxException('invalid_argument', message: name + ' is outside its allowed range');
    }
    return value;
  }

  bool _isIntLike(JsonNode v) => v.isNumber && isPlainJsonIntegerLexeme(v.text!);

  Map<String, JsonNode> _parseConstraints(JsonNode? c) {
    final out = <String, JsonNode>{};
    if (c == null) return out;
    if (!c.isObject) {
      throw KitxException('invalid_argument', message: 'constraints must be an object');
    }
    for (final entry in c.entries!) {
      final name = entry.name;
      if (!_constraintKeys.contains(name)) {
        // 元 schema 说明：未列出的键属于未知约束，实现应忽略而非报错。
        continue;
      }
      final v = entry.value;
      switch (name) {
        case 'minLength':
        case 'maxLength':
        case 'minSize':
        case 'maxSize':
          if (!_isIntLike(v) || BigInt.parse(v.text!) < BigInt.zero) {
            throw KitxException('invalid_argument', message: name + ' must be a non-negative integer');
          }
          break;
        case 'pattern':
          if (!v.isString) throw KitxException('invalid_argument', message: 'constraint pattern must be a string');
          try {
            RegExp(v.text!);
          } on FormatException {
            throw KitxException('invalid_argument', message: 'constraint pattern is not a valid regular expression');
          }
          break;
        case 'mediaType':
          if (!v.isString || v.text!.isEmpty || v.text!.length > 255) {
            throw KitxException('invalid_argument', message: 'constraint mediaType must be a string of 1..255');
          }
          break;
        case 'scale':
          if (!_isIntLike(v) || BigInt.parse(v.text!) < BigInt.zero || BigInt.parse(v.text!) > BigInt.from(18)) {
            throw KitxException('invalid_argument', message: 'constraint scale must be 0..18');
          }
          break;
        case 'precision':
          if (!_isIntLike(v) || BigInt.parse(v.text!) < BigInt.one || BigInt.parse(v.text!) > BigInt.from(38)) {
            throw KitxException('invalid_argument', message: 'constraint precision must be 1..38');
          }
          break;
        case 'granularity':
          if (!v.isString || !const {'ms', 'us', 'ns'}.contains(v.text)) {
            throw KitxException('invalid_argument', message: 'constraint granularity must be ms/us/ns');
          }
          break;
        case 'schemes':
          if (!v.isArray || v.items!.isEmpty) {
            throw KitxException('invalid_argument', message: 'constraint schemes must be a non-empty array');
          }
          final seen = <String>{};
          for (final item in v.items!) {
            if (!item.isString || !seen.add(item.text!)) {
              throw KitxException('invalid_argument', message: 'constraint schemes must contain unique strings');
            }
          }
          break;
        case 'scope':
          if (!v.isString || !const {'kitx-fs', 'host'}.contains(v.text)) {
            throw KitxException('invalid_argument', message: 'constraint scope must be kitx-fs or host');
          }
          break;
        case 'minItems':
          if (!_isIntLike(v) || BigInt.parse(v.text!) < BigInt.zero) {
            throw KitxException('invalid_argument', message: 'minItems must be a non-negative integer');
          }
          break;
        case 'maxItems':
          if (!_isIntLike(v) || BigInt.parse(v.text!) < BigInt.zero || BigInt.parse(v.text!) > BigInt.from(4096)) {
            throw KitxException('invalid_argument', message: 'maxItems must be 0..4096');
          }
          break;
        case 'maxEntries':
          if (!_isIntLike(v) || BigInt.parse(v.text!) < BigInt.zero || BigInt.parse(v.text!) > BigInt.from(1024)) {
            throw KitxException('invalid_argument', message: 'maxEntries must be 0..1024');
          }
          break;
        case 'digestRequired':
        case 'immutable':
          if (!v.isBool) throw KitxException('invalid_argument', message: name + ' must be a boolean');
          break;
        case 'minimum':
        case 'maximum':
        case 'multipleOf':
          // 形状由具体 primitive 决定（数字或十进制字符串），校验时再检查。
          break;
      }
      out[name] = v;
    }
    return out;
  }

  KtmType _parsePrimitive(JsonNode node) {
    _allowKeys(node, {'kind', 'name', 'description', 'constraints'});
    final nameNode = node.getField('name');
    if (nameNode == null || !nameNode.isString) {
      throw KitxException('invalid_argument', message: 'primitive type requires a string name');
    }
    final name = nameNode.text!;
    if (!_primitiveNames.contains(name)) {
      throw KitxException('invalid_argument', message: 'unknown primitive name: ' + name);
    }
    final constraints = _parseConstraints(node.getField('constraints'));
    return KtmPrimitive(name, constraints, description: _parseDescription(node));
  }

  KtmType _parseList(JsonNode node) {
    _allowKeys(node, {'kind', 'items', 'description', 'constraints'});
    final items = node.getField('items');
    if (items == null) throw KitxException('invalid_argument', message: 'list type requires items');
    final c = node.getField('constraints');
    _parseConstraints(c);
    final minItems = c == null ? null : _optionalInt(c, 'minItems');
    final maxItems = c == null ? null : _optionalInt(c, 'maxItems', max: 4096);
    if (minItems != null && maxItems != null && minItems > maxItems) {
      throw KitxException('invalid_argument', message: 'minItems is greater than maxItems');
    }
    return KtmList(parseExpression(items), minItems: minItems, maxItems: maxItems, description: _parseDescription(node));
  }

  KtmType _parseMap(JsonNode node) {
    _allowKeys(node, {'kind', 'values', 'description', 'constraints'});
    final values = node.getField('values');
    if (values == null) throw KitxException('invalid_argument', message: 'map type requires values');
    final c = node.getField('constraints');
    _parseConstraints(c);
    final maxEntries = c == null ? null : _optionalInt(c, 'maxEntries', max: 1024);
    return KtmMap(parseExpression(values), maxEntries: maxEntries, description: _parseDescription(node));
  }

  KtmType _parseOptional(JsonNode node) {
    _allowKeys(node, {'kind', 'inner', 'description'});
    final inner = node.getField('inner');
    if (inner == null) throw KitxException('invalid_argument', message: 'optional type requires inner');
    final parsed = parseExpression(inner);
    if (parsed is KtmOptional) {
      throw KitxException('invalid_argument', message: 'optional must not wrap another optional');
    }
    return KtmOptional(parsed, description: _parseDescription(node));
  }

  KtmType _parseRecord(JsonNode node) {
    _allowKeys(node, {'kind', 'fields', 'closed', 'description'});
    final fieldsNode = node.getField('fields');
    if (fieldsNode == null || !fieldsNode.isArray) {
      throw KitxException('invalid_argument', message: 'record type requires a fields array');
    }
    final rawFields = fieldsNode.items!;
    if (rawFields.isEmpty || rawFields.length > KitxLimits.recordFields) {
      throw KitxException('invalid_argument', message: 'record fields must contain 1..256 entries');
    }
    var closed = true;
    final closedNode = node.getField('closed');
    if (closedNode != null) {
      if (!closedNode.isBool) throw KitxException('invalid_argument', message: 'record.closed must be a boolean');
      closed = closedNode.booleanValue;
    }
    final fields = <KtmRecordField>[];
    final seen = <String>{};
    for (final f in rawFields) {
      if (!f.isObject) throw KitxException('invalid_argument', message: 'record field must be an object');
      for (final e in f.entries!) {
        if (!const {'name', 'type', 'required', 'description', 'default'}.contains(e.name)) {
          throw KitxException('invalid_argument', message: 'unexpected record field key: ' + e.name);
        }
      }
      final nameNode = f.getField('name');
      if (nameNode == null || !nameNode.isString || !_fieldNamePattern.hasMatch(nameNode.text!)) {
        throw KitxException('invalid_argument', message: 'invalid record field name');
      }
      final name = nameNode.text!;
      if (!seen.add(name)) {
        throw KitxException('invalid_argument', message: 'duplicate record field name: ' + name);
      }
      final requiredNode = f.getField('required');
      if (requiredNode == null || !requiredNode.isBool) {
        throw KitxException('invalid_argument', message: 'record field required flag must be explicit boolean');
      }
      final typeNode = f.getField('type');
      if (typeNode == null) throw KitxException('invalid_argument', message: 'record field requires type');
      final fieldType = parseExpression(typeNode);
      if (!requiredNode.booleanValue && fieldType is! KtmOptional) {
        throw KitxException('invalid_argument', message: 'required=false record field must use optional wrapper: ' + name);
      }
      final descNode = f.getField('description');
      String? desc;
      if (descNode != null) {
        if (!descNode.isString || descNode.text!.length > 2048) {
          throw KitxException('invalid_argument', message: 'record field description must be a string <= 2048');
        }
        desc = descNode.text!;
      }
      fields.add(KtmRecordField(name, fieldType, requiredNode.booleanValue,
          description: desc, defaultValue: f.getField('default')));
    }
    return KtmRecord(fields, closed: closed, description: _parseDescription(node));
  }

  KtmType _parseEnum(JsonNode node) {
    _allowKeys(node, {'kind', 'values', 'description'});
    final valuesNode = node.getField('values');
    if (valuesNode == null || !valuesNode.isArray || valuesNode.items!.isEmpty) {
      throw KitxException('invalid_argument', message: 'enum type requires a non-empty values array');
    }
    final values = <String>[];
    final seen = <String>{};
    for (final v in valuesNode.items!) {
      if (!v.isString || !_enumValuePattern.hasMatch(v.text!)) {
        throw KitxException('invalid_argument', message: 'invalid enum value');
      }
      if (!seen.add(v.text!)) {
        throw KitxException('invalid_argument', message: 'duplicate enum value: ' + v.text!);
      }
      values.add(v.text!);
    }
    return KtmEnum(values, description: _parseDescription(node));
  }

  KtmType _parseUnion(JsonNode node) {
    _allowKeys(node, {'kind', 'tag', 'variants', 'description'});
    var tag = 'kind';
    final tagNode = node.getField('tag');
    if (tagNode != null) {
      if (!tagNode.isString || !_fieldNamePattern.hasMatch(tagNode.text!)) {
        throw KitxException('invalid_argument', message: 'union tag must be a valid field name');
      }
      tag = tagNode.text!;
    }
    final variantsNode = node.getField('variants');
    if (variantsNode == null || !variantsNode.isArray || variantsNode.items!.length < 2) {
      throw KitxException('invalid_argument', message: 'union type requires at least 2 variants');
    }
    final variants = <KtmUnionVariant>[];
    final seen = <String>{};
    for (final v in variantsNode.items!) {
      if (!v.isObject) throw KitxException('invalid_argument', message: 'union variant must be an object');
      for (final e in v.entries!) {
        if (!const {'tag', 'type', 'description'}.contains(e.name)) {
          throw KitxException('invalid_argument', message: 'unexpected union variant key: ' + e.name);
        }
      }
      final vt = v.getField('tag');
      if (vt == null || !vt.isString || !_enumValuePattern.hasMatch(vt.text!)) {
        throw KitxException('invalid_argument', message: 'union variant tag is invalid');
      }
      if (!seen.add(vt.text!)) {
        throw KitxException('invalid_argument', message: 'duplicate union variant tag: ' + vt.text!);
      }
      final tt = v.getField('type');
      if (tt == null) throw KitxException('invalid_argument', message: 'union variant requires type');
      final variantType = parseExpression(tt);
      final resolved = _unwrapForVariant(variantType);
      if (resolved != null && resolved is! KtmRecord) {
        throw KitxException('invalid_argument', message: 'union variant type must be a record (or optional record)');
      }
      final vd = v.getField('description');
      if (vd != null && (!vd.isString || vd.text!.length > 2048)) {
        throw KitxException('invalid_argument', message: 'union variant description invalid');
      }
      variants.add(KtmUnionVariant(vt.text!, variantType));
    }
    return KtmUnion(variants, tag: tag, description: _parseDescription(node));
  }

  KtmType? _unwrapForVariant(KtmType t) {
    var x = t;
    if (x is KtmOptional) x = x.inner;
    if (x is KtmRef) {
      final resolved = registry.lookup(x.name);
      if (resolved != null) return _unwrapForVariant(resolved);
      return null; // 尚未解析到（前向引用）——语义检查阶段再确认
    }
    return x;
  }

  KtmType _parseRef(JsonNode node) {
    _allowKeys(node, {'kind', 'name', 'description'});
    final nameNode = node.getField('name');
    if (nameNode == null || !nameNode.isString || !_typeRefPattern.hasMatch(nameNode.text!)) {
      throw KitxException('invalid_argument', message: 'ref type requires a valid kitx.* type name');
    }
    return KtmRef(nameNode.text!, description: _parseDescription(node));
  }

  KtmType _parseResourceRefType(JsonNode node) {
    _allowKeys(node, {'kind', 'description', 'constraints'});
    final c = _parseConstraints(node.getField('constraints'));
    String? mediaType;
    bool? immutable;
    bool? digestRequired;
    final mt = c['mediaType'];
    if (mt != null) mediaType = mt.text!;
    final im = c['immutable'];
    if (im != null) immutable = im.booleanValue;
    final dr = c['digestRequired'];
    if (dr != null) digestRequired = dr.booleanValue;
    return KtmResourceRefType(
      mediaType: mediaType,
      immutable: immutable,
      digestRequired: digestRequired,
      description: _parseDescription(node),
    );
  }
}

// ---------------------------------------------------------------------------
// 值校验（spec/03 §7.2）
// ---------------------------------------------------------------------------

final RegExp _mapKeyPattern = RegExp(r'^[A-Za-z0-9_.:@-]{1,128}$');
final RegExp _uuidPattern = RegExp(r'^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$');
final RegExp _decimalPattern = RegExp(r'^-?(0|[1-9][0-9]*)(\.[0-9]+)?$');

/// 按 KTM 类型校验一个 JsonNode。失败抛 KitxException；成功静默返回。
void validateKtmValue(KtmType type, JsonNode value, {required KtmTypeRegistry registry, String path = '\$'}) {
  _validateKtm(type, value, registry, path, 1);
}

void _validateKtm(KtmType type, JsonNode value, KtmTypeRegistry registry, String path, int depth) {
  if (depth > KitxLimits.depth) {
    throw kitxLimitExceeded('nesting depth exceeds 32 at ' + path);
  }
  if (value.isNull) {
    throw kitxNullNotAllowed('null is not a valid value at ' + path);
  }

  if (type is KtmOptional) {
    _validateKtm(type.inner, value, registry, path, depth);
    return;
  }
  if (type is KtmRef) {
    final resolved = registry.lookup(type.name);
    if (resolved == null) {
      throw KitxException('invalid_argument', message: 'unresolved type reference: ' + type.name + ' at ' + path);
    }
    _validateKtm(resolved, value, registry, path, depth + 1);
    return;
  }
  if (type is KtmPrimitive) {
    _validatePrimitive(type, value, path);
    return;
  }
  if (type is KtmList) {
    if (!value.isArray) throw kitxTypeMismatch('expected array at ' + path);
    final items = value.items!;
    if (items.length > KitxLimits.listItems) {
      throw kitxLimitExceeded('list exceeds 4096 items at ' + path);
    }
    if (type.maxItems != null && items.length > type.maxItems!) {
      throw kitxConstraintViolation('list exceeds maxItems at ' + path);
    }
    if (type.minItems != null && items.length < type.minItems!) {
      throw kitxConstraintViolation('list has fewer than minItems at ' + path);
    }
    for (var i = 0; i < items.length; i++) {
      _validateKtm(type.items, items[i], registry, path + '[' + i.toString() + ']', depth + 1);
    }
    return;
  }
  if (type is KtmMap) {
    if (!value.isObject) throw kitxTypeMismatch('expected object for map at ' + path);
    final entries = value.entries!;
    if (entries.length > KitxLimits.mapEntries) {
      throw kitxLimitExceeded('map exceeds 1024 entries at ' + path);
    }
    if (type.maxEntries != null && entries.length > type.maxEntries!) {
      throw kitxConstraintViolation('map exceeds maxEntries at ' + path);
    }
    for (final entry in entries) {
      if (!_mapKeyPattern.hasMatch(entry.name)) {
        throw kitxConstraintViolation('invalid map key at ' + path);
      }
      _validateKtm(type.values, entry.value, registry, path + '.' + entry.name, depth + 1);
    }
    return;
  }
  if (type is KtmRecord) {
    _validateRecord(type, value, registry, path, depth);
    return;
  }
  if (type is KtmEnum) {
    if (!value.isString) throw kitxTypeMismatch('expected enum string at ' + path);
    if (!type.contains(value.text!)) {
      throw kitxInvalid('unknown_enum_value', 'unknown enum value at ' + path);
    }
    return;
  }
  if (type is KtmUnion) {
    _validateUnion(type, value, registry, path, depth);
    return;
  }
  if (type is KtmResourceRefType) {
    validateResourceRef(value, mediaType: type.mediaType, immutable: type.immutable,
        digestRequired: type.digestRequired ?? true, path: path);
    return;
  }
  if (type is KtmJsonType) {
    return;
  }
  throw KitxException('internal', message: 'unexpected KTM type implementation');
}

void _validateRecord(KtmRecord type, JsonNode value, KtmTypeRegistry registry, String path, int depth) {
  if (!value.isObject) throw kitxTypeMismatch('expected object at ' + path);
  final byName = <String, KtmRecordField>{for (final f in type.fields) f.name: f};
  // 4.1 必填先于 4.2 未知字段
  for (final f in type.fields) {
    if (f.required && !value.hasField(f.name)) {
      throw kitxMissing('missing required field: ' + path + '.' + f.name, field: f.name);
    }
  }
  if (type.closed) {
    for (final entry in value.entries!) {
      if (!byName.containsKey(entry.name)) {
        throw kitxUnknownField(entry.name);
      }
    }
  }
  for (final entry in value.entries!) {
    final f = byName[entry.name];
    if (f == null) continue;
    _validateKtm(f.type, entry.value, registry, path + '.' + entry.name, depth + 1);
  }
}

KtmRecord? _variantRecord(KtmType type) {
  var t = type;
  if (t is KtmOptional) t = t.inner;
  if (t is KtmRecord) return t;
  return null;
}

void _validateUnion(KtmUnion type, JsonNode value, KtmTypeRegistry registry, String path, int depth) {
  if (!value.isObject) throw kitxTypeMismatch('expected object for union at ' + path);
  final tagNode = value.getField(type.tag);
  if (tagNode == null || !tagNode.isString) {
    throw kitxInvalid('union_tag_invalid', 'union tag is missing or not a string at ' + path);
  }
  KtmUnionVariant? variant;
  for (final v in type.variants) {
    if (v.tag == tagNode.text) {
      variant = v;
      break;
    }
  }
  if (variant == null) {
    throw kitxInvalid('union_tag_invalid', 'unknown union tag at ' + path);
  }
  final record = _variantRecord(variant.type);
  if (record == null) {
    throw KitxException('invalid_argument', message: 'union variant does not resolve to a record at ' + path);
  }
  final fields = <String, KtmRecordField>{
    for (final f in record.fields) f.name: f,
  };
  final allowed = <String>{type.tag, ...fields.keys};
  final otherFieldNames = <String>{};
  for (final v in type.variants) {
    if (v.tag == variant.tag) continue;
    final r = _variantRecord(v.type);
    if (r != null) {
      for (final f in r.fields) {
        if (f.name != type.tag) otherFieldNames.add(f.name);
      }
    }
  }
  // 4.1 必填（标签本身 + 变体字段）先于未知字段。
  if (!fields.keys.any((k) => k == type.tag) && !value.hasField(type.tag)) {
    throw kitxMissing('missing union tag: ' + path + '.' + type.tag, field: type.tag);
  }
  for (final f in record.fields) {
    if (f.required && !value.hasField(f.name)) {
      throw kitxMissing('missing required field: ' + path + '.' + f.name, field: f.name);
    }
  }
  // 5.2 混入其它变体专属字段 → union_tag_invalid；其它未声明字段 → unknown_field。
  for (final entry in value.entries!) {
    if (allowed.contains(entry.name)) continue;
    if (otherFieldNames.contains(entry.name)) {
      throw kitxInvalid('union_tag_invalid', 'field belongs to another union variant: ' + entry.name);
    }
    if (record.closed) throw kitxUnknownField(entry.name);
  }
  for (final entry in value.entries!) {
    if (entry.name == type.tag) continue;
    final f = fields[entry.name];
    if (f == null) continue;
    _validateKtm(f.type, entry.value, registry, path + '.' + entry.name, depth + 1);
  }
}

void _validatePrimitive(KtmPrimitive type, JsonNode value, String path) {
  final c = type.constraints;
  switch (type.name) {
    case 'Bool':
      if (!value.isBool) throw kitxTypeMismatch('expected boolean at ' + path);
      return;
    case 'Int32':
      _validateIntNumber(value, path, min: BigInt.from(-2147483648), max: BigInt.from(2147483647), c: c);
      return;
    case 'UInt32':
      _validateIntNumber(value, path, min: BigInt.zero, max: BigInt.from(4294967295), c: c);
      return;
    case 'Int64':
      _validateInt64Wire(value, path, signed: true, c: c);
      return;
    case 'UInt64':
      _validateInt64Wire(value, path, signed: false, c: c);
      return;
    case 'Float32':
      _validateFloat(value, path, c: c, isFloat32: true);
      return;
    case 'Float64':
      _validateFloat(value, path, c: c, isFloat32: false);
      return;
    case 'Decimal':
      _validateDecimal(value, path, c: c);
      return;
    case 'String':
      _validateString(value, path, c: c);
      return;
    case 'Bytes':
      _validateBytes(value, path, c: c);
      return;
    case 'DateTime':
      if (!value.isString) throw kitxTypeMismatch('expected DateTime string at ' + path);
      kitxParseDateTimeString(value.text!, granularity: _constraintString(c, 'granularity') ?? 'ms', path: path);
      return;
    case 'Duration':
      kitxParseDuration(value, path: path);
      return;
    case 'Uuid':
      if (!value.isString) throw kitxTypeMismatch('expected Uuid string at ' + path);
      if (!_uuidPattern.hasMatch(value.text!)) throw kitxTypeMismatch('Uuid must be lowercase hyphenated 8-4-4-4-12 at ' + path);
      return;
    case 'Url':
      _validateUrl(value, path, c: c);
      return;
    case 'FsPath':
      _validateFsPath(value, path, c: c);
      return;
    case 'Json':
      return;
    default:
      throw KitxException('invalid_argument', message: 'unknown primitive ' + type.name + ' at ' + path);
  }
}

BigInt? _constraintBigInt(JsonNode? n) {
  if (n == null) return null;
  if (n.isString) return kitxTryParseCanonicalInteger(n.text!);
  if (n.isNumber) {
    if (isPlainJsonIntegerLexeme(n.text!)) return BigInt.tryParse(n.text!);
    final d = double.tryParse(n.text!);
    if (d != null && d.isFinite && d == d.truncateToDouble()) return BigInt.tryParse(n.text!) ?? BigInt.from(d.toInt());
  }
  return null;
}

void _checkBigIntRange(BigInt v, Map<String, JsonNode> c, String path) {
  final min = _constraintBigInt(c['minimum']);
  final max = _constraintBigInt(c['maximum']);
  final step = _constraintBigInt(c['multipleOf']);
  if (min != null && v < min) throw kitxOutOfRange('below minimum at ' + path);
  if (max != null && v > max) throw kitxOutOfRange('above maximum at ' + path);
  if (step != null) {
    if (step <= BigInt.zero) throw kitxConstraintViolation('multipleOf must be positive at ' + path);
    if (v % step != BigInt.zero) throw kitxConstraintViolation('not a multiple of multipleOf at ' + path);
  }
}

void _validateIntNumber(JsonNode value, String path, {required BigInt min, required BigInt max, required Map<String, JsonNode> c}) {
  if (!value.isNumber) throw kitxTypeMismatch('expected JSON integer at ' + path);
  final raw = value.text!;
  if (isNegativeZeroLexeme(raw)) {
    throw KitxException('invalid_argument', reason: 'negative_zero', message: 'negative zero is not allowed at ' + path);
  }
  if (!isPlainJsonIntegerLexeme(raw)) {
    throw kitxTypeMismatch('expected a plain JSON integer (no fraction/exponent) at ' + path);
  }
  final v = BigInt.parse(raw);
  if (v < min || v > max) throw kitxOutOfRange('integer out of range at ' + path);
  _checkBigIntRange(v, c, path);
}

void _validateInt64Wire(JsonNode value, String path, {required bool signed, required Map<String, JsonNode> c}) {
  if (value.isNumber) {
    throw KitxException('invalid_argument', reason: 'int64_must_be_string',
        message: (signed ? 'Int64' : 'UInt64') + ' must be a JSON string at ' + path);
  }
  if (!value.isString) throw kitxTypeMismatch('expected string-encoded integer at ' + path);
  final raw = value.text!;
  final v = signed ? kitxParseInt64String(raw) : kitxParseUInt64String(raw);
  _checkBigIntRange(v, c, path);
}

void _validateFloat(JsonNode value, String path, {required Map<String, JsonNode> c, required bool isFloat32}) {
  if (!value.isNumber) throw kitxTypeMismatch('expected JSON number at ' + path);
  final raw = value.text!;
  if (isNegativeZeroLexeme(raw)) {
    throw KitxException('invalid_argument', reason: 'negative_zero', message: 'negative zero is not allowed at ' + path);
  }
  final d = double.tryParse(raw);
  if (d == null || d.isNaN || d.isInfinite) throw kitxOutOfRange('number out of range at ' + path);
  var effective = d;
  if (isFloat32) {
    final data = ByteData(4)..setFloat32(0, d, Endian.big);
    effective = data.getFloat32(0, Endian.big);
    if (effective.isNaN || effective.isInfinite) throw kitxOutOfRange('Float32 overflow at ' + path);
  }
  final min = c['minimum'] == null ? null : double.tryParse(c['minimum']!.isString ? c['minimum']!.text! : c['minimum']!.text!);
  final max = c['maximum'] == null ? null : double.tryParse(c['maximum']!.isString ? c['maximum']!.text! : c['maximum']!.text!);
  if (min != null && effective < min) throw kitxOutOfRange('below minimum at ' + path);
  if (max != null && effective > max) throw kitxOutOfRange('above maximum at ' + path);
  // 注：Float32 的最短往返比较（spec/02 §2.2）在当前最小实现中只做有限性/范围检查，
  // 完整 binary32 往返校验留待 M2 生成器（一致套件当前不覆盖此路径）。
}

BigInt _pow10(int n) {
  var r = BigInt.one;
  for (var i = 0; i < n; i++) {
    r *= BigInt.from(10);
  }
  return r;
}

({BigInt coeff, int scale})? _parseDecimalParts(String s) {
  if (!_decimalPattern.hasMatch(s)) return null;
  var neg = false;
  var body = s;
  if (body.startsWith('-')) {
    neg = true;
    body = body.substring(1);
  }
  final dot = body.indexOf('.');
  var coeffText = body;
  var scale = 0;
  if (dot >= 0) {
    coeffText = body.substring(0, dot) + body.substring(dot + 1);
    scale = body.length - dot - 1;
  }
  var coeff = BigInt.parse(coeffText);
  if (neg) coeff = -coeff;
  return (coeff: coeff, scale: scale);
}

int _compareDecimalParts(({BigInt coeff, int scale}) a, ({BigInt coeff, int scale}) b) {
  final s = a.scale > b.scale ? a.scale : b.scale;
  final ac = a.coeff * _pow10(s - a.scale);
  final bc = b.coeff * _pow10(s - b.scale);
  return ac.compareTo(bc);
}

void _validateDecimal(JsonNode value, String path, {required Map<String, JsonNode> c}) {
  if (!value.isString) throw kitxTypeMismatch('Decimal must be a JSON string at ' + path);
  final raw = value.text!;
  if (isNegativeZeroLexeme(raw)) {
    throw KitxException('invalid_argument', reason: 'negative_zero', message: 'negative zero is not allowed at ' + path);
  }
  final parts = _parseDecimalParts(raw);
  if (parts == null) throw kitxTypeMismatch('Decimal is not in canonical fixed-point form at ' + path);

  final scaleNode = c['scale'];
  if (scaleNode != null) {
    final requiredScale = int.parse(scaleNode.text!);
    if (parts.scale != requiredScale) {
      throw kitxConstraintViolation('Decimal must have exactly ' + requiredScale.toString() + ' fractional digits at ' + path);
    }
  } else if (parts.scale > 0 && raw.endsWith('0')) {
    throw kitxConstraintViolation('Decimal has redundant trailing zeros at ' + path);
  }

  final precisionNode = c['precision'];
  if (precisionNode != null) {
    final maxPrecision = int.parse(precisionNode.text!);
    var digits = parts.coeff.abs().toString();
    var i = 0;
    while (i < digits.length - 1 && digits.codeUnitAt(i) == 0x30) {
      i++;
    }
    digits = digits.substring(i);
    if (digits.length > maxPrecision) {
      throw kitxConstraintViolation('Decimal exceeds precision at ' + path);
    }
  }

  final minNode = c['minimum'];
  if (minNode != null) {
    final minText = minNode.isString ? minNode.text! : minNode.text!;
    final minParts = _parseDecimalParts(minText);
    if (minParts == null) throw kitxConstraintViolation('invalid minimum constraint at ' + path);
    if (_compareDecimalParts(parts, minParts) < 0) throw kitxOutOfRange('Decimal below minimum at ' + path);
  }
  final maxNode = c['maximum'];
  if (maxNode != null) {
    final maxParts = _parseDecimalParts(maxNode.text!);
    if (maxParts == null) throw kitxConstraintViolation('invalid maximum constraint at ' + path);
    if (_compareDecimalParts(parts, maxParts) > 0) throw kitxOutOfRange('Decimal above maximum at ' + path);
  }
  final stepNode = c['multipleOf'];
  if (stepNode != null) {
    final stepParts = _parseDecimalParts(stepNode.text!);
    if (stepParts == null || stepParts.coeff <= BigInt.zero) {
      throw kitxConstraintViolation('invalid multipleOf constraint at ' + path);
    }
    final s = parts.scale > stepParts.scale ? parts.scale : stepParts.scale;
    final a = parts.coeff * _pow10(s - parts.scale);
    final b = stepParts.coeff * _pow10(s - stepParts.scale);
    if (a % b != BigInt.zero) throw kitxConstraintViolation('Decimal is not a multiple of multipleOf at ' + path);
  }
}

String? _constraintString(Map<String, JsonNode> c, String name) {
  final n = c[name];
  return n != null && n.isString ? n.text : null;
}

void _validateString(JsonNode value, String path, {required Map<String, JsonNode> c}) {
  if (!value.isString) throw kitxTypeMismatch('expected string at ' + path);
  final s = value.text!;
  final count = s.runes.length;
  final minLength = c['minLength'] == null ? null : int.parse(c['minLength']!.text!);
  final maxLength = c['maxLength'] == null ? null : int.parse(c['maxLength']!.text!);
  if (minLength != null && count < minLength) throw kitxConstraintViolation('string shorter than minLength at ' + path);
  if (maxLength != null && count > maxLength) throw kitxConstraintViolation('string longer than maxLength at ' + path);
  final pattern = c['pattern'];
  if (pattern != null) {
    if (!RegExp(pattern.text!).hasMatch(s)) {
      throw kitxConstraintViolation('string does not match pattern at ' + path);
    }
  }
  if (count > KitxLimits.stringScalars) {
    throw kitxLimitExceeded('string exceeds 1 MiB scalars at ' + path);
  }
}

void _validateBytes(JsonNode value, String path, {required Map<String, JsonNode> c}) {
  if (!value.isString) throw kitxTypeMismatch('expected base64 string at ' + path);
  final s = value.text!;
  if (s.length > KitxLimits.stringScalars) {
    throw kitxLimitExceeded('string exceeds 1 MiB at ' + path);
  }
  final bytes = kitxDecodeBase64Strict(s);
  if (bytes == null) throw kitxTypeMismatch('invalid standard base64 (with padding, no whitespace) at ' + path);
  final minSize = c['minSize'] == null ? null : int.parse(c['minSize']!.text!);
  final maxSize = c['maxSize'] == null ? null : int.parse(c['maxSize']!.text!);
  if (minSize != null && bytes.length < minSize) throw kitxConstraintViolation('Bytes shorter than minSize at ' + path);
  if (maxSize != null && bytes.length > maxSize) throw kitxConstraintViolation('Bytes longer than maxSize at ' + path);
  if (bytes.length > KitxLimits.bytesDecoded) throw kitxLimitExceeded('Bytes decoded exceeds 2 MiB at ' + path);
}

void _validateUrl(JsonNode value, String path, {required Map<String, JsonNode> c}) {
  if (!value.isString) throw kitxTypeMismatch('expected Url string at ' + path);
  final raw = value.text!;
  final uri = Uri.tryParse(raw);
  if (uri == null || !uri.hasScheme || !uri.isAbsolute) {
    throw kitxTypeMismatch('Url must be an absolute URI at ' + path);
  }
  final allowed = <String>[];
  final schemes = c['schemes'];
  if (schemes != null && schemes.isArray) {
    for (final item in schemes.items!) {
      if (item.isString) allowed.add(item.text!);
    }
  } else {
    allowed.add('https');
  }
  if (!allowed.contains(uri.scheme)) {
    throw kitxConstraintViolation('Url scheme is not in constraints.schemes at ' + path);
  }
  final colon = raw.indexOf(':');
  if (colon <= 0 || raw.substring(0, colon) != uri.scheme.toLowerCase()) {
    throw kitxConstraintViolation('Url scheme must be lowercase and normalized at ' + path);
  }
  if (raw.endsWith('?') || raw.endsWith('#')) {
    throw kitxConstraintViolation('Url must not end with an empty query or fragment at ' + path);
  }
}

void _validateFsPath(JsonNode value, String path, {required Map<String, JsonNode> c}) {
  if (!value.isString) throw kitxTypeMismatch('expected FsPath string at ' + path);
  final raw = value.text!;
  final scope = _constraintString(c, 'scope') ?? 'kitx-fs';
  if (raw.contains('\\')) throw kitxConstraintViolation('FsPath must use forward slashes at ' + path);
  if (scope == 'kitx-fs') {
    if (!raw.startsWith('kitx-fs://') || raw.length <= 'kitx-fs://'.length) {
      throw kitxTypeMismatch('kitx-fs FsPath must start with kitx-fs:// at ' + path);
    }
  } else {
    final drive = RegExp(r'^[A-Za-z]:/').hasMatch(raw);
    if (!raw.startsWith('/') && !drive) {
      throw kitxTypeMismatch('host FsPath must be absolute with / separators at ' + path);
    }
  }
}
