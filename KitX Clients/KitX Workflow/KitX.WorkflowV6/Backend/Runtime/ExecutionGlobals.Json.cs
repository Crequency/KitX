namespace KitX.WorkflowV6.Backend.Runtime;

using System.Text.Json;

// ─────────────────────────────────────────────────────────────────────────────
// ExecutionGlobals.Json — the JSON function family (7 functions) plus the private
// AsJsonElement / TryParseJson normalisers. Plugin communication is JSON-based
// (WebSocket Command.Body); PluginCall returns are normalised to JsonElement via
// AsJsonElement. Partial of ExecutionGlobals (see ExecutionGlobals.cs).
// ─────────────────────────────────────────────────────────────────────────────

public partial class ExecutionGlobals
{
    /// <summary>
    /// Normalises an arbitrary runtime value into a JsonElement. JsonElement passes
    /// through; JSON strings are parsed; non-JSON strings are wrapped as JSON string
    /// values; other objects are serialised.
    /// </summary>
    private static JsonElement AsJsonElement(object? value) => value switch
    {
        JsonElement je => je,
        null => default,
        string s => TryParseJson(s, out var parsed) ? parsed : JsonSerializer.SerializeToElement(s),
        _ => JsonSerializer.SerializeToElement(value),
    };

    /// <summary>
    /// Parses text as JSON, but only when it can be JSON at all.
    /// </summary>
    /// <remarks>
    /// Ordinary workflow strings ("hello", a file name, a plugin name) used to be handed
    /// straight to the JSON reader and rejected by an exception per call — exception
    /// construction is the single most expensive thing on this path. A first-character
    /// check rejects the common case without touching the parser: JSON documents can only
    /// start with an object, an array, a string, a digit/sign, or true/false/null.
    /// </remarks>
    private static bool TryParseJson(string s, out JsonElement result)
    {
        result = default;
        var start = FirstNonWhitespace(s);
        if (start < 0) return false;

        var first = s[start];
        var couldBeJson = first is '{' or '[' or '"' or '-' or '+' or '.'
                          || (first >= '0' && first <= '9')
                          || first is 't' or 'f' or 'n';
        if (!couldBeJson) return false;

        try
        {
            result = JsonSerializer.Deserialize<JsonElement>(s);
            return true;
        }
        catch (JsonException)
        {
            return false;
        }
    }

    private static int FirstNonWhitespace(string s)
    {
        for (var i = 0; i < s.Length; i++)
            if (!char.IsWhiteSpace(s[i]))
                return i;
        return -1;
    }

    /// <summary>
    /// Enumerates a forEach collection source at runtime: JSON arrays yield their
    /// elements, other IEnumerables pass through, anything else (null, scalars,
    /// JSON objects) yields nothing. Codegen routes JsonElement- and object?-typed
    /// forEach sources through this helper because JsonElement does not implement
    /// IEnumerable and cannot appear directly in a C# foreach.
    /// </summary>
    public IEnumerable<object?> Enumerate(object? source)
    {
        switch (source)
        {
            case null:
                break;
            case JsonElement { ValueKind: JsonValueKind.Array } array:
                foreach (var element in array.EnumerateArray())
                    yield return element;
                break;
            case JsonElement { ValueKind: JsonValueKind.Object } obj:
                foreach (var property in obj.EnumerateObject())
                    yield return property.Value;
                break;
            case JsonElement scalar:
                yield return scalar;
                break;
            case string text:
            {
                // A string that holds a JSON array is a collection of elements, not a
                // collection of characters: `"[1,2,3]"` used to enumerate '[' , '1', ','
                // ... which silently produced a char-by-char loop.
                if (TryParseJson(text, out var parsed) && parsed.ValueKind == JsonValueKind.Array)
                {
                    foreach (var element in parsed.EnumerateArray())
                        yield return element;
                    break;
                }
                foreach (var ch in text)
                    yield return ch.ToString();
                break;
            }
            case System.Collections.IEnumerable enumerable:
                foreach (var item in enumerable)
                    yield return item;
                break;
            default:
                yield return source;
                break;
        }
    }

