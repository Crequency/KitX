using System.Text;
using KitX.Standard.Json;

namespace KitX.Standard.Conformance;

/// <summary>runner-contract.md §3 的单条结论。只序列化协议允许的字段。</summary>
public sealed class Verdict
{
    public required string CaseId { get; init; }

    public required bool Accepted { get; init; }

    public string? Code { get; init; }

    public string? Reason { get; init; }

    public string? Canonical { get; init; }

    public string? Digest { get; init; }

    public static Verdict Accept(string caseId, string? canonical = null, string? digest = null) => new()
    {
        CaseId = caseId,
        Accepted = true,
        Canonical = canonical,
        Digest = digest,
    };

    public static Verdict Reject(string caseId, string code, string? reason = null) => new()
    {
        CaseId = caseId,
        Accepted = false,
        Code = code,
        Reason = reason,
    };

    public string ToJsonLine()
    {
        var builder = new StringBuilder();
        builder.Append('{');
        builder.Append("\"caseId\":").Append(JsonCanonicalizer.EscapeString(CaseId));
        builder.Append(",\"accepted\":").Append(Accepted ? "true" : "false");

        if (!Accepted)
        {
            if (string.IsNullOrEmpty(Code))
            {
                throw new InvalidOperationException("a rejected verdict must carry a code");
            }

            builder.Append(",\"code\":").Append(JsonCanonicalizer.EscapeString(Code));
            if (!string.IsNullOrEmpty(Reason))
            {
                builder.Append(",\"reason\":").Append(JsonCanonicalizer.EscapeString(Reason));
            }
        }
        else
        {
            if (Canonical is not null)
            {
                builder.Append(",\"canonical\":").Append(JsonCanonicalizer.EscapeString(Canonical));
            }

            if (Digest is not null)
            {
                builder.Append(",\"digest\":").Append(JsonCanonicalizer.EscapeString(Digest));
            }
        }

        builder.Append('}');
        return builder.ToString();
    }
}
