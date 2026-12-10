namespace KitX.WorkflowV6.Lens.BpGraphLens;

using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Diff;
using KitX.WorkflowV6.Ir;

// ─────────────────────────────────────────────────────────────────────────────
// BpGraphLens — BP graph ↔ structured IR (v6).
//
// Ported contract from archived v5.1 KitX.WorkflowIR.Lens.BpGraphLens.BpGraphLens: this lens is
// the bidirectional bridge between the structured IR and the on-canvas Blueprint graph.
// Project renders the IR as a Blueprint; Diff folds a stream of BP edits back into the
// IR as a WorkflowDiff.
//
// The v6 BP side enforces a *structured-graph* constraint (discussion notes §7): the
// canvas graph must reduce to a structured tree. Non-structural back edges are rejected
// at edit time. Loops are expressed by control-flow nodes (ForEach / While) whose Body
// output pin connects to a sub-graph that implicitly re-enters the loop node; the
// editor's connection validator invokes the structured-reduction check (§7.2) on every
// Exec-edge edit.
//
// Status:
//   • Project — fully implemented (BpRenderer + LayoutService)
//   • Reverse — fully implemented (BpReverseTranslator, 13 round-trip tests)
//   • Diff — intentionally empty. The v5.1-era BpEditAction hierarchy is Block-centric
//     and has no V6 equivalent, and the previous translator only emitted placeholder
//     changes with NewValue=null (a dead stub that could never produce a valid IR
//     statement). Rather than keep a protocol that lies about its capability, the lens
//     reports "no IR-level change" and the real BP→KS path reverses the whole graph.
//     A V6-native replay design is recorded in
//     Package/Archive/Docs/V6-BpEditAction-Future-Design-ADR.md.
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// BP graph ↔ structured-IR lens. Project and Reverse are fully implemented;
/// <see cref="Diff"/> is intentionally empty (see the file header note).
/// </summary>
public sealed class BpGraphLens : ILens<Blueprint, IReadOnlyList<BpEditAction>>
{
    private readonly BuiltinFunctionRegistry _registry;
    private readonly IScopeAnalyzer _scopeAnalyzer;

    public BpGraphLens(BuiltinFunctionRegistry registry)
        : this(registry, new ScopeAnalyzer())
    {
    }

    /// <summary>Internal constructor allowing a custom scope analyzer (testing/DI).</summary>
    internal BpGraphLens(BuiltinFunctionRegistry registry, IScopeAnalyzer scopeAnalyzer)
    {
        _registry = registry ?? throw new ArgumentNullException(nameof(registry));
        _scopeAnalyzer = scopeAnalyzer ?? throw new ArgumentNullException(nameof(scopeAnalyzer));
    }

    /// <summary>Renders the structured IR as a Blueprint graph.</summary>
    public Blueprint Project(Workflow ir)
    {
        ArgumentNullException.ThrowIfNull(ir);
        var renderer = new BpRenderer(_registry);
        return renderer.Render(ir);
    }

    /// <summary>
    /// Validates the blueprint and returns a structured violation (with node IDs for
    /// frontend highlighting) on failure, or null on success. Frontend BP editor calls
    /// this during connection hover-preview and on commit to enforce strong constraints.
    /// </summary>
    public ConstraintViolation? ValidateDetailed(Blueprint blueprint)
    {
        ArgumentNullException.ThrowIfNull(blueprint);
        return StructuralReducer.CheckDetailed(blueprint);
    }

    /// <summary>
    /// Analyzes the Blueprint's exec topology and returns sub-scope regions for
    /// decorative background-frame rendering. Coordinates must already be assigned
    /// (call after <see cref="Project"/>, which runs LayoutService internally).
    /// </summary>
    public IReadOnlyList<ScopeRegion> AnalyzeScopes(Blueprint blueprint)
    {
        ArgumentNullException.ThrowIfNull(blueprint);
        return _scopeAnalyzer.Analyze(blueprint);
    }

