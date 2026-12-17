using System.Text.RegularExpressions;
using KitX.Standard.Errors;
using KitX.Standard.Json;

namespace KitX.Standard.Types;

public sealed class KtmParseOptions
{
    public static KtmParseOptions Default { get; } = new();

    public int MaxDepth { get; init; } = KitxLimits.Depth;
}

/// <summary>
/// 解析并校验 KTM 类型表达式（schemas/kitx-type.schema.json 的语义超集：未知 kind、保留类型、
/// required=false 必须显式 optional 都在这里拦下）。
/// </summary>
public static class KtmTypeParser
{
    private static readonly HashSet<string> PrimitiveNames = new(StringComparer.Ordinal)
    {
        "Bool", "Int32", "Int64", "UInt32", "UInt64", "Float32", "Float64", "Decimal",
        "String", "Bytes", "DateTime", "Duration", "Uuid", "Url", "FsPath", "Json",
    };

    private static readonly HashSet<string> ReservedKinds = new(StringComparer.Ordinal) { "stream", "handle", "result" };

    private static readonly Regex FieldNamePattern = new("^[a-z][a-zA-Z0-9]{0,63}$", RegexOptions.CultureInvariant);
    private static readonly Regex EnumValuePattern = new("^[a-z][a-z0-9_]{0,63}$", RegexOptions.CultureInvariant);
    private static readonly Regex VariantTagPattern = new("^[a-z][a-z0-9_]{0,63}$", RegexOptions.CultureInvariant);
    private static readonly Regex UnionTagPattern = new("^[a-z][a-zA-Z0-9]{0,63}$", RegexOptions.CultureInvariant);
    private static readonly Regex TypeNamePattern = new("^kitx(\\.[A-Za-z][A-Za-z0-9]*)+$", RegexOptions.CultureInvariant);

    public static KtmType Parse(JsonValue expression, KtmParseOptions? options = null)
    {
        ArgumentNullException.ThrowIfNull(expression);
        return ParseInternal(expression, options ?? KtmParseOptions.Default, 0, "type");
    }

    public static bool IsKnownPrimitive(string name) => PrimitiveNames.Contains(name);

    /// <summary>spec/02 §7 的保留类型 reason：stream/handle/result。</summary>
    public static string ReservedKindReason(string kind) => kind switch
    {
        "stream" => "stream_not_supported",
        "handle" => "handle_not_supported",
        "result" => "result_not_supported",
        _ => "unsupported_type",
    };

