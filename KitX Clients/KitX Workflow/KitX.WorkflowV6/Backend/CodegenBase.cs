namespace KitX.WorkflowV6.Backend;

using System.Collections.Concurrent;
using System.Reflection;
using System.Text;
using KitX.WorkflowV6.Backend.RoslynBackend;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Ast;
using KitX.WorkflowV6.Ir.Lowering;
using KitX.WorkflowV6.Ir.Statements;

// ─────────────────────────────────────────────────────────────────────────────
// CodegenBase — the ONE structured-C# generator for WorkflowV6.
//
// There used to be two independent AST walkers: StructuredCodegen (release) and
// DebugCodegen (instrumented), each with its own EmitBody / EmitStatement /
// EmitIf / EmitForEach / EmitWhile / EmitSwitch / EmitPipeline. They drifted in
// three ways that were visible to users:
//   • the debug walker evaluated a pipeline source two or three times (once for
//     the data wire, once inline in the first segment's arguments, once more for
//     a variable tap);
//   • a conditional pipeline was checkpointed segment-by-segment but then
//     evaluated as one whole expression after every checkpoint had already run;
//   • `break` inside a loop's `switch` only left the switch (C# semantics),
//     whereas KScript defines it as "leave the enclosing loop".
//
// This file now owns the single traversal. The two concrete generators are thin
// facades that only choose the mode (see StructuredCodegen / DebugCodegen); the
// only thing `_isDebug` changes is whether the instrumentation is emitted, which
// is deliberately confined to small, named switches inside the walker.
// ─────────────────────────────────────────────────────────────────────────────
internal abstract class CodegenBase
{
    protected readonly StringBuilder _sb = new();
    protected int _indent;
    protected Workflow _ir = null!;
    protected HashSet<string> _helperNames = new(StringComparer.Ordinal);
    protected int _pipeCounter;
    protected readonly BuiltinFunctionRegistry _registry;

    /// <summary>
    /// The runtime base type the generated G class derives from. Defaults to
    /// <see cref="Runtime.ExecutionGlobals"/>; a host (e.g. KitX.ToolKit) supplies a
    /// subclass via <see cref="Runtime.IExecutionGlobalsFactory"/> so its first-class
    /// builtin methods are reachable directly on G (see IExecutionGlobalsFactory.cs).
    /// </summary>
    protected Type BaseType { get; }

    protected CodegenBase(BuiltinFunctionRegistry registry, Type baseType)
    {
        _registry = registry;
        BaseType = baseType;
    }

    /// <summary>
    /// The C# type name emitted for the G base class. The default base keeps the
    /// historical short name (the generated file already has the Runtime using);
    /// a host-supplied base is emitted by its full name so no extra using is needed.
    /// </summary>
    protected string BaseTypeName
        => BaseType == typeof(Runtime.ExecutionGlobals)
            ? "ExecutionGlobals"
            // Reflection spells a nested type Ns.Outer+Inner; C# source needs Ns.Outer.Inner.
            : BaseType.FullName!.Replace('+', '.');

    protected void EmitLine(string line)
    {
        _sb.Append(' ', _indent * 4);
        _sb.AppendLine(line);
    }

    protected void Emit(string text) => _sb.Append(text);

    protected void Indent() => _indent++;
    protected void Dedent() => _indent--;

    protected string RenderKsNode(KsNode node) => node switch
    {
        KsLiteral lit => RenderLiteral(lit),
        KsIdentifier id => RenderIdentifier(id),
        KsCall call => RenderCall(call.MethodName, call.Args.Select(RenderKsNode)),
        KsPipeline pipe => RenderPipelineAsExpression(pipe),
        KsPipelineSegment seg => seg.IsVariableTap
            ? seg.Target
            : RenderCall(seg.Target, seg.Args.Select(RenderKsNode)),
        KsPlaceholder => "_placeholder_",
        _ => throw new InvalidOperationException($"Unknown KS node type: {node.GetType().Name}"),
    };

    /// <summary>
    /// Renders one call on the generated class, awaiting it when the runtime method is
    /// task-returning. <paramref name="renderedArgs"/> is evaluated lazily so an argument that is
    /// itself a call is rendered exactly once.
    /// </summary>
    protected string RenderCall(string methodName, IEnumerable<string> renderedArgs)
        => Await($"{MethodRef(methodName)}({string.Join(", ", renderedArgs)})", methodName);

    private string MethodRef(string methodName) => $"this.{methodName}";

    /// <summary>Same as <see cref="MethodRef"/>; named for call sites in derived generators.</summary>
    protected string MethodRefFor(string methodName) => MethodRef(methodName);

    /// <summary>
    /// Prepends <c>await</c> when <paramref name="methodName"/> resolves to a task-returning
    /// method on <see cref="BaseType"/>.
    /// </summary>
    /// <remarks>
    /// <para>Awaiting here rather than at the statement level is what keeps arbitrary nesting
    /// legal: C# lets an awaited expression sit anywhere inside an async body, so
    /// <c>await this.StringConcat(await this.ToolkitWait("k"), b)</c> compiles even though
    /// StringConcat itself is synchronous. The alternative — only awaiting when the result is
    /// assigned straight to a variable — would have meant the generator had to model which
    /// positions tolerate a Task, duplicating what the compiler already knows.</para>
    ///
    /// <para>Detection is by reflection on the base type, not a hardcoded name list: a host that
    /// makes one of its own builtins async gets the await for free, and a name that stops being
    /// async stops being awaited.</para>
    /// </remarks>
    protected string Await(string callExpr, string methodName)
        => IsTaskReturning(methodName) ? $"await {callExpr}" : callExpr;

    protected bool IsTaskReturning(string methodName)
        => _taskReturning.GetOrAdd(methodName, static (name, baseType) =>
        {
            foreach (var m in baseType.GetMethods(BindingFlags.Public | BindingFlags.Instance))
            {
                if (!string.Equals(m.Name, name, StringComparison.Ordinal)) continue;
                var returnType = m.ReturnType;
                // Task, Task<T>, ValueTask and ValueTask<T> are all awaited the same way.
                if (typeof(Task).IsAssignableFrom(returnType)) return true;
                if (returnType == typeof(ValueTask)) return true;
                if (returnType.IsGenericType
                    && returnType.GetGenericTypeDefinition() == typeof(ValueTask<>)) return true;
            }
            return false;
        }, BaseType);

    private readonly ConcurrentDictionary<string, bool> _taskReturning = new(StringComparer.Ordinal);

    protected string RenderLiteral(KsLiteral lit)
    {
        // KS text and C# literal syntax agree for strings/chars (same escape table), so
        // the shared codec renders them; doubles additionally carry the C# `d` suffix.
        var text = KsScalarLiteralCodec.Encode(lit);
        return lit.Kind == KsLiteralKind.Double ? text + "d" : text;
    }

