namespace KitX.Standard.Types;

/// <summary>KTM 值校验的上下文：命名类型解析、Json 逃逸舱开关、深度上限。</summary>
public sealed class KtmValidationContext
{
    public static KtmValidationContext Default { get; } = new();

    public IKtmTypeRegistry? Registry { get; init; }

    /// <summary>false：任一 <c>json</c> 类型都判 json_not_allowed（契约载荷默认）。</summary>
    public bool AllowJson { get; init; }

    public int MaxDepth { get; init; } = KitxLimits.Depth;
}
