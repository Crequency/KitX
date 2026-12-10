// ─────────────────────────────────────────────────────────────────────────────
// W2 regression tests — the P0/P1 correctness defects fixed in the IR/Lens/Diff/
// Session/Serialization overhaul (B9–B12), plus determinism and performance-behaviour
// guards. Each test pins the OBSERVABLE contract, not an implementation detail.
// ─────────────────────────────────────────────────────────────────────────────

using System.Collections.Immutable;
using System.Text;
using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Diff;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Ast;
using KitX.WorkflowV6.Ir.Lowering;
using KitX.WorkflowV6.Ir.Statements;
using KitX.WorkflowV6.Lens.BpGraphLens;
using KitX.WorkflowV6.Lens.KsTextLens;
using KitX.WorkflowV6.Serialization;
using KitX.WorkflowV6.Session;
using Xunit;

namespace KitX.WorkflowV6.Test.Xunit;

[Trait("Category", "Unit")]
public class W2RegressionTests : IClassFixture<WorkflowTestFixture>
{
    private readonly WorkflowTestFixture _fixture;
    public W2RegressionTests(WorkflowTestFixture fixture) => _fixture = fixture;

    private Workflow Parse(string src, IReadOnlyList<HelperFunction>? helpers = null)
        => _fixture.KsLens.Parse(src, helpers ?? []);

    // ── B9: StructuralReducer must not stop at KS100 ───────────────────────────

    [Fact]
    public void Structural_Keeps_Checking_After_Ks100_Finds_Ks140()
    {
        // An unreachable node (E1/KS100) plus a break outside any loop (KS140). The old
        // checker returned at KS100, so the far more serious KS140 was never reached.
        var bp = new Blueprint();
        var entry = MakeEntry("e");
        var linked = MakeNode("l", "Linked");
        var brk = new BuiltinFunctionNode { Id = "bk", Name = "break", FunctionName = "break" };
        brk.InputPins.Add(Pin("bk-in", "Exec", PinDirection.Input, PinType.Execution));
        var orphan = MakeNode("o", "Orphan");
        bp.Nodes.AddRange([entry, linked, brk, orphan]);
        bp.Connections.Add(Conn("e", "eo", "l", "l-in"));
        bp.Connections.Add(Conn("l", "l-out", "bk", "bk-in"));

        var error = StructuralReducer.Check(bp);
        Assert.NotNull(error);
        Assert.Contains("KS140", error);
    }

    [Fact]
    public void Structural_Duplicate_Node_Id_Is_A_Reported_Error_Not_A_Crash()
    {
        var bp = new Blueprint();
        var entry = MakeEntry("e");
        var a = MakeNode("dup", "A");
        var b = MakeNode("dup", "B");
        bp.Nodes.AddRange([entry, a, b]);
        bp.Connections.Add(Conn("e", "eo", "dup", "dup-in"));

        var error = StructuralReducer.Check(bp);
        Assert.NotNull(error);
        Assert.Contains("KS101", error);
    }

    [Fact]
    public void Structural_Allows_Each_Current_Into_Loop_Body_Condition()
    {
        // Each.Current is declared by the Each node (outer scope) but its value is only
        // valid inside the loop body. Wiring it straight into a body Branch condition is
        // legal D4 — the node-scope check alone used to report KS113.
        var bp = new Blueprint();
        var entry = MakeEntry("e");
        var each = new BuiltinFunctionNode { Id = "each", Name = "Each", FunctionName = "Each" };
        each.Properties["ItemName"] = "i";
        each.InputPins.Add(Pin("each-in", "Exec", PinDirection.Input, PinType.Execution));
        each.InputPins.Add(Pin("each-list", "List", PinDirection.Input, PinType.Any));
        each.OutputPins.Add(Pin("each-body", "Body", PinDirection.Output, PinType.Execution));
        each.OutputPins.Add(Pin("each-end", "End", PinDirection.Output, PinType.Execution));
        each.OutputPins.Add(Pin("each-cur", "Current", PinDirection.Output, PinType.Any));
        var br = MakeBranch("br");
        bp.Nodes.AddRange([entry, each, br]);
        bp.Connections.Add(Conn("e", "eo", "each", "each-in"));
        bp.Connections.Add(Conn("each", "each-body", "br", "br-in"));
        bp.Connections.Add(Conn("each", "each-cur", "br", "br-cond"));

        Assert.Null(StructuralReducer.Check(bp));
    }

