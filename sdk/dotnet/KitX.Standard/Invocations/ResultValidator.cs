using System.Globalization;
using System.Text.RegularExpressions;
using KitX.Standard.Contracts;
using KitX.Standard.Errors;
using KitX.Standard.Json;
using KitX.Standard.Types;

namespace KitX.Standard.Invocations;

public sealed class InvocationResultFrame
{
    public required JsonValue Frame { get; init; }

    public required string Id { get; init; }

    public required string InvocationId { get; init; }

    public required string Status { get; init; }

    public JsonValue? Output { get; init; }

    public KitxErrorObject? Error { get; init; }

    /// <summary>解析契约使用的有效 capability/major：顶层优先，缺失回落 binding.*。</summary>
    public required string Capability { get; init; }

    public required int Major { get; init; }

    public required string BindingCapability { get; init; }

    public required int BindingMajor { get; init; }

    public required string BindingContractDigest { get; init; }

    public required bool Replayed { get; init; }

    public CapabilityContract? Contract { get; init; }

    public string? TraceId { get; init; }
}

/// <summary>spec/06 §4 的结果信封 + spec/07 §7 的 status/error 一致性。</summary>
public static class ResultValidator
{
    private static readonly Regex InvocationIdPattern = new("^inv-[0-9A-HJKMNP-TV-Z]{26}$", RegexOptions.CultureInvariant);
    private static readonly Regex DigestPattern = new("^sha256:[0-9a-f]{64}$", RegexOptions.CultureInvariant);
    private static readonly Regex CapabilityPattern = new("^kitx(\\.[a-z]([a-z0-9-]*[a-z0-9])?)+$", RegexOptions.CultureInvariant);

    private static readonly HashSet<string> Statuses = new(StringComparer.Ordinal)
    {
        "succeeded", "failed", "cancelled", "timed_out", "unknown",
    };

    private static readonly HashSet<string> ResultLayers = new(StringComparer.Ordinal)
    {
        "contract", "permission", "resource", "lifecycle",
    };