    protected string RenderIdentifier(KsIdentifier id)
    {
        // Locals win over declarations. A forEach item that shadows a constant name
        // (`forEach ... as loopMax:`) previously resolved to the constant's value, so the
        // loop body silently read the wrong variable.
        if (IsLocal(id.Name)) return id.Name;

        if (_ir.Constants.TryGetValue(id.Name, out var c))
        {
            // A dict const carries a structured DictInitializer — inline its C# Dictionary
            // construction. This MUST take priority over the field: after a BP round-trip
            // the text field may hold the JSON payload, not a valid C# expression.
            if (c.DictInitializer is not null)
                return RenderDictInitializer(c.DictInitializer);

            // Scalars are referenced through their field, not re-inlined. Every declared
            // constant gets a field (EmitClassHeader), and the field is what
            // G.ApplyOverrides writes, so a run-time override is actually observed.
            return $"this.{id.Name}";
        }
        return IsLocal(id.Name) ? id.Name : $"this.{id.Name}";
    }

    protected string RenderPipelineAsExpression(KsPipeline pipe)
    {
        if (pipe.Segments.Length == 0)
        {
            // A segment-less pipeline with no sources has no value; `true` is the
            // historical fallback for conditions and keeps the source compilable.
            return pipe.Sources.Length > 0 ? RenderKsNode(pipe.Sources[0]) : "true";
        }

        string currentExpr = "";
        for (int i = 0; i < pipe.Segments.Length; i++)
        {
            var seg = pipe.Segments[i];
            IEnumerable<string> inputArgs = i == 0
                ? pipe.Sources.Select(RenderKsNode)
                : [currentExpr];
            var allArgs = BuildArgList(seg.Args, inputArgs);

            // A variable tap in expression position still has to write the variable: a
            // parenthesised assignment is an expression, so `while ((this.i = Next()))`
            // keeps both the write and the value flowing downstream.
            if (seg.IsVariableTap && !_helperNames.Contains(seg.Target))
            {
                var value = string.IsNullOrEmpty(allArgs) ? "null" : allArgs;
                currentExpr = $"(this.{seg.Target} = {value})";
                continue;
            }

            currentExpr = Await($"{MethodRef(seg.Target)}({allArgs})", seg.Target);
        }
        return currentExpr;
    }

    protected string RenderCallStatement(KsCall call)
    {
        var args = string.Join(", ", call.Args.Select(RenderKsNode));
        return Await($"{MethodRef(call.MethodName)}({args})", call.MethodName);
    }

    protected string BuildArgList(ImmutableArray<KsNode> args, IEnumerable<string> inputs)
    {
        var queue = new Queue<string>(inputs);
        var result = new List<string>();
        foreach (var arg in args)
        {
            if (arg is KsPlaceholder)
                result.Add(queue.Count > 0 ? queue.Dequeue() : "null");
            else
                result.Add(RenderKsNode(arg));
        }
        while (queue.Count > 0)
            result.Add(queue.Dequeue());
        return string.Join(", ", result);
    }

    // Local-name tracking uses reference counting so that nested scopes binding the
    // same name (e.g. `forEach ... as i:` inside another `forEach ... as i:`) push/pop
    // correctly — the outer binding survives the inner scope's pop.
    private readonly Dictionary<string, int> _localNameCounts = new(StringComparer.Ordinal);

    protected void PushLocal(string name)
    {
        _localNameCounts[name] = _localNameCounts.GetValueOrDefault(name) + 1;
    }
    protected void PopLocal(string name)
    {
        if (!_localNameCounts.TryGetValue(name, out var count)) return;
        if (count <= 1) _localNameCounts.Remove(name);
        else _localNameCounts[name] = count - 1;
    }
    protected bool IsLocal(string name) => _localNameCounts.ContainsKey(name);

    public abstract string Generate(Workflow ir, LoweringResult? lowering, bool hasDebugger = false);

    /// <summary>
    /// Emits the user-defined helper functions as public methods on the generated G
    /// class (shared by both codegen paths — Run and Debug must produce the same G
    /// surface, otherwise debug runs fail with CS1061 for every helper call).
    /// </summary>
    protected void EmitHelperFunctions(Workflow ir)
    {
        if (ir.HelperFunctions.IsDefault || ir.HelperFunctions.Length == 0) return;
        EmitLine("");
        foreach (var func in ir.HelperFunctions)
        {
            var paramList = string.Join(", ",
                func.Parameters.Select(p => $"{p.Type} {p.Name}"));
            EmitLine($"public {func.ReturnType} {func.Name}({paramList})");
            EmitLine("{");
            Indent();
            var isVoid = string.Equals(func.ReturnType, "void", StringComparison.OrdinalIgnoreCase);
            if (!string.IsNullOrWhiteSpace(func.Code))
            {
                foreach (var codeLine in func.Code.Split('\n'))
                    EmitLine(codeLine.TrimEnd());
            }
            else if (isVoid)
            {
                // `return default(void);` is CS1547 — a void method returns by falling
                // off the end (or with a bare `return;`).
                EmitLine("return;");
            }
            else
            {
                EmitLine($"return default({func.ReturnType});");
            }
            Dedent();
            EmitLine("}");
            EmitLine("");
        }
    }

    /// <summary>
    /// Renders a method body into a fresh buffer and returns the emitted text, leaving
    /// <see cref="_sb"/> as it was. Used to decide whether <c>RunAsync</c> needs to be
    /// <c>async</c> (a body with no <c>await</c> would otherwise still allocate a state
    /// machine and capture a builder).
    /// </summary>
    protected string CaptureBody(Action render)
    {
        var outer = _sb.ToString();
        _sb.Clear();
        Indent();
        render();
        Dedent();
        var body = _sb.ToString();
        _sb.Clear();
        _sb.Append(outer);
        return body;
    }

    /// <summary>
    /// Emits <c>RunAsync</c> around an already rendered body. A body without any
    /// <c>await</c> is emitted as a plain method returning <c>Task.CompletedTask</c>, so a
    /// synchronous workflow pays no async state machine and allocates no task.
    /// </summary>
    protected void EmitRunMethod(string bodyText)
    {
        var isAsync = bodyText.Contains("await ", StringComparison.Ordinal);
        EmitLine(isAsync
            ? "public override async System.Threading.Tasks.Task RunAsync()"
            : "public override System.Threading.Tasks.Task RunAsync()");
        EmitLine("{");
        _sb.Append(bodyText);
        if (!isAsync)
        {
            Indent();
            EmitLine("return System.Threading.Tasks.Task.CompletedTask;");
            Dedent();
        }
        EmitLine("}");
    }

    // ═════════════════════════════════════════════════════════════════════════
    // Single AST traversal
    // ═════════════════════════════════════════════════════════════════════════

    /// <summary>True when the instrumented (debugger) instrumentation is emitted.</summary>
    private bool _isDebug;

    /// <summary>
    /// Emit-time statement counter driving the global cancellation-check cadence
    /// (release mode only — the debug mode's checkpoints consult the same token).
    /// </summary>
    private int _cancelCheckCounter;

    /// <summary>Names the <c>__cond_N</c> temporaries (one per condition/selector/source).</summary>
    private int _condCounter;

    /// <summary>
    /// Names the single-evaluation temporaries (<c>__src_N</c> for pipeline sources,
    /// <c>__seg_N</c> for non-final condition segments). Globally unique on purpose: two
    /// statements in the same C# block must never declare the same local name (CS0128).
    /// </summary>
    private int _tempCounter;