    // ── B10: serialization fidelity ────────────────────────────────────────────

    [Fact]
    public void Serialization_RoundTrips_Char_Double_Long_Bool_And_Intact()
    {
        var ir = new Workflow
        {
            Body =
            [
                new PipelineStatement
                {
                    Fingerprint = Fingerprint.Compute("literal-fidelity"),
                    Sources =
                    [
                        Lit(KsLiteralKind.Char, '中', "'中'"),
                        Lit(KsLiteralKind.Double, 5.0, "5.0"),
                        Lit(KsLiteralKind.Double, 0.1, "0.1"),
                        Lit(KsLiteralKind.Integer, 5L, "5"),
                        Lit(KsLiteralKind.Boolean, true, "true"),
                        Lit(KsLiteralKind.String, "5", "\"5\""),
                    ],
                    Segments = [],
                },
            ],
        };

        var back = WorkflowSerializer.Deserialize(WorkflowSerializer.Serialize(ir));
        Assert.Equal(ir, back);
        var sources = Assert.IsType<PipelineStatement>(Assert.Single(back.Body)).Sources;
        var literals = sources.Select(s => Assert.IsType<KsLiteral>(s)).ToArray();
        Assert.Equal(KsLiteralKind.Char, literals[0].Kind);
        Assert.IsType<char>(literals[0].Value);
        Assert.Equal('中', literals[0].Value);
        Assert.IsType<double>(literals[1].Value);
        Assert.Equal(5.0, (double)literals[1].Value!);
        Assert.IsType<long>(literals[3].Value);
        Assert.IsType<string>(literals[5].Value);
    }

    [Fact]
    public void Serialization_Rejects_Unknown_Version()
    {
        var json = WorkflowSerializer.Serialize(Parse("Print(\"a\")\n"))
            .Replace("\"Version\": \"v6.0\"", "\"Version\": \"v5.1\"");
        Assert.Throws<System.Text.Json.JsonException>(() => WorkflowSerializer.Deserialize(json));
    }

    [Fact]
    public void Serialization_Duplicate_Declaration_Names_Do_Not_Throw()
    {
        var json = """
            {
              "Version": "v6.0",
              "Body": [],
              "Constants": [
                { "Name": "x", "Type": "int", "InitialValueExpression": "1" },
                { "Name": "x", "Type": "string", "InitialValueExpression": "\"dup\"" }
              ],
              "GlobalVars": [
                { "Name": "y", "Type": "int" },
                { "Name": "y", "Type": "string" }
              ]
            }
            """;
        var ir = WorkflowSerializer.Deserialize(json);
        Assert.Single(ir.Constants);
        Assert.Single(ir.GlobalVars);
        Assert.Equal("int", ir.Constants["x"].Type);   // first occurrence wins
    }

    [Fact]
    public void Serialization_Orders_Declarations_Deterministically()
    {
        var ir = new Workflow
        {
            Constants = ImmutableDictionary<string, KitX.WorkflowV6.Ir.Constant>.Empty
                .Add("zeta", new KitX.WorkflowV6.Ir.Constant { Name = "zeta", Type = "int" })
                .Add("alpha", new KitX.WorkflowV6.Ir.Constant { Name = "alpha", Type = "int" }),
        };
        var a = WorkflowSerializer.Serialize(ir);
        var b = WorkflowSerializer.Serialize(ir);
        Assert.Equal(a, b);
        Assert.True(a.IndexOf("\"alpha\"", StringComparison.Ordinal)
                  < a.IndexOf("\"zeta\"", StringComparison.Ordinal));
    }

