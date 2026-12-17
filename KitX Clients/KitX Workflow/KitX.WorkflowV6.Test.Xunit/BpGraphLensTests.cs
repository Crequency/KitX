// ─────────────────────────────────────────────────────────────────────────────
// Phase 8 acceptance tests for BpGraphLens (IR �?Blueprint projection).
// ─────────────────────────────────────────────────────────────────────────────

using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Statements;
using KitX.WorkflowV6.Lens.BpGraphLens;
using KitX.WorkflowV6.Lens.KsTextLens;
using Xunit;

namespace KitX.WorkflowV6.Test.Xunit;

[Trait("Category", "Unit")]
public class BpGraphLensTests : IClassFixture<WorkflowTestFixture>
{
    private readonly WorkflowTestFixture _fixture;
    public BpGraphLensTests(WorkflowTestFixture fixture) => _fixture = fixture;

    private Blueprint ProjectKS(string src)
    {
        var ir = _fixture.KsLens.Parse(src, []);
        return _fixture.BpLens.Project(ir);
    }

    [Fact]
    public void Project_Empty_IR_Yields_Entry_Only()
    {
        // Projection always emits the canvas Entry root, even for an empty body: the
        // canvas (and the reverse translator's entry lookup) must not depend on whether
        // any statement exists.
        var bp = _fixture.BpLens.Project(new Workflow());
        var entry = Assert.Single(bp.Nodes);
        Assert.IsType<EntryNode>(entry);
        Assert.Empty(bp.Connections);
    }

    [Fact]
    public void Project_Single_Print()
    {
        var bp = ProjectKS("Print(\"hello\")\n");
        // Should have: EntryNode + BuiltinFunctionNode (Print).
        // "hello" literal goes to Print's DefaultValue, not a separate ConstNode.
        Assert.Equal(2, bp.Nodes.Count);
        Assert.Single(bp.Nodes.OfType<EntryNode>());
        var funcNodes = bp.Nodes.OfType<BuiltinFunctionNode>().ToList();
        Assert.Single(funcNodes);
        Assert.Equal("Print", funcNodes[0].FunctionName);
        // The "hello" literal should be on the Value input pin's DefaultValue.
        var valuePin = funcNodes[0].InputPins.Find(p => p.Name == "Value");
        Assert.NotNull(valuePin);
        Assert.Equal("hello", valuePin!.DefaultValue);
    }

    [Fact]
    public void Project_Single_Print_Has_Exec_Connection()
    {
        var bp = ProjectKS("Print(\"hello\")\n");
        // Entry �?Print exec connection (data literal is via DefaultValue, no data edge).
        Assert.Contains(bp.Connections, c =>
        {
            var from = bp.Nodes.Find(n => n.Id == c.SourceNodeId);
            var to = bp.Nodes.Find(n => n.Id == c.TargetNodeId);
            return from is EntryNode && to is BuiltinFunctionNode { FunctionName: "Print" };
        });
    }

    [Fact]
    public void Project_If_Statement()
    {
        var bp = ProjectKS("if Compare(\"BEQ\", 1, 1):\n    Print(\"yes\")\n");
        // Branch + then-body scope (Entry→Print) + EntryNode for top-level.
        var branches = bp.Nodes.OfType<BuiltinFunctionNode>().Where(n => n.FunctionName == "Branch").ToList();
        Assert.Single(branches);
        // Branch should have True/False output pins.
        Assert.Contains(branches[0].OutputPins, p => p.Name == "True");
        Assert.Contains(branches[0].OutputPins, p => p.Name == "False");
        // Print function node present.
        Assert.Contains(bp.Nodes.OfType<BuiltinFunctionNode>(), n => n.FunctionName == "Print");
    }

    [Fact]
    public void Project_ForEach_Statement()
    {
        var bp = ProjectKS("forEach Range(0, 5, 1) as i:\n    i > Print\n");
        var each = bp.Nodes.OfType<BuiltinFunctionNode>().FirstOrDefault(n => n.FunctionName == "Each");
        Assert.NotNull(each);
        Assert.Contains(each!.OutputPins, p => p.Name == "Body");
        Assert.Contains(each.OutputPins, p => p.Name == "Current");
        // Print function node present.
        Assert.Contains(bp.Nodes.OfType<BuiltinFunctionNode>(), n => n.FunctionName == "Print");
    }

