using System.Text.Json;
using KitX.Console.Node;

namespace KitX.Console.Node.SerializationSmoke;

internal static class Program
{
    private static int _checks;
    private static int _failures;

    private static int Main()
    {
        var ctx = NodeIpcJsonContext.Default;

        static JsonElement Object(string raw) => JsonDocument.Parse(raw).RootElement.Clone();
        string E(string name, JsonElement element, string expected)
        {
            _checks++;
            var actual = element.GetRawText();
            if (actual == expected) return actual;
            _failures++;
            System.Console.Error.WriteLine("[serialization-smoke] FAIL " + name);
            System.Console.Error.WriteLine("  expected: " + expected);
            System.Console.Error.WriteLine("  actual:   " + actual);
            return actual;
        }
        void Expect(string name, JsonElement element, string expected) => E(name, element, expected);

        Expect("system-info includeProcess omitted",
            JsonSerializer.SerializeToElement(new SystemInfoInputWire(), ctx.SystemInfoInputWire), "{}");
        Expect("system-info includeProcess true",
            JsonSerializer.SerializeToElement(new SystemInfoInputWire { IncludeProcess = true }, ctx.SystemInfoInputWire),
            "{\"includeProcess\":true}");

        Expect("capabilities includeTestOnly false",
            JsonSerializer.SerializeToElement(new CapabilitiesParamsWire { IncludeTestOnly = false }, ctx.CapabilitiesParamsWire),
            "{\"includeTestOnly\":false}");
        Expect("capabilities includeTestOnly true",
            JsonSerializer.SerializeToElement(new CapabilitiesParamsWire { IncludeTestOnly = true }, ctx.CapabilitiesParamsWire),
            "{\"includeTestOnly\":true}");

        var input = Object("{\"name\":\"A\"}");
        Expect("invoke minimal",
            JsonSerializer.SerializeToElement(new InvokeParamsWire
            {
                Capability = "kitx.system.info",
                Major = 1,
                Input = Object("{}"),
            }, ctx.InvokeParamsWire),
            "{\"capability\":\"kitx.system.info\",\"major\":1,\"input\":{}}");
        Expect("invoke all optional fields",
            JsonSerializer.SerializeToElement(new InvokeParamsWire
            {
                Capability = "kitx.system.info",
                Major = 1,
                Input = input,
                TimeoutMs = 0,
                IdempotencyKey = "idem",
                TraceId = "tr",
            }, ctx.InvokeParamsWire),
            "{\"capability\":\"kitx.system.info\",\"major\":1,\"input\":{\"name\":\"A\"},\"timeoutMs\":0,\"idempotencyKey\":\"idem\",\"traceId\":\"tr\"}");

        Expect("cancel requestId",
            JsonSerializer.SerializeToElement(new CancelParamsWire { RequestId = "req-3" }, ctx.CancelParamsWire),
            "{\"requestId\":\"req-3\"}");
        Expect("status invocationId",
            JsonSerializer.SerializeToElement(new StatusParamsWire { InvocationId = "inv-1" }, ctx.StatusParamsWire),
            "{\"invocationId\":\"inv-1\"}");
        Expect("grants.revoke grantId",
            JsonSerializer.SerializeToElement(new GrantRevokeParamsWire { GrantId = "grant-1" }, ctx.GrantRevokeParamsWire),
            "{\"grantId\":\"grant-1\"}");
        Expect("audit.list limit/offset",
            JsonSerializer.SerializeToElement(new AuditListParamsWire { Limit = 20, Offset = 5 }, ctx.AuditListParamsWire),
            "{\"limit\":20,\"offset\":5}");

        Expect("invocations.list minimal",
            JsonSerializer.SerializeToElement(new InvocationsListParamsWire { Limit = 50, Offset = 0 }, ctx.InvocationsListParamsWire),
            "{\"limit\":50,\"offset\":0}");
        Expect("invocations.list all filters",
            JsonSerializer.SerializeToElement(new InvocationsListParamsWire
            {
                Limit = 50, Offset = 0, Status = "failed", Capability = "kitx.system.info", Major = 1,
                TraceId = "tr", AgentRunId = "run-1",
            }, ctx.InvocationsListParamsWire),
            "{\"limit\":50,\"offset\":0,\"status\":\"failed\",\"capability\":\"kitx.system.info\",\"major\":1,\"traceId\":\"tr\",\"agentRunId\":\"run-1\"}");

        Expect("approvals.list minimal",
            JsonSerializer.SerializeToElement(new ApprovalsListParamsWire { Limit = 50, Offset = 0 }, ctx.ApprovalsListParamsWire),
            "{\"limit\":50,\"offset\":0}");
        Expect("approvals.list all filters and false includeResolved",
            JsonSerializer.SerializeToElement(new ApprovalsListParamsWire
            {
                Limit = 50, Offset = 0, Status = "all", RunId = "run-1", Source = "agent", IncludeResolved = false,
            }, ctx.ApprovalsListParamsWire),
            "{\"limit\":50,\"offset\":0,\"status\":\"all\",\"runId\":\"run-1\",\"source\":\"agent\",\"includeResolved\":false}");

        Expect("approvals.resolve minimal",
            JsonSerializer.SerializeToElement(new ApprovalResolveParamsWire { ApprovalId = "a", Decision = "approve" }, ctx.ApprovalResolveParamsWire),
            "{\"approvalId\":\"a\",\"decision\":\"approve\"}");
        Expect("approvals.resolve optional",
            JsonSerializer.SerializeToElement(new ApprovalResolveParamsWire
            {
                ApprovalId = "a", Decision = "deny", Reason = "why", ExpectedCardDigest = "sha256:x",
            }, ctx.ApprovalResolveParamsWire),
            "{\"approvalId\":\"a\",\"decision\":\"deny\",\"reason\":\"why\",\"expectedCardDigest\":\"sha256:x\"}");

        Expect("agent run.start minimal",
            JsonSerializer.SerializeToElement(new AgentRunStartParamsWire
            {
                Goal = "g", Script = Object("[{\"kind\":\"finish\"}]"),
            }, ctx.AgentRunStartParamsWire),
            "{\"kind\":\"agent\",\"goal\":\"g\",\"script\":[{\"kind\":\"finish\"}]}");
        Expect("agent run.start optional",
            JsonSerializer.SerializeToElement(new AgentRunStartParamsWire
            {
                Goal = "g", Script = Object("[]"), GoalId = "goal-1", TraceId = "tr",
            }, ctx.AgentRunStartParamsWire),
            "{\"kind\":\"agent\",\"goal\":\"g\",\"script\":[],\"goalId\":\"goal-1\",\"traceId\":\"tr\"}");

        Expect("runId params",
            JsonSerializer.SerializeToElement(new RunIdParamsWire { RunId = "run-1" }, ctx.RunIdParamsWire),
            "{\"runId\":\"run-1\"}");
        Expect("run.authorize params",
            JsonSerializer.SerializeToElement(new RunAuthorizeParamsWire
            {
                RunId = "run-1", ApprovalId = "a", ExpectedCardDigest = "sha256:x",
            }, ctx.RunAuthorizeParamsWire),
            "{\"runId\":\"run-1\",\"approvalId\":\"a\",\"expectedCardDigest\":\"sha256:x\"}");

        Expect("workflow.validate object",
            JsonSerializer.SerializeToElement(new WorkflowValidateParamsWire { Workflow = Object("{\"id\":\"wf\"}") }, ctx.WorkflowValidateParamsWire),
            "{\"workflow\":{\"id\":\"wf\"}}");
        var definitionText = "{\"id\":\"wf\"}";
        var encodedDefinition = JsonSerializer.SerializeToElement(definitionText, ctx.String);
        var encodedString = encodedDefinition.GetString();
        Expect("workflow.validate text is a JSON string", encodedDefinition, "\"{\\u0022id\\u0022:\\u0022wf\\u0022}\"");
        _checks++;
        if (encodedString != definitionText)
        {
            _failures++;
            System.Console.Error.WriteLine("[serialization-smoke] FAIL workflow.validate text round-trip");
        }

        Expect("workflow run.start minimal",
            JsonSerializer.SerializeToElement(new WorkflowRunStartParamsWire
            {
                Workflow = Object("{\"id\":\"wf\"}"),
            }, ctx.WorkflowRunStartParamsWire),
            "{\"kind\":\"workflow\",\"workflow\":{\"id\":\"wf\"}}");
        Expect("workflow run.start all optional fields",
            JsonSerializer.SerializeToElement(new WorkflowRunStartParamsWire
            {
                Workflow = Object("{\"id\":\"wf\"}"),
                Inputs = Object("{\"name\":\"A\"}"),
                RunId = "run-1", TraceId = "tr", Deadline = 0, AuthorizationPlanDigest = "sha256:x",
            }, ctx.WorkflowRunStartParamsWire),
            "{\"kind\":\"workflow\",\"workflow\":{\"id\":\"wf\"},\"inputs\":{\"name\":\"A\"},\"runId\":\"run-1\",\"traceId\":\"tr\",\"deadline\":0,\"authorizationPlanDigest\":\"sha256:x\"}");

        Expect("workflow trace minimal",
            JsonSerializer.SerializeToElement(new WorkflowTraceParamsWire { RunId = "run-1" }, ctx.WorkflowTraceParamsWire),
            "{\"runId\":\"run-1\"}");
        Expect("workflow trace zero-valued optional included",
            JsonSerializer.SerializeToElement(new WorkflowTraceParamsWire { RunId = "run-1", AfterSeq = 0, Limit = 0 }, ctx.WorkflowTraceParamsWire),
            "{\"runId\":\"run-1\",\"afterSeq\":0,\"limit\":0}");

        var frameWithoutParams = new NodeIpcRequestFrameWire { Protocol = 1, Id = "req-1", Method = "ping" };
        Expect("frame without params",
            JsonSerializer.SerializeToElement(frameWithoutParams, ctx.NodeIpcRequestFrameWire),
            "{\"protocol\":1,\"id\":\"req-1\",\"method\":\"ping\"}");
        var capabilityParams = JsonSerializer.SerializeToElement(new CapabilitiesParamsWire { IncludeTestOnly = true }, ctx.CapabilitiesParamsWire);
        var frameWithParams = new NodeIpcRequestFrameWire { Protocol = 1, Id = "req-2", Method = "capabilities", Params = capabilityParams };
        Expect("frame with JsonElement params",
            JsonSerializer.SerializeToElement(frameWithParams, ctx.NodeIpcRequestFrameWire),
            "{\"protocol\":1,\"id\":\"req-2\",\"method\":\"capabilities\",\"params\":{\"includeTestOnly\":true}}");
        _checks++;
        var serializedFrame = JsonSerializer.Serialize(frameWithParams, ctx.NodeIpcRequestFrameWire);
        if (serializedFrame != "{\"protocol\":1,\"id\":\"req-2\",\"method\":\"capabilities\",\"params\":{\"includeTestOnly\":true}}")
        {
            _failures++;
            System.Console.Error.WriteLine("[serialization-smoke] FAIL Serialize(frame) differs from SerializeToElement(frame)");
            System.Console.Error.WriteLine(serializedFrame);
        }

        if (_failures != 0)
        {
            System.Console.Error.WriteLine("[serialization-smoke] FAIL checks=" + _checks + " failures=" + _failures);
            return 1;
        }
        System.Console.WriteLine("[serialization-smoke] PASS checks=" + _checks + " failures=0");
        return 0;
    }
}
