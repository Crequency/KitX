using System.Text;
using KitX.Standard.Errors;

namespace KitX.Standard.Json;

public sealed class JsonParseOptions
{
    public int MaxDepth { get; init; } = KitxLimits.Depth;

    public int MaxStringLength { get; init; } = KitxLimits.StringChars;

    public bool RejectDuplicateKeys { get; init; } = true;
}

/// <summary>
/// spec/03 的严格 JSON 解码器。
/// 与通用 JSON 解析器的差异：拒绝重复键、拒绝孤立代理项、保留数字字面量、限制嵌套深度与字符串长度。
/// 坏 JSON / 根不是对象由调用方映射为 protocol.error；重复键映射为 protocol.duplicate_key。
/// </summary>
public static class JsonParser
{
    public static JsonValue Parse(string text, JsonParseOptions? options = null)
    {
        ArgumentNullException.ThrowIfNull(text);
        return new Parser(text, options ?? new JsonParseOptions()).ParseDocument();
    }

    private sealed class Parser
    {
        private readonly string _text;
        private readonly JsonParseOptions _options;
        private int _index;
        private int _depth;

        public Parser(string text, JsonParseOptions options)
        {
            _text = text;
            _options = options;
        }

        public JsonValue ParseDocument()
        {
            SkipWhitespace();
            if (_index >= _text.Length)
            {
                throw Error("empty document");
            }

            var value = ParseValue();
            SkipWhitespace();
            if (_index != _text.Length)
            {
                throw Error("trailing content after the JSON value");
            }

            return value;
        }

        private JsonValue ParseValue()
        {
            if (_index >= _text.Length)
            {
                throw Error("unexpected end of input");
            }

            var c = _text[_index];
            switch (c)
            {
                case '{':
                    return ParseObject();
                case '[':
                    return ParseArray();
                case '"':
                    return JsonValue.String(ParseString());
                case 't':
                    ExpectLiteral("true");
                    return JsonValue.Bool(true);
                case 'f':
                    ExpectLiteral("false");
                    return JsonValue.Bool(false);
                case 'n':
                    ExpectLiteral("null");
                    return JsonValue.Null;
                default:
                    if (c == '-' || (c >= '0' && c <= '9'))
                    {
                        return JsonValue.Number(ParseNumber());
                    }

                    throw Error($"unexpected character '{c}'");
            }
        }

        private JsonValue ParseObject()
        {
            EnterContainer();
            _index++; // '{'

            var properties = new List<JsonProperty>();
            var seen = _options.RejectDuplicateKeys ? new HashSet<string>(StringComparer.Ordinal) : null;

            SkipWhitespace();
            if (Peek() == '}')
            {
                _index++;
                _depth--;
                return JsonValue.Object(properties);
            }

            while (true)
            {
                SkipWhitespace();
                if (Peek() != '"')
                {
                    throw Error("expected an object member name");
                }

                var name = ParseString();
                if (seen is not null && !seen.Add(name))
                {
                    throw new KitxException("protocol.duplicate_key", null, $"duplicate object key: {name}");
                }

                SkipWhitespace();
                if (Peek() != ':')
                {
                    throw Error("expected ':' after object member name");
                }

                _index++;
                SkipWhitespace();
                var value = ParseValue();
                properties.Add(new JsonProperty(name, value));

                SkipWhitespace();
                var c = Peek();
                if (c == ',')
                {
                    _index++;
                    continue;
                }

                if (c == '}')
                {
                    _index++;
                    break;
                }

                throw Error("expected ',' or '}' in object");
            }

            _depth--;
            return JsonValue.Object(properties);
        }

        private JsonValue ParseArray()
        {
            EnterContainer();
            _index++; // '['
            var items = new List<JsonValue>();

            SkipWhitespace();
            if (Peek() == ']')
            {
                _index++;
                _depth--;
                return JsonValue.ArrayOf(items);
            }

            while (true)
            {
                SkipWhitespace();
                items.Add(ParseValue());
                SkipWhitespace();
                var c = Peek();
                if (c == ',')
                {
                    _index++;
                    continue;
                }

                if (c == ']')
                {
                    _index++;
                    break;
                }

                throw Error("expected ',' or ']' in array");
            }

            _depth--;
            return JsonValue.ArrayOf(items);
        }

        private string ParseString()
        {
            _index++; // opening quote
            var builder = new StringBuilder();

            while (true)
            {
                if (_index >= _text.Length)
                {
                    throw Error("unterminated string");
                }

                var c = _text[_index++];
                if (c == '"')
                {
                    break;
                }

                if (c < 0x20)
                {
                    throw Error("unescaped control character in string");
                }

                if (c == '\\')
                {
                    ParseEscape(builder);
                }
                else if (char.IsHighSurrogate(c))
                {
                    if (_index >= _text.Length || !char.IsLowSurrogate(_text[_index]))
                    {
                        throw Error("lone high surrogate in string");
                    }

                    builder.Append(c);
                    builder.Append(_text[_index++]);
                }
                else if (char.IsLowSurrogate(c))
                {
                    throw Error("lone low surrogate in string");
                }
                else
                {
                    builder.Append(c);
                }

                if (builder.Length > _options.MaxStringLength)
                {
                    throw KitxException.LimitExceeded($"string value exceeds {_options.MaxStringLength} UTF-16 code units");
                }
            }

            return builder.ToString();
        }