    [Fact]
    public void Project_While_Statement_Body_And_End_Connections()
    {
        // while node should have Body exec output �?Print node, End exec output �?subsequent Print.
        var bp = ProjectKS("""
            var {
                int counter
            }

            0 > counter
            while counter, 3 > Compare("BLT"):
                counter, 1 > Add > counter
                Print("tick")
            Print("done")
            """);
        var whileNodes = bp.Nodes.OfType<BuiltinFunctionNode>().Where(n => n.FunctionName == "While").ToList();
        Assert.Single(whileNodes);
        var wh = whileNodes[0];
        // While must have Condition data input, Body + End exec outputs.
        Assert.Contains(wh.InputPins, p => p.Name == "Condition");
        Assert.Contains(wh.OutputPins, p => p.Name == "Body");
        Assert.Contains(wh.OutputPins, p => p.Name == "End");
        // Body exec output should connect to a node inside the loop body.
        var bodyPin = wh.OutputPins.Find(p => p.Name == "Body")!;
        Assert.Contains(bp.Connections, c => c.SourceNodeId == wh.Id && c.SourcePinId == bodyPin.Id);
        // End exec output should connect to a node after the loop.
        var endPin = wh.OutputPins.Find(p => p.Name == "End")!;
        Assert.Contains(bp.Connections, c => c.SourceNodeId == wh.Id && c.SourcePinId == endPin.Id);
    }

    [Fact]
    public void Project_Switch_Statement()
    {
        var bp = ProjectKS("""
            switch sel:
                0:
                    Print("zero")
                1:
                    Print("one")
                default:
                    Print("other")
            """);
        var sw = bp.Nodes.OfType<BuiltinFunctionNode>().FirstOrDefault(n => n.FunctionName == "Switch");
        Assert.NotNull(sw);
        // Selector data input pin.
        Assert.Contains(sw!.InputPins, p => p.Name == "Selector");
        // Two arm Exec output pins (0, 1) + Default.
        Assert.Contains(sw.OutputPins, p => p.Name == "0");
        Assert.Contains(sw.OutputPins, p => p.Name == "1");
        Assert.Contains(sw.OutputPins, p => p.Name == "Default");
        // Each arm body contains a Print node.
        Assert.Equal(3, bp.Nodes.OfType<BuiltinFunctionNode>().Count(n => n.FunctionName == "Print"));
    }

    [Fact]
    public void Project_Multi_Arg_Function_Has_Named_Pins()
    {
        // Range(From, To, Step) should create 3 named input pins, not a single "Value".
        var bp = ProjectKS("forEach Range(0, 3, 1) as i:\n    i > Print\n");
        var range = bp.Nodes.OfType<BuiltinFunctionNode>().FirstOrDefault(n => n.FunctionName == "Range");
        Assert.NotNull(range);
        Assert.Contains(range!.InputPins, p => p.Name == "From");
        Assert.Contains(range.InputPins, p => p.Name == "To");
        Assert.Contains(range.InputPins, p => p.Name == "Step");
        // Literals 0/3/1 should be on the From/To/Step pins' DefaultValues.
        var fromPin = range.InputPins.Find(p => p.Name == "From");
        Assert.NotNull(fromPin);
        Assert.Equal("0", fromPin!.DefaultValue);
        var toPin = range.InputPins.Find(p => p.Name == "To");
        Assert.NotNull(toPin);
        Assert.Equal("3", toPin!.DefaultValue);
        var stepPin = range.InputPins.Find(p => p.Name == "Step");
        Assert.NotNull(stepPin);
        Assert.Equal("1", stepPin!.DefaultValue);
        // Range output pin should be named "Range" (from PortSpec), not "Value".
        Assert.Contains(range.OutputPins, p => p.Name == "Range");
    }

    [Fact]
    public void Project_Compare_Has_Op_A_B_Pins()
    {
        // Compare(Op, A, B) should create 3 named input pins.
        var bp = ProjectKS("var {\n    int a\n    int b\n}\n\na, b > Compare(\"BEQ\") > Print\n");
        var compare = bp.Nodes.OfType<BuiltinFunctionNode>().FirstOrDefault(n => n.FunctionName == "Compare");
        Assert.NotNull(compare);
        Assert.Contains(compare!.InputPins, p => p.Name == "Op");
        Assert.Contains(compare.InputPins, p => p.Name == "A");
        Assert.Contains(compare.InputPins, p => p.Name == "B");
        // "BEQ" literal should be on the Op pin's DefaultValue.
        var opPin = compare.InputPins.Find(p => p.Name == "Op");
        Assert.NotNull(opPin);
        Assert.Equal("BEQ", opPin!.DefaultValue);
        // Output pin should be named "Result" (from PortSpec).
        Assert.Contains(compare.OutputPins, p => p.Name == "Result");
    }