    /// <summary>Names the <c>__loop_end_N</c> labels, one per loop.</summary>
    private int _loopCounter;

    /// <summary>How many `switch` statements lexically enclose the current statement.</summary>
    private int _switchDepth;

    private readonly Stack<LoopScope> _loops = new();

    /// <summary>PubVar types of the current run's lowering (release forEach typing).</summary>
    private IReadOnlyDictionary<string, string>? _pubVarTypes;

    /// <summary>
    /// Emit one cancellation check per this many emitted statements. Bounds the
    /// instrumentation overhead on long straight-line programs while keeping
    /// cancellation latency bounded (worst case: a check fires N statements late).
    /// </summary>
    private const int CancelCheckInterval = 1000;

    /// <summary>Checkpoint id for the execution-complete stop point (never collides with n_XXXXXXXX node ids).</summary>
    private const string ExecutionEndCheckpointId = "end";

    /// <summary>
    /// One enclosing loop. <see cref="HasLabel"/> is set when the body contains a
    /// <c>break</c> hosted by a `switch`, i.e. the case where the loop must be left by a
    /// jump rather than by C#'s `break` (which would only leave the switch).
    /// </summary>
    private readonly record struct LoopScope(string Label, bool HasLabel);

    /// <summary>
    /// The shared generator entry point. Both facades funnel here; only
    /// <paramref name="hasDebugger"/> decides whether the instrumentation is emitted.
    /// </summary>
    protected string GenerateCore(Workflow ir, LoweringResult? lowering, bool hasDebugger)
    {
        _isDebug = hasDebugger;
        _cancelCheckCounter = 0;
        _condCounter = 0;
        _tempCounter = 0;
        _loopCounter = 0;
        _switchDepth = 0;
        _loops.Clear();
        _pipeCounter = 0;
        _ir = ir;
        _pubVarTypes = lowering?.PubVarTypes;
        _helperNames = new HashSet<string>(
            ir.HelperFunctions.Where(h => !string.IsNullOrEmpty(h.Name)).Select(h => h.Name!),
            StringComparer.Ordinal);

        _sb.Clear();
        _indent = 0;
        EmitClassHeader(ir, lowering);
        var body = CaptureBody(() =>
        {
            EmitBody(ir.Body, NodePath.Top);
            // Execution-complete stop point: in step-through mode the debugger pauses here
            // once more after the last node, so the user steps once to formally finish the
            // debug session (free-run / Continue passes straight through).
            if (_isDebug) EmitCheckpoint(ExecutionEndCheckpointId, "end");
        });
        EmitRunMethod(body);
        // Helpers MUST be emitted on the debug path too — Run and Debug generate the
        // same G surface, otherwise every helper call fails with CS1061 in debug runs.
        EmitHelperFunctions(ir);
        EmitClassFooter();
        return _sb.ToString();
    }

    /// <summary>
    /// Emits one debugger stop point. A no-op in release mode, which is why the release
    /// output contains no <c>Checkpoint</c> text at all.
    /// </summary>
    /// <remarks>
    /// Awaited, not blocking: the previous synchronous <c>G.Checkpoint</c> parked the thread
    /// in GetAwaiter().GetResult() for the whole pause, so every paused debug run held
    /// a thread-pool thread hostage until the user pressed Continue.
    /// </remarks>
    private void EmitCheckpoint(string stmtId, string lexicalPath)
    {
        if (!_isDebug) return;
        EmitLine($"await this.CheckpointAsync(\"{stmtId}\", \"{lexicalPath}\");");
    }

    // ── Body / statement dispatch ──
    //
    // Path convention mirrors BpRenderer exactly (Lens/BpGraphLens/BpRenderer.cs);
    // all path shapes are centralised in Ir/NodePath.cs (single source of truth):
    //   • top-level:      NodePath.Stmt(NodePath.Top, i)          → /top/stmt/{i}
    //   • if-then body:   NodePath.Stmt(NodePath.Then(p), i)      → {parentPath}/then/stmt/{i}   (parentPath = the If statement's own path)
    //   • if-else body:   NodePath.Stmt(NodePath.Else(p), i)      → {parentPath}/else/stmt/{i}
    //   • forEach body:   NodePath.Stmt(NodePath.Body(p), i)      → {parentPath}/body/stmt/{i}
    //   • while body:     NodePath.Stmt(NodePath.Body(p), i)      → {parentPath}/body/stmt/{i}
    //   • switch arm i:   NodePath.Stmt(NodePath.Arm(p, i), j)    → {parentPath}/arm/{i}/stmt/{j}
    //   • switch default: NodePath.Stmt(NodePath.Default(p), j)   → {parentPath}/default/stmt/{j}
    //
    // Control-flow node paths (used as the data-wire target identifier):
    //   • Branch (If):    {parentPath}                     — Condition wire: w:{NodeId.Of(parentPath)}:Condition
    //   • Each:           {parentPath}                     — List wire:       w:{NodeId.Of(parentPath)}:List
    //   • While:          {parentPath}                     — Condition wire: w:{NodeId.Of(parentPath)}:Condition
    //   • Switch:         {parentPath}                     — Selector wire:   w:{NodeId.Of(parentPath)}:Selector
    //
    // Pipeline segment path: NodePath.Segment(stmtPath, i)  — output wire: w:{NodeId.Of(stmtPath + "/seg/" + i)}
    //
    // Checkpoint ids equal BP node ids (both derive from the same path via
    // NodeId.Of — see Ir/NodeId.cs). This is the foundation that lets a
    // breakpoint set on a BP node fire when execution reaches the matching
    // IR statement. (Discussion notes §十二-I MVP-required debug UX.)
    //
    // Pipeline statements checkpoint at NODE granularity — every source and
    // segment node gets its own stop point (the BP user's mental model is
    // node-by-node stepping: `a > Print` pauses on a, then on Print).
    // Control-flow statements checkpoint INSIDE their Emit* method, AFTER the
    // condition/source sub-graph evaluates — so the highlight order matches the
    // BP exec chain (… → condition nodes → Branch/Each/While/Switch → body).
    // break/continue (terminators, no sub-graph) keep the statement-level point.

    /// <summary>
    /// Emits a statement sequence. Returns true when the last statement was an
    /// unconditional jump, so <see cref="EmitSwitch"/> can omit the trailing
    /// <c>break;</c> that would otherwise be unreachable (CS0162).
    /// </summary>
    private bool EmitBody(ImmutableArray<Statement> body, string scopePath)
    {
        var lastWasJump = false;
        for (int i = 0; i < body.Length; i++)
            lastWasJump = EmitStatement(body[i], NodePath.Stmt(scopePath, i));
        return lastWasJump;
    }

