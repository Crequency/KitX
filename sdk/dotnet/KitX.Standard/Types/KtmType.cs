using KitX.Standard.Json;

namespace KitX.Standard.Types;

/// <summary>KTM 的封闭 kind 集合（spec/02 §1）。</summary>
public enum KtmKind
{
    Primitive,
    List,
    Map,
    Optional,
    Record,
    Enum,
    Union,
    Ref,
    ResourceRef,
    Json,
}

/// <summary>spec/02 §2/§3 的约束词汇表。未列出的键被忽略（便于演进）。</summary>
public sealed class KtmConstraints
{
    public static KtmConstraints Empty { get; } = new();

    public int? MinLength { get; init; }

    public int? MaxLength { get; init; }

    public string? Pattern { get; init; }

    public int? MinSize { get; init; }

    public int? MaxSize { get; init; }

    public string? MediaType { get; init; }

    public JsonValue? Minimum { get; init; }

    public JsonValue? Maximum { get; init; }

    public JsonValue? MultipleOf { get; init; }

    public int? Scale { get; init; }

    public int? Precision { get; init; }

    public string? Granularity { get; init; }

    public IReadOnlyList<string>? Schemes { get; init; }

    public string? Scope { get; init; }

    public int? MinItems { get; init; }

    public int? MaxItems { get; init; }

    public int? MaxEntries { get; init; }

    public bool? DigestRequired { get; init; }

    public bool? Immutable { get; init; }
}

public sealed class KtmField
{
    public required string Name { get; init; }

    public required KtmType Type { get; init; }

    public required bool Required { get; init; }

    public string? Description { get; init; }
}

public sealed class KtmVariant
{
    public required string Tag { get; init; }

    public required KtmType Type { get; init; }
}

/// <summary>KTM 类型表达式（spec/02 §6）。由 <c>KtmTypeParser</c> 解析，不手写构造。</summary>
public sealed class KtmType
{
    public required KtmKind Kind { get; init; }

    public string? PrimitiveName { get; init; }

    public string? Description { get; init; }

    public KtmConstraints Constraints { get; init; } = KtmConstraints.Empty;

    public KtmType? Items { get; init; }

    public KtmType? Values { get; init; }

    public KtmType? Inner { get; init; }

    public IReadOnlyList<KtmField> Fields { get; init; } = Array.Empty<KtmField>();

    /// <summary>缺省 true。closed record 拒绝未声明字段。</summary>
    public bool Closed { get; init; } = true;

    public IReadOnlyList<string> EnumValues { get; init; } = Array.Empty<string>();

    public string UnionTag { get; init; } = "kind";

    public IReadOnlyList<KtmVariant> Variants { get; init; } = Array.Empty<KtmVariant>();

    public string? RefName { get; init; }
}

/// <summary>参数化的命名类型解析器。契约的 types 表与 kitx.core.* 内建类型都从这里查。</summary>
public interface IKtmTypeRegistry
{
    bool TryResolve(string name, out KtmType? type);
}
