using System.Globalization;
using System.Text.RegularExpressions;
using KitX.Standard.Contracts;
using KitX.Standard.Errors;
using KitX.Standard.Json;
using KitX.Standard.Resources;
using KitX.Standard.Security;
using KitX.Standard.Types;

namespace KitX.Standard.Invocations;

/// <summary>spec/06 §3 的请求信封解析结果（已按契约校验 input）。</summary>
public sealed class InvocationRequest
{
    public required JsonValue Frame { get; init; }

    public required string Id { get; init; }

    public required string Capability { get; init; }

    public required int Major { get; init; }

    public required JsonValue Input { get; init; }

    public required CapabilityContract Contract { get; init; }

    public Principal? Principal { get; init; }

    public int? TimeoutMs { get; init; }

    public string? Deadline { get; init; }

    public JsonValue? Budget { get; init; }

    public string? BindingPolicy { get; init; }

    public string? IdempotencyKey { get; init; }

    public string? ExpectedContractDigest { get; init; }

    public string? TraceId { get; init; }

    public string? ParentInvocationId { get; init; }
}

public static class InvocationValidator
{
    private static readonly Regex CapabilityPattern = new("^kitx(\\.[a-z]([a-z0-9-]*[a-z0-9])?)+$", RegexOptions.CultureInvariant);
    private static readonly Regex DigestPattern = new("^sha256:[0-9a-f]{64}$", RegexOptions.CultureInvariant);
    private static readonly Regex InvocationIdPattern = new("^inv-[0-9A-HJKMNP-TV-Z]{26}$", RegexOptions.CultureInvariant);

    private static readonly HashSet<string> Methods = new(StringComparer.Ordinal)
    {
        "invoke", "cancel", "status", "ping", "shutdown", "resolve_approval", "resource.lease", "resource.release",
    };