    private static KtmType ParseInternal(JsonValue expression, KtmParseOptions options, int depth, string path)
    {
        if (depth > options.MaxDepth)
        {
            throw KitxException.LimitExceeded($"type expression nesting exceeds {options.MaxDepth} at {path}");
        }

        if (expression.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be a type expression object, got {expression.DescribeKind()}");
        }

        var kind = RequireString(expression, "kind", path);
        if (ReservedKinds.Contains(kind))
        {
            throw KitxException.VersionNotSupported(ReservedKindReason(kind), $"reserved KTM type '{kind}' is not supported in M1 ({path})");
        }

        switch (kind)
        {
            case "primitive":
                EnsureOnly(expression, path, "kind", "name", "description", "constraints");
                var primitiveName = RequireString(expression, "name", path);
                if (!PrimitiveNames.Contains(primitiveName))
                {
                    throw KitxException.Invalid(null, $"unknown primitive type '{primitiveName}' at {path}");
                }

                return new KtmType
                {
                    Kind = KtmKind.Primitive,
                    PrimitiveName = primitiveName,
                    Description = OptionalDescription(expression, path),
                    Constraints = ParseConstraints(expression.GetProperty("constraints"), path + ".constraints"),
                };

            case "list":
                EnsureOnly(expression, path, "kind", "items", "description", "constraints");
                var items = expression.GetProperty("items") ?? throw KitxException.Missing("list type requires items", path + ".items");
                return new KtmType
                {
                    Kind = KtmKind.List,
                    Items = ParseInternal(items, options, depth + 1, path + ".items"),
                    Description = OptionalDescription(expression, path),
                    Constraints = ParseConstraints(expression.GetProperty("constraints"), path + ".constraints"),
                };

            case "map":
                EnsureOnly(expression, path, "kind", "values", "description", "constraints");
                var values = expression.GetProperty("values") ?? throw KitxException.Missing("map type requires values", path + ".values");
                return new KtmType
                {
                    Kind = KtmKind.Map,
                    Values = ParseInternal(values, options, depth + 1, path + ".values"),
                    Description = OptionalDescription(expression, path),
                    Constraints = ParseConstraints(expression.GetProperty("constraints"), path + ".constraints"),
                };

            case "optional":
                EnsureOnly(expression, path, "kind", "inner", "description");
                var innerValue = expression.GetProperty("inner") ?? throw KitxException.Missing("optional type requires inner", path + ".inner");
                var inner = ParseInternal(innerValue, options, depth + 1, path + ".inner");
                if (inner.Kind == KtmKind.Optional)
                {
                    throw KitxException.Invalid(null, $"optional.inner must not be optional at {path}");
                }

                return new KtmType { Kind = KtmKind.Optional, Inner = inner, Description = OptionalDescription(expression, path) };

            case "record":
                EnsureOnly(expression, path, "kind", "fields", "closed", "description");
                var closed = true;
                if (expression.GetProperty("closed") is { } closedValue)
                {
                    closed = RequireBool(closedValue, path + ".closed");
                }

                var fieldsValue = expression.GetProperty("fields") ?? throw KitxException.Missing("record type requires fields", path + ".fields");
                var fields = ParseFields(fieldsValue, options, depth, path + ".fields");
                return new KtmType
                {
                    Kind = KtmKind.Record,
                    Fields = fields,
                    Closed = closed,
                    Description = OptionalDescription(expression, path),
                };

            case "enum":
                EnsureOnly(expression, path, "kind", "values", "description");
                var enumValues = ParseEnumValues(expression.GetProperty("values"), path + ".values");
                return new KtmType { Kind = KtmKind.Enum, EnumValues = enumValues, Description = OptionalDescription(expression, path) };

            case "union":
                EnsureOnly(expression, path, "kind", "tag", "variants", "description");
                var unionTag = expression.GetProperty("tag") is { } tagValue ? RequireStringValue(tagValue, path + ".tag") : "kind";
                if (!UnionTagPattern.IsMatch(unionTag))
                {
                    throw KitxException.Invalid(null, $"invalid union tag '{unionTag}' at {path}");
                }

                var variants = ParseVariants(expression.GetProperty("variants"), options, depth, path + ".variants");
                return new KtmType
                {
                    Kind = KtmKind.Union,
                    UnionTag = unionTag,
                    Variants = variants,
                    Description = OptionalDescription(expression, path),
                };

            case "ref":
                EnsureOnly(expression, path, "kind", "name", "description");
                var typeName = RequireString(expression, "name", path);
                if (!TypeNamePattern.IsMatch(typeName))
                {
                    throw KitxException.Invalid(null, $"invalid type reference name '{typeName}' at {path}");
                }

                return new KtmType { Kind = KtmKind.Ref, RefName = typeName, Description = OptionalDescription(expression, path) };

            case "resourceRef":
                EnsureOnly(expression, path, "kind", "constraints", "description");
                return new KtmType
                {
                    Kind = KtmKind.ResourceRef,
                    Constraints = ParseConstraints(expression.GetProperty("constraints"), path + ".constraints"),
                    Description = OptionalDescription(expression, path),
                };

            case "json":
                EnsureOnly(expression, path, "kind", "description");
                return new KtmType { Kind = KtmKind.Json, Description = OptionalDescription(expression, path) };

            default:
                throw KitxException.Invalid("unknown_type_kind", $"unknown KTM type kind '{kind}' at {path}");
        }
    }

