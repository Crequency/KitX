using System.Globalization;
using System.Text.RegularExpressions;
using KitX.Standard.Errors;
using KitX.Standard.Json;
using KitX.Standard.Types;

namespace KitX.Standard.Contracts;

/// <summary>spec/04 §5 的 semantics，未写字段取最保守的默认值。</summary>
public sealed class ContractSemantics
{
    public string Effects { get; init; } = "pure";

    public string Idempotency { get; init; } = "none";

    public string Cancellation { get; init; } = "cooperative";

    public string Concurrency { get; init; } = "any";

    public string Approval { get; init; } = "never";

    public string Cost { get; init; } = "free";

    public string Restore { get; init; } = "none";

    public bool Deterministic { get; init; } = true;

    public int DefaultDeadlineMs { get; init; } = 10000;

    public int MaxDeadlineMs { get; init; } = 300000;

    public static ContractSemantics Parse(JsonValue value, string path)
    {
        if (value.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch($"{path} must be an object");
        }

        var effects = EnumValue(value, "effects", path, new[] { "pure", "reads", "writes", "external", "destructive" }, "pure");
        var idempotency = EnumValue(value, "idempotency", path, new[] { "natural", "caller_key", "none" }, "none");
        var cancellation = EnumValue(value, "cancellation", path, new[] { "immediate", "cooperative", "none" }, "cooperative");
        var concurrency = EnumValue(value, "concurrency", path, new[] { "any", "single_per_subject", "single_per_resource" }, "any");
        var approval = EnumValue(value, "approval", path, new[] { "never", "optional", "required" }, "never");
        var cost = EnumValue(value, "cost", path, new[] { "free", "metered" }, "free");
        var restore = EnumValue(value, "restore", path, new[] { "none", "snapshot", "trash", "compensate" }, "none");

        var deterministic = true;
        if (value.GetProperty("deterministic") is { } deterministicValue)
        {
            if (deterministicValue.Kind != JsonKind.Boolean)
            {
                throw KitxException.TypeMismatch($"{path}.deterministic must be a boolean");
            }

            deterministic = deterministicValue.Boolean;
        }

        var defaultDeadline = OptionalPositiveInt(value, "defaultDeadlineMs", path) ?? 10000;
        var maxDeadline = OptionalPositiveInt(value, "maxDeadlineMs", path) ?? 300000;

        return new ContractSemantics
        {
            Effects = effects,
            Idempotency = idempotency,
            Cancellation = cancellation,
            Concurrency = concurrency,
            Approval = approval,
            Cost = cost,
            Restore = restore,
            Deterministic = deterministic,
            DefaultDeadlineMs = defaultDeadline,
            MaxDeadlineMs = maxDeadline,
        };
    }

    private static string EnumValue(JsonValue value, string name, string path, string[] allowed, string fallback)
    {
        if (!value.TryGetProperty(name, out var property))
        {
            return fallback;
        }

        if (property.Kind != JsonKind.String || !allowed.Contains(property.Text, StringComparer.Ordinal))
        {
            throw KitxException.TypeMismatch($"{path}.{name} must be one of: {string.Join("/", allowed)}");
        }

        return property.Text;
    }

    private static int? OptionalPositiveInt(JsonValue value, string name, string path)
    {
        if (!value.TryGetProperty(name, out var property))
        {
            return null;
        }

        if (property.Kind != JsonKind.Number || !int.TryParse(property.Text, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out var parsed) || parsed < 1)
        {
            throw KitxException.TypeMismatch($"{path}.{name} must be a positive integer");
        }

        return parsed;
    }
}