    /// <summary>校验一个请求帧。返回 null 表示该帧不是 invoke（已按对应 method 校验）。</summary>
    public static InvocationRequest? ValidateFrame(JsonValue frame, ContractRepository repository)
    {
        if (frame.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch("invocation frame must be an object");
        }

        ValidateProtocol(frame);

        var methodValue = frame.GetProperty("method") ?? throw KitxException.Protocol("protocol.error", null, "invocation frame is missing method");
        if (methodValue.Kind != JsonKind.String)
        {
            throw KitxException.TypeMismatch("invocation.method must be a string");
        }

        var method = methodValue.Text;
        if (!Methods.Contains(method))
        {
            throw KitxException.Invalid(null, $"unknown invocation method: {method}");
        }

        if (!string.Equals(method, "invoke", StringComparison.Ordinal))
        {
            ValidateNonInvoke(frame, method);
            return null;
        }

        var id = RequireString(frame, "id", "frame");
        ValidateRequestId(id, "frame.id");

        var paramsValue = frame.GetProperty("params") ?? throw KitxException.Missing("invoke frame requires params", "params");
        if (paramsValue.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch("invoke.params must be an object");
        }

        // M0 别名归一：params.params → params.input；两者同时出现必须拒绝。
        var hasInput = paramsValue.TryGetProperty("input", out var inputValue);
        var hasAlias = paramsValue.TryGetProperty("params", out var aliasValue);
        if (hasInput && hasAlias)
        {
            throw KitxException.Protocol("protocol.error", null, "invoke.params must not carry both 'input' and the legacy 'params' alias");
        }

        if (!hasInput && hasAlias)
        {
            inputValue = aliasValue;
        }

        if (inputValue is null)
        {
            throw KitxException.Missing("invoke.params.input is required", "input");
        }

        if (inputValue.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch("invoke.params.input must be an object");
        }

        var capabilityRaw = RequireString(paramsValue, "capability", "params");
        var (capability, inlineMajor) = SplitCapability(capabilityRaw);
        if (!CapabilityPattern.IsMatch(capability))
        {
            throw KitxException.Invalid(null, $"invalid capability id: {capability}");
        }

        var explicitMajor = OptionalInt(paramsValue, "major", "params", minimum: 1);
        if (inlineMajor is null && explicitMajor is null)
        {
            throw KitxException.Missing("invoke.params.major is required", "major");
        }

        if (inlineMajor is not null && explicitMajor is not null && inlineMajor != explicitMajor)
        {
            // spec/03 §7.1 0.6：别名冲突属于信封层，判 protocol.error。
            throw KitxException.Protocol("protocol.error", null, "invoke.params.capability embeds a major that conflicts with params.major");
        }

        var major = explicitMajor ?? inlineMajor!.Value;

        var timeoutMs = OptionalInt(paramsValue, "timeoutMs", "params", minimum: 1);
        var deadline = OptionalString(paramsValue, "deadline", "params");
        if (timeoutMs is not null && deadline is not null)
        {
            throw KitxException.Invalid(null, "invoke.params must not carry both timeoutMs and deadline");
        }

        if (deadline is not null)
        {
            KitxDateTime.ValidateUtc(deadline, "ns", "params.deadline");
        }

        var principal = paramsValue.GetProperty("principal") is { } principalValue
            ? Principal.Parse(principalValue, "params.principal")
            : null;

        if (paramsValue.GetProperty("budget") is { } budget)
        {
            ValidateBudget(budget);
        }

        string? bindingPolicy = null;
        if (paramsValue.GetProperty("binding") is { } binding)
        {
            bindingPolicy = ValidateBindingRequest(binding);
        }

        var idempotencyKey = OptionalString(paramsValue, "idempotencyKey", "params");
        if (idempotencyKey is not null && idempotencyKey.Length is < 1 or > 128)
        {
            throw KitxException.OutOfRange("invoke.params.idempotencyKey must be 1..128 characters");
        }

        var expectedDigest = OptionalString(paramsValue, "expectedContractDigest", "params");
        if (expectedDigest is not null && !DigestPattern.IsMatch(expectedDigest))
        {
            throw KitxException.TypeMismatch("invoke.params.expectedContractDigest must be sha256:<64 lowercase hex>");
        }

        var traceId = OptionalString(paramsValue, "traceId", "params");
        if (traceId is { Length: > 128 })
        {
            throw KitxException.OutOfRange("invoke.params.traceId must be at most 128 characters");
        }

        string? parentInvocationId = null;
        if (paramsValue.GetProperty("parentInvocationId") is { } parentValue)
        {
            if (parentValue.Kind == JsonKind.Null)
            {
                parentInvocationId = null;
            }
            else if (parentValue.Kind == JsonKind.String)
            {
                parentInvocationId = parentValue.Text;
            }
            else
            {
                throw KitxException.TypeMismatch("invoke.params.parentInvocationId must be a string or null");
            }
        }

        var contract = repository.ResolveOrThrow(capability, major);

        if (expectedDigest is not null && !string.Equals(expectedDigest, contract.Digest, StringComparison.Ordinal))
        {
            throw KitxException.ContractMismatch($"expected contract digest {expectedDigest} does not match {contract.Digest}");
        }

        ValidateIdempotencyPolicy(contract, idempotencyKey);

        var context = new KtmValidationContext { Registry = contract.Registry };
        KtmValidator.Validate(contract.Request, inputValue, context, "params.input");

        return new InvocationRequest
        {
            Frame = frame,
            Id = id,
            Capability = capability,
            Major = major,
            Input = inputValue,
            Contract = contract,
            Principal = principal,
            TimeoutMs = timeoutMs,
            Deadline = deadline,
            Budget = paramsValue.GetProperty("budget"),
            BindingPolicy = bindingPolicy,
            IdempotencyKey = idempotencyKey,
            ExpectedContractDigest = expectedDigest,
            TraceId = traceId,
            ParentInvocationId = parentInvocationId,
        };
    }