    private bool EmitStatement(Statement stmt, string stmtPath)
    {
        // Release mode only: the instrumentation path has its own cancellation points
        // (checkpoints consult the same token), and adding both would double the cost.
        if (!_isDebug) EmitCancellationCheck();

        switch (stmt)
        {
            case PipelineStatement p:
                EmitPipeline(p, stmtPath);
                return false;
            case IfStatement iff:
                EmitIf(iff, stmtPath);
                return false;
            case ForEachStatement fe:
                EmitForEach(fe, stmtPath);
                return false;
            case WhileStatement ws:
                EmitWhile(ws, stmtPath);
                return false;
            case SwitchStatement sw:
                EmitSwitch(sw, stmtPath);
                return false;
            case BreakStatement:
                EmitBreak(stmtPath);
                return true;
            case ContinueStatement:
                EmitCheckpoint(NodeId.Of(stmtPath), stmtPath);
                EmitLine("continue;");
                return true;
            default:
                throw new InvalidOperationException($"Unknown statement kind: {stmt.Kind}");
        }
    }

    /// <summary>
    /// Emits `break`. KScript's `break` escapes the enclosing LOOP (Ir/Statements/
    /// LoopControlStatements.cs, §十二-D), but C# resolves `break` to the nearest
    /// breakable statement — so inside a switch arm it only left the switch and the loop
    /// kept iterating. When a switch encloses the break, jump to the loop's exit label.
    /// </summary>
    private void EmitBreak(string stmtPath)
    {
        EmitCheckpoint(NodeId.Of(stmtPath), stmtPath);

        if (_switchDepth > 0 && _loops.Count > 0 && _loops.Peek().HasLabel)
        {
            EmitLine($"goto {_loops.Peek().Label};");
            return;
        }
        EmitLine("break;");
    }

    private void EmitIf(IfStatement iff, string stmtPath)
    {
        string conditionExpr;
        if (_isDebug)
        {
            // Condition wire: the data source feeding Branch.Condition. Source path
            // is {stmtPath}/cond (mirrors BpRenderer:323). The wireId targets the
            // Branch node + its Condition input pin, so the frontend can compose it
            // from BlueprintConnection.TargetNodeId + TargetPin.Name.
            EmitConditionEvaluation(iff.Condition, stmtPath, "Condition", NodePath.Condition(stmtPath));
            // Branch checkpoint AFTER the condition sub-graph (BP exec order:
            // … → condition nodes → Branch → branches).
            EmitCheckpoint(NodeId.Of(stmtPath), stmtPath);
            conditionExpr = $"this.ToBool(__cond_{_condCounter - 1})";
        }
        else
        {
            conditionExpr = RenderCondition(iff.Condition);
        }

        EmitLine($"if ({conditionExpr})");
        EmitLine("{");
        Indent();
        EmitBody(iff.ThenBody, NodePath.Then(stmtPath));
        Dedent();
        if (iff.ElseBody.Length > 0)
        {
            EmitLine("} else {");
            Indent();
            EmitBody(iff.ElseBody, NodePath.Else(stmtPath));
            Dedent();
        }
        EmitLine("}");
    }

    private void EmitForEach(ForEachStatement fe, string stmtPath)
    {
        if (_isDebug)
        {
            // List wire: the data source feeding Each.List. Source path is {stmtPath}/src.
            EmitConditionEvaluation(fe.Source, stmtPath, "List", NodePath.SourceRoot(stmtPath));
            // Each checkpoint AFTER the source sub-graph (BP exec order:
            // … → source nodes → Each → body).
            EmitCheckpoint(NodeId.Of(stmtPath), stmtPath);
            EmitLine($"foreach (var {fe.ItemName} in this.Enumerate(__cond_{_condCounter - 1}))");
        }
        else
        {
            EmitLine($"foreach (var {fe.ItemName} in {RenderForEachSource(fe.Source)})");
        }

        EmitLine("{");
        Indent();
        if (!_isDebug) EmitLoopIterationCheck();
        var scope = PushLoop(fe.Body);
        PushLocal(fe.ItemName);
        EmitBody(fe.Body, NodePath.Body(stmtPath));
        PopLocal(fe.ItemName);
        PopLoop();
        Dedent();
        EmitLine("}");
        EmitLoopExitLabel(scope);
    }

    private void EmitWhile(WhileStatement ws, string stmtPath)
    {
        // CRITICAL (instrumented mode): the condition must be re-evaluated EVERY
        // iteration (its variables typically change inside the body). Evaluating it
        // before the loop would freeze the condition at its initial value — a true
        // initial condition then loops forever (the generated `while (__cond_0)` never
        // re-reads the variables). The while(true) + break form keeps the per-iteration
        // OnWireValue publication. The While checkpoint sits AFTER the condition
        // sub-graph checkpoints, matching the BP exec order (… → condition nodes →
        // While → body) on every iteration.
        EmitLine(_isDebug ? "while (true)" : $"while ({RenderCondition(ws.Condition)})");
        EmitLine("{");
        Indent();
        if (_isDebug)
        {
            EmitConditionEvaluation(ws.Condition, stmtPath, "Condition", NodePath.Condition(stmtPath));
            EmitCheckpoint(NodeId.Of(stmtPath), stmtPath);
            EmitLine($"if (!this.ToBool(__cond_{_condCounter - 1})) break;");
        }
        else
        {
            EmitLoopIterationCheck();
        }

        var scope = PushLoop(ws.Body);
        EmitBody(ws.Body, NodePath.Body(stmtPath));
        PopLoop();
        Dedent();
        EmitLine("}");
        EmitLoopExitLabel(scope);
    }

    private void EmitSwitch(SwitchStatement sw, string stmtPath)
    {
        string selectorExpr;
        if (_isDebug)
        {
            // Selector wire: the data source feeding Switch.Selector. Source path is {stmtPath}/sel.
            EmitConditionEvaluation(sw.Selector, stmtPath, "Selector", NodePath.Selector(stmtPath));
            // Switch checkpoint AFTER the selector sub-graph (BP exec order:
            // … → selector nodes → Switch → arms).
            EmitCheckpoint(NodeId.Of(stmtPath), stmtPath);
            selectorExpr = $"__cond_{_condCounter - 1}";
        }
        else
        {
            selectorExpr = RenderKsNode(sw.Selector);
        }

        EmitLine($"switch ({selectorExpr})");
        EmitLine("{");
        Indent();
        _switchDepth++;
        for (int i = 0; i < sw.Arms.Length; i++)
        {
            var label = i < sw.ArmLabels.Length ? sw.ArmLabels[i] : i;
            EmitLine($"case {label}:");
            EmitLine("{");
            Indent();
            var jumped = EmitBody(sw.Arms[i], NodePath.Arm(stmtPath, i));
            if (!jumped) EmitLine("break;");
            Dedent();
            EmitLine("}");
        }
        if (sw.Default.Length > 0)
        {
            EmitLine("default:");
            EmitLine("{");
            Indent();
            var jumped = EmitBody(sw.Default, NodePath.Default(stmtPath));
            if (!jumped) EmitLine("break;");
            Dedent();
            EmitLine("}");
        }
        _switchDepth--;
        Dedent();
        EmitLine("}");
    }

    // ── Loop exit labels ──

    private LoopScope PushLoop(ImmutableArray<Statement> body)
    {
        var scope = new LoopScope($"__loop_end_{_loopCounter++}", ContainsSwitchHostedBreak(body, false));
        _loops.Push(scope);
        return scope;
    }

