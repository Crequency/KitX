using System.Globalization;
using System.Text.RegularExpressions;
using KitX.Standard.Contracts;
using KitX.Standard.Errors;
using KitX.Standard.Invocations;
using KitX.Standard.Json;

namespace KitX.Standard.Manifests;

public sealed class ManifestProvides
{
    public required string Capability { get; init; }

    public required int Major { get; init; }

    public int? Minor { get; init; }

    public required string ContractDigest { get; init; }

    public string Key => $"{Capability}@{Major}";
}

/// <summary>spec/05 的 Provider Manifest。manifest 是 open 对象；未知顶层字段被忽略。</summary>
public sealed class ProviderManifest
{
    private static readonly Regex CapabilityPattern = new("^kitx(\\.[a-z]([a-z0-9-]*[a-z0-9])?)+$", RegexOptions.CultureInvariant);
    private static readonly Regex CapabilityVersionPattern = new("^kitx(\\.[a-z]([a-z0-9-]*[a-z0-9])?)+@[1-9][0-9]*$", RegexOptions.CultureInvariant);
    private static readonly Regex SemVerPattern = new(
        "^(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)(-[0-9A-Za-z.-]+)?(\\+[0-9A-Za-z.-]+)?$",
        RegexOptions.CultureInvariant);
    private static readonly Regex DigestPattern = new("^sha256:[0-9a-f]{64}$", RegexOptions.CultureInvariant);
    private static readonly Regex AdapterVersionPattern = new("^[1-9][0-9]*$", RegexOptions.CultureInvariant);

    private static readonly string[] OsNames = { "windows", "linux", "macos", "android", "ios" };
    private static readonly string[] ArchNames = { "x86_64", "aarch64", "x86", "armv7" };
    private static readonly string[] RuntimeKinds = { "rust-native", "dotnet", "python", "wasm" };
    private static readonly string[] TrustLevels = { "restricted", "isolated", "trusted" };

    public required JsonValue Document { get; init; }

    public required string ProviderId { get; init; }

    public required string ProviderVersion { get; init; }

    public required string RuntimeKind { get; init; }

    public required string AdapterVersion { get; init; }

    public required string TrustLevel { get; init; }

    public required IReadOnlyList<ManifestProvides> Provides { get; init; }