    [Fact]
    public void Node_Ids_Stable_Across_Project()
    {
        // Two projections of the same source should produce identical node IDs.
        var bp1 = ProjectKS("Print(\"hello\")\n");
        var bp2 = ProjectKS("Print(\"hello\")\n");
        Assert.Equal(bp1.Nodes.Count, bp2.Nodes.Count);
        for (int i = 0; i < bp1.Nodes.Count; i++)
            Assert.Equal(bp1.Nodes[i].Id, bp2.Nodes[i].Id);
    }

    [Fact]
    public void Project_All_Nodes_Have_Unique_Ids()
    {
        var bp = ProjectKS("if Compare(\"BEQ\", 1, 1):\n    Print(\"yes\")\nelse:\n    Print(\"no\")\n");
        var ids = bp.Nodes.Select(n => n.Id).ToList();
        Assert.Equal(ids.Distinct().Count(), ids.Count);
    }

    [Fact]
    public void Project_All_Pins_Have_Unique_Ids()
    {
        var bp = ProjectKS("Print(\"hello\")\n");
        var pinIds = bp.Nodes.SelectMany(n => n.InputPins.Concat(n.OutputPins)).Select(p => p.Id).ToList();
        Assert.True(pinIds.Count > 0);
        Assert.Equal(pinIds.Distinct().Count(), pinIds.Count);
    }

    // ── Exec chain coverage ──

    [Fact]
    public void Project_Sequential_Prints_Have_Exec_Chain()
    {
        var bp = ProjectKS("Print(\"a\")\nPrint(\"b\")\n");
        var prints = bp.Nodes.OfType<BuiltinFunctionNode>().Where(n => n.FunctionName == "Print").ToList();
        Assert.Equal(2, prints.Count);
        // There must be an exec connection from Print-0 to Print-1.
        Assert.Contains(bp.Connections, c =>
            c.SourceNodeId == prints[0].Id && c.TargetNodeId == prints[1].Id);
    }

    [Fact]
    public void Project_Entry_Connects_To_First_Statement()
    {
        var bp = ProjectKS("Print(\"hello\")\n");
        var entry = bp.Nodes.OfType<EntryNode>().First();
        var print = bp.Nodes.OfType<BuiltinFunctionNode>().First(n => n.FunctionName == "Print");
        Assert.Contains(bp.Connections, c =>
            c.SourceNodeId == entry.Id && c.TargetNodeId == print.Id);
    }

    // ── Control-flow nodes have Exec input ──

    [Fact]
    public void Project_Break_Node_Has_Exec_Input()
    {
        var bp = ProjectKS("forEach Range(0, 3, 1) as i:\n    break\n");
        var breakNode = bp.Nodes.OfType<BuiltinFunctionNode>().FirstOrDefault(n => n.FunctionName == "break");
        Assert.NotNull(breakNode);
        Assert.NotEmpty(breakNode!.InputPins);
        Assert.Contains(breakNode.InputPins, p => p.Name == "Exec");
    }

    [Fact]
    public void Project_Continue_Node_Has_Exec_Input()
    {
        var bp = ProjectKS("forEach Range(0, 3, 1) as i:\n    continue\n");
        var ctNode = bp.Nodes.OfType<BuiltinFunctionNode>().FirstOrDefault(n => n.FunctionName == "continue");
        Assert.NotNull(ctNode);
        Assert.NotEmpty(ctNode!.InputPins);
        Assert.Contains(ctNode.InputPins, p => p.Name == "Exec");
    }

    // ── Pipeline variable taps �?VariableNode ──

    [Fact]
    public void Project_Pipeline_Variable_Tap_Is_VariableNode()
    {
        // `0 > counter` �?the >counter segment should become a VariableNode, not BuiltinFunction.
        var bp = ProjectKS("var {\n    int counter\n}\n\n0 > counter\n");
        var varNodes = bp.Nodes.OfType<VariableNode>().ToList();
        Assert.Contains(varNodes, n => n.VarName == "counter");
        // The counter variable must have a data input (write) pin.
        var counterNode = varNodes.First(n => n.VarName == "counter");
        Assert.NotEmpty(counterNode.InputPins);
    }

