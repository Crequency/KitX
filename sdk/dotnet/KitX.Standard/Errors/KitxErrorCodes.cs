namespace KitX.Standard.Errors;

/// <summary>spec/07 的错误码表项。Retryable 为 null 表示“由契约幂等性决定”（execution_failed / timed_out / transport.*）。</summary>
public sealed record KitxErrorCodeInfo(string Code, string Layer, bool? Retryable, int ExitCode);

/// <summary>
/// spec/07 §3/§4 的冻结码表。错误码是跨端常量：本实现不新增、不改写字符串。
/// 机器可读副本见 standard/definitions/kitx-types.json 的 errors 段。
/// </summary>
public static class KitxErrorCodes
{
    private static readonly IReadOnlyDictionary<string, KitxErrorCodeInfo> Map = Build();

    public static IEnumerable<KitxErrorCodeInfo> All => Map.Values;

    public static bool TryGet(string code, out KitxErrorCodeInfo? info)
    {
        if (Map.TryGetValue(code, out var found))
        {
            info = found;
            return true;
        }

        info = null;
        return false;
    }

    public static bool IsKnown(string code) => Map.ContainsKey(code);

    /// <summary>契约层（扁平 snake_case）码；spec/04 的 errors 只允许声明这些。</summary>
    public static bool IsContractCode(string code) => Map.TryGetValue(code, out var info) && string.Equals(info.Layer, "contract", StringComparison.Ordinal);

    public static string LayerOf(string code)
    {
        if (Map.TryGetValue(code, out var info))
        {
            return info.Layer;
        }

        var dot = code.IndexOf('.');
        return dot > 0 ? code[..dot] : "contract";
    }

    private static IReadOnlyDictionary<string, KitxErrorCodeInfo> Build()
    {
        var map = new Dictionary<string, KitxErrorCodeInfo>(StringComparer.Ordinal);

        void Add(string code, string layer, bool? retryable, int exitCode) =>
            map.Add(code, new KitxErrorCodeInfo(code, layer, retryable, exitCode));

        // spec/07 §3 契约层
        Add("invalid_argument", "contract", false, 2);
        Add("capability_unavailable", "contract", false, 3);
        Add("version_not_supported", "contract", false, 4);
        Add("contract_mismatch", "contract", false, 4);
        Add("execution_failed", "contract", null, 5);
        Add("cancelled", "contract", false, 6);
        Add("timed_out", "contract", null, 7);
        Add("idempotency_conflict", "contract", false, 12);
        Add("outcome_unknown", "contract", false, 13);
        Add("budget_exceeded", "contract", false, 5);
        Add("internal", "contract", false, 70);

        // spec/07 §4 非契约层
        Add("protocol.error", "protocol", false, 10);
        Add("protocol.frame_too_large", "protocol", false, 10);
        Add("protocol.duplicate_key", "protocol", false, 10);
        Add("protocol.version_unsupported", "protocol", false, 10);
        Add("transport.closed", "transport", null, 10);
        Add("transport.timeout", "transport", null, 10);
        Add("transport.unreachable", "transport", true, 10);
        Add("lifecycle.not_ready", "lifecycle", true, 11);
        Add("lifecycle.stopping", "lifecycle", false, 11);
        Add("lifecycle.shutdown_timeout", "lifecycle", false, 11);
        Add("lifecycle.unsupported_operation", "lifecycle", false, 11);
        Add("permission.denied", "permission", false, 8);
        Add("permission.revoked", "permission", false, 8);
        Add("permission.scope_exceeded", "permission", false, 8);
        Add("permission.approval_denied", "permission", false, 8);
        Add("resource.not_found", "resource", false, 9);
        Add("resource.expired", "resource", false, 9);
        Add("resource.denied", "resource", false, 9);
        Add("resource.unavailable", "resource", true, 9);
        Add("resource.digest_mismatch", "resource", true, 9);

        return map;
    }
}
