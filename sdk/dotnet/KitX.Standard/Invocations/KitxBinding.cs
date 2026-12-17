namespace KitX.Standard.Invocations;

/// <summary>
/// definitions/kitx-types.json 的 <c>binding</c> 节（errata E7 / spec/06 §4.2）：
/// pre-binding 表示用的两个机器常量。真实 Provider 不得使用 UnboundProviderId（spec/05 §2）。
/// </summary>
public static class KitxBinding
{
    /// <summary>宿主保留身份：绑定尚未解析到任何实现。</summary>
    public const string UnboundProviderId = "kitx.host.unbound";

    /// <summary>NO_CONTRACT：sha256: + 64 个 0，表示契约未解析；只在 pre-binding 失败时合法。</summary>
    public const string NoContractDigest = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
}
