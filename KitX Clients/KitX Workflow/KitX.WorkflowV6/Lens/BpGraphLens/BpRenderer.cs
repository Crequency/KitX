namespace KitX.WorkflowV6.Lens.BpGraphLens;

using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Ast;
using KitX.WorkflowV6.Ir.Statements;
using Serilog;

// ─────────────────────────────────────────────────────────────────────────────
// BpRenderer — structured IR → Blueprint graph data.
//
// v6.0 design (discussion notes §十二, refactoring plan Phase 2):
//   • ExecTail tracking — each statement consumes incoming exec tails and produces
//     new tails for the next statement. if/else merge both branches' tails.
//   • Single Entry — only top-level has an EntryNode; sub-scopes receive entry
//     tails from control-flow nodes' named output pins (True/False/Body).
//   • Variable def/use separation — const/var declarations produce standalone
//     definition nodes; pipeline usages produce separate VariableNode instances.
//   • Literal → DefaultValue — literal args inside function parens set the input
//     pin's DefaultValue instead of creating separate ConstNode + connection.
//   • Condition data input — Branch and While nodes get a Condition input pin;
//     the condition KsNode renders as a data source connected to this pin.
//   • NodeID = FNV-1a hash of path → short, deterministic, nesting-independent.
// ─────────────────────────────────────────────────────────────────────────────

internal sealed class BpRenderer
{
    private readonly BuiltinFunctionRegistry _registry;
    private readonly ILayoutService _layout;
    private Blueprint _bp = null!;

    /// <summary>Helper-function names from the IR — a bare helper call (`> CreateMemory`)
    /// must NOT be misread as a variable tap (registry only knows builtins).</summary>
    private readonly HashSet<string> _helperNames = new(StringComparer.Ordinal);

    /// <summary>const-block declaration names — a read reference to one of these renders
    /// as a VariableNode with VarKind=Const (read-only: no Value input pin, so a data edge
    /// into it — a write — is structurally impossible on the BP side).</summary>
    private readonly HashSet<string> _constNames = new(StringComparer.Ordinal);

    /// <summary>Helper metadata (name → definition) so BP nodes get one pin per parameter.</summary>
    private readonly Dictionary<string, KitX.Core.Contract.Workflow.HelperFunction> _helpersByName = new(StringComparer.Ordinal);

    /// <summary>
    /// The current statement's primary node — the node the exec chain enters (Branch/
    /// Each/While/Switch/control node, or the last function node of a pipeline). Set by
    /// each Render* method; read by <see cref="RenderStatement"/> to anchor the leading
    /// comment (GroupComment) and to attach the trailing comment. Save/restored across
    /// nested statements so sub-scope rendering never clobbers the parent's primary.
    /// </summary>
    private BlueprintNode? _currentPrimaryNode;

    /// <summary>Tracks which node + output pin is the current exec chain tail.</summary>
    private readonly record struct ExecTail(BlueprintNode Node, string OutputPin);

    /// <summary>
    /// Undirected DATA-edge adjacency, maintained incrementally as connections are added.
    /// <see cref="CollectDataComponent"/> used to rebuild this map by scanning every
    /// connection and every node (with an O(N) FirstOrDefault per edge) for EVERY
    /// statement — O(N^3) on a large workflow. Keeping it warm makes the component walk
    /// O(V+E) per statement and removes the scans entirely.
    /// </summary>
    private readonly Dictionary<string, HashSet<string>> _dataAdj = new(StringComparer.Ordinal);

    public BpRenderer(BuiltinFunctionRegistry registry, ILayoutService? layout = null)
    {
        _registry = registry;
        _layout = layout ?? new LayoutService();
    }

    public Blueprint Render(Workflow ir)
    {
        _bp = new Blueprint { Name = "Workflow" };

        _helperNames.Clear();
        _helpersByName.Clear();
        _constNames.Clear();
        _dataAdj.Clear();
        foreach (var name in ir.Constants.Keys)
            _constNames.Add(name);
        foreach (var h in ir.HelperFunctions)
        {
            if (!string.IsNullOrEmpty(h.Name))
            {
                _helperNames.Add(h.Name);
                _helpersByName[h.Name] = h;
            }
        }

        RenderDefinitions(ir);

        // The Entry node is part of the canvas contract for EVERY workflow, including an
        // empty body (an empty workflow still needs its root, and the reverse translator's
        // "find the entry" step must not depend on whether any statement follows).
        var entry = Add(new EntryNode { Name = "Entry" }, "/entry");
        SeedNodePins(entry);
        RenderScope(ir.Body, NodePath.Top, [new ExecTail(entry, BpPinNames.Exec)]);

        // Deterministic pin ids: projection is a pure function of the IR, so the same IR
        // must produce the same view — Guid ids broke that contract (a re-projection
        // produced a different graph, defeating view diffing and persisted selections).
        MakePinIdsDeterministic();

        _layout.Layout(_bp);

        // Re-emit BP-side detached (exec-unreachable) sub-graphs AFTER layout so their
        // stored coordinates are preserved verbatim (layout must not re-arrange them).
        // The snapshots are cloned — the projected blueprint is mutable canvas state and
        // must never share node/connection instances with the immutable IR.
        foreach (var graph in ir.DetachedGraphs)
        {
            foreach (var node in graph.Nodes)
            {
                var clone = DetachedGraphUtil.CloneNode(node);
                clone.Blueprint = _bp;
                _bp.Nodes.Add(clone);
            }
            foreach (var conn in graph.Connections)
                _bp.Connections.Add(DetachedGraphUtil.CloneConnection(conn));
        }

        return _bp;
    }

    // ── Definitions (standalone nodes, no connections) ──

    private void RenderDefinitions(Workflow ir)
    {
        // Definition nodes carry TWO value slots (2026-08-02):
        //   DefaultValue — the KS script's declaration initialiser, read-only on the BP
        //     side (the node's display falls back to it while the user value is empty).
        //   ConstValue / VarInitialValue — the USER value (empty by default), edited on
        //     the BP node and synced to the KS Variable Constants panel as an override.
        // The KS script text is never rewritten from the user value.
        foreach (var (name, c) in ir.Constants)
        {
            if (c.DictInitializer is not null)
            {
                RenderDictNewDefinition(name, "const", c.DictInitializer,
                    c.TrailingComment, c.LeadingComment, NodePath.DefConstOf(name));
                continue;
            }
            var node = Add(new ConstNode
            {
                Name = name,
                ConstName = name,
                ConstType = c.Type,
                DefaultValue = c.InitialValueExpression,
                IsDefinition = true,
                // 1:1 mapping: the row's inline comment lands on the definition node's
                // Comment field (read back as TrailingComment by the reverse translator).
                Comment = c.TrailingComment,
            }, NodePath.DefConstOf(name));
            SeedNodePins(node);
            EmitDeclLeadingComment(node, c.LeadingComment);
        }

        foreach (var (name, g) in ir.GlobalVars)
        {
            if (g.DictInitializer is not null)
            {
                RenderDictNewDefinition(name, "var", g.DictInitializer,
                    g.TrailingComment, g.LeadingComment, NodePath.DefVarOf(name));
                continue;
            }
            var node = Add(new VariableNode
            {
                Name = name,
                VarName = name,
                VarType = g.Type,
                VarKind = VariableKind.PubVar,
                DefaultValue = g.InitialValueExpression,
                IsDefinition = true,
                Comment = g.TrailingComment,
            }, NodePath.DefVarOf(name));
            SeedNodePins(node);
            EmitDeclLeadingComment(node, g.LeadingComment);
        }
    }

