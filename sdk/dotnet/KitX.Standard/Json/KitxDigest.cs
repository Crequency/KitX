using System.Security.Cryptography;
using System.Text;
using System.Text.RegularExpressions;

namespace KitX.Standard.Json;

/// <summary>
/// spec/03 §4：digest(文档) = "sha256:" + hex(SHA-256(UTF8(KCJ(文档去掉顶层 digest))))。
/// 契约摘要、manifest 摘要、包摘要共用同一算法。
/// </summary>
public static class KitxDigest
{
    public const string Prefix = "sha256:";

    private static readonly Regex DigestPattern = new("^sha256:[0-9a-f]{64}$", RegexOptions.CultureInvariant);

    public static string ComputeForDocument(JsonValue document)
    {
        ArgumentNullException.ThrowIfNull(document);
        return ComputeForCanonical(CanonicalizeWithoutTopLevelDigest(document));
    }

    public static string ComputeForCanonical(string canonical) => Prefix + Sha256Hex(Encoding.UTF8.GetBytes(canonical));

    public static string Sha256Hex(ReadOnlySpan<byte> bytes) => Convert.ToHexString(SHA256.HashData(bytes)).ToLowerInvariant();

    public static bool IsWellFormed(string? value) => value is not null && DigestPattern.IsMatch(value);

    /// <summary>计算摘要前去掉**顶层** digest 字段（避免自指）；其余字段（含空数组/空对象）原样保留。</summary>
    public static string CanonicalizeWithoutTopLevelDigest(JsonValue document)
    {
        if (document.Kind != JsonKind.Object)
        {
            return JsonCanonicalizer.Canonicalize(document);
        }

        var filtered = new List<JsonProperty>(document.Properties.Count);
        foreach (var property in document.Properties)
        {
            if (string.Equals(property.Name, "digest", StringComparison.Ordinal))
            {
                continue;
            }

            filtered.Add(property);
        }

        return JsonCanonicalizer.Canonicalize(JsonValue.Object(filtered));
    }
}
