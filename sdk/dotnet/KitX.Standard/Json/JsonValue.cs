using System.Diagnostics.CodeAnalysis;

namespace KitX.Standard.Json;

/// <summary>JSON 值的线类型。</summary>
public enum JsonKind
{
    Null,
    Boolean,
    Number,
    String,
    Array,
    Object,
}

/// <summary>对象成员。保留插入顺序，便于诊断；规范化时重新排序。</summary>
public readonly struct JsonProperty
{
    public JsonProperty(string name, JsonValue value)
    {
        Name = name ?? throw new ArgumentNullException(nameof(name));
        Value = value ?? throw new ArgumentNullException(nameof(value));
    }

    public string Name { get; }

    public JsonValue Value { get; }
}

/// <summary>
/// 最小 JSON 值模型。与 System.Text.Json 的 JsonElement 不同，它保留数字的字面量（lexeme），
/// 这是校验 Int32/Int64/Decimal 形态与越界数值的关键。
/// </summary>
public sealed class JsonValue
{
    private static readonly JsonValue NullSingleton = new(JsonKind.Null, false, string.Empty, Array.Empty<JsonValue>(), Array.Empty<JsonProperty>());
    private readonly JsonValue[] _items;
    private readonly JsonProperty[] _properties;

    private JsonValue(JsonKind kind, bool boolean, string text, JsonValue[] items, JsonProperty[] properties)
    {
        Kind = kind;
        Boolean = boolean;
        Text = text;
        _items = items;
        _properties = properties;
    }

    public JsonKind Kind { get; }

    /// <summary>仅对 <see cref="JsonKind.Boolean"/> 有意义。</summary>
    public bool Boolean { get; }

    /// <summary>String 的解码值，或 Number 的原始字面量。</summary>
    public string Text { get; }

    public IReadOnlyList<JsonValue> Items => _items;

    public IReadOnlyList<JsonProperty> Properties => _properties;

    public static JsonValue Null => NullSingleton;

    public static JsonValue Bool(bool value) => new(JsonKind.Boolean, value, value ? "true" : "false", Array.Empty<JsonValue>(), Array.Empty<JsonProperty>());

    public static JsonValue Number(string lexeme)
    {
        ArgumentNullException.ThrowIfNull(lexeme);
        return new JsonValue(JsonKind.Number, false, lexeme, Array.Empty<JsonValue>(), Array.Empty<JsonProperty>());
    }

    public static JsonValue String(string value)
    {
        ArgumentNullException.ThrowIfNull(value);
        return new JsonValue(JsonKind.String, false, value, Array.Empty<JsonValue>(), Array.Empty<JsonProperty>());
    }

    public static JsonValue ArrayOf(IEnumerable<JsonValue> items)
    {
        ArgumentNullException.ThrowIfNull(items);
        return new JsonValue(JsonKind.Array, false, string.Empty, items.ToArray(), Array.Empty<JsonProperty>());
    }

    public static JsonValue Object(IEnumerable<JsonProperty> properties)
    {
        ArgumentNullException.ThrowIfNull(properties);
        var materialized = properties.ToArray();
        var seen = new HashSet<string>(StringComparer.Ordinal);
        foreach (var property in materialized)
        {
            if (!seen.Add(property.Name))
            {
                throw new ArgumentException($"duplicate object key: {property.Name}", nameof(properties));
            }
        }

        return new JsonValue(JsonKind.Object, false, string.Empty, Array.Empty<JsonValue>(), materialized);
    }

    public bool TryGetProperty(string name, [NotNullWhen(true)] out JsonValue? value)
    {
        foreach (var property in _properties)
        {
            if (string.Equals(property.Name, name, StringComparison.Ordinal))
            {
                value = property.Value;
                return true;
            }
        }

        value = null;
        return false;
    }

    public JsonValue? GetProperty(string name) => TryGetProperty(name, out var value) ? value : null;

    /// <summary>用于错误消息的简短类型名。</summary>
    public string DescribeKind() => Kind switch
    {
        JsonKind.Null => "null",
        JsonKind.Boolean => "boolean",
        JsonKind.Number => "number",
        JsonKind.String => "string",
        JsonKind.Array => "array",
        JsonKind.Object => "object",
        _ => "unknown",
    };
}