    /// <summary>
    /// Renders a dict declaration row (const/var block entry with a <c>{k: v}</c>
    /// initialiser) as a DictNew definition node: one Key/Value input pin pair per
    /// entry (scalar text in DefaultValue), a single Dict output pin, and NO Exec pins
    /// — definition semantics identical to the ConstNode/VariableNode definition nodes.
    /// The reverse translator folds the node back into a KsDictLiteral declaration.
    /// Not registered in BuiltinFunctionRegistry: this is a declaration shape, not an
    /// executable function.
    /// </summary>
    private void RenderDictNewDefinition(string name, string declKind,
        KsDictLiteral dictInit, string? trailingComment, string? leadingComment, string path)
    {
        var node = Add(new BuiltinFunctionNode
        {
            Name = name,
            FunctionName = "DictNew",
            Comment = trailingComment,
        }, path);
        node.Properties["DeclKind"] = declKind;
        node.Properties["DeclName"] = name;
        for (int i = 0; i < dictInit.Entries.Length; i++)
        {
            var entry = dictInit.Entries[i];
            var keyPin = MakePin($"Key{i}", PinDirection.Input, PinType.String);
            keyPin.DefaultValue = DictKeyToText(entry.Key);
            node.InputPins.Add(keyPin);
            var valuePin = MakePin($"Value{i}", PinDirection.Input, PinType.Any);
            valuePin.DefaultValue = DictValueToText(entry.Value);
            node.InputPins.Add(valuePin);
        }
        node.OutputPins.Add(MakePin("Dict", PinDirection.Output, PinType.Dict));
        EmitDeclLeadingComment(node, leadingComment);
    }

    /// <summary>
    /// Key pin text: the raw string value without quotes (reverse translation treats it
    /// as a string literal; round-trip equality is value-based, so the identifier/string
    /// key distinction is presentation-only).
    /// </summary>
    private static string DictKeyToText(KsNode key)
        => key is KsLiteral { Kind: KsLiteralKind.String } kl
            ? (kl.Value as string) ?? string.Empty
            : key.SourceText;

    /// <summary>
    /// Value pin text: the scalar literal's value in text form via the shared codec
    /// (bare value, invariant-culture numbers, bool lowercased, null as <c>null</c>).
    /// Strings carry no quotes — the reverse translator re-parses the text by type.
    /// </summary>
    private static string DictValueToText(KsNode value) => value switch
    {
        KsLiteral lit => KsScalarLiteralCodec.EncodeBareValue(lit),
        _ => "null",
    };

    /// <summary>
    /// Emits a GroupComment anchoring a declaration row's leading comment to its
    /// definition node (single-node anchor, mirroring the statement GroupComment
    /// pattern — the reverse translator reattaches it by AnchorNodeId).
    /// </summary>
    private void EmitDeclLeadingComment(BlueprintNode node, string? leading)
    {
        if (leading is { Length: > 0 })
        {
            _bp.GroupComments.Add(new BlueprintGroupComment
            {
                Comment = leading,
                AnchorNodeId = node.Id,
                NodeIds = [node.Id],
            });
        }
    }

    // ── Scope rendering ──

    private void RenderScope(ImmutableArray<Statement> body, string scopePath, List<ExecTail> entryTails)
    {
        var tails = entryTails;
        for (int i = 0; i < body.Length; i++)
            tails = RenderStatement(body[i], NodePath.Stmt(scopePath, i), tails);
    }

    /// <summary>Renders a sub-scope (if-then/else body, loop body). No Entry node.</summary>
    private List<ExecTail> RenderSubScope(ImmutableArray<Statement> body, string scopePath, List<ExecTail> entryTails)
    {
        var tails = entryTails;
        for (int i = 0; i < body.Length; i++)
            tails = RenderStatement(body[i], NodePath.Stmt(scopePath, i), tails);
        return tails;
    }

    private List<ExecTail> RenderStatement(Statement stmt, string path, List<ExecTail> prevTails)
    {
        var savedPrimary = _currentPrimaryNode;
        _currentPrimaryNode = null;

        var tails = stmt switch
        {
            PipelineStatement p => RenderPipelineStmt(p, path, prevTails),
            IfStatement iff => RenderIfElse(iff, path, prevTails),
            ForEachStatement fe => RenderForEach(fe, path, prevTails),
            WhileStatement ws => RenderWhile(ws, path, prevTails),
            SwitchStatement sw => RenderSwitch(sw, path, prevTails),
            BreakStatement => RenderCtrlNode("break", path, prevTails),
            ContinueStatement => RenderCtrlNode("continue", path, prevTails),
            _ => prevTails,
        };

        var primary = _currentPrimaryNode;
        _currentPrimaryNode = savedPrimary;

        if (primary is not null)
        {
            // Record the statement's leader (primary) node so the frontend can offer
            // group-comment anchoring on valid statement leaders (the reverse translator
            // reattaches leading comments by this node's id).
            _bp.StatementPrimaryNodeIds.Add(primary.Id);

            // Data subgraph: the connected component of DATA edges reachable from the
            // primary node. KS one line ⇔ one data subgraph; subgraphs never overlap —
            // cross-statement data edges do not exist (variable writes/reads are separate
            // usage nodes, control-flow data pins connect only their own statement's
            // subgraph, Each.Current is not wired). Every node in the component belongs
            // to THIS statement's primary (frontend snap target).
            var component = CollectDataComponent(primary);
            foreach (var id in component)
                _bp.StatementNodeToPrimary[id] = primary.Id;

            // The statement TrailingComment is attached to the LAST SOURCE node (parser
            // capture point A reads it back from the source list's final line) — NOT the
            // primary node, whose Comment is reserved for the last segment's inline
            // comment. This is done inside RenderPipelineStmt for pipelines; non-pipeline
            // statements (control flow) keep the trailing comment on the primary node.
            if (stmt is not PipelineStatement && stmt.TrailingComment is { Length: > 0 })
                primary.Comment = stmt.TrailingComment;

            // Emit a GroupComment anchoring the leading comment to this statement's data
            // subgraph. A statement with no data edges still keeps its primary node so the
            // dashed frame shows the node itself.
            if (stmt.LeadingComment is { Length: > 0 })
            {
                _bp.GroupComments.Add(new BlueprintGroupComment
                {
                    Comment = stmt.LeadingComment,
                    AnchorNodeId = primary.Id,
                    NodeIds = component.Count > 0 ? [.. component] : [primary.Id],
                });
            }
        }

        return tails;
    }