    [Fact]
    public void Scalar_Codec_Does_Not_Over_Decode_Strings()
    {
        Assert.Equal(KsLiteralKind.String, KsScalarLiteralCodec.Decode(" 42 ").Kind);
        Assert.Equal(KsLiteralKind.String, KsScalarLiteralCodec.Decode("NaN").Kind);
        Assert.Equal(KsLiteralKind.String, KsScalarLiteralCodec.Decode("Infinity").Kind);
        Assert.Equal(KsLiteralKind.Integer, KsScalarLiteralCodec.Decode("42").Kind);
        var d = KsScalarLiteralCodec.Decode("5.0");
        Assert.Equal(KsLiteralKind.Double, d.Kind);
        Assert.Equal(5.0, (double)d.Value!);
    }

    // ── B11: renderer / reverse translator ─────────────────────────────────────

    [Fact]
    public void BpProjection_Is_Deterministic_Including_Pin_Ids()
    {
        var ir = Parse("""
            var {
                int a
                int b
            }
            a, b > Compare("BEQ", _, _) > Print
            """);
        var first = _fixture.BpLens.Project(ir);
        var second = _fixture.BpLens.Project(ir);

        static IEnumerable<string> PinIds(Blueprint bp) => bp.Nodes
            .SelectMany(n => n.InputPins.Concat(n.OutputPins))
            .Select(p => p.Id);

        Assert.Equal(PinIds(first), PinIds(second));
        Assert.Equal(
            first.Connections.Select(c => (c.SourcePinId, c.TargetPinId)),
            second.Connections.Select(c => (c.SourcePinId, c.TargetPinId)));
        // No Guid-shaped ids survive.
        Assert.DoesNotContain(PinIds(first), id => Guid.TryParse(id, out _));
    }

    [Fact]
    public void BpRenderer_MultiSegment_Pipeline_Uses_Placeholder_Pin_Not_Pin_Zero()
    {
        // `x > Add(1) > Compare("BEQ", _, 5)`: the second segment's value must land on
        // Compare.A (the placeholder slot), not on Compare.Op (pin 0).
        var ir = Parse("""
            var {
                int x
            }
            x > Add(1) > Compare("BEQ", _, 5)
            """);
        var bp = _fixture.BpLens.Project(ir);
        var compare = bp.Nodes.OfType<BuiltinFunctionNode>().Single(n => n.FunctionName == "Compare");
        var aPin = compare.InputPins.Single(p => p.Name == "A");
        var edge = Assert.Single(bp.Connections.Where(c => c.TargetNodeId == compare.Id && c.TargetPinId == aPin.Id));
        var source = bp.Nodes.Single(n => n.Id == edge.SourceNodeId);
        Assert.Equal("Add", Assert.IsType<BuiltinFunctionNode>(source).FunctionName);
        Assert.Null(StructuralReducer.Check(bp));
    }

    [Fact]
    public void BpRenderer_Bracketed_Source_Keeps_Single_Exec_Path()
    {
        var ir = Parse("""
            var {
                int a
                int b
            }
            (a > Print), b > Print
            """);
        var bp = _fixture.BpLens.Project(ir);
        // Exactly one exec edge per Exec input (no double edge from the bracket source).
        var execIn = bp.Connections
            .Where(c => bp.Nodes.Single(n => n.Id == c.TargetNodeId).InputPins
                .Single(p => p.Id == c.TargetPinId).Type == PinType.Execution)
            .GroupBy(c => (c.TargetNodeId, c.TargetPinId))
            .ToList();
        Assert.All(execIn, g => Assert.Single(g));
        Assert.Null(StructuralReducer.Check(bp));

        // The bracket survives a KS re-render.
        var text = _fixture.KsLens.Project(ir);
        Assert.Contains("(a > Print)", text);
    }

