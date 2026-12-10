namespace KitX.WorkflowV6.Backend.RoslynBackend;

using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Lowering;

// ─────────────────────────────────────────────────────────────────────────────
// StructuredCodegen — the release facade over the shared generator.
//
// This used to be a full second AST walker (EmitBody / EmitStatement / EmitIf /
// EmitForEach / EmitWhile / EmitSwitch / EmitPipeline) that had to be kept in step
// with DebugCodegen by hand. The traversal now lives once in CodegenBase; this
// type exists so the release path keeps its name and its historical call surface.
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// Generates the release (uninstrumented) C# for a workflow by delegating to the
/// single traversal in <see cref="CodegenBase"/>.
/// </summary>
internal sealed class StructuredCodegen : CodegenBase
{
    public StructuredCodegen(BuiltinFunctionRegistry registry, Type baseType) : base(registry, baseType) { }

    /// <inheritdoc/>
    public override string Generate(Workflow ir, LoweringResult? lowering, bool hasDebugger = false)
        // hasDebugger is accepted for interface parity; the release generator is by
        // definition uninstrumented (callers that want a debugger pass DebugCodegen).
        => GenerateCore(ir, lowering, hasDebugger: false);
}
