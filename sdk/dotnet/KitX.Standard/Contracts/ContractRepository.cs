using System.Text;
using KitX.Standard.Errors;
using KitX.Standard.Json;

namespace KitX.Standard.Contracts;

public enum ContractLookupStatus
{
    Found,
    MajorNotSupported,
    CapabilityUnknown,
    RepositoryUnavailable,
}

public sealed class ContractLookupResult
{
    public required ContractLookupStatus Status { get; init; }

    public CapabilityContract? Contract { get; init; }

    public string? Message { get; init; }
}

/// <summary>
/// 按 runner-contract 约定从 &lt;standard&gt;/samples/contracts/ 建索引。
/// 优先级：显式目录 &gt; env KITX_STANDARD &gt; env KITX_STANDARD_DIR &gt; 从程序目录/cwd 向上探测 standard/VERSION.json。
/// </summary>
public sealed class ContractRepository
{
    private static readonly string[] EnvironmentNames = { "KITX_STANDARD", "KITX_STANDARD_DIR" };

    private readonly Action<string>? _log;
    private readonly Lazy<IReadOnlyDictionary<string, CapabilityContract>> _contracts;

    public ContractRepository(string? standardDirectory = null, Action<string>? log = null)
    {
        _log = log;
        StandardDirectory = ResolveStandardDirectory(standardDirectory);
        _contracts = new Lazy<IReadOnlyDictionary<string, CapabilityContract>>(LoadContracts);
    }

    public string? StandardDirectory { get; }

    public IReadOnlyDictionary<string, CapabilityContract> Contracts => _contracts.Value;

    public ContractLookupResult Lookup(string capability, int major)
    {
        if (StandardDirectory is null)
        {
            return new ContractLookupResult
            {
                Status = ContractLookupStatus.RepositoryUnavailable,
                Message = "standard directory not found; pass --standard or set KITX_STANDARD",
            };
        }

        var key = $"{capability}@{major}";
        if (_contracts.Value.TryGetValue(key, out var contract))
        {
            return new ContractLookupResult { Status = ContractLookupStatus.Found, Contract = contract };
        }

        if (_contracts.Value.Keys.Any(existing => existing.StartsWith(capability + "@", StringComparison.Ordinal)))
        {
            return new ContractLookupResult
            {
                Status = ContractLookupStatus.MajorNotSupported,
                Message = $"contract '{capability}@{major}' is not available; other major versions exist",
            };
        }

        return new ContractLookupResult
        {
            Status = ContractLookupStatus.CapabilityUnknown,
            Message = $"no contract named '{capability}' is present in the standard",
        };
    }

    public CapabilityContract ResolveOrThrow(string capability, int major)
    {
        var result = Lookup(capability, major);
        return result.Status switch
        {
            ContractLookupStatus.Found => result.Contract!,
            ContractLookupStatus.MajorNotSupported => throw KitxException.VersionNotSupported("major_not_supported", result.Message ?? "contract major is not supported"),
            ContractLookupStatus.CapabilityUnknown => throw KitxException.CapabilityUnavailable(result.Message ?? "capability is not available"),
            ContractLookupStatus.RepositoryUnavailable => throw new KitxException("internal", null, result.Message ?? "standard directory is not available"),
            _ => throw new KitxException("internal", null, "unreachable contract lookup status"),
        };
    }

    public static string? ResolveStandardDirectory(string? explicitDirectory)
    {
        if (!string.IsNullOrWhiteSpace(explicitDirectory))
        {
            return Path.GetFullPath(explicitDirectory);
        }

        foreach (var name in EnvironmentNames)
        {
            var value = Environment.GetEnvironmentVariable(name);
            if (!string.IsNullOrWhiteSpace(value))
            {
                return Path.GetFullPath(value);
            }
        }

        var starts = new[]
        {
            AppContext.BaseDirectory,
            Environment.CurrentDirectory,
            Path.GetDirectoryName(typeof(ContractRepository).Assembly.Location),
        };

        foreach (var start in starts)
        {
            if (string.IsNullOrWhiteSpace(start))
            {
                continue;
            }

            var directory = new DirectoryInfo(start);
            for (var level = 0; level < 10 && directory is not null; level++)
            {
                var nested = Path.Combine(directory.FullName, "standard");
                if (LooksLikeStandard(nested))
                {
                    return nested;
                }

                if (LooksLikeStandard(directory.FullName))
                {
                    return directory.FullName;
                }

                directory = directory.Parent;
            }
        }

        return null;
    }

    private static bool LooksLikeStandard(string directory) =>
        File.Exists(Path.Combine(directory, "VERSION.json")) &&
        Directory.Exists(Path.Combine(directory, "schemas")) &&
        Directory.Exists(Path.Combine(directory, "samples"));

    private IReadOnlyDictionary<string, CapabilityContract> LoadContracts()
    {
        var contracts = new Dictionary<string, CapabilityContract>(StringComparer.Ordinal);
        if (StandardDirectory is null)
        {
            return contracts;
        }

        var directory = Path.Combine(StandardDirectory, "samples", "contracts");
        if (!Directory.Exists(directory))
        {
            _log?.Invoke($"contracts directory not found: {directory}");
            return contracts;
        }

        var encoding = new UTF8Encoding(encoderShouldEmitUTF8Identifier: false, throwOnInvalidBytes: true);
        foreach (var file in Directory.EnumerateFiles(directory, "*.contract.json").OrderBy(path => path, StringComparer.Ordinal))
        {
            try
            {
                var document = JsonParser.Parse(File.ReadAllText(file, encoding));
                var contract = CapabilityContract.Parse(document);
                if (!contracts.TryAdd(contract.TypeTableKey, contract))
                {
                    _log?.Invoke($"duplicate contract for {contract.TypeTableKey}: {Path.GetFileName(file)}");
                }
            }
            catch (KitxException exception)
            {
                _log?.Invoke($"skip contract {Path.GetFileName(file)}: {exception.Code} {exception.Reason} {exception.Message}");
            }
            catch (IOException exception)
            {
                _log?.Invoke($"read contract {Path.GetFileName(file)} failed: {exception.Message}");
            }
            catch (DecoderFallbackException exception)
            {
                _log?.Invoke($"contract {Path.GetFileName(file)} is not valid UTF-8: {exception.Message}");
            }
        }

        return contracts;
    }
}