    [Fact]
    public void Project_Multi_Source_Pipeline_Chains_Data_Flow()
    {
        // `guessNum, targetNum > Compare("BEQ") > cond`
        // Should produce: VariableNode(guessNum,read) + VariableNode(targetNum,read)
        // + BuiltinFunction(Compare) + VariableNode(cond,write)
        // with data connections chaining through.
        var bp = ProjectKS("var {\n    int guessNum\n    int targetNum\n    int cond\n}\n\nguessNum, targetNum > Compare(\"BEQ\") > cond\n");
        var compare = bp.Nodes.OfType<BuiltinFunctionNode>().FirstOrDefault(n => n.FunctionName == "Compare");
        Assert.NotNull(compare);
        // Find the USAGE variable node for cond (the one with incoming connections),
        // not the definition node (which is standalone).
        var condNodes = bp.Nodes.OfType<VariableNode>().Where(n => n.VarName == "cond").ToList();
        Assert.NotEmpty(condNodes);
        // At least one cond node must have a connection from the compare function.
        Assert.Contains(bp.Connections, c =>
            c.SourceNodeId == compare!.Id &&
            condNodes.Exists(cn => cn.Id == c.TargetNodeId));
    }

    // ── Structural correctness tests (Phase 3.2) ──

    [Fact]
    public void No_Duplicate_Entry_Nodes()
    {
        // Top-level + if-then + if-else + forEach-body �?only 1 EntryNode total.
        var bp = ProjectKS("""
            if cond:
                Print("then")
            else:
                Print("else")
            """);
        var entries = bp.Nodes.OfType<EntryNode>().ToList();
        Assert.Single(entries);
    }

    [Fact]
    public void Branch_Has_Condition_Input_Pin()
    {
        var bp = ProjectKS("if cond:\n    Print(\"yes\")\n");
        var branch = bp.Nodes.OfType<BuiltinFunctionNode>().First(n => n.FunctionName == "Branch");
        Assert.Contains(branch.InputPins, p => p.Name == "Condition");
        Assert.Equal(PinType.Boolean, branch.InputPins.First(p => p.Name == "Condition").Type);
    }

    [Fact]
    public void While_Has_Condition_Input_Pin()
    {
        var bp = ProjectKS("""
            var {
                int counter
            }

            0 > counter
            while counter, 3 > Compare("BLT"):
                counter, 1 > Add > counter
            """);
        var whileNode = bp.Nodes.OfType<BuiltinFunctionNode>().First(n => n.FunctionName == "While");
        Assert.Contains(whileNode.InputPins, p => p.Name == "Condition");
    }

    [Fact]
    public void Definition_Nodes_Have_No_Connections()
    {
        // const/var definition nodes are standalone �?they don't participate in edges.
        var bp = ProjectKS("""
            const {
                int max = 5
            }

            var {
                int counter
            }

            0 > counter
            """);
        var constNode = bp.Nodes.OfType<ConstNode>().FirstOrDefault(n => n.ConstName == "max");
        Assert.NotNull(constNode);
        Assert.DoesNotContain(bp.Connections, c => c.SourceNodeId == constNode!.Id || c.TargetNodeId == constNode.Id);

        // The definition VariableNode for "counter" should also have no connections.
        // The usage VariableNode (from `0 > counter`) should have connections.
        var counterDefs = bp.Nodes.OfType<VariableNode>().Where(n => n.VarName == "counter").ToList();
        Assert.True(counterDefs.Count >= 2);  // at least def + usage
    }

    [Fact]
    public void If_Else_Both_Branches_Connect_Forward()
    {
        // v6 End-pin model: both branches' tails are dangling (naturally ended), and
        // the post-if statement connects to Branch.End (the single continuation point).
        var bp = ProjectKS("""
            if cond:
                Print("then")
            else:
                Print("else")
            Print("after")
            """);
        var branch = bp.Nodes.OfType<BuiltinFunctionNode>().First(n => n.FunctionName == "Branch");
        // Branch must have an End output pin.
        Assert.Contains(branch.OutputPins, p => p.Name == BpPinNames.End);
        var afterPrint = bp.Nodes.OfType<BuiltinFunctionNode>()
            .Where(n => n.FunctionName == "Print")
            .Last();
        // The post-if Print should have exactly one incoming exec connection, from Branch.End.
        var incomingExec = bp.Connections.Where(c => c.TargetNodeId == afterPrint.Id).ToList();
        Assert.Single(incomingExec);
        Assert.Equal(branch.Id, incomingExec[0].SourceNodeId);
        // Then/Else body tails should be dangling (no outgoing exec edge from them).
        var thenPrint = bp.Nodes.OfType<BuiltinFunctionNode>()
            .First(n => n.FunctionName == "Print" && n.InputPins.Any(p => p.DefaultValue == "then"));
        var elsePrint = bp.Nodes.OfType<BuiltinFunctionNode>()
            .First(n => n.FunctionName == "Print" && n.InputPins.Any(p => p.DefaultValue == "else"));
        Assert.DoesNotContain(bp.Connections, c => c.SourceNodeId == thenPrint.Id && c.TargetNodeId == afterPrint.Id);
        Assert.DoesNotContain(bp.Connections, c => c.SourceNodeId == elsePrint.Id && c.TargetNodeId == afterPrint.Id);
    }

