namespace KitX.Console.App;

/// <summary>
/// Built-in workflow definition for the Console Workflow page examples/probes (copied from
/// clients/cli/tests/fixtures/system-info-workflow.json; the input declaration includeProcess
/// is required boolean, so the UI input example is {\"includeProcess\":true}).
/// </summary>
internal static class WorkflowExamples
{
    public const string SystemInfoInputsJson = "{\"includeProcess\":true}";

    public static readonly string SystemInfoJson = string.Join("\n", new[]
    {
        "{",
        "  \"schema\": \"kitx.workflow/1\",",
        "  \"id\": \"wf-cli-system-info\",",
        "  \"title\": \"CLI 真实链路：输入 → system.info → 依赖比较\",",
        "  \"revision\": 1,",
        "  \"inputs\": [",
        "    {",
        "      \"name\": \"includeProcess\",",
        "      \"type\": { \"kind\": \"primitive\", \"name\": \"Bool\" },",
        "      \"required\": true",
        "    }",
        "  ],",
        "  \"nodes\": [",
        "    {",
        "      \"id\": \"info\",",
        "      \"kind\": \"capability\",",
        "      \"capability\": \"kitx.system.info@1\",",
        "      \"label\": \"读取系统信息（includeProcess 来自工作流输入）\",",
        "      \"bindings\": [",
        "        { \"port\": \"includeProcess\", \"source\": { \"kind\": \"input\", \"name\": \"includeProcess\" } }",
        "      ]",
        "    },",
        "    {",
        "      \"id\": \"has_cpu\",",
        "      \"kind\": \"compare\",",
        "      \"op\": \"greater_than\",",
        "      \"left\": { \"kind\": \"ref\", \"node\": \"info\", \"port\": \"cpuCount\" },",
        "      \"right\": { \"kind\": \"literal\", \"value\": 0 }",
        "    },",
        "    {",
        "      \"id\": \"gate\",",
        "      \"kind\": \"branch\",",
        "      \"condition\": { \"kind\": \"ref\", \"node\": \"has_cpu\", \"port\": \"result\" }",
        "    },",
        "    {",
        "      \"id\": \"info_again\",",
        "      \"kind\": \"capability\",",
        "      \"capability\": \"kitx.system.info@1\",",
        "      \"label\": \"条件分支内再次读取\",",
        "      \"when\": { \"kind\": \"ref\", \"node\": \"gate\", \"port\": \"then\" },",
        "      \"bindings\": [",
        "        { \"port\": \"includeProcess\", \"source\": { \"kind\": \"literal\", \"value\": false } }",
        "      ]",
        "    }",
        "  ],",
        "  \"outputs\": [",
        "    { \"name\": \"os\", \"type\": { \"kind\": \"json\" }, \"fromNode\": \"info\", \"fromPort\": \"os\" },",
        "    { \"name\": \"cpuCount\", \"type\": { \"kind\": \"json\" }, \"fromNode\": \"info\", \"fromPort\": \"cpuCount\" },",
        "    { \"name\": \"pid\", \"type\": { \"kind\": \"json\" }, \"fromNode\": \"info\", \"fromPort\": \"processId\" },",
        "    { \"name\": \"hasCpu\", \"type\": { \"kind\": \"json\" }, \"fromNode\": \"has_cpu\", \"fromPort\": \"result\" }",
        "  ]",
        "}",
    });
}
