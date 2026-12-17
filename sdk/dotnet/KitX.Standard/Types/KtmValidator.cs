using KitX.Standard.Errors;
using KitX.Standard.Json;
using KitX.Standard.Resources;

namespace KitX.Standard.Types;

/// <summary>按 KTM 类型校验一个 JSON 值（spec/02 §6 / spec/03 §5）。</summary>
public static class KtmValidator
{
    public static void Validate(KtmType type, JsonValue value, KtmValidationContext? context = null, string path = "$")
    {
        ArgumentNullException.ThrowIfNull(type);
        ArgumentNullException.ThrowIfNull(value);
        ValidateInternal(type, value, context ?? KtmValidationContext.Default, path, 0);
    }

    private static void ValidateInternal(KtmType type, JsonValue value, KtmValidationContext context, string path, int depth)
    {
        if (depth > context.MaxDepth)
        {
            throw KitxException.LimitExceeded($"value nesting exceeds {context.MaxDepth} at {path}");
        }

        // spec/03 §7.2 2.1：null 不是任何类型的取值（Json 逃逸舱除外，它定义为“任意 JSON 值”）。
        if (value.Kind == JsonKind.Null && type.Kind != KtmKind.Json)
        {
            throw KitxException.NullNotAllowed(path);
        }

        switch (type.Kind)
        {
            case KtmKind.Primitive:
                PrimitiveValidators.Validate(type.PrimitiveName!, type.Constraints, value, context, path);
                return;

            case KtmKind.Record:
                ValidateRecord(type, value, context, path, depth);
                return;

            case KtmKind.Optional:
                ValidateInternal(type.Inner!, value, context, path, depth);
                return;

            case KtmKind.List:
                ValidateList(type, value, context, path, depth);
                return;

            case KtmKind.Map:
                ValidateMap(type, value, context, path, depth);
                return;

            case KtmKind.Enum:
                if (value.Kind != JsonKind.String)
                {
                    throw KitxException.TypeMismatch($"{path} must be one of the declared enum strings");
                }

                if (!type.EnumValues.Contains(value.Text, StringComparer.Ordinal))
                {
                    throw KitxException.Invalid("unknown_enum_value", $"{path} is not a declared enum value: {value.Text}");
                }

                return;

            case KtmKind.Union:
                ValidateUnion(type, value, context, path, depth);
                return;

            case KtmKind.Ref:
                var resolved = Resolve(type, context);
                ValidateInternal(resolved, value, context, path, depth + 1);
                return;

            case KtmKind.ResourceRef:
                ResourceRefValidator.Validate(value, type.Constraints, path);
                return;

            case KtmKind.Json:
                if (!context.AllowJson)
                {
                    throw new KitxException("invalid_argument", "json_not_allowed", $"Json type is not allowed at {path}");
                }

                return;

            default:
                throw new KitxException("internal", null, $"unknown KTM kind at {path}");
        }
    }

    private static void ValidateRecord(KtmType type, JsonValue value, KtmValidationContext context, string path, int depth)
    {
        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be an object");
        }

        var declared = new Dictionary<string, KtmField>(StringComparer.Ordinal);
        foreach (var field in type.Fields)
        {
            declared[field.Name] = field;
        }

        // spec/03 §7.2：必填缺失（4.1）先于未声明字段（4.2）。
        foreach (var field in type.Fields)
        {
            if (!field.Required)
            {
                continue;
            }

            if (!value.TryGetProperty(field.Name, out _))
            {
                throw KitxException.Missing($"missing required field '{field.Name}' at {path}", field.Name);
            }
        }

        foreach (var property in value.Properties)
        {
            if (!declared.ContainsKey(property.Name) && type.Closed)
            {
                throw KitxException.UnknownField($"{path}.{property.Name}");
            }
        }

        if (value.Properties.Count > KitxLimits.RecordFields)
        {
            throw KitxException.LimitExceeded($"{path} carries more than {KitxLimits.RecordFields} fields");
        }