    private static IReadOnlyList<KtmField> ParseFields(JsonValue value, KtmParseOptions options, int depth, string path)
    {
        if (value.Kind != JsonKind.Array)
        {
            throw KitxException.TypeMismatch($"{path} must be an array");
        }

        if (value.Items.Count is < 1 or > KitxLimits.RecordFields)
        {
            throw KitxException.LimitExceeded($"{path} must contain 1..{KitxLimits.RecordFields} fields");
        }

        var result = new List<KtmField>(value.Items.Count);
        var names = new HashSet<string>(StringComparer.Ordinal);
        for (var i = 0; i < value.Items.Count; i++)
        {
            var fieldPath = $"{path}[{i}]";
            var field = value.Items[i];
            if (field.Kind != JsonKind.Object)
            {
                throw KitxException.TypeMismatch($"{fieldPath} must be an object");
            }

            EnsureOnly(field, fieldPath, "name", "type", "required", "description", "default");
            var name = RequireString(field, "name", fieldPath);
            if (!FieldNamePattern.IsMatch(name))
            {
                throw KitxException.Invalid(null, $"invalid field name '{name}' at {fieldPath}");
            }

            if (!names.Add(name))
            {
                throw KitxException.Invalid(null, $"duplicate field name '{name}' at {path}");
            }

            var requiredValue = field.GetProperty("required") ?? throw KitxException.Missing("field.required must be explicit", fieldPath + ".required");
            var required = RequireBool(requiredValue, fieldPath + ".required");
            var typeValue = field.GetProperty("type") ?? throw KitxException.Missing("field.type is required", fieldPath + ".type");
            var type = ParseInternal(typeValue, options, depth + 1, fieldPath + ".type");
            if (!required && type.Kind != KtmKind.Optional)
            {
                throw KitxException.Invalid(null, $"optional field '{name}' must be wrapped in an explicit optional type ({fieldPath})");
            }

            result.Add(new KtmField
            {
                Name = name,
                Type = type,
                Required = required,
                Description = OptionalString(field, "description", fieldPath),
            });
        }

        return result;
    }

    private static IReadOnlyList<KtmVariant> ParseVariants(JsonValue? value, KtmParseOptions options, int depth, string path)
    {
        if (value is null || value.Kind != JsonKind.Array)
        {
            throw KitxException.TypeMismatch($"{path} must be a non-empty array");
        }

        if (value.Items.Count < 2)
        {
            throw KitxException.LimitExceeded($"{path} must contain at least 2 variants");
        }

        var result = new List<KtmVariant>(value.Items.Count);
        var tags = new HashSet<string>(StringComparer.Ordinal);
        for (var i = 0; i < value.Items.Count; i++)
        {
            var variantPath = $"{path}[{i}]";
            var variant = value.Items[i];
            if (variant.Kind != JsonKind.Object)
            {
                throw KitxException.TypeMismatch($"{variantPath} must be an object");
            }

            EnsureOnly(variant, variantPath, "tag", "type", "description");
            var tag = RequireString(variant, "tag", variantPath);
            if (!VariantTagPattern.IsMatch(tag))
            {
                throw KitxException.Invalid(null, $"invalid union variant tag '{tag}' at {variantPath}");
            }

            if (!tags.Add(tag))
            {
                throw KitxException.Invalid(null, $"duplicate union variant tag '{tag}' at {path}");
            }

            var typeValue = variant.GetProperty("type") ?? throw KitxException.Missing("union variant requires type", variantPath + ".type");
            var type = ParseInternal(typeValue, options, depth + 1, variantPath + ".type");
            var effective = type.Kind == KtmKind.Optional ? type.Inner : type;
            if (effective is null || effective.Kind != KtmKind.Record)
            {
                throw KitxException.Invalid(null, $"union variant type must be a record at {variantPath}");
            }

            result.Add(new KtmVariant { Tag = tag, Type = type });
        }

        return result;
    }

    private static IReadOnlyList<string> ParseEnumValues(JsonValue? value, string path)
    {
        if (value is null || value.Kind != JsonKind.Array || value.Items.Count < 1)
        {
            throw KitxException.Invalid(null, $"{path} must be a non-empty array");
        }

        var result = new List<string>(value.Items.Count);
        var seen = new HashSet<string>(StringComparer.Ordinal);
        foreach (var item in value.Items)
        {
            if (item.Kind != JsonKind.String)
            {
                throw KitxException.TypeMismatch($"{path} values must be strings");
            }

            if (!EnumValuePattern.IsMatch(item.Text))
            {
                throw KitxException.Invalid(null, $"invalid enum value '{item.Text}' at {path}");
            }

            if (!seen.Add(item.Text))
            {
                throw KitxException.Invalid(null, $"duplicate enum value '{item.Text}' at {path}");
            }

            result.Add(item.Text);
        }

        return result;
    }

    internal static KtmConstraints ParseConstraints(JsonValue? value, string path)
    {
        if (value is null)
        {
            return KtmConstraints.Empty;
        }

        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be an object");
        }