    /// <summary>
    /// Collects the connected component of data edges (undirected) reachable from the root
    /// node. Exec edges are excluded — the data subgraph is the pure data-flow region.
    /// Uses the incrementally maintained <see cref="_dataAdj"/> (O(V+E), no rescan).
    /// </summary>
    private HashSet<string> CollectDataComponent(BlueprintNode root)
    {
        var visited = new HashSet<string>(StringComparer.Ordinal) { root.Id };
        var queue = new Queue<string>();
        queue.Enqueue(root.Id);
        while (queue.Count > 0)
        {
            var id = queue.Dequeue();
            if (!_dataAdj.TryGetValue(id, out var neighbors)) continue;
            foreach (var n in neighbors)
                if (visited.Add(n))
                    queue.Enqueue(n);
        }
        return visited;
    }

    /// <summary>Records one data edge in the undirected adjacency used by component walks.</summary>
    private void RegisterDataEdge(string sourceNodeId, string targetNodeId)
    {
        if (!_dataAdj.TryGetValue(sourceNodeId, out var src)) _dataAdj[sourceNodeId] = src = new(StringComparer.Ordinal);
        src.Add(targetNodeId);
        if (!_dataAdj.TryGetValue(targetNodeId, out var tgt)) _dataAdj[targetNodeId] = tgt = new(StringComparer.Ordinal);
        tgt.Add(sourceNodeId);
    }

    private List<ExecTail> RenderCtrlNode(string name, string path, List<ExecTail> prevTails)
    {
        var node = AddCtrlNode(name, path);
        _currentPrimaryNode = node;
        ConnectExecTails(prevTails, node);
        return [];
    }

    // ── Pipeline rendering ──

    /// <summary>One pipeline segment as the shared renderer consumes it (IR Segment or KS AST segment).</summary>
    private readonly record struct SegmentSpec(
        string Target, ImmutableArray<KsNode> Args, bool IsVariableTap, string? Comment);

    private List<ExecTail> RenderPipelineStmt(PipelineStatement p, string path, List<ExecTail> prevTails)
    {
        // Bare call: Print("hello") — one source that is a KsCall, no segments. The call
        // node hangs on the statement path itself (not /src/0), matching the reverse
        // translator's bare-call canonical id.
        if (p.Segments.Length == 0 && p.Sources.Length == 1 && p.Sources[0] is KsCall call)
        {
            var func = AddBuiltin(call.MethodName, path);
            _currentPrimaryNode = func;
            WireCallArgs(func, call.Args, NodePath.Args(path));
            ConnectExecTails(prevTails, func);
            // Bare call: the trailing comment lands on the single function node
            // (there is no source node; the reverse translator reads it back here).
            if (p.TrailingComment is { Length: > 0 } && func.Comment is null)
                func.Comment = p.TrailingComment;
            return [new ExecTail(func, BpPinNames.Exec)];
        }

        var specs = new SegmentSpec[p.Segments.Length];
        for (int i = 0; i < p.Segments.Length; i++)
        {
            var seg = p.Segments[i];
            specs[i] = new SegmentSpec(seg.Target, seg.Arguments, seg.IsVariableTap, seg.Comment);
        }

        var (lastNode, _) = RenderPipelineCore(
            p.Sources, specs, p.TrailingComment, path, prevTails);

        if (lastNode is not null)
        {
            _currentPrimaryNode = lastNode;
            return [new ExecTail(lastNode, BpPinNames.Exec)];
        }

        // No sources and no segments — should be unreachable (Parser rejects bare
        // expressions via KS053), but keep the safety net for direct IR construction.
        return prevTails;
    }