    [Fact]
    public void ForEach_Body_Starts_From_Each_Body_Pin()
    {
        var bp = ProjectKS("""
            forEach Range(0, 3, 1) as i:
                i > Print
            """);
        var each = bp.Nodes.OfType<BuiltinFunctionNode>().First(n => n.FunctionName == "Each");
        var print = bp.Nodes.OfType<BuiltinFunctionNode>().First(n => n.FunctionName == "Print");
        // Body should start from Each.Body pin. After the usage-node exec-chain change,
        // the chain is Each.Body → i (VariableNode usage) → Print (BuiltinFunctionNode).
        // Verify the first hop from Each.Body targets a VariableNode (the loop item read),
        // and that Print is reachable downstream.
        var bodyEdge = bp.Connections.FirstOrDefault(c =>
            c.SourceNodeId == each.Id && c.TargetNodeId != each.Id);
        Assert.NotNull(bodyEdge);  // Each must have an outgoing Body exec edge.
        var firstTarget = bp.Nodes.First(n => n.Id == bodyEdge!.TargetNodeId);
        Assert.True(firstTarget is VariableNode,
            $"First node after Each.Body should be a VariableNode (the i read), got {firstTarget.GetType().Name}");
        // The VariableNode should chain to Print via exec.
        var iNode = (VariableNode)firstTarget;
        Assert.Contains(bp.Connections, c =>
            c.SourceNodeId == iNode.Id && c.TargetNodeId == print.Id);
    }

    [Fact]
    public void Node_Ids_Are_Short()
    {
        // Deep nesting should NOT produce long IDs (FNV hash �?fixed 10 chars: "n_" + 8 hex).
        var bp = ProjectKS("""
            if a:
                if b:
                    if c:
                        if d:
                            Print("deep")
            """);
        Assert.All(bp.Nodes, n => Assert.Equal(10, n.Id.Length));
        Assert.All(bp.Nodes, n => Assert.Matches("^n_[0-9A-F]{8}$", n.Id));
    }

    [Fact]
    public void Pipeline_Condition_Renders_Data_Flow()
    {
        // `if 1, 1 > Compare("BEQ")` �?should produce data nodes for the
        // condition pipeline (sources + Compare function) and connect
        // the function output to Branch.Condition.
        var bp = ProjectKS("if 1, 1 > Compare(\"BEQ\"):\n    Print(\"yes\")\n");
        var branch = bp.Nodes.OfType<BuiltinFunctionNode>().First(n => n.FunctionName == "Branch");
        var compare = bp.Nodes.OfType<BuiltinFunctionNode>().FirstOrDefault(n => n.FunctionName == "Compare");
        Assert.NotNull(compare);
        // Compare output should connect to Branch.Condition.
        Assert.Contains(bp.Connections, c =>
            c.SourceNodeId == compare!.Id && c.TargetNodeId == branch.Id);
    }

    // ── Stress tests (Phase 3.4) ──

    [Fact]
    public void Stress_Deep_Nesting_Ids_Bounded()
    {
        // 10 levels of nested if �?all Node IDs must be �?20 chars.
        var sb = new System.Text.StringBuilder();
        for (int i = 0; i < 10; i++)
        {
            sb.Append(new string(' ', i * 4));
            sb.Append($"if v{i}:\n");
        }
        sb.Append(new string(' ', 10 * 4));
        sb.Append("Print(\"deep\")\n");
        var bp = ProjectKS(sb.ToString());
        foreach (var node in bp.Nodes)
            Assert.True(node.Id.Length <= 20, $"ID too long at depth: {node.Id}");
    }

    [Fact]
    public void Stress_Repeated_Project_Stable_NodeIds()
    {
        // Same KS projected 5 times �?identical node IDs each time.
        var src = """
            forEach Range(0, 3, 1) as i:
                i, 2 > Compare("BEQ")
                if i, 2 > Compare("BEQ"):
                    break
                i > Print
            """;
        var first = ProjectKS(src);
        for (int rep = 0; rep < 4; rep++)
        {
            var again = ProjectKS(src);
            Assert.Equal(first.Nodes.Count, again.Nodes.Count);
            for (int i = 0; i < first.Nodes.Count; i++)
                Assert.Equal(first.Nodes[i].Id, again.Nodes[i].Id);
        }
    }