    public static void ValidateProtocol(JsonValue frame)
    {
        var protocolValue = frame.GetProperty("protocol") ?? throw KitxException.Missing("frame.protocol is required", "protocol");
        if (protocolValue.Kind != JsonKind.Number ||
            !int.TryParse(protocolValue.Text, NumberStyles.None, CultureInfo.InvariantCulture, out var protocol))
        {
            throw KitxException.TypeMismatch("frame.protocol must be the integer 1");
        }

        if (protocol != 1)
        {
            throw KitxException.Protocol("protocol.version_unsupported", null, $"protocol {protocol} is not supported; this node speaks protocol 1");
        }
    }

    public static (string Capability, int? Major) SplitCapability(string raw)
    {
        var at = raw.LastIndexOf('@');
        if (at <= 0)
        {
            return (raw, null);
        }

        var majorText = raw[(at + 1)..];
        if (!int.TryParse(majorText, NumberStyles.None, CultureInfo.InvariantCulture, out var major) || major < 1)
        {
            throw KitxException.Invalid(null, $"invalid inline major in capability: {raw}");
        }

        return (raw[..at], major);
    }

    private static void ValidateIdempotencyPolicy(CapabilityContract contract, string? idempotencyKey)
    {
        var idempotency = contract.Semantics.Idempotency;
        if (string.Equals(idempotency, "none", StringComparison.Ordinal) && idempotencyKey is not null)
        {
            throw new KitxException("invalid_argument", "idempotency_unsupported", "this contract does not support idempotencyKey");
        }

        var hasExternalEffects = contract.Semantics.Effects is "external" or "destructive";
        if (string.Equals(idempotency, "caller_key", StringComparison.Ordinal) && hasExternalEffects && idempotencyKey is null)
        {
            throw new KitxException("invalid_argument", "idempotency_unsupported", "this contract requires an idempotencyKey");
        }
    }

    private static void ValidateBudget(JsonValue budget)
    {
        if (budget.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch("invoke.params.budget must be an object");
        }

        foreach (var property in budget.Properties)
        {
            if (property.Name is not ("maxCalls" or "maxDepth" or "maxBytes" or "costUnits"))
            {
                throw KitxException.UnknownField($"params.budget.{property.Name}");
            }

            if (property.Value.Kind != JsonKind.Number ||
                !int.TryParse(property.Value.Text, NumberStyles.None, CultureInfo.InvariantCulture, out var parsed))
            {
                throw KitxException.TypeMismatch($"params.budget.{property.Name} must be an integer");
            }

            var minimum = string.Equals(property.Name, "maxDepth", StringComparison.Ordinal) ? 1 : 0;
            if (parsed < minimum)
            {
                throw KitxException.OutOfRange($"params.budget.{property.Name} must be >= {minimum}");
            }
        }
    }

    private static string? ValidateBindingRequest(JsonValue binding)
    {
        if (binding.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch("invoke.params.binding must be an object");
        }

        foreach (var property in binding.Properties)
        {
            if (property.Name is not ("policy" or "providerId" or "providerVersion" or "contractDigest"))
            {
                throw KitxException.UnknownField($"params.binding.{property.Name}");
            }
        }

        string? policy = null;
        if (binding.GetProperty("policy") is { } policyValue)
        {
            if (policyValue.Kind != JsonKind.String || policyValue.Text is not ("pinned" or "compatible" or "dynamic"))
            {
                throw KitxException.Invalid(null, "invoke.params.binding.policy must be pinned/compatible/dynamic");
            }

            policy = policyValue.Text;
        }

        if (binding.GetProperty("providerId") is { } providerId)
        {
            if (providerId.Kind != JsonKind.String || !CapabilityPattern.IsMatch(providerId.Text))
            {
                throw KitxException.Invalid(null, "invoke.params.binding.providerId must be a kitx provider id");
            }
        }

        if (binding.GetProperty("providerVersion") is { } providerVersion && providerVersion.Kind != JsonKind.String)
        {
            throw KitxException.TypeMismatch("invoke.params.binding.providerVersion must be a string");
        }

        if (binding.GetProperty("contractDigest") is { } digest)
        {
            if (digest.Kind != JsonKind.String || !DigestPattern.IsMatch(digest.Text))
            {
                throw KitxException.TypeMismatch("invoke.params.binding.contractDigest must be sha256:<64 lowercase hex>");
            }
        }

        return policy;
    }