    /// <summary>
    /// Single implementation of pipeline rendering shared by statement pipelines and
    /// condition/source pipelines (they had drifted apart: the condition copy missed the
    /// multi-segment source wiring, the statement copy missed the bracket-source exec
    /// rule, and each had its own 90 lines to keep in sync).
    ///
    /// Threads every source and segment into the exec chain in left-to-right order, then
    /// wires data: all sources feed the first segment, each later segment consumes the
    /// preceding segment's value. A bracketed pipeline source (<c>(a &gt; F)</c>) is
    /// rendered recursively and its LAST node becomes the source — with the recursive call
    /// doing the exec threading, so the outer loop does not add a second exec input
    /// (KS102) or leave the inner sources unreachable (KS100).
    /// </summary>
    private (BlueprintNode? Last, List<BlueprintNode> Sources) RenderPipelineCore(
        ImmutableArray<KsNode> sources, IReadOnlyList<SegmentSpec> segments,
        string? trailingComment, string path, List<ExecTail> entryTails)
    {
        BlueprintNode? lastNode = null;
        var sourceNodes = new List<BlueprintNode>();
        var currentTails = entryTails;

        // 1. Render every source as a node and chain it into the exec flow.
        for (int i = 0; i < sources.Length; i++)
        {
            var src = sources[i];
            string srcPath = NodePath.Source(path, i);
            BlueprintNode srcNode;
            if (src is KsPipeline inner)
            {
                // Bracketed source: render the inner pipeline with the current exec tails,
                // so its internal nodes are chained exactly once. The returned last node is
                // already the tail of that chain.
                var innerResult = RenderPipelineCore(inner.Sources, AdaptSegments(inner.Segments),
                    trailingComment: null, srcPath, currentTails);
                if (innerResult.Last is null) continue;
                srcNode = innerResult.Last;
            }
            else
            {
                srcNode = RenderSourceAsNode(src, srcPath);
                ConnectExecTails(currentTails, srcNode);
            }

            sourceNodes.Add(srcNode);
            // Statement TrailingComment lands on the LAST source node (parser capture
            // point A reads it back from the source list's final line) — unless the
            // source itself carries an inline comment.
            if (i == sources.Length - 1
                && trailingComment is { Length: > 0 }
                && srcNode.Comment is null)
            {
                srcNode.Comment = trailingComment;
            }
            currentTails = [new ExecTail(srcNode, BpPinNames.Exec)];
            lastNode = srcNode;
        }

        // 2. Render every segment and chain it into the exec flow.
        for (int i = 0; i < segments.Count; i++)
        {
            var seg = segments[i];
            string segPath = NodePath.Segment(path, i);
            // The flag-OR is intentional: seg.IsVariableTap marks the KS `= name`
            // assignment form (Parser sets it; KsLowerer clears it for helper-colliding
            // names only). A target that collides with a BUILTIN name (`a = Print`) must
            // still render as a variable tap — KsSegmentClassifier alone would classify
            // it as a function call and break the `a = Print` round-trip.
            bool isVarTap = seg.IsVariableTap
                         || KsSegmentClassifier.IsVariableTap(seg.Target, seg.Args.Length, name => _registry.Contains(name), _helperNames);

            BlueprintNode segNode;
            if (isVarTap)
            {
                var vn = new VariableNode
                {
                    Name = seg.Target, VarName = seg.Target,
                    VarKind = VariableKind.PubVar,
                };
                SeedNodePins(vn);
                var usageVn = AddUsageNode(vn, segPath);
                // Per-segment inline comment → this segment's variable-tap node Comment.
                if (seg.Comment is { Length: > 0 })
                    usageVn.Comment = seg.Comment;
                var dataSource = lastNode ?? (sourceNodes.Count > 0 ? sourceNodes[^1] : null);
                if (dataSource is not null) ConnectValue(dataSource, usageVn);
                segNode = usageVn;
            }
            else
            {
                var fn = AddBuiltin(seg.Target, segPath);
                // Per-segment inline comment → this segment's function node Comment.
                if (seg.Comment is { Length: > 0 })
                    fn.Comment = seg.Comment;
                WireCallArgs(fn, seg.Args, NodePath.Args(segPath));
                if (i == 0)
                {
                    ConnectPipelineSources(fn, seg.Args, sourceNodes);
                }
                else if (lastNode is not null)
                {
                    // Later segment: its value comes from the PREVIOUS segment. Reuse the
                    // placeholder-aware source wiring (a single source) instead of blindly
                    // connecting pin 0 — `x > Add(1) > Compare("BEQ", _, 5)` must land on
                    // Compare.A, not Compare.Op.
                    ConnectPipelineSources(fn, seg.Args, [lastNode]);
                }
                segNode = fn;
            }

            ConnectExecTails(currentTails, segNode);
            currentTails = [new ExecTail(segNode, BpPinNames.Exec)];
            lastNode = segNode;
        }

        return (lastNode, sourceNodes);
    }

    /// <summary>Adapts KS AST pipeline segments to the shared <see cref="SegmentSpec"/> shape.</summary>
    private static SegmentSpec[] AdaptSegments(ImmutableArray<KsPipelineSegment> segments)
    {
        var specs = new SegmentSpec[segments.Length];
        for (int i = 0; i < segments.Length; i++)
        {
            var seg = segments[i];
            specs[i] = new SegmentSpec(seg.Target, seg.Args, seg.IsVariableTap, seg.Comment);
        }
        return specs;
    }

    /// <summary>
    /// Wires literal/identifier args from a function call's parens to the function
    /// node's input pins. Per v6.0 rule, parens may only contain literals/placeholders.
    /// Literals → input pin DefaultValue; identifiers → usage VariableNode + Connect.
    /// Args are matched to pins by position: arg[i] → the i-th non-Exec data input pin.
    /// </summary>
    private void WireCallArgs(BuiltinFunctionNode func, ImmutableArray<KsNode> args, string path)
    {
        // Collect data input pins (exclude Exec) in order.
        var dataPins = func.InputPins.Where(p => p.Name != BpPinNames.Exec).ToList();
        // Variadic input group (P5-C1): args beyond the static PortSpec extend the group.
        var variadic = _registry?.Get(func.FunctionName)?.InputVariadic;
        for (int i = 0; i < args.Length; i++)
        {
            // Beyond the static PortSpec: append a variadic input pin when the function
            // declares one. Without this, KS calls with more arguments than static pins
            // would silently drop the extra args on the way to the Blueprint, breaking the
            // KS↔BP round-trip for e.g. StringConcat(a, b, c) or
            // PluginCall(plugin, method, ...params). Placeholders at variadic positions
            // must also materialise their pin so pipeline sources have somewhere to attach.
            var pin = EnsureDataPinAt(func, dataPins, variadic, i);
            if (pin is null) continue;

            // Skip placeholders — pipeline sources fill these positions separately.
            // (The pin above is already in place, including variadic positions.)
            if (args[i] is KsPlaceholder) continue;

            switch (args[i])
            {
                case KsLiteral lit:
                    pin.DefaultValue = KsScalarLiteralCodec.EncodeBareValue(lit);
                    break;
                case KsIdentifier id:
                    var vn = MakeIdentifierUsageNode(id.Name, $"{path}/{i}");
                    if (id.Comment is { Length: > 0 })
                        vn.Comment = id.Comment;
                    ConnectToInput(vn, func, pin.Name);
                    break;
            }
        }
    }