        foreach (var field in type.Fields)
        {
            if (value.TryGetProperty(field.Name, out var fieldValue))
            {
                ValidateInternal(field.Type, fieldValue, context, $"{path}.{field.Name}", depth + 1);
            }
        }
    }

    private static void ValidateList(KtmType type, JsonValue value, KtmValidationContext context, string path, int depth)
    {
        if (value.Kind != JsonKind.Array)
        {
            throw KitxException.TypeMismatch($"{path} must be an array");
        }

        if (type.Constraints.MaxItems is { } maxItems)
        {
            if (value.Items.Count > maxItems)
            {
                throw KitxException.Invalid("constraint_violation", $"{path} has more than maxItems={maxItems}");
            }
        }
        else if (value.Items.Count > KitxLimits.ListItems)
        {
            throw KitxException.LimitExceeded($"{path} has more than {KitxLimits.ListItems} items");
        }

        if (type.Constraints.MinItems is { } minItems && value.Items.Count < minItems)
        {
            throw KitxException.Invalid("constraint_violation", $"{path} has fewer than minItems={minItems}");
        }

        for (var i = 0; i < value.Items.Count; i++)
        {
            ValidateInternal(type.Items!, value.Items[i], context, $"{path}[{i}]", depth + 1);
        }
    }

    private static void ValidateMap(KtmType type, JsonValue value, KtmValidationContext context, string path, int depth)
    {
        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be an object");
        }

        if (type.Constraints.MaxEntries is { } maxEntries)
        {
            if (value.Properties.Count > maxEntries)
            {
                throw KitxException.Invalid("constraint_violation", $"{path} has more than maxEntries={maxEntries}");
            }
        }
        else if (value.Properties.Count > KitxLimits.MapEntries)
        {
            throw KitxException.LimitExceeded($"{path} has more than {KitxLimits.MapEntries} entries");
        }

        foreach (var property in value.Properties)
        {
            if (!PrimitiveValidators.IsValidMapKey(property.Name))
            {
                throw KitxException.TypeMismatch($"{path} contains an invalid map key: {property.Name}");
            }

            ValidateInternal(type.Values!, property.Value, context, $"{path}.{property.Name}", depth + 1);
        }
    }

    private static void ValidateUnion(KtmType type, JsonValue value, KtmValidationContext context, string path, int depth)
    {
        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be an object carrying union tag '{type.UnionTag}'");
        }

        if (!value.TryGetProperty(type.UnionTag, out var tagValue) || tagValue.Kind != JsonKind.String)
        {
            throw KitxException.Invalid("union_tag_invalid", $"{path}.{type.UnionTag} must be a declared union variant string");
        }

        var variant = type.Variants.FirstOrDefault(v => string.Equals(v.Tag, tagValue.Text, StringComparison.Ordinal));
        if (variant is null)
        {
            throw KitxException.Invalid("union_tag_invalid", $"{path}.{type.UnionTag} is not a declared union variant: {tagValue.Text}");
        }

        var effectiveVariant = variant.Type.Kind == KtmKind.Optional ? variant.Type.Inner : variant.Type;
        if (effectiveVariant is null || effectiveVariant.Kind != KtmKind.Record)
        {
            throw new KitxException("internal", null, "union variant type is not a record");
        }

        var allowedFields = new HashSet<string>(effectiveVariant.Fields.Select(field => field.Name), StringComparer.Ordinal)
        {
            type.UnionTag,
        };
        foreach (var property in value.Properties)
        {
            if (!allowedFields.Contains(property.Name))
            {
                throw KitxException.Invalid("union_tag_invalid", $"{path}.{property.Name} does not belong to union variant '{tagValue.Text}'");
            }
        }

        var flattened = value.Properties
            .Where(p => !string.Equals(p.Name, type.UnionTag, StringComparison.Ordinal))
            .ToArray();
        ValidateInternal(variant.Type, JsonValue.Object(flattened), context, path, depth + 1);
    }

    private static KtmType Resolve(KtmType type, KtmValidationContext context)
    {
        if (context.Registry is null || !context.Registry.TryResolve(type.RefName!, out var resolved) || resolved is null)
        {
            throw KitxException.Invalid(null, $"unresolved named type reference '{type.RefName}'");
        }

        return resolved;
    }
}
