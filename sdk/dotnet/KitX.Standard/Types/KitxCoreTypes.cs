using KitX.Standard.Json;

namespace KitX.Standard.Types;

/// <summary>
/// definitions/kitx-types.json 的 <c>core</c> 表：kitx.core.ResourceRef 与 kitx.core.Lease。
/// 这里按机器可读定义内联；合同 types 表里出现的 kitx.core.* 引用由本注册表兜底解析。
/// 注：definitions 的 ResourceRef 未包含可选 storage 字段（spec/08 允许），见 README 的差异说明。
/// </summary>
public sealed class KitxCoreTypes : IKtmTypeRegistry
{
    public static KitxCoreTypes Instance { get; } = new();

    private const string ResourceRefJson =
        "{\"kind\":\"record\",\"closed\":true,\"fields\":[" +
        "{\"name\":\"owner\",\"required\":true,\"type\":{\"kind\":\"record\",\"closed\":true,\"fields\":[" +
        "{\"name\":\"account\",\"required\":true,\"type\":{\"kind\":\"primitive\",\"name\":\"String\"}}," +
        "{\"name\":\"device\",\"required\":true,\"type\":{\"kind\":\"primitive\",\"name\":\"String\"}}]}}," +
        "{\"name\":\"fileId\",\"required\":true,\"type\":{\"kind\":\"primitive\",\"name\":\"Uuid\"}}," +
        "{\"name\":\"revision\",\"required\":true,\"type\":{\"kind\":\"primitive\",\"name\":\"UInt64\",\"constraints\":{\"minimum\":\"1\"}}}," +
        "{\"name\":\"digest\",\"required\":true,\"type\":{\"kind\":\"primitive\",\"name\":\"String\",\"constraints\":{\"pattern\":\"^sha256:[0-9a-f]{64}$\"}}}," +
        "{\"name\":\"size\",\"required\":true,\"type\":{\"kind\":\"primitive\",\"name\":\"UInt64\"}}," +
        "{\"name\":\"mediaType\",\"required\":true,\"type\":{\"kind\":\"primitive\",\"name\":\"String\",\"constraints\":{\"maxLength\":255}}}," +
        "{\"name\":\"immutable\",\"required\":true,\"type\":{\"kind\":\"primitive\",\"name\":\"Bool\"}}," +
        "{\"name\":\"uploadedAt\",\"required\":true,\"type\":{\"kind\":\"primitive\",\"name\":\"DateTime\"}}," +
        "{\"name\":\"expiresAt\",\"required\":false,\"type\":{\"kind\":\"optional\",\"inner\":{\"kind\":\"primitive\",\"name\":\"DateTime\"}}}]}";

    private const string LeaseJson =
        "{\"kind\":\"record\",\"closed\":true,\"fields\":[" +
        "{\"name\":\"leaseId\",\"required\":true,\"type\":{\"kind\":\"primitive\",\"name\":\"String\"}}," +
        "{\"name\":\"resource\",\"required\":true,\"type\":{\"kind\":\"ref\",\"name\":\"kitx.core.ResourceRef\"}}," +
        "{\"name\":\"expiresAt\",\"required\":true,\"type\":{\"kind\":\"primitive\",\"name\":\"DateTime\"}}," +
        "{\"name\":\"renewable\",\"required\":true,\"type\":{\"kind\":\"primitive\",\"name\":\"Bool\"}}]}";

    private readonly Lazy<KtmType> _resourceRef = new(() => KtmTypeParser.Parse(JsonParser.Parse(ResourceRefJson)));
    private readonly Lazy<KtmType> _lease = new(() => KtmTypeParser.Parse(JsonParser.Parse(LeaseJson)));

    private KitxCoreTypes()
    {
    }

    public bool TryResolve(string name, out KtmType? type)
    {
        switch (name)
        {
            case "kitx.core.ResourceRef":
                type = _resourceRef.Value;
                return true;
            case "kitx.core.Lease":
                type = _lease.Value;
                return true;
            default:
                type = null;
                return false;
        }
    }
}

/// <summary>契约 types 表 + 内建 core 表的组合解析器。</summary>
public sealed class CompositeTypeRegistry : IKtmTypeRegistry
{
    private readonly IReadOnlyDictionary<string, KtmType> _named;

    public CompositeTypeRegistry(IReadOnlyDictionary<string, KtmType> named)
    {
        _named = named ?? throw new ArgumentNullException(nameof(named));
    }

    public bool TryResolve(string name, out KtmType? type)
    {
        if (_named.TryGetValue(name, out type))
        {
            return true;
        }

        return KitxCoreTypes.Instance.TryResolve(name, out type);
    }
}