/// <summary>spec/04 的 Capability Contract。契约文档是 open 对象，未知顶层字段被忽略。</summary>
public sealed class CapabilityContract
{
    private static readonly Regex CapabilityPattern = new("^kitx(\\.[a-z]([a-z0-9-]*[a-z0-9])?)+$", RegexOptions.CultureInvariant);
    private static readonly Regex DigestPattern = new("^sha256:[0-9a-f]{64}$", RegexOptions.CultureInvariant);
    private static readonly Regex TypeNamePattern = new("^kitx(\\.[A-Za-z][A-Za-z0-9]*)+$", RegexOptions.CultureInvariant);
    private static readonly Regex ExampleNamePattern = new("^[a-z0-9][a-z0-9-]{0,63}$", RegexOptions.CultureInvariant);
    private static readonly Regex PermissionScopePattern = new("^[a-z][a-z0-9]*(\\.[a-z][a-z0-9]*)+$", RegexOptions.CultureInvariant);
    private static readonly Regex ResourceKindPattern = new("^[a-z][a-z0-9_]*$", RegexOptions.CultureInvariant);

    // Lead 裁决：M1 契约的 errors 只允许声明这两个契约层码（spec/04 §4 收敛口径）。
    private static readonly HashSet<string> DeclarableErrorCodes = new(StringComparer.Ordinal)
    {
        "invalid_argument",
        "execution_failed",
    };

    public required JsonValue Document { get; init; }

    public required string Capability { get; init; }

    public required int Major { get; init; }

    public required int Minor { get; init; }

    public required string Status { get; init; }

    public required string Summary { get; init; }

    public required KtmType Request { get; init; }

    public required KtmType Response { get; init; }

    public required IReadOnlyDictionary<string, KtmType> NamedTypes { get; init; }

    public required ContractSemantics Semantics { get; init; }

    public required IReadOnlyList<string> Errors { get; init; }

    public required string Digest { get; init; }

    public required IKtmTypeRegistry Registry { get; init; }

    public string TypeTableKey => $"{Capability}@{Major}";