    private void PopLoop() => _loops.Pop();

    private void EmitLoopExitLabel(LoopScope scope)
    {
        // Emitted only for loops that actually need it, so ordinary loops keep the exact
        // generated shape they had before. A labelled block (not a labelled empty
        // statement) cannot trip CS0642.
        if (scope.HasLabel) EmitLine($"{scope.Label}: {{ }}");
    }

    /// <summary>
    /// True when <paramref name="body"/> contains a <c>break</c> that a C# compiler would
    /// bind to a `switch` — i.e. one lexically inside a switch without an intervening
    /// loop. Nested loops own their own breaks and are therefore not scanned.
    /// </summary>
    private static bool ContainsSwitchHostedBreak(ImmutableArray<Statement> body, bool insideSwitch)
    {
        foreach (var stmt in body)
        {
            switch (stmt)
            {
                case BreakStatement when insideSwitch:
                    return true;
                case IfStatement iff:
                    if (ContainsSwitchHostedBreak(iff.ThenBody, insideSwitch)
                        || ContainsSwitchHostedBreak(iff.ElseBody, insideSwitch))
                        return true;
                    break;
                case SwitchStatement sw:
                    foreach (var arm in sw.Arms)
                        if (ContainsSwitchHostedBreak(arm, true)) return true;
                    if (ContainsSwitchHostedBreak(sw.Default, true)) return true;
                    break;
                case ForEachStatement:
                case WhileStatement:
                    // A nested loop is the break target for anything inside it.
                    break;
            }
        }
        return false;
    }

    // ── Release-mode instrumentation ──

    /// <summary>
    /// Global cancellation check: emitted every <see cref="CancelCheckInterval"/>
    /// statements so long straight-line programs stay cancellable (W-1). The token is
    /// <see cref="ExecutionGlobals.DebugToken"/>, set by the backend from the caller's
    /// CancellationToken — the same field the debug path's Checkpoint consults. On a
    /// cancelled token <c>ThrowIfCancellationRequested</c> throws
    /// <see cref="OperationCanceledException"/>, which the backend unwraps from the
    /// reflection TargetInvocationException and rethrows as a cancellation.
    /// </summary>
    private void EmitCancellationCheck()
    {
        if (++_cancelCheckCounter < CancelCheckInterval) return;
        _cancelCheckCounter = 0;
        EmitLine("this.DebugToken.ThrowIfCancellationRequested();");
    }

    /// <summary>
    /// Per-iteration cancellation check emitted at the top of every loop body
    /// (while/foreach). The emit-time global counter alone cannot bound an infinite
    /// loop — a body of a few statements would never accumulate 1000 emits — so every
    /// iteration pays one token check (a near-free field read on a non-cancelled token)
    /// and `while true` workflows become stoppable via Stop/cancellation (W-1).
    /// </summary>
    private void EmitLoopIterationCheck()
        => EmitLine("this.DebugToken.ThrowIfCancellationRequested();");

    /// <summary>
    /// Renders a forEach collection source. <see cref="System.Text.Json.JsonElement"/>
    /// does not implement IEnumerable, and object?-typed sources may hold a JSON array
    /// at runtime — both are routed through the runtime <c>Enumerate</c> helper so the
    /// standard "iterate a JSON array" idiom compiles. Strongly-typed collections
    /// (e.g. Range's int[]) keep the direct foreach, byte-identical to before.
    /// </summary>
    private string RenderForEachSource(KsNode source)
    {
        string? staticType = null;
        if (source is KsIdentifier id && _pubVarTypes is not null
            && _pubVarTypes.TryGetValue(id.Name, out var varType))
        {
            staticType = varType;
        }
        else if (source is KsPipeline pipe && pipe.Segments.Length > 0)
        {
            // A pipeline source (e.g. `Range(0, 5, 1) > Reverse`) ends at its last
            // segment's method, so that method's runtime return type is what forEach
            // has to iterate.
            staticType = RuntimeTypeKey(pipe.Segments[^1].Target);
        }
        else if (source is KsCall call)
        {
            staticType = RuntimeTypeKey(call.MethodName);
        }
        else if (source is KsLiteral)
        {
            // A literal source is a string/array literal at best; Enumerate handles both
            // the JSON-array-text case and plain strings.
            staticType = "object";
        }

        if (staticType is "JsonElement" or "object") return $"this.Enumerate({RenderKsNode(source)})";

        // A helper call's return type is whatever the author declared; unless it is a
        // concrete collection, route it through Enumerate rather than emitting a
        // foreach over a value whose shape is only known at run time (CS1579).
        if (source is KsCall helperCall && IsHelper(helperCall.MethodName))
        {
            var declared = DeclaredHelperReturnType(helperCall.MethodName);
            return IsKnownCollectionType(declared)
                ? RenderKsNode(source)
                : $"this.Enumerate({RenderKsNode(source)})";
        }

        return RenderKsNode(source);
    }

    /// <summary>Maps a builtin's runtime return type to the small vocabulary
    /// <see cref="RenderForEachSource"/> branches on; null for concrete collections.</summary>
    private string? RuntimeTypeKey(string methodName)
        => BuiltinRuntimeTypes.Resolve(BaseType, methodName) switch
        {
            { } actual when actual == typeof(object) => "object",
            { } actual when actual == typeof(System.Text.Json.JsonElement) => "JsonElement",
            { } actual when IsKnownCollection(actual) => null,
            { } => "object",
            null => null,
        };

    private static bool IsKnownCollection(Type type)
        => type.IsArray
           || typeof(System.Collections.IEnumerable).IsAssignableFrom(type)
           || type.IsGenericType;

    private static bool IsKnownCollectionType(string? declared)
        => declared is not null
           && (declared.EndsWith("[]", StringComparison.Ordinal)
               || declared.Contains("List<", StringComparison.Ordinal)
               || declared.Contains("Dictionary<", StringComparison.Ordinal)
               || declared.Contains("IEnumerable", StringComparison.Ordinal)
               || declared.Contains("HashSet", StringComparison.Ordinal));

    private bool IsHelper(string name)
        => _ir.HelperFunctions.Any(h => string.Equals(h.Name, name, StringComparison.Ordinal));

    private string? DeclaredHelperReturnType(string name)
        => _ir.HelperFunctions.FirstOrDefault(h => string.Equals(h.Name, name, StringComparison.Ordinal))?.ReturnType;

    // ── Pipelines ──

    private void EmitPipeline(PipelineStatement p, string stmtPath)
    {
        if (_isDebug) EmitDebugPipeline(p, stmtPath);
        else EmitReleasePipeline(p);
    }

