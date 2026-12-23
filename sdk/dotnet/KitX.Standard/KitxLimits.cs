namespace KitX.Standard;

/// <summary>
/// spec/03 §7 与 spec/02 §9 的硬上限。适配器与校验器共用同一组常量，避免各模块各写一份。
/// </summary>
public static class KitxLimits
{
    /// <summary>单帧字节上限（4 MiB）。</summary>
    public const int FrameBytes = 4 * 1024 * 1024;

    /// <summary>嵌套深度上限（对象/数组计一层）。</summary>
    public const int Depth = 32;

    /// <summary>单个 record 的字段数上限。</summary>
    public const int RecordFields = 256;

    /// <summary>单个 list 的元素数缺省上限。</summary>
    public const int ListItems = 4096;

    /// <summary>单个 map 的条目数缺省上限。</summary>
    public const int MapEntries = 1024;

    /// <summary>单个字符串标量的长度上限。规范按 Unicode 标量值计；本实现用它约束 UTF-16 码元数作为上界。</summary>
    public const int StringChars = 1024 * 1024;

    /// <summary>单个 Bytes 字段解码后的字节上限。</summary>
    public const int BytesDecoded = 2 * 1024 * 1024;

    /// <summary>ext 扩展区的总字节上限（spec/03 §5.1）。</summary>
    public const int ExtBytes = 64 * 1024;
}