    public static CapabilityContract Parse(JsonValue document)
    {
        if (document.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch("capability contract must be a JSON object");
        }

        // spec/03 §7.3 第 1 步：保留类型先于 schema 与摘要。
        KtmTypeInspector.EnsureNoReservedTypes(document);

        // Phase A：标量字段（不含 request/response/types/examples）。
        var schema = RequireString(document, "schema", "contract");
        if (!string.Equals(schema, "kitx.capability-contract/1", StringComparison.Ordinal))
        {
            throw KitxException.Invalid(null, $"unsupported contract schema: {schema}");
        }

        var capability = RequireString(document, "capability", "contract");
        if (!CapabilityPattern.IsMatch(capability))
        {
            throw KitxException.Invalid(null, $"invalid capability id: {capability}");
        }

        var major = RequireInt(document, "major", "contract");
        if (major < 1)
        {
            throw KitxException.OutOfRange("contract major must be >= 1");
        }

        var minor = RequireInt(document, "minor", "contract");
        if (minor < 0)
        {
            throw KitxException.OutOfRange("contract minor must be >= 0");
        }

        var status = RequireString(document, "status", "contract");
        if (status is not ("draft" or "stable" or "deprecated" or "removed"))
        {
            throw KitxException.Invalid(null, $"invalid contract status: {status}");
        }

        var summary = RequireString(document, "summary", "contract");
        if (summary.Length is < 1 or > 200)
        {
            throw KitxException.OutOfRange("contract summary must be 1..200 characters");
        }

        if (document.GetProperty("description") is { } description)
        {
            if (description.Kind != JsonKind.String || description.Text.Length > 8192)
            {
                throw KitxException.TypeMismatch("contract description must be a string of at most 8192 characters");
            }
        }

        // Phase B：先解析 request/response（保留类型在这里必须被拦下，优先于 examples/digest 检查）。
        var requestValue = document.GetProperty("request") ?? throw KitxException.Missing("contract.request is required", "request");
        var responseValue = document.GetProperty("response") ?? throw KitxException.Missing("contract.response is required", "response");
        var request = KtmTypeParser.Parse(requestValue);
        var response = KtmTypeParser.Parse(responseValue);
        EnsureRecordRoot(request, "request");
        EnsureRecordRoot(response, "response");

        // Phase C：types 表。
        var namedTypes = new Dictionary<string, KtmType>(StringComparer.Ordinal);
        if (document.GetProperty("types") is { } typesValue)
        {
            if (typesValue.Kind != JsonKind.Array)
            {
                throw KitxException.TypeMismatch("contract.types must be an array");
            }

            for (var i = 0; i < typesValue.Items.Count; i++)
            {
                var typeEntry = typesValue.Items[i];
                var entryPath = $"types[{i}]";
                if (typeEntry.Kind != JsonKind.Object)
                {
                    throw KitxException.TypeMismatch($"{entryPath} must be an object");
                }

                EnsureOnly(typeEntry, entryPath, "name", "type");
                var name = RequireString(typeEntry, "name", entryPath);
                if (!TypeNamePattern.IsMatch(name))
                {
                    throw KitxException.Invalid(null, $"invalid named type: {name}");
                }

                if (!(name.StartsWith(capability + ".", StringComparison.Ordinal) || name.StartsWith("kitx.core.", StringComparison.Ordinal)))
                {
                    throw KitxException.Invalid(null, $"named type '{name}' must be under '{capability}.' or 'kitx.core.'");
                }

                if (namedTypes.ContainsKey(name))
                {
                    throw KitxException.Invalid(null, $"duplicate named type: {name}");
                }

                var typeValue = typeEntry.GetProperty("type") ?? throw KitxException.Missing($"{entryPath}.type is required", entryPath + ".type");
                namedTypes[name] = KtmTypeParser.Parse(typeValue);
            }
        }

        var registry = new CompositeTypeRegistry(namedTypes);
        var references = new HashSet<string>(StringComparer.Ordinal);
        KtmTypeInspector.CollectReferences(request, references);
        KtmTypeInspector.CollectReferences(response, references);
        foreach (var namedType in namedTypes.Values)
        {
            KtmTypeInspector.CollectReferences(namedType, references);
        }

        foreach (var reference in references)
        {
            if (!registry.TryResolve(reference, out _))
            {
                throw KitxException.Invalid(null, $"dangling type reference: {reference}");
            }
        }

        KtmTypeInspector.EnsureJsonPlacement(request, "request");
        KtmTypeInspector.EnsureJsonPlacement(response, "response");
        foreach (var pair in namedTypes)
        {
            KtmTypeInspector.EnsureJsonPlacement(pair.Value, "types." + pair.Key);
        }

        // Phase D：errors / semantics / examples / digest / 可选声明。
        var errors = ParseErrors(document.GetProperty("errors"));
        var semanticsValue = document.GetProperty("semantics") ?? throw KitxException.Missing("contract.semantics is required", "semantics");
        var semantics = ContractSemantics.Parse(semanticsValue, "semantics");

        var examplesValue = document.GetProperty("examples") ?? throw KitxException.Missing("contract.examples is required", "examples");
        ParseExamples(examplesValue, request, response, errors, registry, capability);

        var digest = RequireString(document, "digest", "contract");
        if (!DigestPattern.IsMatch(digest))
        {
            throw KitxException.TypeMismatch("contract.digest must be sha256:<64 lowercase hex>");
        }

        ParsePermissions(document.GetProperty("permissions"));
        ParseResources(document.GetProperty("resources"));

        return new CapabilityContract
        {
            Document = document,
            Capability = capability,
            Major = major,
            Minor = minor,
            Status = status,
            Summary = summary,
            Request = request,
            Response = response,
            NamedTypes = namedTypes,
            Semantics = semantics,
            Errors = errors,
            Digest = digest,
            Registry = registry,
        };
    }

    private static void EnsureRecordRoot(KtmType type, string name)
    {
        if (type.Kind != KtmKind.Record)
        {
            throw KitxException.Invalid(null, $"contract.{name} root must be a record");
        }
    }