    /// <summary>
    /// Connects pipeline source nodes to the first segment function's data input pins.
    /// Placeholder positions in the segment's Arguments determine which pin each source
    /// connects to; sources without an explicit placeholder are appended to remaining
    /// pins in order (v6 rule: no-placeholder → sources fill remaining arg slots).
    /// </summary>
    private void ConnectPipelineSources(BuiltinFunctionNode fn, ImmutableArray<KsNode> segArgs, List<BlueprintNode> sourceNodes)
    {
        if (sourceNodes.Count == 0) return;

        // Map: arg index → pin index. Placeholders mark where pipeline sources insert.
        // Non-placeholder args (literals/identifiers) are already wired by WireCallArgs
        // and occupy their positional pin. Sources fill placeholder slots first, then
        // any remaining pins (the append rule for no-placeholder pipelines).
        var dataPins = fn.InputPins.Where(p => p.Name != BpPinNames.Exec).ToList();
        var variadic = _registry?.Get(fn.FunctionName)?.InputVariadic;
        var placeholderPinIndices = new List<int>();
        var occupiedPinIndices = new HashSet<int>();
        var placeholderSet = new HashSet<int>();
        for (int i = 0; i < segArgs.Length; i++)
        {
            if (segArgs[i] is KsPlaceholder)
            {
                placeholderPinIndices.Add(i);
                placeholderSet.Add(i);
            }
            else if (i < dataPins.Count)
            {
                occupiedPinIndices.Add(i);
            }
        }

        int sourceIdx = 0;
        // Fill placeholder positions first. A placeholder beyond the static PortSpec still
        // materialises a variadic pin — the placeholder IS the wiring slot, dropping it
        // shifted every later source one argument left.
        foreach (var pinIdx in placeholderPinIndices)
        {
            if (sourceIdx >= sourceNodes.Count) break;
            var pin = EnsureDataPinAt(fn, dataPins, variadic, pinIdx);
            if (pin is null) break;
            ConnectToInput(sourceNodes[sourceIdx], fn, pin.Name);
            sourceIdx++;
        }
        // Append remaining sources to unoccupied pins in order. When sources exceed
        // the existing data pins (e.g. `vaaa0001 > PluginCall(Lit, Lit)` — both static
        // pins occupied by literals, or `a, b > StringConcat("|")`), a variadic pin is
        // created on demand — otherwise the source edge is silently dropped and the
        // BP→IR reverse splits the statement (KS053 bare statement + bare call).
        // Note: a function with NO static data pins still accepts variadic sources.
        for (int pinIdx = 0; sourceIdx < sourceNodes.Count; pinIdx++)
        {
            if (occupiedPinIndices.Contains(pinIdx)) continue;
            if (placeholderSet.Contains(pinIdx)) continue;   // already filled above
            var pin = EnsureDataPinAt(fn, dataPins, variadic, pinIdx);
            if (pin is null) break;
            ConnectToInput(sourceNodes[sourceIdx], fn, pin.Name);
            sourceIdx++;
        }
    }

    /// <summary>
    /// Returns the data input pin at <paramref name="index"/>, extending the node with
    /// variadic pins when the index is beyond the static PortSpec. Returns null when the
    /// function declares neither enough ports nor a variadic group.
    /// </summary>
    private BlueprintPin? EnsureDataPinAt(BuiltinFunctionNode fn, List<BlueprintPin> dataPins,
        VariadicPinSpec? variadic, int index)
    {
        while (index >= dataPins.Count)
        {
            if (variadic is null) return null;
            var pin = MakePin(NextVariadicPinName(dataPins, variadic), PinDirection.Input, variadic.PinType);
            fn.InputPins.Add(pin);
            dataPins.Add(pin);
        }
        return dataPins[index];
    }

    /// <summary>
    /// Next free variadic pin name. The old counter counted names starting with the base
    /// name and required the base name to be non-empty, so an EMPTY base name always
    /// produced index 0 — every extra pin was named "0" and overwrote the first slot.
    /// </summary>
    private static string NextVariadicPinName(List<BlueprintPin> dataPins, VariadicPinSpec variadic)
    {
        var names = new HashSet<string>(dataPins.Select(p => p.Name), StringComparer.Ordinal);
        int next = variadic.StartIndex;
        if (!string.IsNullOrEmpty(variadic.BasePinName))
        {
            while (names.Contains($"{variadic.BasePinName}{next}")) next++;
            return $"{variadic.BasePinName}{next}";
        }
        while (names.Contains(next.ToString(System.Globalization.CultureInfo.InvariantCulture))) next++;
        return next.ToString(System.Globalization.CultureInfo.InvariantCulture);
    }

    // ── If/Else ──

    private List<ExecTail> RenderIfElse(IfStatement iff, string path, List<ExecTail> prevTails)
    {
        // Condition node is rendered first and threaded into the exec chain before Branch.
        // Per the v6 design principle "every non-definition node participates in the exec
        // graph", the condition node (VariableNode / ConstNode / pipeline of function nodes)
        // is a usage node with Exec pins and is reached by the exec flow before Branch.
        //
        // The BpReverseTranslator handles this via _consumedNodes tracking: when
        // WalkExecChain reaches the Branch node it calls PreMarkControlFlowConsumed,
        // which marks the entire condition sub-graph as consumed BEFORE ReverseIf reads
        // the condition via ReadDataInput; WalkExecChain then skips those nodes,
        // avoiding spurious standalone PipelineStatements for the condition expression.
        var condNode = RenderCondition(iff.Condition, NodePath.Condition(path), prevTails);
        var afterCondTails = new List<ExecTail> { new(condNode, BpPinNames.Exec) };

        var br = Add(new BuiltinFunctionNode { Name = "Branch", FunctionName = "Branch" }, path);
        _currentPrimaryNode = br;
        br.InputPins.Add(MakePin(BpPinNames.Exec, PinDirection.Input, PinType.Execution));
        br.InputPins.Add(MakePin(BpPinNames.Condition, PinDirection.Input, PinType.Boolean));
        br.OutputPins.Add(MakePin(BpPinNames.True, PinDirection.Output, PinType.Execution));
        br.OutputPins.Add(MakePin(BpPinNames.False, PinDirection.Output, PinType.Execution));
        br.OutputPins.Add(MakePin(BpPinNames.End, PinDirection.Output, PinType.Execution));

        ConnectExecTails(afterCondTails, br);
        ConnectToInput(condNode, br, BpPinNames.Condition);

        // Sub-scope bodies' exec-out tails are left dangling (no target) per the v6
        // End-pin model: a branch body naturally ends → control returns to Branch.End,
        // which is the single continuation point. The dangling tails are intentionally
        // discarded here — the caller threads the post-if statement from Branch.End.
        _ = RenderSubScope(iff.ThenBody, NodePath.Then(path),
            [new ExecTail(br, BpPinNames.True)]);
        if (iff.ElseBody.Length > 0)
        {
            _ = RenderSubScope(iff.ElseBody, NodePath.Else(path),
                [new ExecTail(br, BpPinNames.False)]);
        }

        return [new ExecTail(br, BpPinNames.End)];
    }

    // ── ForEach ──

    private List<ExecTail> RenderForEach(ForEachStatement fe, string path, List<ExecTail> prevTails)
    {
        // Source node threaded into exec chain before Each. See RenderIfElse comment for
        // the _consumedNodes-based reverse-translation rationale.
        var sourceNode = RenderSourceAsNode(fe.Source, NodePath.SourceRoot(path), prevTails);
        var afterSrcTails = new List<ExecTail> { new(sourceNode, BpPinNames.Exec) };

        var each = Add(new BuiltinFunctionNode { Name = "Each", FunctionName = "Each" }, path);
        _currentPrimaryNode = each;
        each.Properties["ItemName"] = fe.ItemName;
        each.InputPins.Add(MakePin(BpPinNames.Exec, PinDirection.Input, PinType.Execution));
        each.InputPins.Add(MakePin(BpPinNames.List, PinDirection.Input, PinType.Any));
        each.OutputPins.Add(MakePin(BpPinNames.Body, PinDirection.Output, PinType.Execution));
        each.OutputPins.Add(MakePin(BpPinNames.End, PinDirection.Output, PinType.Execution));
        each.OutputPins.Add(MakePin(BpPinNames.Current, PinDirection.Output, PinType.Any));

        ConnectExecTails(afterSrcTails, each);
        ConnectToInput(sourceNode, each, BpPinNames.List);

        RenderSubScope(fe.Body, NodePath.Body(path), [new ExecTail(each, BpPinNames.Body)]);

        return [new ExecTail(each, BpPinNames.End)];
    }

