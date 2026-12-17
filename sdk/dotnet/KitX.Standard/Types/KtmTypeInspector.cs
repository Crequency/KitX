using KitX.Standard.Errors;
using KitX.Standard.Json;

namespace KitX.Standard.Types;

/// <summary>类型表达式的静态检查：悬空 ref 与 Json 逃逸舱的允许位置（spec/02 §6.8）。</summary>
public static class KtmTypeInspector
{
    public static void CollectReferences(KtmType type, ISet<string> references)
    {
        switch (type.Kind)
        {
            case KtmKind.Ref:
                references.Add(type.RefName!);
                return;
            case KtmKind.List:
                CollectReferences(type.Items!, references);
                return;
            case KtmKind.Map:
                CollectReferences(type.Values!, references);
                return;
            case KtmKind.Optional:
                CollectReferences(type.Inner!, references);
                return;
            case KtmKind.Record:
                foreach (var field in type.Fields)
                {
                    CollectReferences(field.Type, references);
                }

                return;
            case KtmKind.Union:
                foreach (var variant in type.Variants)
                {
                    CollectReferences(variant.Type, references);
                }

                return;
            default:
                return;
        }
    }

    public static void EnsureJsonPlacement(KtmType type, string path, bool allowedHere = false)
    {
        switch (type.Kind)
        {
            case KtmKind.Json:
                if (!allowedHere)
                {
                    throw new KitxException("invalid_argument", "json_not_allowed", $"Json is only allowed in ext/metadata/details: {path}");
                }

                return;
            case KtmKind.List:
                EnsureJsonPlacement(type.Items!, path + "[]");
                return;
            case KtmKind.Map:
                EnsureJsonPlacement(type.Values!, path + "{}");
                return;
            case KtmKind.Optional:
                EnsureJsonPlacement(type.Inner!, path);
                return;
            case KtmKind.Record:
                foreach (var field in type.Fields)
                {
                    var fieldPath = $"{path}.{field.Name}";
                    if (field.Type.Kind == KtmKind.Json)
                    {
                        if (!string.Equals(field.Name, "ext", StringComparison.Ordinal))
                        {
                            throw new KitxException("invalid_argument", "json_not_allowed", $"Json is only allowed in an 'ext' field: {fieldPath}");
                        }

                        continue;
                    }

                    EnsureJsonPlacement(field.Type, fieldPath);
                }

                return;
            case KtmKind.Union:
                foreach (var variant in type.Variants)
                {
                    EnsureJsonPlacement(variant.Type, path + "." + variant.Tag);
                }

                return;
            default:
                return;
        }
    }

    /// <summary>spec/03 §7.3 第 1 步：契约文档先识别保留类型，早于 schema / 摘要检查。</summary>
    public static void EnsureNoReservedTypes(JsonValue document)
    {
        if (document.Kind != JsonKind.Object)
        {
            return;
        }

        ScanTypeRoot(document.GetProperty("request"));
        ScanTypeRoot(document.GetProperty("response"));

        if (document.GetProperty("types") is { Kind: JsonKind.Array } types)
        {
            foreach (var entry in types.Items)
            {
                if (entry.Kind == JsonKind.Object)
                {
                    ScanTypeRoot(entry.GetProperty("type"));
                }
            }
        }
    }

    private static void ScanTypeRoot(JsonValue? expression)
    {
        if (expression is null)
        {
            return;
        }

        ScanReserved(expression);
    }

    private static void ScanReserved(JsonValue expression)
    {
        if (expression.Kind != JsonKind.Object)
        {
            return;
        }

        if (expression.GetProperty("kind") is { Kind: JsonKind.String } kindValue &&
            kindValue.Text is "stream" or "handle" or "result")
        {
            throw KitxException.VersionNotSupported(
                KtmTypeParser.ReservedKindReason(kindValue.Text),
                $"reserved KTM type '{kindValue.Text}' is not supported in M1");
        }

        foreach (var name in new[] { "items", "values", "inner" })
        {
            if (expression.GetProperty(name) is { } child)
            {
                ScanReserved(child);
            }
        }

        if (expression.GetProperty("fields") is { Kind: JsonKind.Array } fields)
        {
            foreach (var field in fields.Items)
            {
                if (field.Kind == JsonKind.Object && field.GetProperty("type") is { } fieldType)
                {
                    ScanReserved(fieldType);
                }
            }
        }

        if (expression.GetProperty("variants") is { Kind: JsonKind.Array } variants)
        {
            foreach (var variant in variants.Items)
            {
                if (variant.Kind == JsonKind.Object && variant.GetProperty("type") is { } variantType)
                {
                    ScanReserved(variantType);
                }
            }
        }
    }
}