    public static ProviderManifest Parse(JsonValue document, ContractRepository? contracts = null, Action<string>? log = null)
    {
        if (document.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch("provider manifest must be a JSON object");
        }

        var schema = RequireString(document, "schema", "manifest");
        if (!string.Equals(schema, "kitx.provider-manifest/1", StringComparison.Ordinal))
        {
            throw KitxException.Invalid(null, $"unsupported manifest schema: {schema}");
        }

        var provider = RequireObject(document, "provider", "manifest");
        EnsureOnly(provider, "manifest.provider", "id", "version", "publisher", "distribution");
        var providerId = RequireString(provider, "id", "manifest.provider");
        if (!CapabilityPattern.IsMatch(providerId))
        {
            throw KitxException.Invalid(null, $"invalid provider id: {providerId}");
        }

        // spec/05 §2（errata E7）：kitx.host.unbound 是宿主保留身份，真实 Provider 的 manifest 不得使用。
        if (string.Equals(providerId, KitxBinding.UnboundProviderId, StringComparison.Ordinal))
        {
            throw KitxException.Invalid(null, "provider.id must not use the host-reserved identity kitx.host.unbound");
        }

        var providerVersion = RequireString(provider, "version", "manifest.provider");
        if (!SemVerPattern.IsMatch(providerVersion))
        {
            throw KitxException.Invalid(null, $"provider.version must be SemVer 2.0.0: {providerVersion}");
        }

        var publisher = RequireObject(provider, "publisher", "manifest.provider");
        EnsureOnly(publisher, "manifest.provider.publisher", "kind", "id");
        var publisherKind = RequireString(publisher, "kind", "manifest.provider.publisher");
        if (publisherKind is not ("repository" or "account" or "organization" or "builtin"))
        {
            throw KitxException.Invalid(null, $"invalid publisher.kind: {publisherKind}");
        }

        var publisherId = RequireString(publisher, "id", "manifest.provider.publisher");
        if (publisherId.Length is < 1 or > 128)
        {
            throw KitxException.OutOfRange("publisher.id must be 1..128 characters");
        }

        var distribution = RequireObject(provider, "distribution", "manifest.provider");
        EnsureOnly(distribution, "manifest.provider.distribution", "kind", "path", "packageDigest");
        var distributionKind = RequireString(distribution, "kind", "manifest.provider.distribution");
        if (distributionKind is not ("in_repo" or "kxp" or "builtin"))
        {
            throw KitxException.Invalid(null, $"invalid distribution.kind: {distributionKind}");
        }

        if (distribution.GetProperty("path") is { } distributionPath)
        {
            if (distributionPath.Kind != JsonKind.String || distributionPath.Text.Length > 512)
            {
                throw KitxException.TypeMismatch("distribution.path must be a string of at most 512 characters");
            }
        }

        var packageDigest = distribution.GetProperty("packageDigest");
        if (packageDigest is not null && (packageDigest.Kind != JsonKind.String || !DigestPattern.IsMatch(packageDigest.Text)))
        {
            throw KitxException.TypeMismatch("distribution.packageDigest must be sha256:<64 lowercase hex>");
        }

        if (string.Equals(distributionKind, "kxp", StringComparison.Ordinal) && packageDigest is null)
        {
            throw KitxException.Missing("manifest.provider.distribution.packageDigest is required when kind=kxp", "packageDigest");
        }

        var providesValue = document.GetProperty("provides") ?? throw KitxException.Missing("manifest.provides is required", "provides");
        if (providesValue.Kind != JsonKind.Array || providesValue.Items.Count < 1)
        {
            throw KitxException.TypeMismatch("manifest.provides must be a non-empty array");
        }

        var provides = new List<ManifestProvides>(providesValue.Items.Count);
        var provideKeys = new HashSet<string>(StringComparer.Ordinal);
        for (var i = 0; i < providesValue.Items.Count; i++)
        {
            var provide = providesValue.Items[i];
            var path = $"manifest.provides[{i}]";
            if (provide.Kind != JsonKind.Object)
            {
                throw KitxException.TypeMismatch($"{path} must be an object");
            }

            EnsureOnly(provide, path, "capability", "major", "minor", "contractDigest");
            var capability = RequireString(provide, "capability", path);
            if (!CapabilityPattern.IsMatch(capability))
            {
                throw KitxException.Invalid(null, $"invalid provided capability: {capability}");
            }

            var major = RequireInt(provide, "major", path, minimum: 1);
            var minor = provide.GetProperty("minor") is { } minorValue
                ? RequireIntValue(minorValue, path + ".minor", minimum: 0)
                : (int?)null;
            var contractDigest = RequireString(provide, "contractDigest", path);
            if (!DigestPattern.IsMatch(contractDigest))
            {
                throw KitxException.TypeMismatch($"{path}.contractDigest must be sha256:<64 lowercase hex>");
            }

            var providedEntry = new ManifestProvides
            {
                Capability = capability,
                Major = major,
                Minor = minor,
                ContractDigest = contractDigest,
            };

            if (!provideKeys.Add(providedEntry.Key))
            {
                throw KitxException.Invalid(null, $"duplicate provided capability: {providedEntry.Key}");
            }

            provides.Add(providedEntry);
        }

        var requires = RequireObject(document, "requires", "manifest");
        EnsureOnly(requires, "manifest.requires", "capabilities", "permissions");
        if (requires.GetProperty("capabilities") is { } requiredCapabilities)
        {
            if (requiredCapabilities.Kind != JsonKind.Array)
            {
                throw KitxException.TypeMismatch("manifest.requires.capabilities must be an array");
            }

            foreach (var required in requiredCapabilities.Items)
            {
                if (required.Kind != JsonKind.String || !CapabilityVersionPattern.IsMatch(required.Text))
                {
                    throw KitxException.Invalid(null, "manifest.requires.capabilities entries must be <capability>@<major>");
                }
            }
        }

        if (requires.GetProperty("permissions") is { } requiredPermissions)
        {
            if (requiredPermissions.Kind != JsonKind.Array)
            {
                throw KitxException.TypeMismatch("manifest.requires.permissions must be an array");
            }

            for (var i = 0; i < requiredPermissions.Items.Count; i++)
            {
                var permission = requiredPermissions.Items[i];
                var path = $"manifest.requires.permissions[{i}]";
                if (permission.Kind != JsonKind.Object)
                {
                    throw KitxException.TypeMismatch($"{path} must be an object");
                }

                EnsureOnly(permission, path, "scope", "resource");
                RequireString(permission, "scope", path);
                if (permission.GetProperty("resource") is { } resource &&
                    (resource.Kind != JsonKind.String || resource.Text.Length > 512))
                {
                    throw KitxException.TypeMismatch($"{path}.resource must be a string of at most 512 characters");
                }
            }
        }

        var runtime = RequireObject(document, "runtime", "manifest");
        EnsureOnly(runtime, "manifest.runtime", "kind", "entry", "adapterVersion");
        var runtimeKind = RequireString(runtime, "kind", "manifest.runtime");
        if (!RuntimeKinds.Contains(runtimeKind, StringComparer.Ordinal))
        {
            throw KitxException.Invalid(null, $"unknown runtime.kind: {runtimeKind}");
        }

        if (runtime.GetProperty("entry") is { } runtimeEntry && (runtimeEntry.Kind != JsonKind.String || runtimeEntry.Text.Length > 512))
        {
            throw KitxException.TypeMismatch("manifest.runtime.entry must be a string of at most 512 characters");
        }

        var adapterVersion = RequireString(runtime, "adapterVersion", "manifest.runtime");
        if (!AdapterVersionPattern.IsMatch(adapterVersion))
        {
            throw KitxException.Invalid(null, $"manifest.runtime.adapterVersion must be a positive integer string: {adapterVersion}");
        }

        var platform = RequireObject(document, "platform", "manifest");
        EnsureOnly(platform, "manifest.platform", "os", "arch");
        ValidateEnumArray(platform, "os", OsNames, "manifest.platform");
        ValidateEnumArray(platform, "arch", ArchNames, "manifest.platform");

        var trust = RequireObject(document, "trust", "manifest");
        EnsureOnly(trust, "manifest.trust", "level", "justification");
        var trustLevel = RequireString(trust, "level", "manifest.trust");
        if (!TrustLevels.Contains(trustLevel, StringComparer.Ordinal))
        {
            throw KitxException.Invalid(null, $"invalid trust.level: {trustLevel}");
        }

        var justification = trust.GetProperty("justification");
        if (justification is not null && (justification.Kind != JsonKind.String || justification.Text.Length > 1024))
        {
            throw KitxException.TypeMismatch("manifest.trust.justification must be a string of at most 1024 characters");
        }

        if (string.Equals(trustLevel, "trusted", StringComparison.Ordinal) && justification is null)
        {
            throw KitxException.Missing("manifest.trust.justification is required for trust.level=trusted", "justification");
        }

        var limits = RequireObject(document, "limits", "manifest");
        EnsureOnly(limits, "manifest.limits", "maxConcurrency", "memoryMiB", "cpuMs", "gpuMemoryMiB");
        foreach (var name in new[] { "maxConcurrency", "memoryMiB", "cpuMs", "gpuMemoryMiB" })
        {
            if (limits.GetProperty(name) is { } limit)
            {
                RequirePositiveIntValue(limit, $"manifest.limits.{name}");
            }
        }

        if (document.GetProperty("lifecycle") is { } lifecycle)
        {
            ValidateLifecycle(lifecycle);
        }

        var flags = RequireObject(document, "flags", "manifest");
        EnsureOnly(flags, "manifest.flags", "testOnly", "deprecated", "experimental", "replacedBy");
        foreach (var name in new[] { "testOnly", "deprecated", "experimental" })
        {
            if (flags.GetProperty(name) is { } flag && flag.Kind != JsonKind.Boolean)
            {
                throw KitxException.TypeMismatch($"manifest.flags.{name} must be a boolean");
            }
        }

        if (flags.GetProperty("replacedBy") is { } replacedBy &&
            (replacedBy.Kind != JsonKind.String || replacedBy.Text.Length > 256))
        {
            throw KitxException.TypeMismatch("manifest.flags.replacedBy must be a string of at most 256 characters");
        }

        if (contracts is not null && contracts.StandardDirectory is not null)
        {
            foreach (var provide in provides)
            {
                var lookup = contracts.Lookup(provide.Capability, provide.Major);
                if (lookup.Status == ContractLookupStatus.Found && lookup.Contract is not null)
                {
                    if (!string.Equals(lookup.Contract.Digest, provide.ContractDigest, StringComparison.Ordinal))
                    {
                        throw KitxException.Invalid(null, $"contractDigest mismatch for {provide.Key}: manifest {provide.ContractDigest} != contract {lookup.Contract.Digest}");
                    }
                }
                else if (lookup.Status == ContractLookupStatus.RepositoryUnavailable)
                {
                    log?.Invoke($"contract digest comparison skipped for {provide.Key}: standard directory unavailable");
                }
                else
                {
                    throw KitxException.Invalid(null, $"no contract is available for declared capability {provide.Key}");
                }
            }
        }

        return new ProviderManifest
        {
            Document = document,
            ProviderId = providerId,
            ProviderVersion = providerVersion,
            RuntimeKind = runtimeKind,
            AdapterVersion = adapterVersion,
            TrustLevel = trustLevel,
            Provides = provides,
        };
    }