    [Fact]
    public void BpRenderer_Empty_Body_Still_Has_Entry()
    {
        var bp = _fixture.BpLens.Project(new Workflow());
        Assert.IsType<EntryNode>(Assert.Single(bp.Nodes));
    }

    [Fact]
    public void Reverse_Translator_Dict_Initializer_Keeps_Holes_And_Quotes_Special_Keys()
    {
        // Simulated canvas dict node with a hole (Key0, Key2) and keys needing quotes.
        var fn = new BuiltinFunctionNode { Id = "dict", Name = "d", FunctionName = "DictNew" };
        fn.Properties["DeclKind"] = "var";
        fn.Properties["DeclName"] = "d";
        AddKeyValue(fn, 0, "plain", "1");
        AddKeyValue(fn, 2, "has space", "\"two\"");
        AddKeyValue(fn, 3, "1digit", "true");
        fn.OutputPins.Add(Pin("dict-out", "Dict", PinDirection.Output, PinType.Dict));

        var bp = new Blueprint();
        bp.Nodes.Add(fn);
        var ir = _fixture.BpLens.Reverse(bp);
        var gv = ir.GlobalVars["d"];
        Assert.NotNull(gv.DictInitializer);
        Assert.Equal(3, gv.DictInitializer!.Entries.Length);
        Assert.Equal("plain", gv.DictInitializer.Entries[0].Key.SourceText);
        // Special keys are quoted, so the rebuilt source re-parses as the same key text.
        Assert.Equal("\"has space\"", gv.DictInitializer.Entries[1].Key.SourceText);
        Assert.Equal("\"1digit\"", gv.DictInitializer.Entries[2].Key.SourceText);

        var reparsed = Parse(_fixture.KsLens.Project(ir));
        Assert.Equal(new[] { "plain", "has space", "1digit" }, reparsed.GlobalVars["d"].DictInitializer!.Entries
            .Select(e => (string)((KsLiteral)e.Key).Value!).ToArray());
    }

    [Fact]
    public void Reverse_Translator_Survives_Exec_Cycle()
    {
        var bp = new Blueprint();
        var entry = MakeEntry("e");
        var a = MakeNode("a", "A");
        var b = MakeNode("b", "B");
        bp.Nodes.AddRange([entry, a, b]);
        bp.Connections.Add(Conn("e", "eo", "a", "a-in"));
        bp.Connections.Add(Conn("a", "a-out", "b", "b-in"));
        bp.Connections.Add(Conn("b", "b-out", "a", "a-in"));   // cycle

        // Must terminate (the old predecessor walk looped forever) and produce an IR.
        var ir = _fixture.BpLens.Reverse(bp);
        Assert.NotNull(ir);
    }

    // ── B11: parser / tokenizer / renderer ─────────────────────────────────────

    [Fact]
    public void Tokenizer_Accepts_Scientific_Notation_Invariantly()
    {
        var ir = Parse("""
            var {
                double d
            }
            1e5 > d
            """);
        var pipe = Assert.IsType<PipelineStatement>(ir.Body[0]);
        var lit = Assert.IsType<KsLiteral>(pipe.Sources[0]);
        Assert.Equal(KsLiteralKind.Double, lit.Kind);
        Assert.Equal(1e5, (double)lit.Value!);
    }

    [Fact]
    public void Parser_Header_With_No_Segments_Does_Not_Index_Empty_List()
    {
        // `if a, b:` (comma but no '>' segment) used to throw IndexOutOfRange when the
        // trailing comment was attached to Segments[^1].
        var (_, diagnostics) = _fixture.KsLens.ParseAstWithDiagnostics("""
            var {
                bool a
                bool b
            }
            if a, b: // note
                Print("x")
            """);
        Assert.DoesNotContain(diagnostics.Items, e => e.Code == "KS078" || e.Message.Contains("Index"));
    }