    // ── While ──

    private List<ExecTail> RenderWhile(WhileStatement ws, string path, List<ExecTail> prevTails)
    {
        // Condition node threaded into exec chain before While.
        var condNode = RenderCondition(ws.Condition, NodePath.Condition(path), prevTails);
        var afterCondTails = new List<ExecTail> { new(condNode, BpPinNames.Exec) };

        var wh = Add(new BuiltinFunctionNode { Name = "While", FunctionName = "While" }, path);
        _currentPrimaryNode = wh;
        wh.InputPins.Add(MakePin(BpPinNames.Exec, PinDirection.Input, PinType.Execution));
        wh.InputPins.Add(MakePin(BpPinNames.Condition, PinDirection.Input, PinType.Boolean));
        wh.OutputPins.Add(MakePin(BpPinNames.Body, PinDirection.Output, PinType.Execution));
        wh.OutputPins.Add(MakePin(BpPinNames.End, PinDirection.Output, PinType.Execution));

        ConnectExecTails(afterCondTails, wh);
        ConnectToInput(condNode, wh, BpPinNames.Condition);

        RenderSubScope(ws.Body, NodePath.Body(path), [new ExecTail(wh, BpPinNames.Body)]);

        return [new ExecTail(wh, BpPinNames.End)];
    }

    // ── Switch ──

    private List<ExecTail> RenderSwitch(SwitchStatement sw, string path, List<ExecTail> prevTails)
    {
        // Selector node threaded into exec chain before Switch.
        var selNode = RenderCondition(sw.Selector, NodePath.Selector(path), prevTails);
        var afterSelTails = new List<ExecTail> { new(selNode, BpPinNames.Exec) };

        var sn = Add(new BuiltinFunctionNode { Name = "Switch", FunctionName = "Switch" }, path);
        _currentPrimaryNode = sn;
        sn.InputPins.Add(MakePin(BpPinNames.Exec, PinDirection.Input, PinType.Execution));
        sn.InputPins.Add(MakePin(BpPinNames.Selector, PinDirection.Input, PinType.Integer));

        ConnectExecTails(afterSelTails, sn);
        ConnectToInput(selNode, sn, BpPinNames.Selector);

        // Each arm body's exec-out tails are left dangling per the v6 End-pin model:
        // an arm naturally ends → control returns to Switch.End, the single
        // continuation point. Dangling tails are intentionally discarded.
        // Arm pin names use the label value (value-match semantics) so the BP graph
        // is self-documenting — e.g. pin "43" means "case 43:".
        for (int i = 0; i < sw.Arms.Length; i++)
        {
            var label = i < sw.ArmLabels.Length ? sw.ArmLabels[i] : i;
            var pinName = label.ToString();
            sn.OutputPins.Add(MakePin(pinName, PinDirection.Output, PinType.Execution));
            _ = RenderSubScope(sw.Arms[i], NodePath.Arm(path, i),
                [new ExecTail(sn, pinName)]);
        }
        if (sw.Default.Length > 0)
        {
            sn.OutputPins.Add(MakePin(BpPinNames.Default, PinDirection.Output, PinType.Execution));
            _ = RenderSubScope(sw.Default, NodePath.Default(path),
                [new ExecTail(sn, BpPinNames.Default)]);
        }
        sn.OutputPins.Add(MakePin(BpPinNames.End, PinDirection.Output, PinType.Execution));
        return [new ExecTail(sn, BpPinNames.End)];
    }

    // ── Condition / source rendering ──

    /// <summary>
    /// Renders a condition KsNode as a data-source node whose output is the condition value.
    /// Handles KsIdentifier (variable read), KsCall (function call), and KsPipeline
    /// (pipeline condition like `a, b > Compare("BEQ")`).
    ///
    /// Per the v6 contract (§3.3.2-3.3.5 of KScript-Blueprint-Correspondence.md), the
    /// condition/source sub-graph IS threaded into the exec chain before the control-flow
    /// node — every non-definition node participates in the exec graph. <paramref name="prevTails"/>
    /// are connected to the condition's first node; the returned node's Exec out becomes
    /// the tail the caller threads into the Branch/Each/While/Switch node.
    /// </summary>
    private BlueprintNode RenderCondition(KsNode cond, string path, List<ExecTail> prevTails)
    {
        switch (cond)
        {
            case KsIdentifier id:
                {
                    var vn = MakeIdentifierUsageNode(id.Name, path);
                    ConnectExecTails(prevTails, vn);
                    return vn;
                }
            case KsLiteral lit:
                {
                    var litNode = new ConstNode
                    {
                        Name = lit.Value?.ToString() ?? "null",
                        ConstName = lit.Value?.ToString() ?? "null",
                        ConstValue = KsScalarLiteralCodec.EncodeBareValue(lit),
                    };
                    SeedNodePins(litNode);
                    var cn = AddUsageNode(litNode, path);
                    ConnectExecTails(prevTails, cn);
                    return cn;
                }
            case KsCall call:
                {
                    var fn = AddBuiltin(call.MethodName, path);
                    WireCallArgs(fn, call.Args, NodePath.Args(path));
                    ConnectExecTails(prevTails, fn);
                    return fn;
                }
            case KsPipeline pipe:
                return RenderPipelineAsCondition(pipe, path, prevTails);
            default:
                throw new InvalidOperationException($"Unexpected condition node: {cond.GetType().Name}");
        }
    }

    /// <summary>
    /// Renders a KsPipeline condition as a chain of data nodes and returns the last
    /// function node whose output is the condition value.
    /// </summary>
    private BlueprintNode RenderPipelineAsCondition(KsPipeline pipe, string path, List<ExecTail> prevTails)
    {
        // Same renderer as statement pipelines (see RenderPipelineCore) — the condition
        // path only differs in what the caller does with the returned tail. The value of
        // a pipeline is its LAST node; returning sourceNodes[0] (the old bug) handed the
        // control-flow pin the first source instead of the final segment's output.
        var (last, sources) = RenderPipelineCore(
            pipe.Sources, AdaptSegments(pipe.Segments), trailingComment: null, path, prevTails);

        if (last is not null) return last;
        if (sources.Count > 0) return sources[^1];

        // No sources and no segments — safety net (Parser rejects empty conditions).
        var fallbackNode = new ConstNode { Name = "true", ConstName = "true", ConstValue = "true" };
        SeedNodePins(fallbackNode);
        var fallback = AddUsageNode(fallbackNode, NodePath.Fallback(path));
        ConnectExecTails(prevTails, fallback);
        return fallback;
    }