    private void EmitReleasePipeline(PipelineStatement p)
    {
        if (p.Segments.Length == 0)
        {
            if (p.Sources.Length == 1 && p.Sources[0] is KsCall call)
            {
                EmitLine($"{RenderCallStatement(call)};");
                return;
            }
            if (p.Sources.Length == 0)
            {
                // An empty pipeline statement is a no-op; indexing Sources[0] here threw
                // IndexOutOfRangeException out of codegen (which the compiler path reports
                // as "compilation threw an exception", hiding the real shape).
                EmitLine("/* empty pipeline statement */");
                return;
            }
            EmitLine($"/* bare expression: {RenderKsNode(p.Sources[0])} */");
            return;
        }

        string? currentExpr = null;
        bool lastWasAssignment = false;

        for (int segIdx = 0; segIdx < p.Segments.Length; segIdx++)
        {
            var seg = p.Segments[segIdx];
            lastWasAssignment = false;

            // A helper-named segment is NEVER a variable tap — helper bodies are
            // emitted as methods on G, so writing `this.{helper} = ...` would be
            // CS1656 (method group). This also heals IR that was reverse-projected
            // before BpRenderer learned the helper names.
            bool isVarTap = (seg.IsVariableTap && !_helperNames.Contains(seg.Target))
                         || KsSegmentClassifier.IsVariableTap(seg, name => _registry.Contains(name), _helperNames);

            if (isVarTap)
            {
                var tapValue = currentExpr
                    ?? (p.Sources.Length > 0 ? RenderKsNode(p.Sources[0]) : "null");
                EmitLine($"this.{seg.Target} = {tapValue};");
                currentExpr = $"this.{seg.Target}";
                lastWasAssignment = true;
                continue;
            }

            IEnumerable<string> inputArgs = segIdx == 0
                ? p.Sources.Select(RenderKsNode)
                : new[] { currentExpr ?? "null" };
            var allArgs = BuildArgList(seg.Arguments, inputArgs);
            var callExpr = Await($"{MethodRefFor(seg.Target)}({allArgs})", seg.Target);

            // A void call in a non-final segment has no value to hand downstream; emit it
            // as a statement and let the next segment see null (previously the void
            // expression itself became the next call's argument — a compile error, but
            // only on the release path because the debug path already split these out).
            if (IsVoidFunction(seg.Target) && segIdx < p.Segments.Length - 1)
            {
                EmitLine($"{callExpr};");
                currentExpr = "null";
                continue;
            }

            currentExpr = callExpr;
        }

        if (!lastWasAssignment && currentExpr is not null)
            EmitLine($"{currentExpr};");
    }

    /// <summary>
    /// Instrumented pipeline: node-granularity checkpoints, data-wire publication and
    /// single evaluation of every node.
    /// </summary>
    private void EmitDebugPipeline(PipelineStatement p, string stmtPath)
    {
        // Bare call: Print("hello") — one source that is a KsCall, no segments.
        // The function node occupies the statement's own path (mirrors BpRenderer:164).
        if (p.Segments.Length == 0 && p.Sources.Length == 1 && p.Sources[0] is KsCall call)
        {
            EmitCheckpoint(NodeId.Of(stmtPath), stmtPath);
            EmitLine($"{RenderCall(call.MethodName, call.Args.Select(RenderKsNode))};");
            // No data output to record (bare call has no Value pin consumer).
            return;
        }

        if (p.Segments.Length == 0)
        {
            // No-op read (bare identifier/literal line): a single usage node at src/0.
            var srcPath = NodePath.Source(stmtPath, 0);
            EmitCheckpoint(NodeId.Of(srcPath), srcPath);
            EmitLine($"/* bare expression: {(p.Sources.Length > 0 ? RenderKsNode(p.Sources[0]) : "null")} */");
            return;
        }

        // Every source is evaluated EXACTLY ONCE into a temporary. The old code published
        // the source expression on its data wire and then inlined the same expression into
        // the first segment's argument list (and a variable tap in first position
        // evaluated it a third time), so `Tick() > Print` ran Tick two or three times in
        // debug mode while the release path ran it once.
        var sourceVars = new string[p.Sources.Length];
        for (int i = 0; i < p.Sources.Length; i++)
        {
            var srcPath = NodePath.Source(stmtPath, i);
            EmitCheckpoint(NodeId.Of(srcPath), srcPath);
            var tmp = NextTemp("__src");
            EmitLine($"var {tmp} = {RenderKsNode(p.Sources[i])};");
            EmitLine($"this.OnWireValue(\"w:{NodeId.Of(srcPath)}\", {tmp});");
            sourceVars[i] = tmp;
        }

        string? currentVar = null;

        for (int i = 0; i < p.Segments.Length; i++)
        {
            var seg = p.Segments[i];
            string segPath = NodePath.Segment(stmtPath, i);
            string segNodeId = NodeId.Of(segPath);
            EmitCheckpoint(segNodeId, segPath);
            string outputVar = $"__pipe_{_pipeCounter++}";
            bool isVarTap = (seg.IsVariableTap && !_helperNames.Contains(seg.Target))
                         || KsSegmentClassifier.IsVariableTap(seg, name => _registry.Contains(name), _helperNames);

            if (isVarTap)
            {
                // Variable tap: write to PubVar + notify. The "wire" here is the
                // VariableNode's input pin — its value equals what was written.
                string? tapValue = i == 0
                    ? (sourceVars.Length > 0 ? sourceVars[0] : "null")
                    : currentVar;
                if (tapValue is null)
                {
                    // Reached only by a tap immediately after a void segment (no value to
                    // hand on). Keeping the declaration would be `var x = null` (CS0815).
                    EmitLine($"this.{seg.Target} = null;");
                    EmitLine($"this.OnVarChanged(\"{seg.Target}\", this.{seg.Target});");
                    currentVar = null;
                    continue;
                }
                EmitLine($"this.{seg.Target} = {tapValue};");
                EmitLine($"var {outputVar} = {tapValue};");
                // Notify PubVar change (variable panel update).
                EmitLine($"this.OnVarChanged(\"{seg.Target}\", this.{seg.Target});");
                // Also publish as a wire value so a connection hovered between the
                // upstream segment and this VariableNode shows the flowing value.
                // The wireId uses the VariableNode's own path (matches BpRenderer:190).
                EmitLine($"this.OnWireValue(\"w:{segNodeId}\", {outputVar});");
                currentVar = outputVar;
                continue;
            }

            IEnumerable<string> inputs = i == 0 ? sourceVars : new[] { currentVar ?? "null" };
            string args = BuildArgList(seg.Arguments, inputs);
            string callExpr = Await($"{MethodRefFor(seg.Target)}({args})", seg.Target);

            if (IsVoidFunction(seg.Target))
            {
                // Void segment (Print / Pause / WriteTextFile / StartPlugin / ...):
                // no return value to bind into a __pipe variable or to publish as a
                // wire value. The pipeline's value stream ends here — a following
                // segment defensively receives null.
                EmitLine($"{callExpr};");
                currentVar = null;
            }
            else
            {
                EmitLine($"var {outputVar} = {callExpr};");
                // Function call output wire — segment node's primary data output pin.
                EmitLine($"this.OnWireValue(\"w:{segNodeId}\", {outputVar});");
                currentVar = outputVar;
            }
        }
    }

    // ── Control-flow condition evaluation (instrumented mode) ──

