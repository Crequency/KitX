namespace KitX.WorkflowV6.Lens.KsTextLens;

using KitX.WorkflowV6.Ir;

// ─────────────────────────────────────────────────────────────────────────────
// Tokenizer — indent-aware KS lexer (discussion notes §十二-A: 4 spaces per level,
// Tab forbidden).
//
// Unlike v5's Superpower token combinator, the v6 tokenizer is line-oriented: it
// emits an Indent token at the start of each non-blank line, then the rest of that
// line's tokens. Blank lines are dropped. Full-line `//` comments emit Indent +
// Comment (so the parser can attach them as leading comments). Inline `//` comments
// emit a Comment token that terminates the line's token stream.
//
// Token kinds:
//   • Indent(n)         — leading-whitespace count / 4, at the start of each logical line
//   • Identifier(s)    — bareword, may be a keyword (resolved by Parser, not here)
//   • StringLiteral(s) — double-quoted, with C#-style escapes; payload is the decoded text
//   • IntegerLiteral(n)
//   • DoubleLiteral(d)
//   • CharLiteral(c)
//   • BooleanLiteral — true / false (lexed directly; the token payload is the bool)
//   • NullLiteral    — null (lexed directly; the token payload is null)
//   • Pipe            — `>`
//   • Comma           — `,`
//   • Colon           — `:` (used only by switch arms)
//   • LBrace/RBrace   — `{` `}` (used by const/var blocks)
//   • Semicolon       — `;` (optional statement separator; parser treats as no-op)
//   • Placeholder     — `_`
//   • Assign          — `=` (single char only — comparison/arithmetic ops are disabled
//                          per §十二-B, so `==`/`<=`/`>=`/`!=`/`+`/`-`/`*`/`/` are NOT lexed;
//                          they would be illegal and surface as Identifier-or-Error)
//
// Errors emitted into the KsDiagnosticSink:
//   • KS001 Tab character in indentation — at the offending line/column
//   • KS002 Indent not a multiple of 4 — at the offending line/column
//   • KS003 Unterminated string literal
//   • KS004 Unterminated char literal
//   • KS005 Unexpected character (anything not in the grammar's alphabet)
//   • KS006 Malformed numeric literal (e.g. a lone "." — unparsable double/int)
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>A token produced by the v6 KS tokenizer.</summary>
internal readonly record struct KsToken
{
    public KsTokenKind Kind { get; init; }
    public string Text { get; init; }
    public int Line { get; init; }
    public int Column { get; init; }
    public int IndentLevel { get; init; }   // only meaningful for Indent tokens
    public object? Value { get; init; }       // decoded payload for literals
}

/// <summary>Discriminant for <see cref="KsToken"/>.</summary>
internal enum KsTokenKind
{
    Indent,
    Identifier,
    StringLiteral,
    IntegerLiteral,
    DoubleLiteral,
    CharLiteral,
    BooleanLiteral,
    NullLiteral,
    Pipe,
    Comma,
    Colon,
    LBrace,
    RBrace,
    LParen,
    RParen,
    Semicolon,
    Placeholder,
    Assign,
    Comment,
    EndOfInput,
}