    /// <summary>
    /// Renders a single KsNode as a data-source BP node. When <paramref name="prevTails"/>
    /// is non-null, the node is threaded into the exec chain (usage sites of
    /// control-flow sources); when null the caller (RenderPipelineStmt) threads it itself.
    /// </summary>
    private BlueprintNode RenderSourceAsNode(KsNode node, string path, List<ExecTail>? prevTails = null)
    {
        switch (node)
        {
            case KsLiteral lit:
                {
                    var litNode = new ConstNode
                    {
                        Name = lit.Value?.ToString() ?? "null",
                        ConstName = lit.Value?.ToString() ?? "null",
                        ConstValue = KsScalarLiteralCodec.EncodeBareValue(lit),
                    };
                    SeedNodePins(litNode);
                    var cn = AddUsageNode(litNode, path);
                    if (lit.Comment is { Length: > 0 })
                        cn.Comment = lit.Comment;
                    if (prevTails is not null) ConnectExecTails(prevTails, cn);
                    return cn;
                }
            case KsIdentifier id:
                {
                    var vn = MakeIdentifierUsageNode(id.Name, path);
                    if (id.Comment is { Length: > 0 })
                        vn.Comment = id.Comment;
                    if (prevTails is not null) ConnectExecTails(prevTails, vn);
                    return vn;
                }
            case KsCall call:
                {
                    var fn = AddBuiltin(call.MethodName, path);
                    if (call.Comment is { Length: > 0 })
                        fn.Comment = call.Comment;
                    WireCallArgs(fn, call.Args, NodePath.Args(path));
                    if (prevTails is not null) ConnectExecTails(prevTails, fn);
                    return fn;
                }
            case KsPipeline pipe:
                // A pipeline nested as a single source is always bracketed
                // (`(a > F)`); the caller has already chained prevTails, so pass them
                // through and let the shared renderer thread the inner nodes once.
                return RenderPipelineAsCondition(pipe, path, prevTails ?? []);
            default:
                throw new InvalidOperationException($"Unexpected pipeline source: {node.GetType().Name}");
        }
    }

    // ── Node factories ──

    private BuiltinFunctionNode AddBuiltin(string name, string path)
    {
        var n = new BuiltinFunctionNode { Name = name, FunctionName = name };
        n.InputPins.Add(MakePin(BpPinNames.Exec, PinDirection.Input, PinType.Execution));
        n.OutputPins.Add(MakePin(BpPinNames.Exec, PinDirection.Output, PinType.Execution));
        var bi = _registry.Get(name);
        if (bi is not null)
        {
            // Create named data pins from the function's PortSpec (v5.1 pattern).
            foreach (var port in bi.InputPorts)
                n.InputPins.Add(MakePin(port.Name, PinDirection.Input, port.Type));
            foreach (var port in bi.OutputPorts)
                n.OutputPins.Add(MakePin(port.Name, PinDirection.Output, port.Type));
        }
        else if (_helpersByName.TryGetValue(name, out var helper))
        {
            // User helper: create one input pin per declared parameter so multi-arg
            // pipelines like `bfCode, ip > CharCodeAt` wire EVERY source (the generic
            // single-Value fallback would silently drop all but the first source and
            // break the BP→IR round-trip).
            foreach (var p in helper.Parameters)
                n.InputPins.Add(MakePin(p.Name, PinDirection.Input, MapKsType(p.Type)));
            // A void helper produces no value: adding a Value output pin invented a data
            // source the reverse translator would then read as an argument.
            if (!string.Equals(helper.ReturnType, "void", StringComparison.OrdinalIgnoreCase))
                n.OutputPins.Add(MakePin(BpPinNames.Value, PinDirection.Output, PinType.Any));
        }
        else
        {
            // Fallback for unknown functions (e.g. user helpers not in registry):
            // single generic Value pin, as before. A function the registry does not
            // know is a possible KS/BP drift — surface it instead of degrading
            // silently, so a typo'd or desynchronised function name is visible in
            // the log (W-11).
            Log.Warning("[BpRenderer] Unknown function '{Name}' rendered with generic Value pins " +
                "(not in builtin registry, not a declared helper)", name);
            n.InputPins.Add(MakePin(BpPinNames.Value, PinDirection.Input, PinType.Any));
            n.OutputPins.Add(MakePin(BpPinNames.Value, PinDirection.Output, PinType.Any));
        }
        return Add(n, path);
    }

    /// <summary>Maps a KS type name to a pin type (helper parameter pins).</summary>
    private static PinType MapKsType(string type) => type.ToLowerInvariant() switch
    {
        "string" or "char" => PinType.String,
        "int" or "long" or "short" or "byte" => PinType.Integer,
        "double" or "float" or "decimal" => PinType.Double,
        "bool" => PinType.Boolean,
        "dict" => PinType.Dict,
        _ => PinType.Any,
    };

    /// <summary>
    /// Adds a *usage* (non-definition) ConstNode/VariableNode to the blueprint, equipped
    /// with Exec input/output pins in addition to the data pins the constructor set up.
    ///
    /// Per the v6 design principle: every node outside the definition region
    /// (/def/const/{name}, /def/var/{name}) participates in the execution graph.
    /// Definition nodes carry only data pins; usage nodes carry Exec pins so they can be
    /// reached by the exec chain (WalkExecChain in BpReverseTranslator). Without this,
    /// a pure assignment like `0 > counter` would create an isolated ConstNode→VariableNode
    /// sub-graph disconnected from the main exec chain — BP→IR round-trip would lose the
    /// statement entirely, and BP-only editors couldn't determine when it executes.
    /// </summary>
    private T AddUsageNode<T>(T node, string path) where T : BlueprintNode
    {
        // Prepend Exec pins (matching AddBuiltin's pin ordering convention: Exec first).
        node.InputPins.Insert(0, MakePin(BpPinNames.Exec, PinDirection.Input, PinType.Execution));
        node.OutputPins.Insert(0, MakePin(BpPinNames.Exec, PinDirection.Output, PinType.Execution));
        return Add(node, path);
    }

