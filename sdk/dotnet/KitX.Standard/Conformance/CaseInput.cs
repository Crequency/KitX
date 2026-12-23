using KitX.Standard.Errors;
using KitX.Standard.Json;

namespace KitX.Standard.Conformance;

public enum CaseInputKind
{
    Value,
    Text,
}

/// <summary>runner 发来的 input 对象。ref 已由 runner 展开成 text，这里仍容忍 kind=ref+text。</summary>
public sealed class CaseInput
{
    public required CaseInputKind Kind { get; init; }

    public JsonValue? Value { get; init; }

    public string? Text { get; init; }

    public static CaseInput From(JsonValue input)
    {
        if (input.Kind != JsonKind.Object)
        {
            throw KitxException.Protocol("protocol.error", null, "case input must be an object");
        }

        var kindValue = input.GetProperty("kind") ?? throw KitxException.Protocol("protocol.error", null, "case input is missing kind");
        if (kindValue.Kind != JsonKind.String)
        {
            throw KitxException.Protocol("protocol.error", null, "case input.kind must be a string");
        }

        switch (kindValue.Text)
        {
            case "value":
                if (!input.TryGetProperty("value", out var value))
                {
                    throw KitxException.Protocol("protocol.error", null, "case input.kind=value requires input.value");
                }

                return new CaseInput { Kind = CaseInputKind.Value, Value = value };
            case "text":
            case "ref":
                if (!input.TryGetProperty("text", out var text) || text.Kind != JsonKind.String)
                {
                    throw KitxException.Protocol("protocol.error", null, "case input.kind=text requires input.text");
                }

                return new CaseInput { Kind = CaseInputKind.Text, Text = text.Text };
            default:
                throw KitxException.Protocol("protocol.error", null, $"unknown case input kind: {kindValue.Text}");
        }
    }
}