    private static void ValidateEnumArray(JsonValue platform, string name, string[] allowed, string path)
    {
        var value = platform.GetProperty(name) ?? throw KitxException.Missing($"{path}.{name} is required", $"{path}.{name}");
        if (value.Kind != JsonKind.Array || value.Items.Count < 1)
        {
            throw KitxException.TypeMismatch($"{path}.{name} must be a non-empty array");
        }

        var seen = new HashSet<string>(StringComparer.Ordinal);
        foreach (var item in value.Items)
        {
            if (item.Kind != JsonKind.String || !allowed.Contains(item.Text, StringComparer.Ordinal))
            {
                throw KitxException.Invalid(null, $"{path}.{name} contains an unknown value");
            }

            if (!seen.Add(item.Text))
            {
                throw KitxException.Invalid(null, $"{path}.{name} must not contain duplicates");
            }
        }
    }

    private static void ValidateLifecycle(JsonValue lifecycle)
    {
        if (lifecycle.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch("manifest.lifecycle must be an object");
        }

        EnsureOnly(lifecycle, "manifest.lifecycle", "startMode", "readyTimeoutMs", "stopTimeoutMs", "healthCheck");
        if (lifecycle.GetProperty("startMode") is { } startMode)
        {
            if (startMode.Kind != JsonKind.String || startMode.Text is not ("in_process" or "child_process"))
            {
                throw KitxException.Invalid(null, "manifest.lifecycle.startMode must be in_process/child_process");
            }
        }

        foreach (var name in new[] { "readyTimeoutMs", "stopTimeoutMs" })
        {
            if (lifecycle.GetProperty(name) is { } timeout)
            {
                var minimum = string.Equals(name, "stopTimeoutMs", StringComparison.Ordinal) ? 0 : 1;
                RequireIntValue(timeout, $"manifest.lifecycle.{name}", minimum);
            }
        }

        if (lifecycle.GetProperty("healthCheck") is { } healthCheck)
        {
            if (healthCheck.Kind != JsonKind.Object)
            {
                throw KitxException.TypeMismatch("manifest.lifecycle.healthCheck must be an object");
            }

            EnsureOnly(healthCheck, "manifest.lifecycle.healthCheck", "capability", "intervalMs");
            if (healthCheck.GetProperty("capability") is { } capability && capability.Kind != JsonKind.String)
            {
                throw KitxException.TypeMismatch("manifest.lifecycle.healthCheck.capability must be a string");
            }

            if (healthCheck.GetProperty("intervalMs") is { } interval)
            {
                RequireIntValue(interval, "manifest.lifecycle.healthCheck.intervalMs", 100);
            }
        }
    }