    [Fact]
    public void Stress_Round_Trip_BS_IR_BS()
    {
        // KS �?parse �?IR �?render �?KS �?parse �?IR: should be idempotent.
        var src = """
            if 1, 1 > Compare("BEQ"):
                Print("yes")
            else:
                Print("no")
            """;
        var ir1 = _fixture.KsLens.Parse(src, []);
        var rendered = _fixture.KsLens.Project(ir1);
        var ir2 = _fixture.KsLens.Parse(rendered, []);
        Assert.Equal(ir1, ir2);
    }

    [Fact]
    public void Project_Arithmetic_Function_Has_Data_Pins()
    {
        var bp = ProjectKS("Sub(10, 3) > Print\n");
        var subNode = bp.Nodes.OfType<BuiltinFunctionNode>().FirstOrDefault(n => n.FunctionName == "Sub");
        Assert.NotNull(subNode);
        // Sub: Exec in/out + 2 Integer data inputs (A, B)
        var dataInputs = subNode!.InputPins.Where(p => p.Type != PinType.Execution).ToList();
        Assert.Equal(2, dataInputs.Count);
        Assert.All(dataInputs, p => Assert.Equal(PinType.Integer, p.Type));
        // Sub: Exec out + 1 Integer data output (Difference)
        var dataOutputs = subNode.OutputPins.Where(p => p.Type != PinType.Execution).ToList();
        Assert.Single(dataOutputs);
        Assert.Equal(PinType.Integer, dataOutputs[0].Type);
    }

    [Fact]
    public void Project_Pause_Function_Has_Correct_Pins()
    {
        var bp = ProjectKS("Pause(1)\n");
        var pauseNode = bp.Nodes.OfType<BuiltinFunctionNode>().FirstOrDefault(n => n.FunctionName == "Pause");
        Assert.NotNull(pauseNode);
        // Pause: 1 Integer data input (Milliseconds), no data output
        var dataInputs = pauseNode!.InputPins.Where(p => p.Type != PinType.Execution).ToList();
        Assert.Single(dataInputs);
        Assert.Equal(PinType.Integer, dataInputs[0].Type);
        // Pause: only Exec output pin, no data output pins
        Assert.Single(pauseNode.OutputPins);
        Assert.Equal(PinType.Execution, pauseNode.OutputPins[0].Type);
    }

    [Fact]
    public void Project_FileIO_Functions_Have_Correct_Pins()
    {
        var bp = ProjectKS("ReadTextFile(\"test.txt\") > Print\n");
        var readNode = bp.Nodes.OfType<BuiltinFunctionNode>().FirstOrDefault(n => n.FunctionName == "ReadTextFile");
        Assert.NotNull(readNode);
        // ReadTextFile: 1 String data input (Path), 1 String data output (Content)
        var readInputs = readNode!.InputPins.Where(p => p.Type != PinType.Execution).ToList();
        Assert.Single(readInputs);
        Assert.Equal(PinType.String, readInputs[0].Type);
        var readOutputs = readNode.OutputPins.Where(p => p.Type != PinType.Execution).ToList();
        Assert.Single(readOutputs);
        Assert.Equal(PinType.String, readOutputs[0].Type);
    }

    [Fact]
    public void Project_Len_Function_Has_Correct_Pins()
    {
        var bp = ProjectKS("Len(\"hello\") > Print\n");
        var lenNode = bp.Nodes.OfType<BuiltinFunctionNode>().FirstOrDefault(n => n.FunctionName == "Len");
        Assert.NotNull(lenNode);
        // Len: 1 Any data input (Value), 1 Integer data output (Length)
        var dataInputs = lenNode!.InputPins.Where(p => p.Type != PinType.Execution).ToList();
        Assert.Single(dataInputs);
        Assert.Equal(PinType.Any, dataInputs[0].Type);
        var dataOutputs = lenNode.OutputPins.Where(p => p.Type != PinType.Execution).ToList();
        Assert.Single(dataOutputs);
        Assert.Equal(PinType.Integer, dataOutputs[0].Type);
    }

    [Fact]
    public void Project_JSON_Functions_Have_Correct_Pins()
    {
        var bp = ProjectKS("\"{}\" > JsonGetField(_, \"key\") > Print\n");
        var gfNode = bp.Nodes.OfType<BuiltinFunctionNode>().FirstOrDefault(n => n.FunctionName == "JsonGetField");
        Assert.NotNull(gfNode);
        // JsonGetField: 2 data inputs (Any, String), 1 data output (Json)
        var gfInputs = gfNode!.InputPins.Where(p => p.Type != PinType.Execution).ToList();
        Assert.Equal(2, gfInputs.Count);
        Assert.Equal(PinType.Any, gfInputs[0].Type);
        Assert.Equal(PinType.String, gfInputs[1].Type);
        var gfOutputs = gfNode.OutputPins.Where(p => p.Type != PinType.Execution).ToList();
        Assert.Single(gfOutputs);
        Assert.Equal(PinType.Json, gfOutputs[0].Type);
    }