    public static InvocationResultFrame Validate(JsonValue frame, ContractRepository repository)
    {
        if (frame.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch("result frame must be an object");
        }

        InvocationValidator.ValidateProtocol(frame);

        var id = RequireString(frame, "id", "frame");
        if (id.Length is < 1 or > 128)
        {
            throw KitxException.OutOfRange("result.id must be 1..128 characters");
        }

        var invocationId = RequireString(frame, "invocationId", "frame");
        if (!InvocationIdPattern.IsMatch(invocationId))
        {
            throw KitxException.TypeMismatch("result.invocationId must be inv-<26 Crockford Base32 characters>");
        }

        var status = RequireString(frame, "status", "frame");
        if (!Statuses.Contains(status))
        {
            throw KitxException.Invalid(null, $"result.status is not one of the five terminal states: {status}");
        }

        var binding = frame.GetProperty("binding") ?? throw KitxException.Missing("result.binding is required", "binding");
        if (binding.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch("result.binding must be an object");
        }

        var bindingCapability = RequireString(binding, "capability", "binding");
        if (!CapabilityPattern.IsMatch(bindingCapability))
        {
            throw KitxException.Invalid(null, $"result.binding.capability is not a valid capability id: {bindingCapability}");
        }

        var bindingMajor = RequireInt(binding, "major", "binding", minimum: 1);
        var bindingDigest = RequireString(binding, "contractDigest", "binding");
        if (!DigestPattern.IsMatch(bindingDigest))
        {
            throw KitxException.TypeMismatch("result.binding.contractDigest must be sha256:<64 lowercase hex>");
        }

        var providerId = RequireString(binding, "providerId", "binding");
        if (providerId.Length == 0)
        {
            throw KitxException.OutOfRange("result.binding.providerId must not be empty");
        }

        var providerVersion = RequireString(binding, "providerVersion", "binding");
        if (providerVersion.Length == 0)
        {
            throw KitxException.OutOfRange("result.binding.providerVersion must not be empty");
        }

        if (binding.GetProperty("node") is { } node && (node.Kind != JsonKind.String || node.Text.Length > 128))
        {
            throw KitxException.TypeMismatch("result.binding.node must be a string of at most 128 characters");
        }

        string? topCapability = null;
        if (frame.GetProperty("capability") is { } topCapabilityValue)
        {
            if (topCapabilityValue.Kind != JsonKind.String || !CapabilityPattern.IsMatch(topCapabilityValue.Text))
            {
                throw KitxException.Invalid(null, "result.capability must be a valid capability id");
            }

            topCapability = topCapabilityValue.Text;
        }

        int? topMajor = null;
        if (frame.GetProperty("major") is { } topMajorValue)
        {
            if (topMajorValue.Kind != JsonKind.Number ||
                !int.TryParse(topMajorValue.Text, NumberStyles.None, CultureInfo.InvariantCulture, out var parsedTopMajor) ||
                parsedTopMajor < 1)
            {
                throw KitxException.TypeMismatch("result.major must be a positive integer");
            }

            topMajor = parsedTopMajor;
        }

        if (topMajor is not null && topCapability is null && topMajor != bindingMajor)
        {
            // 只给 major 时仍回落到 binding.capability；major 与 binding 冲突是调用方写错。
            throw KitxException.Invalid(null, "result.major conflicts with result.binding.major while result.capability is absent");
        }

        var effectiveCapability = topCapability ?? bindingCapability;
        var effectiveMajor = topMajor ?? bindingMajor;

        var replayedValue = frame.GetProperty("replayed") ?? throw KitxException.Missing("result.replayed is required", "replayed");
        if (replayedValue.Kind != JsonKind.Boolean)
        {
            throw KitxException.TypeMismatch("result.replayed must be a boolean");
        }

        var output = frame.GetProperty("output");
        var errorValue = frame.GetProperty("error");

        if (string.Equals(status, "succeeded", StringComparison.Ordinal))
        {
            if (output is null)
            {
                throw KitxException.Missing("result.output is required when status=succeeded", "output");
            }

            if (output.Kind != JsonKind.Object)
            {
                throw KitxException.TypeMismatch("result.output must be an object");
            }

            if (errorValue is not null)
            {
                throw KitxException.Invalid(null, "status=succeeded must not carry error");
            }
        }
        else
        {
            if (errorValue is null)
            {
                throw KitxException.Missing($"result.error is required when status={status}", "error");
            }

            if (output is not null)
            {
                throw KitxException.Invalid(null, $"status={status} must not carry output");
            }
        }

        KitxErrorObject? error = null;
        if (errorValue is not null)
        {
            error = KitxErrorObject.Validate(errorValue, "error");
            ValidateStatusError(status, error);
        }

        CapabilityContract? contract = null;
        var lookup = repository.Lookup(effectiveCapability, effectiveMajor);
        switch (lookup.Status)
        {
            case ContractLookupStatus.Found:
                contract = lookup.Contract;
                break;
            case ContractLookupStatus.MajorNotSupported:
                throw KitxException.VersionNotSupported("major_not_supported", lookup.Message ?? "contract major is not supported");
            case ContractLookupStatus.CapabilityUnknown:
                throw KitxException.CapabilityUnavailable(lookup.Message ?? "capability is not available");
            case ContractLookupStatus.RepositoryUnavailable:
                throw new KitxException("internal", null, lookup.Message ?? "standard directory is not available");
            default:
                throw new KitxException("internal", null, "unreachable contract lookup status");
        }

        if (contract is not null)
        {
            if (!string.Equals(bindingDigest, contract.Digest, StringComparison.Ordinal))
            {
                throw KitxException.ContractMismatch($"binding.contractDigest {bindingDigest} does not match {contract.Digest}");
            }

            if (string.Equals(status, "succeeded", StringComparison.Ordinal))
            {
                var context = new KtmValidationContext { Registry = contract.Registry };
                KtmValidator.Validate(contract.Response, output!, context, "output");
            }
        }

        if (frame.GetProperty("timing") is { } timing)
        {
            ValidateTiming(timing);
        }

        var traceId = OptionalString(frame, "traceId", "frame");
        if (traceId is { Length: > 128 })
        {
            throw KitxException.OutOfRange("result.traceId must be at most 128 characters");
        }

        return new InvocationResultFrame
        {
            Frame = frame,
            Id = id,
            InvocationId = invocationId,
            Status = status,
            Output = output,
            Error = error,
            Capability = effectiveCapability,
            Major = effectiveMajor,
            BindingCapability = bindingCapability,
            BindingMajor = bindingMajor,
            BindingContractDigest = bindingDigest,
            Replayed = replayedValue.Boolean,
            Contract = contract,
            TraceId = traceId,
        };
    }