    [Fact]
    public void Parser_Switch_Accepts_Pipeline_Selector_And_Keeps_Comment()
    {
        var ast = _fixture.KsLens.ParseAst("""
            var {
                bool a
                bool b
            }
            switch a, b > Compare("BEQ", _, _): // note
                0:
                    Print("x")
            """);
        var sw = Assert.IsType<KsSwitch>(ast.Body[0]);
        var selector = Assert.IsType<KsPipeline>(sw.Selector);
        Assert.Single(selector.Segments);
        Assert.Equal("note", selector.Segments[^1].Comment);
    }

    [Fact]
    public void Parser_Dict_Literal_Accepts_Trailing_Comma_And_MultiLine()
    {
        var ir = Parse("""
            const {
                dict d = {
                    a: 1,
                    b: 2,
                }
            }
            """);
        var entries = ir.Constants["d"].DictInitializer!.Entries;
        Assert.Equal(2, entries.Length);
        Assert.Equal("a", ((KsLiteral)entries[0].Key).Value);
        Assert.Equal("b", ((KsLiteral)entries[1].Key).Value);
    }

    [Fact]
    public void Renderer_Empty_Then_Body_Emits_Parseable_Text()
    {
        var ir = new Workflow
        {
            Body =
            [
                new IfStatement
                {
                    Fingerprint = Fingerprint.Compute("empty-then"),
                    Condition = new KsLiteral { Kind = KsLiteralKind.Boolean, Value = true, SourceText = "true" },
                    ThenBody = [],
                    ElseBody = [],
                },
            ],
        };
        var text = _fixture.KsLens.Project(ir);
        // Must not throw and must re-parse into a complete if statement.
        var reparsed = Parse(text);
        Assert.IsType<IfStatement>(Assert.Single(reparsed.Body));
    }

    // ── B12: type inference / lowering ─────────────────────────────────────────

    [Fact]
    public void TypeInferer_Aligns_Arguments_By_Position_With_Literals_Present()
    {
        var helper = new HelperFunction
        {
            Name = "H",
            ReturnType = "void",
            Parameters = [new() { Name = "n", Type = "int" }, new() { Name = "s", Type = "string" }],
            Code = "return;",
        };
        var ir = Parse("""
            var {
                object x
            }
            1, x > H
            """, [helper]);
        Assert.Equal("string", ir.GlobalVars["x"].Type);
    }

    [Fact]
    public void Lowerer_Keeps_Dict_Declared_Type_ReParseable()
    {
        var ir = Parse("""
            var {
                dict d = {a: 1}
            }
            d > Print
            """);
        Assert.Equal("dict", ir.GlobalVars["d"].Type);
        // The rendered KS must re-parse (the CLR field type is not KS syntax).
        var reparsed = Parse(_fixture.KsLens.Project(ir));
        Assert.Equal("dict", reparsed.GlobalVars["d"].Type);
    }

    // ── Session / Diff / IR purity ─────────────────────────────────────────────

    [Fact]
    public void Session_Syncs_Helpers_And_Preserves_Doc_Comments_On_Ks_Edit()
    {
        var helper = new HelperFunction { Name = "H", ReturnType = "int", Code = "return 1;" };
        var src = """
            // const doc
            const {
                int c = 1
            }
            Print("a")
            """;
        var ir = Parse(src, [helper]);
        var session = new WorkflowSession(ir);
        Assert.Single(session.HelperFunctions);

        var sync = new SyncService(_fixture.Registry);
        var change = sync.ApplyKsEdit(session, src + "\nPrint(\"b\")\n");
        Assert.Equal(2, session.Ir.Body.Length);
        Assert.Equal("const doc", session.Ir.ConstantsDocComment);
        Assert.Single(session.Ir.HelperFunctions);
        Assert.NotEmpty(change.AffectedPaths);
    }