    private static int RequireInt(JsonValue value, string name, string path, int minimum)
    {
        var property = value.GetProperty(name) ?? throw KitxException.Missing($"{path}.{name} is required", $"{path}.{name}");
        return RequireIntValue(property, $"{path}.{name}", minimum);
    }

    private static int RequireIntValue(JsonValue property, string path, int minimum)
    {
        if (property.Kind != JsonKind.Number ||
            !int.TryParse(property.Text, NumberStyles.None, CultureInfo.InvariantCulture, out var parsed) ||
            parsed < minimum)
        {
            throw KitxException.TypeMismatch($"{path} must be an integer >= {minimum}");
        }

        return parsed;
    }

    private static void RequirePositiveIntValue(JsonValue property, string path)
    {
        RequireIntValue(property, path, 1);
    }

    private static void EnsureOnly(JsonValue obj, string path, params string[] allowed)
    {
        foreach (var property in obj.Properties)
        {
            if (!allowed.Contains(property.Name, StringComparer.Ordinal))
            {
                throw KitxException.UnknownField($"{path}.{property.Name}");
            }
        }
    }

    private static JsonValue RequireObject(JsonValue value, string name, string path)
    {
        var property = value.GetProperty(name) ?? throw KitxException.Missing($"{path}.{name} is required", $"{path}.{name}");
        return property.Kind == JsonKind.Object
            ? property
            : throw KitxException.TypeMismatch($"{path}.{name} must be an object");
    }

    private static string RequireString(JsonValue value, string name, string path)
    {
        var property = value.GetProperty(name) ?? throw KitxException.Missing($"{path}.{name} is required", $"{path}.{name}");
        return property.Kind == JsonKind.String
            ? property.Text
            : throw KitxException.TypeMismatch($"{path}.{name} must be a string");
    }
}
