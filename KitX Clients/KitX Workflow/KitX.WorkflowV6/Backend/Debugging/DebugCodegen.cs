namespace KitX.WorkflowV6.Backend.Debugging;

using KitX.WorkflowV6.Backend.RoslynBackend;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Lowering;

// ─────────────────────────────────────────────────────────────────────────────
// DebugCodegen — the instrumented facade over the shared generator.
//
// This used to be a full second AST walker: its own EmitBody / EmitStatement /
// EmitIf / EmitForEach / EmitWhile / EmitSwitch / EmitPipeline, a private
// StructuredCodegen instance for the release path, and drift against the release
// walker (pipeline sources evaluated two or three times, conditional pipelines
// evaluated after their checkpoints had already run). All of that now lives once
// in CodegenBase; this class only selects the instrumented mode. Keeping the type
// and its constructor signature keeps every existing caller (ScriptCompiler, the
// DebugTests suite, host integrations) source-compatible.
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// Generates the debugger-instrumented C# for a workflow: checkpoints, data-wire
/// publication and single-evaluation temporaries. With
/// <c>hasDebugger: false</c> it emits exactly the release output of the same walker.
/// </summary>
internal sealed class DebugCodegen : CodegenBase
{
    public DebugCodegen(BuiltinFunctionRegistry registry, Type baseType) : base(registry, baseType) { }

    /// <inheritdoc/>
    public override string Generate(Workflow ir, LoweringResult? lowering, bool hasDebugger = false)
        => GenerateCore(ir, lowering, hasDebugger);
}
