// ─────────────────────────────────────────────────────────────────────────────
// W6 — unified codegen & debug-semantics acceptance tests.
//
// Four defects are pinned here (the first three were open items from the W1
// backend session, see the W1 hand-over):
//   1. StructuredCodegen and DebugCodegen were two independent AST walkers that
//      had drifted. There must be ONE traversal in CodegenBase; DebugCodegen is
//      a thin facade, and the release path of both must be byte-identical.
//   2. A debug-mode pipeline source was evaluated two or three times (once for
//      the data-wire publication, once inline in the first segment's arguments,
//      once more for a variable tap).
//   3. A conditional pipeline was checkpointed segment-by-segment but then
//      evaluated as one whole expression after all checkpoints had run.
//   4. `break` inside a switch nested in a loop only left the switch; in KScript
//      it must leave the enclosing LOOP.
// ─────────────────────────────────────────────────────────────────────────────

using System.Text.RegularExpressions;
using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Backend;
using KitX.WorkflowV6.Backend.Debugging;
using KitX.WorkflowV6.Backend.RoslynBackend;
using KitX.WorkflowV6.Backend.Runtime;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Ast;
using KitX.WorkflowV6.Ir.Statements;
using Xunit;

namespace KitX.WorkflowV6.Test.Xunit;

[Trait("Category", "Integration")]
public class W6CodegenUnificationTests : IClassFixture<WorkflowTestFixture>
{
    private readonly WorkflowTestFixture _fixture;

    public W6CodegenUnificationTests(WorkflowTestFixture fixture) => _fixture = fixture;

    private Workflow Parse(string src) => _fixture.KsLens.Parse(src, []);

    private string Release(Workflow ir) =>
        new StructuredCodegen(_fixture.Registry, typeof(ExecutionGlobals))
            .Generate(ir, null, hasDebugger: false);

    private string Debug(Workflow ir) =>
        new DebugCodegen(_fixture.Registry, typeof(ExecutionGlobals))
            .Generate(ir, null, hasDebugger: true);

    // ── 1. single AST walker ────────────────────────────────────────────────

    /// <summary>
    /// One traversal, two modes. The walker methods live on the shared base; the
    /// debug facade contributes nothing but its <c>Generate</c> override. A new
    /// Emit* copy on either subclass is exactly the drift this pins down.
    /// </summary>
    [Fact]
    public void Walker_Methods_Are_Declared_Once_On_The_Shared_Base()
    {
        const System.Reflection.BindingFlags flags =
            System.Reflection.BindingFlags.Instance
            | System.Reflection.BindingFlags.Public
            | System.Reflection.BindingFlags.NonPublic;

        foreach (var walkerMethod in new[]
                 {
                     "GenerateCore", "EmitBody", "EmitStatement", "EmitIf", "EmitForEach",
                     "EmitWhile", "EmitSwitch", "EmitPipeline",
                 })
        {
            Assert.NotNull(typeof(CodegenBase).GetMethod(walkerMethod, flags));
            // …and neither concrete generator re-implements it.
            Assert.Null(typeof(StructuredCodegen).GetMethod(
                walkerMethod, flags | System.Reflection.BindingFlags.DeclaredOnly));
            Assert.Null(typeof(DebugCodegen).GetMethod(
                walkerMethod, flags | System.Reflection.BindingFlags.DeclaredOnly));
        }

        Assert.NotNull(typeof(CodegenBase).GetMethod("Generate", flags));
        Assert.True(typeof(CodegenBase).IsAssignableFrom(typeof(StructuredCodegen)));
        Assert.True(typeof(CodegenBase).IsAssignableFrom(typeof(DebugCodegen)));
    }

    /// <summary>
    /// The release path of the debug facade IS the structured generator's output —
    /// it must not be a second, independently maintained emission path.
    /// </summary>
    [Fact]
    public void Release_Path_Of_Both_Facades_Is_Byte_Identical()
    {
        var ir = Parse("""
            const {
                int limit = 3
            }
            var {
                int i
                string text
            }
            limit > Print
            forEach Range(0, 3, 1) as n:
                if n, 3 > Compare("BLT"):
                    n > Print
            while i, 3 > Compare("BLT"):
                i, 1 > Add > i
            switch i:
                3:
                    text > Print
            """);

        var structured = Release(ir);
        var debugFacade = new DebugCodegen(_fixture.Registry, typeof(ExecutionGlobals))
            .Generate(ir, null, hasDebugger: false);

        Assert.Equal(structured, debugFacade);
        Assert.DoesNotContain("Checkpoint", debugFacade);
        // The instrumented mode still exists and still differs.
        Assert.Contains("CheckpointAsync", Debug(ir));
    }