    private static IReadOnlyList<string> ParseErrors(JsonValue? value)
    {
        if (value is null)
        {
            throw KitxException.Missing("contract.errors is required", "errors");
        }

        if (value.Kind != JsonKind.Array)
        {
            throw KitxException.TypeMismatch("contract.errors must be an array");
        }

        var result = new List<string>(value.Items.Count);
        var seen = new HashSet<string>(StringComparer.Ordinal);
        foreach (var item in value.Items)
        {
            if (item.Kind != JsonKind.String)
            {
                throw KitxException.TypeMismatch("contract.errors entries must be strings");
            }

            if (!DeclarableErrorCodes.Contains(item.Text))
            {
                throw KitxException.Invalid(null, $"contract.errors may only declare invalid_argument / execution_failed; got '{item.Text}'");
            }

            if (!seen.Add(item.Text))
            {
                throw KitxException.Invalid(null, $"duplicate contract error code: {item.Text}");
            }

            result.Add(item.Text);
        }

        return result;
    }

    private static void ParseExamples(JsonValue value, KtmType request, KtmType response, IReadOnlyList<string> errors, IKtmTypeRegistry registry, string capability)
    {
        if (value.Kind != JsonKind.Array)
        {
            throw KitxException.TypeMismatch("contract.examples must be an array");
        }

        if (value.Items.Count < 2)
        {
            throw KitxException.Invalid(null, "contract.examples must contain at least 2 entries (1 success + 1 failure)");
        }

        var context = new KtmValidationContext { Registry = registry };
        for (var i = 0; i < value.Items.Count; i++)
        {
            var example = value.Items[i];
            var examplePath = $"examples[{i}]";
            if (example.Kind != JsonKind.Object)
            {
                throw KitxException.TypeMismatch($"{examplePath} must be an object");
            }

            EnsureOnly(example, examplePath, "name", "request", "response", "error", "description");
            var name = RequireString(example, "name", examplePath);
            if (!ExampleNamePattern.IsMatch(name))
            {
                throw KitxException.Invalid(null, $"invalid example name: {name}");
            }

            var requestValue = example.GetProperty("request") ?? throw KitxException.Missing($"{examplePath}.request is required", examplePath + ".request");
            if (requestValue.Kind != JsonKind.Object)
            {
                throw KitxException.TypeMismatch($"{examplePath}.request must be an object");
            }

            var hasResponse = example.GetProperty("response") is not null;
            var hasError = example.GetProperty("error") is not null;
            if (hasResponse == hasError)
            {
                throw KitxException.Invalid(null, $"{examplePath} must have exactly one of response/error");
            }

            if (hasResponse)
            {
                var responseValue = example.GetProperty("response")!;
                if (responseValue.Kind != JsonKind.Object)
                {
                    throw KitxException.TypeMismatch($"{examplePath}.response must be an object");
                }

                KtmValidator.Validate(request, requestValue, context, $"{examplePath}.request");
                KtmValidator.Validate(response, responseValue, context, $"{examplePath}.response");
            }
            else
            {
                var errorValue = example.GetProperty("error")!;
                if (errorValue.Kind != JsonKind.Object)
                {
                    throw KitxException.TypeMismatch($"{examplePath}.error must be an object");
                }

                // example.error 是 open 对象：schema 只约束 code/layer/message 的类型，不禁止 retryable/details 等额外字段
                // （errata 后新增的 kitx.system.info@1 失败样例带有 retryable/details）。
                var code = RequireString(errorValue, "code", examplePath + ".error");
                if (errorValue.GetProperty("layer") is { } errorLayer && errorLayer.Kind != JsonKind.String)
                {
                    throw KitxException.TypeMismatch($"{examplePath}.error.layer must be a string");
                }

                if (errorValue.GetProperty("message") is { } errorMessage && errorMessage.Kind != JsonKind.String)
                {
                    throw KitxException.TypeMismatch($"{examplePath}.error.message must be a string");
                }
                if (!KitxErrorCodes.IsKnown(code) && !errors.Contains(code, StringComparer.Ordinal))
                {
                    throw KitxException.Invalid(null, $"{examplePath}.error.code '{code}' is not a known KitX error code");
                }
            }
        }
    }