    private static void ValidateNonInvoke(JsonValue frame, string method)
    {
        var id = RequireString(frame, "id", "frame");
        ValidateRequestId(id, "frame.id");
        var paramsValue = frame.GetProperty("params");

        switch (method)
        {
            case "ping":
            case "shutdown":
                return;
            case "cancel":
                RequireParamsObject(paramsValue, method);
                var hasRequestId = paramsValue!.TryGetProperty("requestId", out _);
                var hasInvocationId = paramsValue.TryGetProperty("invocationId", out var invocationIdValue);
                if (hasRequestId == hasInvocationId)
                {
                    throw KitxException.Invalid(null, "cancel requires exactly one of requestId/invocationId");
                }

                EnsureOnly(paramsValue, "params", "requestId", "invocationId");
                if (hasInvocationId && (invocationIdValue!.Kind != JsonKind.String || !InvocationIdPattern.IsMatch(invocationIdValue.Text)))
                {
                    throw KitxException.TypeMismatch("params.invocationId must be an inv-<ULID> string");
                }

                return;
            case "status":
                RequireParamsObject(paramsValue, method);
                var hasStatusInvocation = paramsValue!.TryGetProperty("invocationId", out _);
                var hasKey = paramsValue.TryGetProperty("idempotencyKey", out _);
                if (hasStatusInvocation == hasKey)
                {
                    throw KitxException.Invalid(null, "status requires exactly one of invocationId/idempotencyKey");
                }

                EnsureOnly(paramsValue, "params", "invocationId", "idempotencyKey");
                return;
            case "resolve_approval":
                RequireParamsObject(paramsValue, method);
                EnsureOnly(paramsValue!, "params", "requestId", "approved");
                RequireString(paramsValue!, "requestId", "params");
                var approved = paramsValue!.GetProperty("approved") ?? throw KitxException.Missing("params.approved is required", "params.approved");
                if (approved.Kind != JsonKind.Boolean)
                {
                    throw KitxException.TypeMismatch("params.approved must be a boolean");
                }

                return;
            case "resource.lease":
                RequireParamsObject(paramsValue, method);
                EnsureOnly(paramsValue!, "params", "resource", "ttlMs", "holder");
                var resource = paramsValue!.GetProperty("resource") ?? throw KitxException.Missing("params.resource is required", "params.resource");
                ResourceRefValidator.Validate(resource, null, "params.resource");
                var ttl = paramsValue.GetProperty("ttlMs") ?? throw KitxException.Missing("params.ttlMs is required", "params.ttlMs");
                if (ttl.Kind != JsonKind.Number ||
                    !long.TryParse(ttl.Text, NumberStyles.None, CultureInfo.InvariantCulture, out var ttlMs) || ttlMs < 1)
                {
                    throw KitxException.TypeMismatch("params.ttlMs must be a positive integer");
                }

                return;
            case "resource.release":
                RequireParamsObject(paramsValue, method);
                EnsureOnly(paramsValue!, "params", "leaseId");
                RequireString(paramsValue!, "leaseId", "params");
                return;
            default:
                throw KitxException.Invalid(null, $"unsupported invocation method: {method}");
        }
    }

    private static void RequireParamsObject(JsonValue? paramsValue, string method)
    {
        if (paramsValue is null || paramsValue.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{method}.params must be an object");
        }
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

    private static void ValidateRequestId(string id, string path)
    {
        if (id.Length is < 1 or > 128)
        {
            throw KitxException.OutOfRange($"{path} must be 1..128 characters");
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

    private static int? OptionalInt(JsonValue value, string name, string path, int minimum)
    {
        if (!value.TryGetProperty(name, out var property))
        {
            return null;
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