    /// <summary>JsonAsString: extracts a string from a JSON value. Undefined (null/empty)
    /// yields an empty string — GetRawText() would throw on ValueKind.Undefined.</summary>
    public string JsonAsString(object? json)
    {
        var je = AsJsonElement(json);
        if (je.ValueKind == JsonValueKind.Undefined) return "";
        return je.ValueKind == JsonValueKind.String ? je.GetString() ?? "" : je.GetRawText();
    }

    /// <summary>JsonAsInt: extracts an integer from a JSON value. Non-integral numbers
    /// truncate toward zero (matching <see cref="JsonElementToObject"/>'s int fallback);
    /// non-numbers yield 0.</summary>
    public int JsonAsInt(object? json)
    {
        var je = AsJsonElement(json);
        if (je.ValueKind != JsonValueKind.Number) return 0;
        return je.TryGetInt32(out var i) ? i : (int)je.GetDouble();
    }

    /// <summary>JsonAsBool: extracts a boolean from a JSON value.</summary>
    public bool JsonAsBool(object? json)
    {
        var je = AsJsonElement(json);
        return je.ValueKind == JsonValueKind.True;
    }

    /// <summary>
    /// JsonArrayAt: gets the element at a zero-based index from a JSON array.
    /// </summary>
    /// <remarks>
    /// Indexed access (<c>je[index]</c>) is O(1); the previous EnumerateArray() loop was a
    /// full scan per access, so reading an N-element array element by element was O(N²).
    /// </remarks>
    public JsonElement JsonArrayAt(object? json, int index)
    {
        var je = AsJsonElement(json);
        if (je.ValueKind != JsonValueKind.Array || index < 0 || index >= je.GetArrayLength())
            return default;
        return je[index];
    }

    /// <summary>JsonObjectKeys: gets the key names of a JSON object as a JSON string array.</summary>
    public JsonElement JsonObjectKeys(object? json)
    {
        var je = AsJsonElement(json);
        if (je.ValueKind != JsonValueKind.Object) return default;
        var keys = je.EnumerateObject().Select(p => p.Name);
        return JsonSerializer.SerializeToElement(keys);
    }

    /// <summary>JsonGetField: traverses a JSON object by dotted path and returns the value.</summary>
    public JsonElement JsonGetField(object? json, string fieldPath)
        => TryGetPropertyPath(AsJsonElement(json), fieldPath, out var result) ? result : default;

    /// <summary>JsonContains: checks whether a dotted path exists in a JSON object.</summary>
    public bool JsonContains(object? json, string path)
        => TryGetPropertyPath(AsJsonElement(json), path, out _);

    /// <summary>
    /// Walks a dot-separated property path from <paramref name="root"/>.
    /// Returns false (and leaves <paramref name="result"/> undefined) when any segment is
    /// missing or the traversal hits a non-object. Shared by <see cref="JsonGetField"/> and
    /// <see cref="JsonContains"/>.
    /// </summary>
    /// <remarks>
    /// Segments are sliced out of the path with <see cref="ReadOnlySpan{T}"/>: the previous
    /// <c>path.Split('.')</c> allocated an array plus one string per segment on every
    /// lookup, which is the hottest call in a JSON-walking workflow.
    /// </remarks>
    private static bool TryGetPropertyPath(JsonElement root, string? path, out JsonElement result)
    {
        result = root;
        if (string.IsNullOrEmpty(path)) return true;

        var remaining = path.AsSpan();
        while (true)
        {
            var dot = remaining.IndexOf('.');
            var segment = dot < 0 ? remaining : remaining[..dot];

            if (result.ValueKind != JsonValueKind.Object
                || !result.TryGetProperty(segment, out result))
                return false;

            if (dot < 0) return true;
            remaining = remaining[(dot + 1)..];
        }
    }
}