/// <summary>
/// Indent-aware tokenizer for the v6 KScript grammar. Produces a flat token list
/// (with Indent markers at line starts) consumed by the recursive-descent parser.
/// Pure: the same input always yields the same tokens + diagnostics.
/// </summary>
internal static class Tokenizer
{
    public static (List<KsToken> Tokens, KsDiagnosticSink Diagnostics) Tokenize(string source)
    {
        var tokens = new List<KsToken>();
        var sink = new KsDiagnosticSink();
        if (string.IsNullOrEmpty(source))
        {
            tokens.Add(new KsToken { Kind = KsTokenKind.EndOfInput, Line = 1, Column = 1 });
            return (tokens, sink);
        }

        // Normalise line endings once, then slice the buffer into ReadOnlySpan<char>
        // lines: the tokenizer used to allocate a string per line plus a string per
        // Replace/Split step before doing any work.
        var normalized = source.Replace("\r\n", "\n").Replace('\r', '\n');
        int lineStartIndex = 0;
        int nextLineNumber = 1;
        for (int li = 0; li <= normalized.Length; li++)
        {
            bool atEnd = li == normalized.Length;
            if (!atEnd && normalized[li] != '\n') continue;

            var line = normalized.AsSpan(lineStartIndex, li - lineStartIndex);
            lineStartIndex = li + 1;
            // Increment BEFORE the body: the body's error paths `continue`, and a
            // per-line counter must not be skipped with them.
            int lineNo = nextLineNumber++;

            // ── Compute indent ──
            // Only a literal SPACE is indentation. char.IsWhiteSpace also accepts vertical
            // tab, form feed and NBSP, which are not legal KS indentation and used to be
            // silently counted as spaces.
            int indentSpaces = 0;
            int idx = 0;
            while (idx < line.Length && line[idx] == ' ')
            {
                indentSpaces++;
                idx++;
            }

            if (idx < line.Length && line[idx] == '\t')
            {
                sink.AddError(KsErrors.TabNotAllowed, "Tab character is not allowed in indentation; use 4 spaces per level", lineNo, indentSpaces + 1);
                // Skip the whole line — there's no point tokenising past an indent error.
                continue;
            }

            // Skip fully-blank lines (no Indent emitted).
            ReadOnlySpan<char> rest = idx < line.Length ? line[idx..] : ReadOnlySpan<char>.Empty;
            if (rest.Length == 0) continue;

            // Full-line comment: emit Indent + Comment so the parser can associate it as
            // a leading comment for the following statement. Indent level uses floor
            // division (comment lines are exempt from the KS002 multiple-of-4 check, so
            // a 3-space comment line still associates with its surroundings).
            if (rest.TrimStart().StartsWith("//"))
            {
                tokens.Add(new KsToken
                {
                    Kind = KsTokenKind.Indent,
                    IndentLevel = indentSpaces / 4,
                    Line = lineNo,
                    Column = 1,
                });
                var commentText = rest.TrimStart()[2..].Trim().ToString();
                tokens.Add(new KsToken
                {
                    Kind = KsTokenKind.Comment,
                    Text = commentText,
                    Line = lineNo,
                    Column = indentSpaces + 1,
                });
                continue;
            }

            // Indent must be a multiple of 4 (§十二-A).
            if (indentSpaces % 4 != 0)
            {
                sink.AddError(KsErrors.IndentNotMultipleOf4,
                    $"Indentation must be a multiple of 4 spaces (got {indentSpaces})", lineNo, 1);
                continue;
            }

            tokens.Add(new KsToken
            {
                Kind = KsTokenKind.Indent,
                IndentLevel = indentSpaces / 4,
                Line = lineNo,
                Column = 1,
            });

            // ── Tokenise the rest of the line ──
            TokenizeLine(rest, lineNo, indentSpaces, tokens, sink);
            if (atEnd) break;
        }

        tokens.Add(new KsToken { Kind = KsTokenKind.EndOfInput, Line = nextLineNumber - 1, Column = 1 });
        return (tokens, sink);
    }

