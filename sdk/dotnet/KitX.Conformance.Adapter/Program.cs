using KitX.Standard;
using KitX.Standard.Conformance;
using KitX.Standard.Contracts;
using KitX.Standard.Errors;
using KitX.Standard.IO;
using KitX.Standard.Json;

namespace KitX.Conformance.Adapter;

/// <summary>
/// conformance/runner-contract.md 的 C# 适配器：
/// stdin 每行一个 NDJSON 请求 → stdout 每行一个 NDJSON 结论；EOF 后退出 0。
/// 诊断信息只写 stderr。
/// </summary>
public static class Program
{
    public static int Main(string[] args)
    {
        string? standardArgument = null;
        var verbose = false;

        for (var i = 0; i < args.Length; i++)
        {
            switch (args[i])
            {
                case "--standard":
                    if (i + 1 >= args.Length)
                    {
                        Console.Error.WriteLine("error: --standard requires a directory argument");
                        return 2;
                    }

                    standardArgument = args[++i];
                    break;
                case "--verbose":
                    verbose = true;
                    break;
                case "--help":
                case "-h":
                    Console.Error.WriteLine("usage: KitX.Conformance.Adapter [--standard <standard-dir>] [--verbose]");
                    Console.Error.WriteLine("env: KITX_STANDARD / KITX_STANDARD_DIR are used when --standard is absent");
                    return 0;
                default:
                    Console.Error.WriteLine($"warning: ignoring unknown argument '{args[i]}'");
                    break;
            }
        }

        void Log(string message)
        {
            Console.Error.WriteLine($"[kitx-adapter] {message}");
        }

        // 契约加载失败必须总是可见（否则只会表现为 capability_unavailable）；
        // --verbose 只放大适配器内部的逐例错误。
        Action<string> repositoryLog = Log;
        Action<string>? adapterLog = null;
        if (verbose)
        {
            adapterLog = Log;
        }
        var contracts = new ContractRepository(standardArgument, repositoryLog);
        if (contracts.StandardDirectory is null)
        {
            Console.Error.WriteLine("warning: standard directory not found; contract-dependent subjects will fail with internal");
        }
        else
        {
            Console.Error.WriteLine($"[kitx-adapter] standard: {contracts.StandardDirectory}");
        }

        var adapter = new StandardAdapter(contracts, adapterLog);
        using var stdin = Console.OpenStandardInput();
        using var stdout = Console.OpenStandardOutput();
        var reader = new NdjsonFrameReader(stdin, KitxLimits.FrameBytes);
        var writer = new NdjsonFrameWriter(stdout);

        while (true)
        {
            if (!reader.TryRead(out var frame, out var tooLarge))
            {
                break;
            }

            if (frame.Length == 0 && !tooLarge)
            {
                continue;
            }

            if (tooLarge)
            {
                writer.WriteLine(Verdict.Reject("protocol-error", "protocol.frame_too_large", "frame_too_large").ToJsonLine());
                continue;
            }

            if (!NdjsonText.TryDecode(frame, out var text))
            {
                writer.WriteLine(Verdict.Reject("protocol-error", "protocol.error", "invalid_utf8").ToJsonLine());
                continue;
            }

            writer.WriteLine(ProcessLine(text, adapter, adapterLog));
        }

        return 0;
    }

    private static string ProcessLine(string text, StandardAdapter adapter, Action<string>? log)
    {
        JsonValue envelope;
        try
        {
            envelope = JsonParser.Parse(text);
        }
        catch (KitxException exception)
        {
            log?.Invoke($"unparsable stdin frame: {exception.Code} {exception.Reason}");
            return Verdict.Reject("protocol-error", exception.Code, exception.Reason).ToJsonLine();
        }

        if (envelope.Kind != JsonKind.Object)
        {
            return Verdict.Reject("protocol-error", "protocol.error", "envelope_not_object").ToJsonLine();
        }

        if (!envelope.TryGetProperty("caseId", out var caseIdValue) || caseIdValue.Kind != JsonKind.String)
        {
            return Verdict.Reject("protocol-error", "protocol.error", "missing_case_id").ToJsonLine();
        }

        var caseId = caseIdValue.Text;

        if (!envelope.TryGetProperty("subject", out var subjectValue) || subjectValue.Kind != JsonKind.String)
        {
            return Verdict.Reject(caseId, "protocol.error", "missing_subject").ToJsonLine();
        }

        var type = envelope.GetProperty("type");
        var inputValue = envelope.GetProperty("input");
        if (inputValue is null)
        {
            return Verdict.Reject(caseId, "protocol.error", "missing_input").ToJsonLine();
        }

        try
        {
            var input = CaseInput.From(inputValue);
            return adapter.Handle(caseId, subjectValue.Text, type, input).ToJsonLine();
        }
        catch (KitxException exception)
        {
            return Verdict.Reject(caseId, exception.Code, exception.Reason).ToJsonLine();
        }
        catch (Exception exception)
        {
            log?.Invoke($"case {caseId}: unhandled error: {exception}");
            return Verdict.Reject(caseId, "internal").ToJsonLine();
        }
    }
}