    /// <summary>
    /// Reconstructs a structured IR from a Blueprint graph (the reverse of
    /// <see cref="Project"/>). Enables the BP → IR → BP round-trip: Project then
    /// Reverse yields an IR structurally equal to the original.
    /// </summary>
    /// <param name="bp">The blueprint to reverse.</param>
    /// <param name="helpers">
    /// Optional user helper functions. The BP graph does NOT carry helper metadata
    /// (helper bodies live only in the IR), so the reversed IR would otherwise lose
    /// them — the Dashboard BP-mode Run/Save/Debug paths pass them through here
    /// (previously re-attached frontend-side via a ReverseWithHelpers wrapper).
    /// </param>
    public Workflow Reverse(Blueprint bp, IReadOnlyList<HelperFunction>? helpers = null, Workflow? ksPrivileged = null)
        => ReverseWithNodePaths(bp, helpers, ksPrivileged).Ir;

    /// <summary>
    /// Like <see cref="Reverse"/>, but also returns the canvas-node-id → canonical-id
    /// map built during the walk. The canonical id is the FNV-1a of the node's
    /// BpRenderer path — the id the same node gets after <see cref="Project"/> (and the
    /// id DebugCodegen emits checkpoints with). Consumers:
    /// <list type="bullet">
    /// <item>Breakpoint migration across DebugRunAsync's re-projection (canvas id →
    /// canonical id keeps a breakpoint pinned to the same statement).</item>
    /// <item>Blueprint layout persistence (T5): layout keys are canonical ids so random
    /// palette ids never leak into the .kcs envelope.</item>
    /// </list>
    /// Entry/PluginTriggerNode and DetachedGraph nodes are NOT in the map.
    /// </summary>
    /// <param name="ksPrivileged">
    /// The pre-reversal IR carrying KS-side privileged content that the BP graph does
    /// NOT project (block doc / file-end comments, T7 K5). A full reversal rebuilds the
    /// IR from scratch, so without this the privileged comments would be silently lost
    /// on the BP round-trip — same re-attachment pattern as <paramref name="helpers"/>.
    /// Null keeps the previous behaviour (privileged fields stay null).
    /// </param>
    public (Workflow Ir, IReadOnlyDictionary<string, string> NodeIdToCanonicalId) ReverseWithNodePaths(
        Blueprint bp, IReadOnlyList<HelperFunction>? helpers = null, Workflow? ksPrivileged = null)
    {
        ArgumentNullException.ThrowIfNull(bp);
        var translator = new BpReverseTranslator(_registry);
        var ir = translator.Reverse(bp);
        if (helpers is { Count: > 0 })
            ir = ir with { HelperFunctions = [.. helpers] };
        // KS-side privileged doc comments (T7): not projected to the BP graph, so they
        // are re-attached from the pre-reversal IR (same pattern as the helpers above).
        if (ksPrivileged is not null)
        {
            ir = ir with
            {
                ConstantsDocComment = ksPrivileged.ConstantsDocComment,
                GlobalVarsDocComment = ksPrivileged.GlobalVarsDocComment,
                TrailingDocComment = ksPrivileged.TrailingDocComment,
            };
        }
        return (ir, translator.NodeIdToCanonicalId);
    }

    /// <summary>
    /// Folds a stream of BP edits back into the IR as a WorkflowDiff. Returns an empty
    /// diff: no V6-native edit protocol exists yet, and the removed v5.1 translator only
    /// fabricated changes with a null statement value (which cannot be applied). Edit-time
    /// structural validation lives in <see cref="ValidateDetailed"/> /
    /// <see cref="StructuralReducer"/> and is called directly by the editor on every
    /// connection edit.
    /// </summary>
    public WorkflowDiff Diff(Workflow baseline, IReadOnlyList<BpEditAction> delta)
    {
        ArgumentNullException.ThrowIfNull(baseline);
        ArgumentNullException.ThrowIfNull(delta);
        return WorkflowDiff.Empty;
    }
}