    private static void TokenizeLine(ReadOnlySpan<char> line, int lineNo, int indentSpaces,
        List<KsToken> tokens, KsDiagnosticSink sink)
    {
        int i = 0;
        int columnBase = indentSpaces + 1;  // 1-based column offset for tokens on this line
        while (i < line.Length)
        {
            char c = line[i];
            // Skip intra-line spaces (not tabs — those would be a parse error mid-line too).
            if (c == ' ') { i++; continue; }
            if (c == '\t')
            {
                sink.AddError(KsErrors.TabNotAllowed, "Tab character is not allowed; use spaces", lineNo, columnBase + i);
                i++;
                continue;
            }

            // Inline comment — emit a Comment token carrying the trimmed text, then stop
            // tokenising this line (the comment terminates the line's token stream).
            if (c == '/' && i + 1 < line.Length && line[i + 1] == '/')
            {
                var commentText = line[(i + 2)..].Trim().ToString();
                tokens.Add(new KsToken { Kind = KsTokenKind.Comment, Text = commentText, Line = lineNo, Column = columnBase + i });
                break;
            }

            int col = columnBase + i;

            // String literal
            if (c == '"')
            {
                var (str, next) = ReadString(line, i, lineNo, col, sink);
                if (str is not null)
                {
                    tokens.Add(new KsToken { Kind = KsTokenKind.StringLiteral, Text = str, Value = str, Line = lineNo, Column = col });
                }
                i = next;
                continue;
            }

            // Char literal
            if (c == '\'')
            {
                var (ch, next) = ReadChar(line, i, lineNo, col, sink);
                if (ch is not null)
                {
                    tokens.Add(new KsToken { Kind = KsTokenKind.CharLiteral, Text = ch.Value.ToString(), Value = ch, Line = lineNo, Column = col });
                }
                i = next;
                continue;
            }

            // Number literal (integer or double)
            if (char.IsDigit(c) || (c == '-' && i + 1 < line.Length && char.IsDigit(line[i + 1])))
            {
                var (num, next) = ReadNumber(line, i, lineNo, col, sink);
                tokens.Add(num);
                i = next;
                continue;
            }

            // Identifier or keyword
            if (char.IsLetter(c) || c == '_')
            {
                int start = i;
                while (i < line.Length && (char.IsLetterOrDigit(line[i]) || line[i] == '_')) i++;
                var word = line[start..i].ToString();
                var kind = ClassifyWord(word);
                tokens.Add(new KsToken
                {
                    Kind = kind,
                    Text = word,
                    Value = kind == KsTokenKind.BooleanLiteral ? bool.Parse(word)
                         : kind == KsTokenKind.NullLiteral ? null
                         : (object?)word,
                    Line = lineNo,
                    Column = col,
                });
                continue;
            }

            // Punctuation
            switch (c)
            {
                case '>':
                    tokens.Add(new KsToken { Kind = KsTokenKind.Pipe, Text = ">", Line = lineNo, Column = col });
                    i++;
                    continue;
                case ',':
                    tokens.Add(new KsToken { Kind = KsTokenKind.Comma, Text = ",", Line = lineNo, Column = col });
                    i++;
                    continue;
                case ':':
                    tokens.Add(new KsToken { Kind = KsTokenKind.Colon, Text = ":", Line = lineNo, Column = col });
                    i++;
                    continue;
                case '{':
                    tokens.Add(new KsToken { Kind = KsTokenKind.LBrace, Text = "{", Line = lineNo, Column = col });
                    i++;
                    continue;
                case '}':
                    tokens.Add(new KsToken { Kind = KsTokenKind.RBrace, Text = "}", Line = lineNo, Column = col });
                    i++;
                    continue;
                case '(':
                    tokens.Add(new KsToken { Kind = KsTokenKind.LParen, Text = "(", Line = lineNo, Column = col });
                    i++;
                    continue;
                case ')':
                    tokens.Add(new KsToken { Kind = KsTokenKind.RParen, Text = ")", Line = lineNo, Column = col });
                    i++;
                    continue;
                case ';':
                    tokens.Add(new KsToken { Kind = KsTokenKind.Semicolon, Text = ";", Line = lineNo, Column = col });
                    i++;
                    continue;
                case '=':
                    tokens.Add(new KsToken { Kind = KsTokenKind.Assign, Text = "=", Line = lineNo, Column = col });
                    i++;
                    continue;
                default:
                    sink.AddError(KsErrors.UnexpectedCharacter, $"Unexpected character '{c}'", lineNo, col);
                    i++;
                    continue;
            }
        }
    }

    private static KsTokenKind ClassifyWord(string word) => word switch
    {
        "true" or "false" => KsTokenKind.BooleanLiteral,
        "null" => KsTokenKind.NullLiteral,
        "_" => KsTokenKind.Placeholder,
        _ => KsTokenKind.Identifier,
    };