    /// <summary>
    /// Evaluates a control-flow condition/selector/source expression into a fresh local
    /// (<c>__cond_N</c>), emitting node-granularity checkpoints and wire publications
    /// that mirror BpRenderer's condition sub-graph paths:
    ///   • single expression (`while i:`)           → one node at {condPath}
    ///   • pipeline (`while i, 3 > Compare(...)`)   → {condPath}/src/{i} + {condPath}/seg/{i}
    /// Every condition/source node therefore gets its own StepOver stop point and its
    /// data port shows the runtime value. Also emits the control-flow input wire
    /// (w:{ctrlNodeId}:{pinName}) that feeds the Branch/While/Switch/Each data pin.
    /// </summary>
    /// <remarks>
    /// A pipeline condition is evaluated SEGMENT BY SEGMENT: each segment's checkpoint and
    /// wire publication happens with that segment's own value in hand, and the final
    /// condition value is the last segment's result. The previous form emitted every
    /// checkpoint first and then evaluated the whole pipeline in one expression, so the
    /// intermediate ports published nothing and the highlight order was wrong.
    /// </remarks>
    /// <param name="cond">The condition/selector KsNode (Identifier / Literal / Call / Pipeline).</param>
    /// <param name="ctrlNodePath">Path of the control-flow node itself (used to compute its nodeId).</param>
    /// <param name="inputPinName">Name of the input pin this value feeds (Condition / List / Selector).</param>
    /// <param name="condPath">Path of the condition data-source node (mirrors BpRenderer's {path}/cond|src|sel).</param>
    private void EmitConditionEvaluation(KsNode cond, string ctrlNodePath, string inputPinName, string condPath)
    {
        string ctrlNodeId = NodeId.Of(ctrlNodePath);
        string condVar = $"__cond_{_condCounter++}";

        if (cond is KsPipeline pipe && pipe.Segments.Length > 0)
        {
            var sourceVars = new string[pipe.Sources.Length];
            for (int i = 0; i < pipe.Sources.Length; i++)
            {
                var srcPath = NodePath.Source(condPath, i);
                EmitCheckpoint(NodeId.Of(srcPath), srcPath);
                var tmp = NextTemp("__src");
                EmitLine($"var {tmp} = {RenderKsNode(pipe.Sources[i])};");
                EmitLine($"this.OnWireValue(\"w:{NodeId.Of(srcPath)}\", {tmp});");
                sourceVars[i] = tmp;
            }

            string? currentVar = null;
            for (int i = 0; i < pipe.Segments.Length; i++)
            {
                var seg = pipe.Segments[i];
                var segPath = NodePath.Segment(condPath, i);
                string segNodeId = NodeId.Of(segPath);
                EmitCheckpoint(segNodeId, segPath);
                bool isLast = i == pipe.Segments.Length - 1;
                string outVar = isLast ? condVar : NextTemp("__seg");

                bool isVarTap = (seg.IsVariableTap && !_helperNames.Contains(seg.Target))
                             || KsSegmentClassifier.IsVariableTap(seg, name => _registry.Contains(name), _helperNames);
                if (isVarTap)
                {
                    var tapValue = i == 0
                        ? (sourceVars.Length > 0 ? sourceVars[0] : "null")
                        : (currentVar ?? "null");
                    EmitLine($"this.{seg.Target} = {tapValue};");
                    EmitLine($"var {outVar} = {tapValue};");
                    EmitLine($"this.OnVarChanged(\"{seg.Target}\", this.{seg.Target});");
                    EmitLine($"this.OnWireValue(\"w:{segNodeId}\", {outVar});");
                    currentVar = outVar;
                    continue;
                }

                IEnumerable<string> inputs = i == 0 ? sourceVars : new[] { currentVar ?? "null" };
                var args = BuildArgList(seg.Args, inputs);
                var callExpr = Await($"{MethodRefFor(seg.Target)}({args})", seg.Target);

                if (IsVoidFunction(seg.Target) && !isLast)
                {
                    // No value to hand downstream; the next segment defensively sees null.
                    EmitLine($"{callExpr};");
                    currentVar = "null";
                    continue;
                }

                EmitLine($"var {outVar} = {callExpr};");
                EmitLine($"this.OnWireValue(\"w:{segNodeId}\", {outVar});");
                currentVar = outVar;
            }
        }
        else
        {
            EmitCheckpoint(NodeId.Of(condPath), condPath);
            EmitLine($"var {condVar} = {RenderKsNode(cond)};");
            EmitLine($"this.OnWireValue(\"w:{NodeId.Of(condPath)}\", {condVar});");
        }

        // The control-flow input wire: value flowing into the Branch/While/Switch/Each
        // data input pin (the frontend composes this id from the connection's target
        // node + pin name).
        EmitLine($"this.OnWireValue(\"w:{ctrlNodeId}:{inputPinName}\", {condVar});");
    }

    private string NextTemp(string prefix) => $"{prefix}_{_tempCounter++}";

    // ── Class shell ──

    /// <summary>
    /// Renders a control-flow condition/selector so it is usable as a C# bool. An
    /// expression whose static type is <c>object?</c> (a plugin call, a dict lookup, a
    /// <c>dynamic</c> var) cannot be used directly — CS0266 — so it goes through the
    /// runtime <c>ToBool</c> converter instead. Statically-typed bools are left alone, so
    /// the hot path keeps zero boxing.
    /// </summary>
    protected string RenderCondition(KsNode node)
    {
        var expr = RenderKsNode(node);
        return ReturnsObject(node) ? $"this.ToBool({expr})" : expr;
    }

    /// <summary>True when the node's runtime method is declared to return <c>object?</c>.</summary>
    protected bool ReturnsObject(KsNode node)
    {
        var method = node switch
        {
            KsCall call => call.MethodName,
            KsPipeline pipe when pipe.Segments.Length > 0 => pipe.Segments[^1].Target,
            KsPipelineSegment seg when !seg.IsVariableTap => seg.Target,
            _ => null,
        };
        if (method is null) return false;
        return BuiltinRuntimeTypes.Resolve(BaseType, method) == typeof(object);
    }

    /// <summary>
    /// True when the named function returns no value (no output ports). A void call in a
    /// pipeline's non-final position would otherwise be assigned to the temporary that
    /// feeds the next segment (CS8150).
    /// </summary>
    protected bool IsVoidFunction(string name)
    {
        if (_registry.Get(name) is { } bi)
            return !bi.OutputPorts.Any();
        foreach (var h in _ir.HelperFunctions)
        {
            if (string.Equals(h.Name, name, StringComparison.Ordinal))
                return string.Equals(h.ReturnType, "void", StringComparison.OrdinalIgnoreCase);
        }
        return false;
    }

