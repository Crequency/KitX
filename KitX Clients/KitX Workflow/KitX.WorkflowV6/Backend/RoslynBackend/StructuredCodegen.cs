namespace KitX.WorkflowV6.Backend.RoslynBackend;

using System.Text;
using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Ast;
using KitX.WorkflowV6.Ir.Lowering;
using KitX.WorkflowV6.Ir.Statements;

internal sealed class StructuredCodegen : CodegenBase
{
    public StructuredCodegen(BuiltinFunctionRegistry registry, Type baseType) : base(registry, baseType) { }

    /// <summary>
    /// Emit-time statement counter driving the global cancellation-check cadence.
    /// Reset at the start of every <see cref="Generate"/> call (alongside
    /// _pipeCounter, per the CodegenBase contract).
    /// </summary>
    private int _cancelCheckCounter;

    /// <summary>
    /// PubVar types from the current Generate call's lowering, used by
    /// <see cref="RenderForEachSource"/> to decide whether a forEach source needs the
    /// runtime Enumerate bridge.
    /// </summary>
    private IReadOnlyDictionary<string, string>? _pubVarTypes;

    /// <summary>
    /// Emit one cancellation check per this many emitted statements. Bounds the
    /// instrumentation overhead on long straight-line programs while keeping
    /// cancellation latency bounded (worst case: a check fires N statements late).
    /// </summary>
    private const int CancelCheckInterval = 1000;

    public override string Generate(Workflow ir, LoweringResult? lowering, bool hasDebugger = false)
    {
        _cancelCheckCounter = 0;
        _ir = ir;
        _pubVarTypes = lowering?.PubVarTypes;
        _helperNames = new HashSet<string>(
            ir.HelperFunctions.Where(h => !string.IsNullOrEmpty(h.Name)).Select(h => h.Name!),
            StringComparer.Ordinal);
        _sb.Clear();
        _indent = 0;
        EmitClassHeader(ir, lowering);
        var body = CaptureBody(() => EmitBody(ir.Body));
        EmitRunMethod(body);
        EmitHelperFunctions(ir);
        EmitClassFooter();
        return _sb.ToString();
    }

    private void EmitBody(ImmutableArray<Statement> body)
    {
        foreach (var s in body)
            EmitStatement(s);
    }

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
            { } actual => "object",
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

    private void EmitStatement(Statement stmt)
    {
        EmitCancellationCheck();
        switch (stmt)
        {
            case PipelineStatement p:
                EmitPipeline(p, "");
                break;
            case IfStatement iff:
                EmitLine($"if ({RenderCondition(iff.Condition)})");
                EmitLine("{");
                Indent();
                EmitBody(iff.ThenBody);
                Dedent();
                if (iff.ElseBody.Length > 0)
                {
                    EmitLine("} else {");
                    Indent();
                    EmitBody(iff.ElseBody);
                    Dedent();
                }
                EmitLine("}");
                break;
            case ForEachStatement fe:
                EmitLine($"foreach (var {fe.ItemName} in {RenderForEachSource(fe.Source)})");
                EmitLine("{");
                Indent();
                EmitLoopIterationCheck();
                PushLocal(fe.ItemName);
                EmitBody(fe.Body);
                PopLocal(fe.ItemName);
                Dedent();
                EmitLine("}");
                break;
            case WhileStatement ws:
                EmitLine($"while ({RenderCondition(ws.Condition)})");
                EmitLine("{");
                Indent();
                EmitLoopIterationCheck();
                EmitBody(ws.Body);
                Dedent();
                EmitLine("}");
                break;
            case SwitchStatement sw:
                EmitSwitch(sw);
                break;
            case BreakStatement:
                EmitLine("break;");
                break;
            case ContinueStatement:
                EmitLine("continue;");
                break;
            default:
                throw new InvalidOperationException($"Unknown statement kind: {stmt.Kind}");
        }
    }

    private void EmitSwitch(SwitchStatement sw)
    {
        EmitLine($"switch ({RenderKsNode(sw.Selector)})");
        EmitLine("{");
        Indent();
        for (int i = 0; i < sw.Arms.Length; i++)
        {
            var label = i < sw.ArmLabels.Length ? sw.ArmLabels[i] : i;
            EmitLine($"case {label}:");
            EmitLine("{");
            Indent();
            EmitBody(sw.Arms[i]);
            EmitLine("break;");
            Dedent();
            EmitLine("}");
        }
        if (sw.Default.Length > 0)
        {
            EmitLine("default:");
            EmitLine("{");
            Indent();
            EmitBody(sw.Default);
            EmitLine("break;");
            Dedent();
            EmitLine("}");
        }
        Dedent();
        EmitLine("}");
    }

    protected override void EmitPipeline(PipelineStatement p, string stmtPath)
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
}