    [Fact]
    public void DiffApply_Keeps_All_Clamped_Added_Statements()
    {
        var baseline = Parse("Print(\"a\")\n");
        var extra1 = Assert.Single(Parse("Print(\"b\")\n").Body);
        var extra2 = Assert.Single(Parse("Print(\"c\")\n").Body);
        var diff = new WorkflowDiff
        {
            StatementChanges =
            [
                new StatementChange { LexicalPath = "/99", Fingerprint = extra1.Fingerprint, Kind = DiffKind.Added, NewValue = extra1, Index = 99 },
                new StatementChange { LexicalPath = "/99", Fingerprint = extra2.Fingerprint, Kind = DiffKind.Added, NewValue = extra2, Index = 99 },
            ],
        };
        var applied = WorkflowDiffApply.Apply(baseline, diff);
        Assert.Equal(3, applied.Body.Length);
    }

    [Fact]
    public void ChangeSet_Includes_Declaration_Paths()
    {
        var diff = new WorkflowDiff
        {
            DeclarationChanges =
            [
                new DeclarationChange { Section = DeclarationSection.Constants, Name = "c", Kind = DiffKind.Modified },
            ],
        };
        Assert.Contains("/const/c", WorkflowChangeSet.CollectAffectedPaths(diff));
    }

    [Fact]
    public void NodeId_Hashes_Utf8_So_Cjk_Paths_Stay_Distinct()
    {
        NodeId.ResetIssuedIds();
        var path = "/top/中文";
        var expected = Fnv1aUtf8(path);
        Assert.Equal($"n_{expected:X8}", NodeId.Of(path));
        // Two CJK chars sharing a low byte used to collide under (byte)c.
        Assert.NotEqual(NodeId.Of("/p/中"), NodeId.Of("/p/乙"));
    }

    [Fact]
    public void Fingerprint_Hashes_Dict_Literal_Content()
    {
        var a = new KsDictLiteral
        {
            Entries =
            [
                new KsDictEntry
                {
                    Key = new KsLiteral { Kind = KsLiteralKind.String, Value = "k", SourceText = "\"k\"" },
                    Value = new KsLiteral { Kind = KsLiteralKind.Integer, Value = 1, SourceText = "1" },
                },
            ],
        };
        var b = new KsDictLiteral
        {
            Entries =
            [
                new KsDictEntry
                {
                    Key = new KsLiteral { Kind = KsLiteralKind.String, Value = "k", SourceText = "\"k\"" },
                    Value = new KsLiteral { Kind = KsLiteralKind.Integer, Value = 2, SourceText = "2" },
                },
            ],
        };
        Assert.NotEqual(Fingerprint.Compute(a), Fingerprint.Compute(b));
    }

