namespace KitX.WorkflowV6.Backend;

using System.Collections.Concurrent;
using System.Reflection;
using System.Text;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Backend.RoslynBackend;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Ast;
using KitX.WorkflowV6.Ir.Lowering;
using KitX.WorkflowV6.Ir.Statements;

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

    protected abstract void EmitPipeline(PipelineStatement p, string stmtPath);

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

    protected virtual void EmitCheckpoint(string stmtId, string lexicalPath) { }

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