    protected virtual void EmitClassHeader(Workflow ir, LoweringResult? lowering)
    {
        EmitLine("using System;");
        EmitLine("using System.Collections.Generic;");
        // JsonElement-typed fields (TypeInferer maps pin Json → JsonElement) are only
        // legal with this using present. Emitted conditionally so fixtures without
        // Json-producing vars keep their exact generated-source bytes.
        var hasJsonElementType =
            (lowering?.PubVarTypes.Values.Any(t => t.Contains("JsonElement")) ?? false)
            || ir.Constants.Values.Any(c => c.Type.Contains("JsonElement"))
            || ir.GlobalVars.Values.Any(g => g.Type.Contains("JsonElement"))
            // Helper bodies are copied into the generated source verbatim, so a helper
            // whose signature or code mentions JsonElement needs the using just as much
            // as a declared field does.
            || ir.HelperFunctions.Any(h =>
                (h.ReturnType?.Contains("JsonElement") ?? false)
                || (h.Code?.Contains("JsonElement") ?? false)
                || h.Parameters.Any(p => p.Type.Contains("JsonElement")));
        if (hasJsonElementType)
            EmitLine("using System.Text.Json;");
        EmitLine("using KitX.WorkflowV6.Backend.Runtime;");
        EmitLine("");
        EmitLine("namespace KitX.WorkflowV6.Generated;");
        EmitLine("");
        EmitLine($"public sealed class G : {BaseTypeName}");
        EmitLine("{");
        _indent++;

        // Generate strongly-typed fields. PubVarTypes (from TypeInferer) is the
        // primary source, but it may be incomplete when lowering is null (BP mode)
        // or when ScriptCompiler's fallback path is used. Fall back to ir.Constants
        // and ir.GlobalVars directly so no declared variable is ever missing.
        var emitted = new HashSet<string>(StringComparer.Ordinal);
        if (lowering is not null)
        {
            foreach (var (name, type) in lowering.PubVarTypes)
            {
                if (emitted.Add(name))
                    EmitLine($"public {KsTypeToCSharp(type)} {name}{RenderDeclInitializer(name, ir)};");
            }
        }
        foreach (var (name, c) in ir.Constants)
        {
            if (emitted.Add(name))
                EmitLine($"public {KsTypeToCSharp(c.Type)} {name}{RenderDeclInitializer(name, ir)};");
        }
        foreach (var (name, g) in ir.GlobalVars)
        {
            if (emitted.Add(name))
                EmitLine($"public {KsTypeToCSharp(g.Type)} {name}{RenderDeclInitializer(name, ir)};");
        }
        EmitLine("");
        EmitApplyOverrides(ir);
        EmitLine("");
    }

    /// <summary>
    /// Emits <c>G.ApplyOverrides</c>: the per-run constant/global values, validated and
    /// assigned to the declared fields. This is what lets a run with different inputs
    /// reuse one compiled assembly — rewriting the IR instead would change the compile
    /// hash and force a 50–300 ms Roslyn rebuild per distinct payload.
    /// </summary>
    private void EmitApplyOverrides(Workflow ir)
    {
        EmitLine("public override void ApplyOverrides(IReadOnlyDictionary<string, string?> overrides)");
        EmitLine("{");
        Indent();
        EmitLine("if (overrides is null || overrides.Count == 0) return;");

        foreach (var (name, type) in DeclaredTypes(ir))
        {
            if (!TryRenderOverrideAssignment(name, type, out var assignment)) continue;
            EmitLine($"if (overrides.TryGetValue(\"{name}\", out var __ov_{name}) && __ov_{name} is not null)");
            EmitLine("{");
            Indent();
            EmitLine(assignment);
            Dedent();
            EmitLine("}");
        }

        Dedent();
        EmitLine("}");
    }

    /// <summary>Declared constant/global names and their KS type, in declaration order.</summary>
    private static IEnumerable<(string Name, string Type)> DeclaredTypes(Workflow ir)
    {
        foreach (var (name, c) in ir.Constants) yield return (name, c.Type);
        foreach (var (name, g) in ir.GlobalVars) yield return (name, g.Type);
    }

    /// <summary>
    /// Renders the assignment for one declared name, or returns false when the declared
    /// type has no override encoding (then the field keeps its default, which is the
    /// behaviour a caller can predict).
    /// </summary>
    private static bool TryRenderOverrideAssignment(string name, string type, out string assignment)
    {
        var csharpType = KsTypeToCSharp(type);
        const string parse = "KitX.WorkflowV6.Ir.WorkflowOverrides.ParseTypedOverride";
        var ksType = type.Trim().ToLowerInvariant();

        switch (ksType)
        {
            case "string":
            case "bool":
            case "int":
            case "long":
            case "double":
            case "float":
            case "char":
            case "object":
            case "dynamic":
            case "jsonelement":
            case "json":
                assignment = $"this.{name} = ({csharpType}){parse}(__ov_{name}, \"{ksType}\")!;";
                return true;
            case "dict":
                assignment = $"this.{name} = this.JsonToDict({parse}(__ov_{name}, \"dict\"));";
                return true;
            default:
                assignment = string.Empty;
                return false;
        }
    }

    /// <summary>Maps a KS type keyword to its C# type name. Non-mapped types pass through.
    /// <c>dynamic</c> deliberately becomes <c>object</c>: the generated code never uses
    /// dynamic dispatch (fields are only assigned and passed to object?-parameter
    /// builtins), and a raw <c>dynamic</c> field requires the Microsoft.CSharp binder
    /// reference (CS1980) for zero benefit.</summary>
    protected static string KsTypeToCSharp(string ksType) => ksType switch
    {
        "dict" => "Dictionary<string, object?>",
        "dynamic" => "object",
        _ => ksType,
    };

    /// <summary>
    /// Renders the C# field-initialiser fragment for a declared PubVar/Const. Dict decls use the
    /// structured <see cref="KsDictLiteral"/>; scalar decls use their verbatim literal text
    /// (Package/Dict-Type-Design.md §2.1 — initialisers are literals only, so the text is valid
    /// C#). Returns "" when there is no initialiser.
    /// </summary>
    protected string RenderDeclInitializer(string name, Workflow ir)
    {
        if (ir.GlobalVars.TryGetValue(name, out var g))
        {
            if (g.DictInitializer is { } gdl) return " = " + RenderDictInitializer(gdl);
            if (g.InitialValueExpression is { Length: > 0 } gie) return " = " + gie;
        }
        if (ir.Constants.TryGetValue(name, out var c))
        {
            if (c.DictInitializer is { } cdl) return " = " + RenderDictInitializer(cdl);
            if (c.InitialValueExpression is { Length: > 0 } cie) return " = " + cie;
        }
        return "";
    }

    /// <summary>Renders a KsDictLiteral as a C# Dictionary collection initialiser.</summary>
    protected string RenderDictInitializer(KsDictLiteral dict)
    {
        var sb = new StringBuilder();
        // Explicit type (not `new()`): when inlined into an object?-typed argument position
        // (e.g. DictGetValue(dictRef, key) where dictRef is a const dict), target-type inference
        // would resolve `new()` to object — which doesn't support [] indexing (CS0021).
        sb.Append("new Dictionary<string, object?>() {");
        bool first = true;
        foreach (var entry in dict.Entries)
        {
            if (!first) sb.Append(',');
            first = false;
            sb.Append(" [");
            sb.Append(RenderKsNode(entry.Key));
            sb.Append("] = ");
            sb.Append(RenderKsNode(entry.Value));
        }
        sb.Append(" }");
        return sb.ToString();
    }

    protected virtual void EmitClassFooter()
    {
        _indent--;
        EmitLine("}");
    }
}