        private void ParseEscape(StringBuilder builder)
        {
            if (_index >= _text.Length)
            {
                throw Error("unterminated escape sequence");
            }

            var escape = _text[_index++];
            switch (escape)
            {
                case '"':
                    builder.Append('"');
                    return;
                case '\\':
                    builder.Append('\\');
                    return;
                case '/':
                    builder.Append('/');
                    return;
                case 'b':
                    builder.Append('\b');
                    return;
                case 'f':
                    builder.Append('\f');
                    return;
                case 'n':
                    builder.Append('\n');
                    return;
                case 'r':
                    builder.Append('\r');
                    return;
                case 't':
                    builder.Append('\t');
                    return;
                case 'u':
                    ParseUnicodeEscape(builder);
                    return;
                default:
                    throw Error($"invalid escape sequence '\\{escape}'");
            }
        }

        private void ParseUnicodeEscape(StringBuilder builder)
        {
            var code = ReadHex4();
            if (char.IsHighSurrogate((char)code))
            {
                if (_index + 1 >= _text.Length || _text[_index] != '\\' || _text[_index + 1] != 'u')
                {
                    throw Error("lone high surrogate escape");
                }

                _index += 2;
                var low = ReadHex4();
                if (low < 0xDC00 || low > 0xDFFF)
                {
                    throw Error("invalid surrogate pair");
                }

                builder.Append((char)code);
                builder.Append((char)low);
                return;
            }

            if (char.IsLowSurrogate((char)code))
            {
                throw Error("lone low surrogate escape");
            }

            builder.Append((char)code);
        }

        private int ReadHex4()
        {
            if (_index + 4 > _text.Length)
            {
                throw Error("truncated \\u escape");
            }

            var value = 0;
            for (var i = 0; i < 4; i++)
            {
                var c = _text[_index++];
                var digit = c switch
                {
                    >= '0' and <= '9' => c - '0',
                    >= 'a' and <= 'f' => c - 'a' + 10,
                    >= 'A' and <= 'F' => c - 'A' + 10,
                    _ => -1,
                };

                if (digit < 0)
                {
                    throw Error("invalid \\u escape digit");
                }

                value = (value << 4) | digit;
            }

            return value;
        }

        private string ParseNumber()
        {
            var start = _index;
            if (Peek() == '-')
            {
                _index++;
            }

            if (_index >= _text.Length)
            {
                throw Error("invalid number");
            }

            var c = _text[_index];
            if (c == '0')
            {
                _index++;
                if (_index < _text.Length && IsDigit(_text[_index]))
                {
                    throw Error("leading zero in number");
                }
            }
            else if (c >= '1' && c <= '9')
            {
                while (_index < _text.Length && IsDigit(_text[_index]))
                {
                    _index++;
                }
            }
            else
            {
                throw Error("invalid number");
            }

            if (_index < _text.Length && _text[_index] == '.')
            {
                _index++;
                if (_index >= _text.Length || !IsDigit(_text[_index]))
                {
                    throw Error("invalid fraction in number");
                }

                while (_index < _text.Length && IsDigit(_text[_index]))
                {
                    _index++;
                }
            }

            if (_index < _text.Length && (_text[_index] == 'e' || _text[_index] == 'E'))
            {
                _index++;
                if (_index < _text.Length && (_text[_index] == '+' || _text[_index] == '-'))
                {
                    _index++;
                }

                if (_index >= _text.Length || !IsDigit(_text[_index]))
                {
                    throw Error("invalid exponent in number");
                }

                while (_index < _text.Length && IsDigit(_text[_index]))
                {
                    _index++;
                }
            }

            return _text[start.._index];
        }

        private void ExpectLiteral(string literal)
        {
            if (_index + literal.Length > _text.Length ||
                !string.Equals(_text.Substring(_index, literal.Length), literal, StringComparison.Ordinal))
            {
                throw Error($"expected literal '{literal}'");
            }

            _index += literal.Length;
        }

        private void EnterContainer()
        {
            _depth++;
            if (_depth > _options.MaxDepth)
            {
                throw KitxException.LimitExceeded($"nesting depth exceeds {_options.MaxDepth}");
            }
        }

        private void SkipWhitespace()
        {
            while (_index < _text.Length)
            {
                var c = _text[_index];
                if (c is ' ' or '\t' or '\n' or '\r')
                {
                    _index++;
                    continue;
                }

                break;
            }
        }

        private char Peek() => _index < _text.Length ? _text[_index] : '\0';

        private static bool IsDigit(char c) => c >= '0' && c <= '9';

        private static KitxException Error(string message) => new("protocol.error", null, "invalid JSON: " + message);
    }
}