    // ── 2. pipeline source evaluated exactly once ───────────────────────────

    /// <summary>
    /// `Tick() > Print`: the source expression is hoisted into one temporary and the
    /// wire publication plus the segment argument both read that temporary.
    /// </summary>
    [Fact]
    public void Debug_Pipeline_Source_Is_Hoisted_Into_One_Temporary()
    {
        var code = Debug(TickPipelineIr("w6-tick-hoist"));

        Assert.Equal(1, CountOccurrences(code, @"this\.Tick\("));
        Assert.Contains("var __src_0 = this.Tick();", code);
        Assert.Contains(
            $"this.OnWireValue(\"w:{NodeId.Of("/top/stmt/0/src/0")}\", __src_0);", code);
        Assert.Contains("this.Print(__src_0);", code);
    }

    /// <summary>
    /// End-to-end: the side effect of the source (a Print inside the helper) must
    /// happen exactly once in BOTH modes. The pre-W6 debug path ran it twice.
    /// </summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task Pipeline_Source_Side_Effect_Runs_Exactly_Once(bool withDebugger)
    {
        var ir = TickPipelineIr(withDebugger ? "w6-tick-e2e-debug" : "w6-tick-e2e-release");
        var backend = _fixture.MakeBackend();

        var result = withDebugger
            ? await backend.ExecuteAsync(ir, null, CancellationToken.None, new RecordingDebugController())
            : await backend.ExecuteAsync(ir, null, CancellationToken.None);

        Assert.True(result.IsSuccess, result.ErrorMessage);
        Assert.Single(result.Output, line => line.Trim() == "tick");
        Assert.Contains("7", result.Output.Select(line => line.Trim()));
    }

    // ── 3. conditional pipeline: per-segment evaluation ─────────────────────