    private static void ValidateStatusError(string status, KitxErrorObject error)
    {
        switch (status)
        {
            case "unknown":
                RequireCode(error, "outcome_unknown");
                return;
            case "cancelled":
                RequireCode(error, "cancelled");
                return;
            case "timed_out":
                RequireCode(error, "timed_out");
                return;
            case "failed":
                if (error.Code is "cancelled" or "timed_out" or "outcome_unknown")
                {
                    throw KitxException.Invalid(null, $"status=failed must not carry '{error.Code}'");
                }

                if (!ResultLayers.Contains(error.Layer))
                {
                    throw KitxException.Invalid(null, $"status=failed must not carry a '{error.Layer}' layer error");
                }

                return;
        }
    }

    private static void RequireCode(KitxErrorObject error, string expected)
    {
        if (!string.Equals(error.Code, expected, StringComparison.Ordinal))
        {
            throw KitxException.Invalid(null, $"status/error mismatch: expected error.code '{expected}', got '{error.Code}'");
        }
    }

    private static void ValidateTiming(JsonValue timing)
    {
        if (timing.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch("result.timing must be an object");
        }

        foreach (var property in timing.Properties)
        {
            if (property.Name is not ("startedAt" or "endedAt" or "durationMs"))
            {
                throw KitxException.UnknownField($"result.timing.{property.Name}");
            }
        }

        foreach (var name in new[] { "startedAt", "endedAt" })
        {
            if (timing.GetProperty(name) is { } value)
            {
                if (value.Kind != JsonKind.String)
                {
                    throw KitxException.TypeMismatch($"result.timing.{name} must be a UTC timestamp string");
                }

                KitxDateTime.ValidateUtc(value.Text, "ns", $"result.timing.{name}");
            }
        }

        if (timing.GetProperty("durationMs") is { } duration)
        {
            if (duration.Kind != JsonKind.Number ||
                !long.TryParse(duration.Text, NumberStyles.None, CultureInfo.InvariantCulture, out var durationMs) ||
                durationMs < 0)
            {
                throw KitxException.TypeMismatch("result.timing.durationMs must be a non-negative integer");
            }
        }
    }

    private static string RequireString(JsonValue value, string name, string path)
    {
        if (!value.TryGetProperty(name, out var property))
        {
            throw KitxException.Missing($"{path}.{name} is required", $"{path}.{name}");
        }

        return property.Kind == JsonKind.String
            ? property.Text
            : throw KitxException.TypeMismatch($"{path}.{name} must be a string");
    }

    private static string? OptionalString(JsonValue value, string name, string path)
    {
        if (!value.TryGetProperty(name, out var property))
        {
            return null;
        }

        return property.Kind == JsonKind.String
            ? property.Text
            : throw KitxException.TypeMismatch($"{path}.{name} must be a string");
    }

    private static int RequireInt(JsonValue value, string name, string path, int minimum)
    {
        if (!value.TryGetProperty(name, out var property))
        {
            throw KitxException.Missing($"{path}.{name} is required", $"{path}.{name}");
        }

        if (property.Kind != JsonKind.Number ||
            !int.TryParse(property.Text, NumberStyles.None, CultureInfo.InvariantCulture, out var parsed) ||
            parsed < minimum)
        {
            throw KitxException.TypeMismatch($"{path}.{name} must be an integer >= {minimum}");
        }

        return parsed;
    }
}