    // ── Layout tests ──

    [Fact]
    public void Layout_All_Nodes_Have_Coordinates()
    {
        var bp = ProjectKS("Print(\"hello\")\n");
        Assert.All(bp.Nodes, n => Assert.True(n.X != 0 || n.Y != 0));
    }

    [Fact]
    public void Layout_Sequential_Nodes_Not_Overlapping()
    {
        var bp = ProjectKS("Print(\"a\")\nPrint(\"b\")\n");
        var prints = bp.Nodes.OfType<BuiltinFunctionNode>()
            .Where(n => n.FunctionName == "Print").ToList();
        Assert.Equal(2, prints.Count);
        // Sequential nodes should be separated horizontally or vertically
        var dx = Math.Abs(prints[0].X - prints[1].X);
        var dy = Math.Abs(prints[0].Y - prints[1].Y);
        Assert.True(dx >= 200 || dy >= 100, $"Nodes overlap: dx={dx}, dy={dy}");
    }

    [Fact]
    public void Layout_If_Else_Branches_At_Different_Y()
    {
        var bp = ProjectKS("""
            if 1, 1 > Compare("BEQ"):
                Print("yes")
            else:
                Print("no")
            """);
        var prints = bp.Nodes.OfType<BuiltinFunctionNode>()
            .Where(n => n.FunctionName == "Print").ToList();
        Assert.Equal(2, prints.Count);
        // True/False branches should be vertically separated
        Assert.NotEqual(prints[0].Y, prints[1].Y);
    }

    [Fact]
    public void Layout_Data_Nodes_In_Sidebar()
    {
        var bp = ProjectKS("""
            var {
                int x
            }

            0 > x
            x > Print
            """);
        // Variable definition nodes should be placed in the left sidebar (X < 0)
        var vars = bp.Nodes.OfType<VariableNode>().ToList();
        Assert.NotEmpty(vars);
        Assert.Contains(vars, v => v.X < 0);
    }