    private static (string?, int) ReadString(ReadOnlySpan<char> line, int i, int lineNo, int col, KsDiagnosticSink sink)
    {
        // i points at the opening quote.
        var sb = new System.Text.StringBuilder();
        int j = i + 1;
        while (j < line.Length)
        {
            char c = line[j];
            if (c == '\\')
            {
                if (j + 1 >= line.Length)
                {
                    sink.AddError(KsErrors.UnterminatedStringLiteral, "Unterminated string literal", lineNo, col);
                    return (null, line.Length);
                }
                // Decode common escapes (shared codec — symmetric with the encoder).
                sb.Append(KsScalarLiteralCodec.DecodeEscapeChar(line[j + 1]));
                j += 2;
                continue;
            }
            if (c == '"')
            {
                return (sb.ToString(), j + 1);
            }
            sb.Append(c);
            j++;
        }
        sink.AddError(KsErrors.UnterminatedStringLiteral, "Unterminated string literal", lineNo, col);
        return (null, line.Length);
    }

    private static (char?, int) ReadChar(ReadOnlySpan<char> line, int i, int lineNo, int col, KsDiagnosticSink sink)
    {
        // i points at the opening quote.
        int j = i + 1;
        if (j >= line.Length)
        {
            sink.AddError(KsErrors.UnterminatedCharLiteral, "Unterminated char literal", lineNo, col);
            return (null, line.Length);
        }
        char first = line[j];
        if (first == '\\')
        {
            if (j + 2 >= line.Length || line[j + 2] != '\'')
            {
                sink.AddError(KsErrors.UnterminatedCharLiteral, "Unterminated char literal", lineNo, col);
                return (null, line.Length);
            }
            char esc = line[j + 1];
            char decoded = KsScalarLiteralCodec.DecodeEscapeChar(esc);
            return (decoded, j + 3);
        }
        if (j + 1 >= line.Length || line[j + 1] != '\'')
        {
            sink.AddError(KsErrors.UnterminatedCharLiteral, "Unterminated char literal", lineNo, col);
            return (null, line.Length);
        }
        return (first, j + 2);
    }

    private static (KsToken, int) ReadNumber(ReadOnlySpan<char> line, int i, int lineNo, int col, KsDiagnosticSink sink)
    {
        int start = i;
        bool isDouble = false;
        if (line[i] == '-') i++;
        while (i < line.Length && char.IsDigit(line[i])) i++;
        // Fractional part: only when a digit follows the dot, so `1.foo` stays malformed
        // rather than swallowing the dot.
        if (i < line.Length && line[i] == '.')
        {
            isDouble = true;
            i++;
            while (i < line.Length && char.IsDigit(line[i])) i++;
        }
        // Scientific notation (1e5 / 1E-05) is a valid double literal.
        if (i < line.Length && (line[i] == 'e' || line[i] == 'E'))
        {
            int expStart = i;
            i++;
            if (i < line.Length && (line[i] == '+' || line[i] == '-')) i++;
            if (i < line.Length && char.IsDigit(line[i]))
            {
                isDouble = true;
                while (i < line.Length && char.IsDigit(line[i])) i++;
            }
            else
            {
                i = expStart;   // not an exponent — leave the 'e' for the identifier lexer
            }
        }
        var text = line[start..i].ToString();
        if (isDouble)
        {
            if (double.TryParse(text, System.Globalization.NumberStyles.Float,
                System.Globalization.CultureInfo.InvariantCulture, out var d))
            {
                return (new KsToken { Kind = KsTokenKind.DoubleLiteral, Text = text, Value = d, Line = lineNo, Column = col }, i);
            }
            sink.AddError(KsErrors.MalformedNumericLiteral, $"Malformed double literal: {text}", lineNo, col);
            return (new KsToken { Kind = KsTokenKind.DoubleLiteral, Text = text, Value = 0.0, Line = lineNo, Column = col }, i);
        }
        // Invariant culture: the current culture's sign/separators must not decide how
        // KS source is read (e.g. a negative value under a culture with a different sign).
        if (int.TryParse(text, System.Globalization.NumberStyles.Integer,
            System.Globalization.CultureInfo.InvariantCulture, out var n))
        {
            return (new KsToken { Kind = KsTokenKind.IntegerLiteral, Text = text, Value = n, Line = lineNo, Column = col }, i);
        }
        sink.AddError(KsErrors.MalformedNumericLiteral, $"Malformed integer literal: {text}", lineNo, col);
        return (new KsToken { Kind = KsTokenKind.IntegerLiteral, Text = text, Value = 0, Line = lineNo, Column = col }, i);
    }
}