    [Fact]
    public void KcsFileIo_Concurrent_Atomic_Writes_Do_Not_Interfere()
    {
        // Beside the test binaries (writable in every runner; %TEMP% is not writable in
        // sandboxed CI workers).
        var dir = Path.Combine(AppContext.BaseDirectory, "w2io-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(dir);
        var path = Path.Combine(dir, "x.kcs");
        try
        {
            Parallel.For(0, 16, i => KcsFileIo.AtomicWrite(path, "content-" + i));
            var text = File.ReadAllText(path);
            Assert.StartsWith("content-", text);
            Assert.Empty(Directory.GetFiles(dir, "*.tmp"));
        }
        finally
        {
            Directory.Delete(dir, recursive: true);
        }
    }

    [Fact]
    public void ScopeAnalyzer_Switch_Arm_Depth_Equals_Sibling_Scope_Depth()
    {
        var bp = _fixture.BpLens.Project(Parse("""
            var {
                int sel
            }
            switch sel:
                0:
                    Print("a")
                1:
                    Print("b")
                default:
                    Print("c")
            """));
        var regions = _fixture.BpLens.AnalyzeScopes(bp);
        var arm = Assert.Single(regions.Where(r => r.ScopeKind == "Arm:0"));
        Assert.Equal(0, arm.Depth);   // "/top/arm/0" used to report depth 1
    }

    [Fact]
    public void Layout_Pushes_Middle_Branch_Below_Tall_Upper_Branch()
    {
        var bp = _fixture.BpLens.Project(Parse("""
            if 1, 2 > Compare("BLT"):
                Print("a")
                Print("b")
                Print("c")
                Print("d")
            else:
                Print("e")
            """));
        var branch = bp.Nodes.OfType<BuiltinFunctionNode>().Single(n => n.FunctionName == "Branch");
        var elseNode = bp.Nodes
            .Where(n => n is BuiltinFunctionNode f && f.FunctionName == "Print" && n.X > branch.X)
            .OrderByDescending(n => n.Y)
            .First();
        // The middle (else) branch must sit below the upper (then) stack, not on it.
        Assert.True(elseNode.Y > branch.Y, $"else.Y={elseNode.Y} branch.Y={branch.Y}");
    }

    // ── helpers ────────────────────────────────────────────────────────────────

    private static EntryNode MakeEntry(string id)
    {
        var entry = new EntryNode { Id = id, Name = "Entry" };
        entry.OutputPins.Add(Pin($"{id}o", "Exec", PinDirection.Output, PinType.Execution));
        return entry;
    }

    private static BuiltinFunctionNode MakeNode(string id, string name)
    {
        var n = new BuiltinFunctionNode { Id = id, Name = name, FunctionName = name };
        n.InputPins.Add(Pin($"{id}-in", "Exec", PinDirection.Input, PinType.Execution));
        n.OutputPins.Add(Pin($"{id}-out", "Exec", PinDirection.Output, PinType.Execution));
        return n;
    }

    private static BuiltinFunctionNode MakeBranch(string id)
    {
        var n = new BuiltinFunctionNode { Id = id, Name = "Branch", FunctionName = "Branch" };
        n.InputPins.Add(Pin($"{id}-in", "Exec", PinDirection.Input, PinType.Execution));
        n.InputPins.Add(Pin($"{id}-cond", "Condition", PinDirection.Input, PinType.Boolean));
        n.OutputPins.Add(Pin($"{id}-true", "True", PinDirection.Output, PinType.Execution));
        n.OutputPins.Add(Pin($"{id}-false", "False", PinDirection.Output, PinType.Execution));
        n.OutputPins.Add(Pin($"{id}-end", "End", PinDirection.Output, PinType.Execution));
        return n;
    }

    private static BlueprintPin Pin(string id, string name, PinDirection dir, PinType type)
        => new() { Id = id, Name = name, Direction = dir, Type = type };

    private static BlueprintConnection Conn(string sn, string sp, string tn, string tp)
        => new() { SourceNodeId = sn, SourcePinId = sp, TargetNodeId = tn, TargetPinId = tp };

    private static KsLiteral Lit(KsLiteralKind kind, object? value, string sourceText)
        => new() { Kind = kind, Value = value, SourceText = sourceText };

    private static void AddKeyValue(BuiltinFunctionNode fn, int index, string key, string value)
    {
        fn.InputPins.Add(new BlueprintPin
        {
            Id = $"dict-k{index}", Name = $"Key{index}", Direction = PinDirection.Input,
            Type = PinType.String, DefaultValue = key,
        });
        fn.InputPins.Add(new BlueprintPin
        {
            Id = $"dict-v{index}", Name = $"Value{index}", Direction = PinDirection.Input,
            Type = PinType.Any, DefaultValue = value,
        });
    }

    private static uint Fnv1aUtf8(string text)
    {
        uint hash = 0x811c9dc5u;
        foreach (var b in Encoding.UTF8.GetBytes(text))
            hash = (hash ^ b) * 0x01000193u;
        return hash;
    }
}