    /// <summary>
    /// `if Tick() > Add(1) > Compare("BEQ", _, 8):` — every segment is its own stop
    /// point AND its own evaluation step: the intermediate segment lands in a
    /// temporary that is published on its wire, and nothing is evaluated twice.
    /// </summary>
    [Fact]
    public void Debug_Condition_Pipeline_Evaluates_And_Publishes_Each_Segment()
    {
        var code = Debug(ConditionPipelineIr("w6-cond-codegen"));
        const string condPath = "/top/stmt/0/cond";

        // Each segment still gets a stop point…
        Assert.Contains($"this.CheckpointAsync(\"{NodeId.Of($"{condPath}/src/0")}\"", code);
        Assert.Contains($"this.CheckpointAsync(\"{NodeId.Of($"{condPath}/seg/0")}\"", code);
        Assert.Contains($"this.CheckpointAsync(\"{NodeId.Of($"{condPath}/seg/1")}\"", code);

        // …and the intermediate segment publishes its own value instead of waiting for
        // the whole pipeline to be evaluated in one expression afterwards.
        Assert.Matches(new Regex(@"var __seg_\d+ = this\.Add\("), code);
        Assert.Contains($"this.OnWireValue(\"w:{NodeId.Of($"{condPath}/seg/0")}\", ", code);

        // The condition value is the LAST segment's result.
        Assert.Matches(new Regex(@"var __cond_0 = this\.Compare\("), code);
        Assert.Contains($"this.OnWireValue(\"w:{NodeId.Of("/top/stmt/0")}:Condition\", __cond_0);", code);

        // Single evaluation of every node.
        Assert.Equal(1, CountOccurrences(code, @"this\.Tick\("));
        Assert.Equal(1, CountOccurrences(code, @"this\.Add\("));
        Assert.Equal(1, CountOccurrences(code, @"this\.Compare\("));
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task Condition_Pipeline_Intermediate_Segment_Runs_Once(bool withDebugger)
    {
        var ir = ConditionPipelineIr(withDebugger ? "w6-cond-e2e-debug" : "w6-cond-e2e-release");
        var backend = _fixture.MakeBackend();

        var result = withDebugger
            ? await backend.ExecuteAsync(ir, null, CancellationToken.None, new RecordingDebugController())
            : await backend.ExecuteAsync(ir, null, CancellationToken.None);

        Assert.True(result.IsSuccess, result.ErrorMessage);
        // Tick() = 7 → Add(1, 7) = 8 → Compare("BEQ", 8, 8) = true.
        Assert.Single(result.Output, line => line.Trim() == "tick");
        Assert.Contains("yes", result.Output.Select(line => line.Trim()));
    }

    // ── 4. break inside a switch nested in a loop ───────────────────────────

    /// <summary>
    /// KScript: `break` leaves the enclosing LOOP. C#: `break` inside a switch arm
    /// leaves only the switch. The generator must therefore jump to the loop's exit
    /// label rather than emit a bare switch break.
    /// </summary>
    [Fact]
    public void Switch_Break_In_A_Loop_Emits_A_Loop_Exit_Jump()
    {
        var ir = Parse(BreakInWhileSwitchSource);

        foreach (var code in new[] { Release(ir), Debug(ir) })
        {
            Assert.Contains("__loop_end_0:", code);
            Assert.Contains("goto __loop_end_0;", code);
            // The switch arm must not fall out with a bare `break;` that only leaves
            // the switch — that is the defect: the loop kept iterating.
            Assert.DoesNotMatch(new Regex(@"case 2:\s*\{\s*break;"), code);
        }
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task Break_In_Switch_Inside_While_Ends_The_Loop(bool withDebugger)
    {
        var result = await RunAsync(BreakInWhileSwitchSource, withDebugger);

        Assert.True(result.IsSuccess, result.ErrorMessage);
        var lines = result.Output.Select(line => line.Trim()).ToList();
        Assert.Contains("0", lines);
        Assert.Contains("1", lines);
        Assert.Contains("done", lines);
        // Iterations 3 and 4 would only run if `break` had left the switch alone.
        Assert.DoesNotContain("3", lines);
        Assert.DoesNotContain("4", lines);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task Break_In_Switch_Inside_ForEach_Ends_The_Loop(bool withDebugger)
    {
        var result = await RunAsync(BreakInForEachSwitchSource, withDebugger);

        Assert.True(result.IsSuccess, result.ErrorMessage);
        var lines = result.Output.Select(line => line.Trim()).ToList();
        Assert.Contains("0", lines);
        Assert.Contains("1", lines);
        Assert.Contains("done", lines);
        Assert.DoesNotContain("3", lines);
        Assert.DoesNotContain("4", lines);
    }

    /// <summary>
    /// Nested loops keep independent exit labels: a break inside the INNER loop's
    /// switch must not terminate the outer loop.
    /// </summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task Break_In_Inner_Loop_Switch_Does_Not_End_The_Outer_Loop(bool withDebugger)
    {
        const string source = """
            forEach Range(0, 3, 1) as i:
                forEach Range(0, 5, 1) as j:
                    switch j:
                        1:
                            break
                        default:
                            j > Print
            Print("done")
            """;

        var result = await RunAsync(source, withDebugger);

        Assert.True(result.IsSuccess, result.ErrorMessage);
        var lines = result.Output.Select(line => line.Trim()).ToList();
        // j = 0 prints once per outer iteration; j = 1 breaks the INNER loop only.
        Assert.Equal(3, lines.Count(line => line == "0"));
        Assert.DoesNotContain("2", lines);
        Assert.Contains("done", lines);
    }

    // ── helpers ─────────────────────────────────────────────────────────────

    private const string BreakInWhileSwitchSource = """
        var {
            int i
        }
        while i, 5 > Compare("BLT"):
            switch i:
                2:
                    break
                default:
                    i > Print
            i, 1 > Add > i
        Print("done")
        """;

    private const string BreakInForEachSwitchSource = """
        forEach Range(0, 6, 1) as i:
            switch i:
                2:
                    break
                default:
                    i > Print
        Print("done")
        """;

    private async Task<KitX.Core.Contract.Workflow.BlockScriptExecutionResult> RunAsync(
        string source, bool withDebugger)
    {
        var ir = Parse(source);
        var backend = _fixture.MakeBackend();
        return withDebugger
            ? await backend.ExecuteAsync(ir, null, CancellationToken.None, new RecordingDebugController())
            : await backend.ExecuteAsync(ir, null, CancellationToken.None);
    }


    /// <summary>Number of non-overlapping matches of <paramref name="pattern"/> in generated code.</summary>
    private static int CountOccurrences(string source, string pattern) => Regex.Matches(source, pattern).Count;

    /// <summary>
    /// `Tick() > Print` where Tick has an observable side effect. A helper body is
    /// emitted verbatim into G, so its Print lands in the run's output lines — that
    /// is how the evaluation count becomes observable without a host globals type.
    /// </summary>
    private static Workflow TickPipelineIr(string fingerprint) => new()
    {
        Body =
        [
            new PipelineStatement
            {
                Sources = [new KsCall { MethodName = "Tick", Args = [] }],
                Segments = [new Segment { Target = "Print" }],
                Fingerprint = Fingerprint.Compute(fingerprint),
            },
        ],
        HelperFunctions =
        [
            new HelperFunction
            {
                Name = "Tick",
                ReturnType = "int",
                Parameters = [],
                Code = "this.Print(\"tick\"); return 7;",
            },
        ],
    };

    /// <summary>
    /// `if Tick() > Add(1) > Compare("BEQ", _, 8): Print("yes") else Print("no")`.
    /// Built as IR so the pipeline shape is exact (three nodes: source, Add, Compare).
    /// </summary>
    private static Workflow ConditionPipelineIr(string fingerprint) => new()
    {
        Body =
        [
            new IfStatement
            {
                Fingerprint = Fingerprint.Compute(fingerprint + "-cond"),
                Condition = new KsPipeline
                {
                    Sources = [new KsCall { MethodName = "Tick", Args = [] }],
                    Segments =
                    [
                        new KsPipelineSegment
                        {
                            Target = "Add",
                            Args =
                            [
                                new KsLiteral
                                {
                                    Kind = KsLiteralKind.Integer, Value = 1, SourceText = "1",
                                },
                            ],
                        },
                        new KsPipelineSegment
                        {
                            Target = "Compare",
                            Args =
                            [
                                new KsLiteral
                                {
                                    Kind = KsLiteralKind.String, Value = "BEQ", SourceText = "\"BEQ\"",
                                },
                                new KsPlaceholder(),
                                new KsLiteral
                                {
                                    Kind = KsLiteralKind.Integer, Value = 8, SourceText = "8",
                                },
                            ],
                        },
                    ],
                },
                ThenBody =
                [
                    new PipelineStatement
                    {
                        Sources = [new KsLiteral { Kind = KsLiteralKind.String, Value = "yes", SourceText = "\"yes\"" }],
                        Segments = [new Segment { Target = "Print" }],
                        Fingerprint = Fingerprint.Compute(fingerprint + "-then"),
                    },
                ],
                ElseBody =
                [
                    new PipelineStatement
                    {
                        Sources = [new KsLiteral { Kind = KsLiteralKind.String, Value = "no", SourceText = "\"no\"" }],
                        Segments = [new Segment { Target = "Print" }],
                        Fingerprint = Fingerprint.Compute(fingerprint + "-else"),
                    },
                ],
            },
        ],
        HelperFunctions =
        [
            new HelperFunction
            {
                Name = "Tick",
                ReturnType = "int",
                Parameters = [],
                Code = "this.Print(\"tick\"); return 7;",
            },
        ],
    };

    /// <summary>Minimal <see cref="IBlueprintDebugController"/>; only the checkpoint is needed.</summary>
    private sealed class RecordingDebugController : IBlueprintDebugController
    {
#pragma warning disable CS0067 // Interface events are not raised by this recorder.
        public event Action<string>? NodeExecuting;
        public event Action<string>? NodeExecuted;
        public event Action<string>? BlockEntered;
        public event Action<string, object?>? VariableChanged;
        public event Action? ExecutionPaused;
        public event Action? ExecutionResumed;
#pragma warning restore CS0067

        public void SetBreakpoint(string nodeId) { }
        public void RemoveBreakpoint(string nodeId) { }
        public void ClearBreakpoints() { }
        public bool HasBreakpoint(string nodeId) => false;
        public void Pause() { }
        public void StepNext() { }
        public void Continue() { }
        public void SetSpeed(ExecutionSpeed speed) { }
        public ExecutionSpeed Speed => ExecutionSpeed.RealTime;
        public bool IsPaused => false;
        public IReadOnlyDictionary<string, object?> CurrentVariableSnapshot
            => new Dictionary<string, object?>();
        public void UpdateVariableSnapshot(Dictionary<string, object?> variables) { }
        public void NotifyValueChanged(string name, object? value) { }
        public Task CheckpointAsync(string statementId, string? blockName, CancellationToken ct)
            => Task.CompletedTask;
    }
}