    /// <summary>
    /// Creates the usage VariableNode for a KsIdentifier read reference. References to
    /// const-block declarations (VarKind=Const) are READ-ONLY on the BP side: their Value
    /// INPUT pin is removed, so no data edge can ever enter the node — a write to a const
    /// is structurally impossible (previously every identifier rendered as a PubVar with a
    /// Value input pin, implying const was mutable). The reverse translator restores a
    /// const reference as a plain identifier (VarKind is not consulted on the usage
    /// path), so round-trips are unaffected.
    /// </summary>
    private VariableNode MakeIdentifierUsageNode(string name, string path)
    {
        var vn = new VariableNode
        {
            Name = name,
            VarName = name,
            VarKind = _constNames.Contains(name) ? VariableKind.Const : VariableKind.PubVar,
        };
        // Seed the Value in + Value out data pins (the S-2 contract refactor removed
        // the constructor pre-fill; usage nodes get their Exec pair in AddUsageNode).
        SeedNodePins(vn);
        if (vn.VarKind == VariableKind.Const)
        {
            // Keep only the Value OUTPUT pin (read source). Seeded Value in + Value out;
            // remove the input so the node exposes a single data out.
            var valueIn = vn.InputPins.Find(p => p.Name == "Value" && p.Direction == PinDirection.Input);
            if (valueIn is not null) vn.InputPins.Remove(valueIn);
        }
        return AddUsageNode(vn, path);
    }

    private BuiltinFunctionNode AddCtrlNode(string name, string path)
    {
        var n = new BuiltinFunctionNode { Name = name, FunctionName = name };
        n.InputPins.Add(MakePin(BpPinNames.Exec, PinDirection.Input, PinType.Execution));
        return Add(n, path);
    }

    // ── ID + pin helpers ──

    private T Add<T>(T node, string path) where T : BlueprintNode
    {
        node.Id = NodeId.Of(path);
        _bp.Nodes.Add(node);
        return node;
    }

    private static BlueprintPin MakePin(string name, PinDirection dir, PinType type = PinType.Any)
        => new() { Id = Guid.NewGuid().ToString(), Name = name, Direction = dir, Type = type };

    /// <summary>
    /// Seeds the pins the contract node constructors used to pre-fill before the
    /// S-2 refactor removed constructor pin-seeding:
    ///   • VariableNode  — Value input + Value output (read/write data pins)
    ///   • ConstNode     — Value output only (read-only data source)
    ///   • EntryNode / PluginTriggerNode — 0-in / 1-Exec-out root shape
    /// Usage nodes then get their Exec in/out pair prepended by <see cref="AddUsageNode"/>.
    /// Definition nodes (no Exec pins) keep only the data pins seeded here.
    /// </summary>
    private static void SeedNodePins(BlueprintNode node)
    {
        switch (node)
        {
            case VariableNode vn:
                vn.InputPins.Add(MakePin(BpPinNames.Value, PinDirection.Input, PinType.Any));
                vn.OutputPins.Add(MakePin(BpPinNames.Value, PinDirection.Output, PinType.Any));
                break;
            case ConstNode cn:
                cn.OutputPins.Add(MakePin(BpPinNames.Value, PinDirection.Output, PinType.Any));
                break;
            case EntryNode:
            case PluginTriggerNode:
                node.OutputPins.Add(MakePin(BpPinNames.Exec, PinDirection.Output, PinType.Execution));
                break;
        }
    }

    // ── Connection helpers ──

    private void ConnectExecTails(List<ExecTail> tails, BlueprintNode target)
    {
        var tp = target.InputPins.Find(p => p.Name == BpPinNames.Exec);
        if (tp is null) return;
        foreach (var tail in tails)
        {
            var fp = tail.Node.OutputPins.Find(p => p.Name == tail.OutputPin);
            if (fp is not null)
                _bp.Connections.Add(new BlueprintConnection
                {
                    SourceNodeId = tail.Node.Id, SourcePinId = fp.Id,
                    TargetNodeId = target.Id, TargetPinId = tp.Id,
                });
        }
    }

    private void ConnectValue(BlueprintNode from, BlueprintNode to)
    {
        var fp = from.OutputPins.Find(p => p.Name != BpPinNames.Exec);
        var tp = to.InputPins.Find(p => p.Name != BpPinNames.Exec);
        if (fp is not null && tp is not null)
        {
            _bp.Connections.Add(new BlueprintConnection
            {
                SourceNodeId = from.Id, SourcePinId = fp.Id,
                TargetNodeId = to.Id, TargetPinId = tp.Id,
            });
            RegisterDataEdge(from.Id, to.Id);
        }
    }

    private void ConnectToInput(BlueprintNode from, BlueprintNode to, string inputPinName)
    {
        var fp = from.OutputPins.Find(p => p.Name != BpPinNames.Exec);
        var tp = to.InputPins.Find(p => p.Name == inputPinName);
        if (fp is not null && tp is not null)
        {
            _bp.Connections.Add(new BlueprintConnection
            {
                SourceNodeId = from.Id, SourcePinId = fp.Id,
                TargetNodeId = to.Id, TargetPinId = tp.Id,
            });
            RegisterDataEdge(from.Id, to.Id);
        }
    }

    // ── Deterministic pin ids ──

    /// <summary>
    /// Rewrites every pin id (and every connection endpoint) as a pure function of the
    /// owning node id + pin direction + pin ordinal. <see cref="ILens.Project"/> is a pure
    /// projection: the same IR must yield the same Blueprint, byte for byte. Guid ids made
    /// two projections of one IR differ, so view diffing, selection persistence and
    /// breakpoint-to-node mapping could never rely on id equality.
    /// </summary>
    private void MakePinIdsDeterministic()
    {
        var newIdByOldId = new Dictionary<string, string>(StringComparer.Ordinal);
        foreach (var node in _bp.Nodes)
        {
            for (int i = 0; i < node.InputPins.Count; i++)
                Stamp(node.InputPins[i], $"{node.Id}/in/{i}", newIdByOldId);
            for (int i = 0; i < node.OutputPins.Count; i++)
                Stamp(node.OutputPins[i], $"{node.Id}/out/{i}", newIdByOldId);
        }
        foreach (var conn in _bp.Connections)
        {
            if (newIdByOldId.TryGetValue(conn.SourcePinId, out var sourceId))
                conn.SourcePinId = sourceId;
            if (newIdByOldId.TryGetValue(conn.TargetPinId, out var targetId))
                conn.TargetPinId = targetId;
        }

        static void Stamp(BlueprintPin pin, string newId, Dictionary<string, string> map)
        {
            map[pin.Id] = newId;
            pin.Id = newId;
        }
    }
}


