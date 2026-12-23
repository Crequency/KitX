using System.Globalization;
using KitX.Standard.Contracts;
using KitX.Standard.Errors;
using KitX.Standard.Invocations;
using KitX.Standard.Json;
using KitX.Standard.Manifests;
using KitX.Standard.Resources;
using KitX.Standard.Security;
using KitX.Standard.Types;

namespace KitX.Standard.Conformance;

/// <summary>
/// spec/12 的九个 subject 路由。所有判定只依赖输入与标准目录（不读 expect）。
/// 返回的 Verdict 直接对应 runner-contract.md §3 的 stdout 行。
/// </summary>
public sealed class StandardAdapter
{
    private readonly ContractRepository _contracts;
    private readonly Action<string>? _log;

    public StandardAdapter(ContractRepository contracts, Action<string>? log = null)
    {
        _contracts = contracts ?? throw new ArgumentNullException(nameof(contracts));
        _log = log;
    }

    public Verdict Handle(string caseId, string subject, JsonValue? type, CaseInput input)
    {
        try
        {
            return Route(caseId, subject, type, input);
        }
        catch (KitxException exception)
        {
            return Verdict.Reject(caseId, exception.Code, exception.Reason);
        }
        catch (Exception exception)
        {
            _log?.Invoke($"case {caseId}: internal error: {exception}");
            return Verdict.Reject(caseId, "internal");
        }
    }

    private Verdict Route(string caseId, string subject, JsonValue? type, CaseInput input)
    {
        switch (subject)
        {
            case "encoding":
                return HandleEncoding(caseId, type, input, withDigest: false);
            case "digest":
                return HandleEncoding(caseId, type, input, withDigest: true);
            case "contract":
                CapabilityContract.Parse(LoadDocument(input));
                return Verdict.Accept(caseId);
            case "manifest":
                ProviderManifest.Parse(LoadDocument(input), _contracts, _log);
                return Verdict.Accept(caseId);
            case "invocation":
                InvocationValidator.ValidateFrame(LoadDocument(input), _contracts);
                return Verdict.Accept(caseId);
            case "result":
                ResultValidator.Validate(LoadDocument(input), _contracts);
                return Verdict.Accept(caseId);
            case "error":
                KitxErrorObject.Validate(LoadDocument(input));
                return Verdict.Accept(caseId);
            case "resourceRef":
                ResourceRefValidator.Validate(LoadDocument(input));
                return Verdict.Accept(caseId);
            case "grant":
                return HandleGrant(caseId, LoadDocument(input));
            default:
                _log?.Invoke($"case {caseId}: unknown subject '{subject}'");
                return Verdict.Reject(caseId, "internal");
        }
    }

    private static JsonValue LoadDocument(CaseInput input)
    {
        if (input.Kind == CaseInputKind.Text)
        {
            if (input.Text is null)
            {
                throw KitxException.Protocol("protocol.error", null, "case input.text is missing");
            }

            return JsonParser.Parse(input.Text);
        }

        return input.Value ?? throw KitxException.Protocol("protocol.error", null, "case input.value is missing");
    }

    private static Verdict HandleEncoding(string caseId, JsonValue? type, CaseInput input, bool withDigest)
    {
        var document = LoadDocument(input);

        if (type is not null && type.Kind != JsonKind.Null)
        {
            // spec/12 §2.3：值层（带 type）→ 按 spec/03 §7.2 逐阶段校验并规范化。
            // 保留类型在 KtmTypeParser 中先于任何值形态判定。
            var ktmType = KtmTypeParser.Parse(type);
            KtmValidator.Validate(ktmType, document, KtmValidationContext.Default, "$");
        }
        else
        {
            // 帧层（无 type）→ 只按 spec/03 §7.1：根必须是对象，再做 protocol 检查。
            if (document.Kind != JsonKind.Object)
            {
                throw KitxException.Protocol("protocol.error", null, "M1 only defines object roots; arrays/scalars are rejected");
            }

            CheckProtocolVersion(document);
        }

        var canonical = JsonCanonicalizer.Canonicalize(document);
        var digest = withDigest ? KitxDigest.ComputeForDocument(document) : null;
        return Verdict.Accept(caseId, canonical, digest);
    }

    /// <summary>无 KTM 上下文时的帧级校验：按 spec/03 §7.1 只检查对象根与 protocol 字段。</summary>
    private static void CheckProtocolVersion(JsonValue document)
    {
        if (!document.TryGetProperty("protocol", out var protocolValue))
        {
            return;
        }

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

    private static Verdict HandleGrant(string caseId, JsonValue document)
    {
        if (document.Kind != JsonKind.Object)
        {
            throw KitxException.TypeMismatch("grant case input must be an object {grant, request}");
        }

        var grantValue = document.GetProperty("grant") ?? throw KitxException.Missing("grant case input requires 'grant'", "grant");
        var requestValue = document.GetProperty("request") ?? throw KitxException.Missing("grant case input requires 'request'", "request");

        var grant = Grant.Parse(grantValue);
        var request = GrantRequest.Parse(requestValue);
        var result = GrantEvaluator.Evaluate(grant, request);

        return result.Decision == GrantDecision.Deny
            ? Verdict.Reject(caseId, result.Code ?? "permission.denied", result.Reason)
            : Verdict.Accept(caseId);
    }
}
