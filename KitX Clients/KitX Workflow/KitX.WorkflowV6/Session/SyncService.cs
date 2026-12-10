namespace KitX.WorkflowV6.Session;

using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Diff;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Lens.KsTextLens;
using KitX.WorkflowV6.Lens.BpGraphLens;

// ─────────────────────────────────────────────────────────────────────────────
// SyncService — the top-level coordinator that turns KS/BP edits into IR updates.
//
// Ported concept from archived v5.1 KitX.WorkflowIR.Session.SyncService, re-typed for the
// structured IR. Both KS edits and BP edits go through the same shape: produce a
// WorkflowDiff, apply it via the pure applier, replace the session's IR, fire
// IrChanged.
//
//   KS edit path:  new KS text → KsTextLens (re-parse + lower) → new IR →
//                  WorkflowDiffer.Compute(old, new) → WorkflowDiff
//   BP edit path:  BpEditAction[] → BpGraphLens → WorkflowDiff
//
// Both then converge: applier.Apply(session.Ir, diff) → new IR →
// session.ApplyChange(new IR, changeSet) → IrChanged fires → renderers re-render.
//
// Layout preservation: unchanged statements keep their canvas positions because
// layout lives in Annotations (excluded from equality) and the applier copies
// Layout annotations from the old IR for unchanged statements. This is the central
// UX requirement (discussion notes §7).
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// Coordinates KS/BP edits into IR updates. One instance per workflow session;
/// constructed with the registries/lenses the session needs.
/// </summary>
public sealed class SyncService
{
    private readonly KsTextLens _ksLens;

    public SyncService(BuiltinFunctionRegistry registry)
    {
        ArgumentNullException.ThrowIfNull(registry);
        _ksLens = new KsTextLens(registry);
    }

    /// <summary>
    /// Applies a KS text edit: re-parses the new source, diffs against the live IR,
    /// applies the diff, and fires <see cref="WorkflowSession.IrChanged"/>.
    /// </summary>
    public WorkflowChangeSet ApplyKsEdit(WorkflowSession session, string newKsSource)
    {
        ArgumentNullException.ThrowIfNull(session);
        ArgumentNullException.ThrowIfNull(newKsSource);

        // Parse the new KS source into a fresh IR. The baseline is passed as bpPrivileged
        // so BP-only content (detached graphs) survives a KS edit.
        var newIr = _ksLens.Parse(newKsSource, session.HelperFunctions, bpPrivileged: session.Ir);

        // Compute the content-addressed diff. WorkflowDiffer now shares Workflow.Equals'
        // helper value-equality, so an empty diff is the single "nothing changed" test —
        // the old extra Equals traversal is gone.
        var diff = WorkflowDiffer.Compute(session.Ir, newIr);
        if (diff.IsEmpty)
            return new WorkflowChangeSet { StatementDiff = null, AffectedPaths = [] };

        // Apply the diff to produce the new IR (with Layout preserved for unchanged
        // statements). Doc comments are excluded from equality/diff, so they must be
        // carried over explicitly: editing the const/var block doc comment is a real
        // edit that the diff cannot express.
        var appliedIr = WorkflowDiffApply.Apply(session.Ir, diff) with
        {
            ConstantsDocComment = newIr.ConstantsDocComment,
            GlobalVarsDocComment = newIr.GlobalVarsDocComment,
            TrailingDocComment = newIr.TrailingDocComment,
            DetachedGraphs = newIr.DetachedGraphs,
        };

        // Build the change set and update the session.
        var changeSet = new WorkflowChangeSet
        {
            StatementDiff = diff,
            AffectedPaths = WorkflowChangeSet.CollectAffectedPaths(diff),
        };
        session.ApplyChange(appliedIr, changeSet);
        return changeSet;
    }

    /// <summary>
    /// Applies a batch of BP edits: translates them into a WorkflowDiff, applies the
    /// diff, and fires <see cref="WorkflowSession.IrChanged"/>.
    /// </summary>
    /// <remarks>
    /// Deferred: the v5.1-era <see cref="BpEditAction"/> hierarchy is Block-centric and has
    /// no V6 equivalent, so a V6-native replay design is required first (see
    /// <c>Package/Archive/Docs/V6-BpEditAction-Future-Design-ADR.md</c>). The BP→KS path
    /// does not need it: BP mode reverses the whole graph and re-renders KS wholesale.
    /// </remarks>
    public WorkflowChangeSet ApplyBpEdits(WorkflowSession session, IReadOnlyList<BpEditAction> edits) =>
        throw new NotSupportedException(
            "SyncService.ApplyBpEdits is deferred until a V6-native BP edit protocol exists. " +
            "KS→BP sync (ApplyKsEdit) is independent and fully functional.");
}