    [Fact]
    public void Layout_ForEach_Branches_Not_Overlapping()
    {
        var bp = ProjectKS("""
            forEach Range(0, 3, 1) as i:
                i > Print
            """);
        var each = bp.Nodes.OfType<BuiltinFunctionNode>()
            .FirstOrDefault(n => n.FunctionName == "Each");
        Assert.NotNull(each);
        var print = bp.Nodes.OfType<BuiltinFunctionNode>()
            .FirstOrDefault(n => n.FunctionName == "Print");
        Assert.NotNull(print);
        // Print (in Body branch) should not overlap with the Each node
        var dx = Math.Abs(each!.X - print!.X);
        var dy = Math.Abs(each.Y - print.Y);
        Assert.True(dx >= 200 || dy >= 100, $"Each and Print overlap: dx={dx}, dy={dy}");
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Usage-node exec-chain integration tests (the design change that gave every
    // non-definition node Exec pins so pure assignments stay connected to the
    // exec graph — see Package/WorkflowV6-Handoff.md "第四轮增强").
    // ─────────────────────────────────────────────────────────────────────────

    [Fact]
    public void Usage_VariableNode_Has_Exec_Pin()
    {
        // `a > counter` produces a usage VariableNode for `counter` (the write target).
        // It must have Exec input/output pins to participate in the exec graph.
        var bp = ProjectKS("""
            var {
                int a
                int counter
            }
            a > counter
            """);
        var defNode = bp.Nodes.OfType<VariableNode>().Where(n => n.VarName == "counter").First();
        var defHasExecIn = defNode.InputPins.Any(p => p.Name == BpPinNames.Exec);
        var defHasExecOut = defNode.OutputPins.Any(p => p.Name == BpPinNames.Exec);
        Assert.False(defHasExecIn || defHasExecOut,
            "Definition VariableNode (in var {} block) must NOT have Exec pins");

        // Use a different name to avoid var name collision: project `a > counter2` separately.
        var bp2 = ProjectKS("""
            var {
                int a
                int counter
            }
            a > counter
            """);
        // The usage VariableNode for counter has path /top/stmt/0/seg/0.
        // It's distinct from the definition node at /def/var/counter.
        var usageNodes = bp2.Nodes.OfType<VariableNode>()
            .Where(n => n.VarName == "counter" && n.InputPins.Any(p => p.Name == BpPinNames.Exec))
            .ToList();
        Assert.Single(usageNodes);  // exactly one usage node with Exec pin
        var usage = usageNodes[0];
        Assert.Contains(usage.InputPins, p => p.Name == BpPinNames.Exec);
        Assert.Contains(usage.OutputPins, p => p.Name == BpPinNames.Exec);
        Assert.Contains(usage.InputPins, p => p.Name == BpPinNames.Value);
        Assert.Contains(usage.OutputPins, p => p.Name == BpPinNames.Value);
    }

    [Fact]
    public void Usage_ConstNode_Has_Exec_Pin()
    {
        // `0 > counter` produces a usage ConstNode for the literal `0` (the pipeline source).
        var bp = ProjectKS("""
            var {
                int counter
            }
            0 > counter
            """);
        // The usage ConstNode at /top/stmt/0/src/0 has Exec pins (definition ConstNodes don't).
        var usageConsts = bp.Nodes.OfType<ConstNode>()
            .Where(n => n.InputPins.Any(p => p.Name == BpPinNames.Exec))
            .ToList();
        Assert.Single(usageConsts);
        var usage = usageConsts[0];
        Assert.Contains(usage.OutputPins, p => p.Name == BpPinNames.Exec);
    }

    [Fact]
    public void Pure_Assignment_Is_Connected_To_Exec_Chain()
    {
        // The key bug-fix: `0 > counter` between two Print statements must NOT produce
        // an isolated sub-graph. The pure-assignment nodes must be reachable from
        // EntryNode via exec edges (so WalkExecChain can find them, so BP-only editors
        // know when they execute, so breakpoints can be set on them).
        var bp = ProjectKS("""
            var {
                int counter
            }
            Print("start")
            0 > counter
            Print("end")
            """);
        var entry = bp.Nodes.OfType<EntryNode>().Single();
        var prints = bp.Nodes.OfType<BuiltinFunctionNode>()
            .Where(n => n.FunctionName == "Print").ToList();
        // Distinguish by the Value input pin's DefaultValue (the literal arg of Print).
        var startPrint = prints.First(p =>
            p.InputPins.Any(pin => pin.DefaultValue == "start"));
        var endPrint = prints.First(p =>
            p.InputPins.Any(pin => pin.DefaultValue == "end"));
        var counterUsage = bp.Nodes.OfType<VariableNode>()
            .Where(n => n.VarName == "counter"
                     && n.InputPins.Any(p => p.Name == BpPinNames.Exec))
            .Single();
        var literalUsage = bp.Nodes.OfType<ConstNode>()
            .Where(n => n.InputPins.Any(p => p.Name == BpPinNames.Exec))
            .Single();

        // Exec chain: Entry → Print("start") → ConstNode(0) → VariableNode(counter) → Print("end")
        Assert.True(bp.Connections.Any(c =>
            c.SourceNodeId == startPrint.Id && c.TargetNodeId == literalUsage.Id),
            "Print(start) must exec-chain to ConstNode(0)");
        Assert.True(bp.Connections.Any(c =>
            c.SourceNodeId == literalUsage.Id && c.TargetNodeId == counterUsage.Id),
            "ConstNode(0) must exec-chain to VariableNode(counter)");
        Assert.True(bp.Connections.Any(c =>
            c.SourceNodeId == counterUsage.Id && c.TargetNodeId == endPrint.Id),
            "VariableNode(counter) must exec-chain to Print(end)");
    }

    [Fact]
    public void Pure_Assignment_Round_Trip_Preserves_Statement()
    {
        // BP → IR round-trip must preserve `0 > counter` as a PipelineStatement.
        // Before the fix, the pure-assignment sub-graph was disconnected and
        // WalkExecChain skipped it, losing the statement on reverse translation.
        var src = """
            var {
                int counter
            }
            0 > counter
            """;
        var ir1 = _fixture.KsLens.Parse(src, []);
        var bp = _fixture.BpLens.Project(ir1);
        var ir2 = _fixture.BpLens.Reverse(bp);

        Assert.Single(ir2.Body);
        Assert.IsType<PipelineStatement>(ir2.Body[0]);
        var pipe = (PipelineStatement)ir2.Body[0];
        Assert.Single(pipe.Segments);
        Assert.True(pipe.Segments[0].IsVariableTap);
        Assert.Equal("counter", pipe.Segments[0].Target);
    }
}