    private static void ParsePermissions(JsonValue? value)
    {
        if (value is null)
        {
            return;
        }

        if (value.Kind != JsonKind.Array)
        {
            throw KitxException.TypeMismatch("contract.permissions must be an array");
        }

        for (var i = 0; i < value.Items.Count; i++)
        {
            var permission = value.Items[i];
            var path = $"permissions[{i}]";
            if (permission.Kind != JsonKind.Object)
            {
                throw KitxException.TypeMismatch($"{path} must be an object");
            }

            EnsureOnly(permission, path, "scope", "resource", "reason");
            var scope = RequireString(permission, "scope", path);
            if (!PermissionScopePattern.IsMatch(scope))
            {
                throw KitxException.Invalid(null, $"invalid permission scope: {scope}");
            }

            if (permission.GetProperty("resource") is { } resource && (resource.Kind != JsonKind.String || resource.Text.Length > 512))
            {
                throw KitxException.TypeMismatch($"{path}.resource must be a string of at most 512 characters");
            }

            if (permission.GetProperty("reason") is { } reason && (reason.Kind != JsonKind.String || reason.Text.Length > 200))
            {
                throw KitxException.TypeMismatch($"{path}.reason must be a string of at most 200 characters");
            }
        }
    }

    private static void ParseResources(JsonValue? value)
    {
        if (value is null)
        {
            return;
        }

        if (value.Kind != JsonKind.Array)
        {
            throw KitxException.TypeMismatch("contract.resources must be an array");
        }

        for (var i = 0; i < value.Items.Count; i++)
        {
            var resource = value.Items[i];
            var path = $"resources[{i}]";
            if (resource.Kind != JsonKind.Object)
            {
                throw KitxException.TypeMismatch($"{path} must be an object");
            }

            EnsureOnly(resource, path, "role", "kind", "mediaType", "immutable", "ttlMs");
            var role = RequireString(resource, "role", path);
            if (role is not ("consumes" or "produces"))
            {
                throw KitxException.Invalid(null, $"{path}.role must be consumes/produces");
            }

            var kind = RequireString(resource, "kind", path);
            if (!ResourceKindPattern.IsMatch(kind))
            {
                throw KitxException.Invalid(null, $"invalid resource kind: {kind}");
            }

            var mediaType = RequireString(resource, "mediaType", path);
            if (mediaType.Length > 255)
            {
                throw KitxException.OutOfRange($"{path}.mediaType must be at most 255 characters");
            }

            if (resource.GetProperty("immutable") is { } immutable && immutable.Kind != JsonKind.Boolean)
            {
                throw KitxException.TypeMismatch($"{path}.immutable must be a boolean");
            }

            if (resource.GetProperty("ttlMs") is { } ttl)
            {
                if (ttl.Kind != JsonKind.Number || !int.TryParse(ttl.Text, NumberStyles.None, CultureInfo.InvariantCulture, out var ttlMs) || ttlMs < 0)
                {
                    throw KitxException.TypeMismatch($"{path}.ttlMs must be a non-negative integer");
                }
            }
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

    private static int RequireInt(JsonValue value, string name, string path)
    {
        if (!value.TryGetProperty(name, out var property))
        {
            throw KitxException.Missing($"{path}.{name} is required", $"{path}.{name}");
        }

        if (property.Kind != JsonKind.Number || !int.TryParse(property.Text, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out var parsed))
        {
            throw KitxException.TypeMismatch($"{path}.{name} must be an integer");
        }

        return parsed;
    }
}