        return new KtmConstraints
        {
            MinLength = OptionalNonNegativeInt(value, "minLength", path),
            MaxLength = OptionalNonNegativeInt(value, "maxLength", path),
            Pattern = OptionalString(value, "pattern", path),
            MinSize = OptionalNonNegativeInt(value, "minSize", path),
            MaxSize = OptionalNonNegativeInt(value, "maxSize", path),
            MediaType = OptionalString(value, "mediaType", path),
            Minimum = value.GetProperty("minimum"),
            Maximum = value.GetProperty("maximum"),
            MultipleOf = value.GetProperty("multipleOf"),
            Scale = OptionalNonNegativeInt(value, "scale", path),
            Precision = OptionalNonNegativeInt(value, "precision", path),
            Granularity = OptionalString(value, "granularity", path),
            Schemes = OptionalStringArray(value, "schemes", path),
            Scope = OptionalString(value, "scope", path),
            MinItems = OptionalNonNegativeInt(value, "minItems", path),
            MaxItems = OptionalNonNegativeInt(value, "maxItems", path),
            MaxEntries = OptionalNonNegativeInt(value, "maxEntries", path),
            DigestRequired = OptionalBool(value, "digestRequired", path),
            Immutable = OptionalBool(value, "immutable", path),
        };
    }

    private static void EnsureOnly(JsonValue obj, string path, params string[] allowed)
    {
        foreach (var property in obj.Properties)
        {
            if (!allowed.Contains(property.Name, StringComparer.Ordinal))
            {
                throw KitxException.UnknownField($"{path}.{property.Name}");
            }
        }
    }

    private static string RequireString(JsonValue obj, string name, string path)
    {
        var value = obj.GetProperty(name) ?? throw KitxException.Missing($"{path}.{name} is required", $"{path}.{name}");
        return RequireStringValue(value, $"{path}.{name}");
    }

    private static string RequireStringValue(JsonValue value, string path) =>
        value.Kind == JsonKind.String ? value.Text : throw KitxException.TypeMismatch($"{path} must be a string");

    private static bool RequireBool(JsonValue value, string path) =>
        value.Kind == JsonKind.Boolean ? value.Boolean : throw KitxException.TypeMismatch($"{path} must be a boolean");

    private static string? OptionalDescription(JsonValue obj, string path) => OptionalString(obj, "description", path);

    private static string? OptionalString(JsonValue obj, string name, string path)
    {
        var value = obj.GetProperty(name);
        if (value is null)
        {
            return null;
        }

        if (value.Kind != JsonKind.String)
        {
            throw KitxException.TypeMismatch($"{path}.{name} must be a string");
        }

        if (value.Text.Length > 2048 && string.Equals(name, "description", StringComparison.Ordinal))
        {
            throw KitxException.LimitExceeded($"{path}.{name} exceeds 2048 characters");
        }

        return value.Text;
    }

    private static bool? OptionalBool(JsonValue obj, string name, string path)
    {
        var value = obj.GetProperty(name);
        return value is null ? null : RequireBool(value, $"{path}.{name}");
    }

    private static int? OptionalNonNegativeInt(JsonValue obj, string name, string path)
    {
        var value = obj.GetProperty(name);
        if (value is null)
        {
            return null;
        }

        if (value.Kind != JsonKind.Number || !int.TryParse(value.Text, System.Globalization.NumberStyles.AllowLeadingSign, System.Globalization.CultureInfo.InvariantCulture, out var parsed) || parsed < 0)
        {
            throw KitxException.TypeMismatch($"{path}.{name} must be a non-negative integer");
        }

        return parsed;
    }

    private static IReadOnlyList<string>? OptionalStringArray(JsonValue obj, string name, string path)
    {
        var value = obj.GetProperty(name);
        if (value is null)
        {
            return null;
        }

        if (value.Kind != JsonKind.Array)
        {
            throw KitxException.TypeMismatch($"{path}.{name} must be an array of strings");
        }

        var result = new List<string>(value.Items.Count);
        foreach (var item in value.Items)
        {
            if (item.Kind != JsonKind.String)
            {
                throw KitxException.TypeMismatch($"{path}.{name} must be an array of strings");
            }

            result.Add(item.Text);
        }

        return result;
    }
}
