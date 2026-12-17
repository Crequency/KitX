namespace KitX.WorkflowV6.Diff;

using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Statements;

// ─────────────────────────────────────────────────────────────────────────────
// WorkflowDiffer — the semantic diff engine for the structured IR.
//
// Ported concept from archived v5.1 KitX.WorkflowIR.Diff.IrDiffer, re-targeted at the structured
// AST. The v5 algorithm aligned two block lists by Name and ran LCS over the
// fingerprint sequence of each common block; v6 aligns two trees by walking them in
// lexical order (depth-first pre-order over the structured statements) and running
// the same LCS-over-fingerprint logic per enclosing scope.
//
// Identity is the Fingerprint (content-derived, re-parse-stable), so a diff survives
// a KS re-parse unchanged. Layout annotations are NOT compared here — they are
// reconciled by the applier which copies Layout from the baseline for unchanged
// statements.
//
// Algorithm (per enclosing scope):
//   1. Collect the fingerprint sequence of baseline and new statements.
//   2. Run LCS over the two fingerprint sequences.
//   3. Statements on the LCS = unchanged (whole subtree identical).
//   4. Baseline statements off the LCS = Removed.
//   5. New statements off the LCS = Added.
//   6. For Modified detection: pair off-LCS baseline and new items by Kind (a Pipeline
//      changed in place pairs with the new Pipeline at the same relative slot), mark
//      the pair as Modified instead of Remove+Add so the applier preserves Layout.
//   7. For container statements (If/ForEach/While/Switch) that are off-LCS but share
//      the same Kind, recurse into their bodies instead of reporting a wholesale
//      Modified — this yields granular per-statement diffs for nested changes.
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// Computes a content-addressed <see cref="WorkflowDiff"/> between two immutable
/// <see cref="Workflow"/> snapshots. Pure: never mutates either input.
/// </summary>
public static class WorkflowDiffer
{
    public static WorkflowDiff Compute(Workflow oldIr, Workflow newIr)
    {
        ArgumentNullException.ThrowIfNull(oldIr);
        ArgumentNullException.ThrowIfNull(newIr);
        var changes = new List<StatementChange>();
        DiffBody(oldIr.Body, newIr.Body, "/", changes);
        var declarationChanges = DiffDeclarations(oldIr, newIr);
        return new WorkflowDiff
        {
            StatementChanges = changes.ToImmutableArray(),
            DeclarationChanges = declarationChanges,
        };
    }

    // ── Declaration sections (Constants / GlobalVars / HelperFunctions) ─────

    /// <summary>
    /// Diffs the declaration sections. Constants and global vars are name-keyed
    /// dictionaries — name is the stable identity, so changes align by name. Helper
    /// functions are Contract-typed classes (reference equality), so they are aligned
    /// by Name and compared field-wise.
    /// </summary>
    private static ImmutableArray<DeclarationChange> DiffDeclarations(
        Workflow oldIr, Workflow newIr)
    {
        var changes = new List<DeclarationChange>();
        DiffNameKeyed(oldIr.Constants, newIr.Constants, DeclarationSection.Constants, changes);
        DiffNameKeyed(oldIr.GlobalVars, newIr.GlobalVars, DeclarationSection.GlobalVars, changes);
        DiffHelperFunctions(oldIr.HelperFunctions, newIr.HelperFunctions, changes);
        return changes.ToImmutableArray();
    }

    private static void DiffNameKeyed<T>(
        ImmutableDictionary<string, T> oldDict,
        ImmutableDictionary<string, T> newDict,
        DeclarationSection section,
        List<DeclarationChange> changes)
        where T : class
    {
        foreach (var (name, oldValue) in oldDict)
        {
            if (!newDict.TryGetValue(name, out var newValue))
            {
                changes.Add(new DeclarationChange
                {
                    Section = section,
                    Name = name,
                    Kind = DiffKind.Removed,
                });
            }
            else if (!oldValue.Equals(newValue))
            {
                changes.Add(new DeclarationChange
                {
                    Section = section,
                    Name = name,
                    Kind = DiffKind.Modified,
                    NewValue = newValue,
                });
            }
        }
        foreach (var (name, newValue) in newDict)
        {
            if (!oldDict.ContainsKey(name))
            {
                changes.Add(new DeclarationChange
                {
                    Section = section,
                    Name = name,
                    Kind = DiffKind.Added,
                    NewValue = newValue,
                });
            }
        }
    }

    private static void DiffHelperFunctions(
        ImmutableArray<HelperFunction> oldHelpers,
        ImmutableArray<HelperFunction> newHelpers,
        List<DeclarationChange> changes)
    {
        // Duplicate names are malformed but must not crash the differ: first occurrence wins.
        var oldByName = FirstByName(oldHelpers);
        var newByName = FirstByName(newHelpers);

        foreach (var (name, oldHelper) in oldByName)
        {
            if (!newByName.TryGetValue(name, out var newHelper))
            {
                changes.Add(new DeclarationChange
                {
                    Section = DeclarationSection.HelperFunctions,
                    Name = name,
                    Kind = DiffKind.Removed,
                });
            }
            else if (!HelperFunctionsEqual(oldHelper, newHelper))
            {
                changes.Add(new DeclarationChange
                {
                    Section = DeclarationSection.HelperFunctions,
                    Name = name,
                    Kind = DiffKind.Modified,
                    NewValue = newHelper,
                });
            }
        }
        foreach (var (name, newHelper) in newByName)
        {
            if (!oldByName.ContainsKey(name))
            {
                changes.Add(new DeclarationChange
                {
                    Section = DeclarationSection.HelperFunctions,
                    Name = name,
                    Kind = DiffKind.Added,
                    NewValue = newHelper,
                });
            }
        }
    }

    private static Dictionary<string, HelperFunction> FirstByName(ImmutableArray<HelperFunction> helpers)
    {
        var map = new Dictionary<string, HelperFunction>(StringComparer.Ordinal);
        foreach (var h in helpers)
            if (!string.IsNullOrEmpty(h.Name))
                map.TryAdd(h.Name, h);
        return map;
    }

    /// <summary>
    /// Field-wise comparison for <see cref="HelperFunction"/> — delegated to the single
    /// shared rule (<see cref="HelperFunctionValue"/>) so Workflow.Equals, GetHashCode and
    /// the differ cannot disagree about a helper change.
    /// </summary>
    private static bool HelperFunctionsEqual(HelperFunction a, HelperFunction b)
        => HelperFunctionValue.Equals(a, b);

    /// <summary>
    /// Diffs one scope (an ordered list of statements). Emits changes for the scope's
    /// direct children; recurses into unchanged container bodies to diff their children.
    /// </summary>
    private static void DiffBody(
        ImmutableArray<Statement> oldBody,
        ImmutableArray<Statement> newBody,
        string path,
        List<StatementChange> changes)
    {
        var (oldIndices, newIndices) = LongestCommonSubsequence(oldBody, newBody);

        int oi = 0, ni = 0;
        for (int lcsIdx = 0; lcsIdx < oldIndices.Count; lcsIdx++)
        {
            int nextOld = oldIndices[lcsIdx];
            int nextNew = newIndices[lcsIdx];

            while (oi < nextOld)
            {
                if (ni < nextNew && TryPairModified(oldBody[oi], newBody[ni]))
                {
                    if (IsContainerStatement(oldBody[oi]) && IsContainerStatement(newBody[ni]))
                        EmitContainerDiff(oldBody[oi], newBody[ni], path, ni, oi, changes);
                    else
                        EmitModified(newBody[ni], path, ni, oi, changes);
                    oi++; ni++;
                    continue;
                }
                EmitRemoved(oldBody[oi], path, oi, changes);
                oi++;
            }

            while (ni < nextNew)
            {
                EmitAdded(newBody[ni], path, ni, changes);
                ni++;
            }

            oi = nextOld + 1;
            ni = nextNew + 1;
        }

        while (oi < oldBody.Length)
        {
            if (ni < newBody.Length && TryPairModified(oldBody[oi], newBody[ni]))
            {
                if (IsContainerStatement(oldBody[oi]) && IsContainerStatement(newBody[ni]))
                    EmitContainerDiff(oldBody[oi], newBody[ni], path, ni, oi, changes);
                else
                    EmitModified(newBody[ni], path, ni, oi, changes);
                oi++; ni++;
                continue;
            }
            EmitRemoved(oldBody[oi], path, oi, changes);
            oi++;
        }
        while (ni < newBody.Length)
        {
            EmitAdded(newBody[ni], path, ni, changes);
            ni++;
        }
    }

    private static void EmitModified(
        Statement newStmt, string path, int idx, int oldIdx, List<StatementChange> changes)
    {
        changes.Add(new StatementChange
        {
            LexicalPath = ChildPath(path, idx),
            Fingerprint = newStmt.Fingerprint,
            Kind = DiffKind.Modified,
            NewValue = newStmt,
            Index = idx,
            OldIndex = oldIdx,
        });
    }

    private static void EmitRemoved(Statement oldStmt, string path, int idx, List<StatementChange> changes)
    {
        changes.Add(new StatementChange
        {
            LexicalPath = ChildPath(path, idx),
            Fingerprint = oldStmt.Fingerprint,
            Kind = DiffKind.Removed,
            NewValue = null,
            Index = idx,
            OldIndex = idx,
        });
    }

    private static void EmitAdded(Statement newStmt, string path, int idx, List<StatementChange> changes)
    {
        changes.Add(new StatementChange
        {
            LexicalPath = ChildPath(path, idx),
            Fingerprint = newStmt.Fingerprint,
            Kind = DiffKind.Added,
            NewValue = newStmt,
            Index = idx,
        });
    }

    private static void EmitContainerDiff(
        Statement oldStmt, Statement newStmt, string path, int idx, int oldIdx, List<StatementChange> changes)
    {
        // Emit a whole-container Modified to capture non-body field changes
        // (e.g. if.Condition, forEach.Source/ItemName, switch.Selector).
        // Sub-body diffs use deeper paths (e.g. /0/then/0), so they coexist without conflict.
        changes.Add(new StatementChange
        {
            LexicalPath = ChildPath(path, idx),
            Fingerprint = newStmt.Fingerprint,
            Kind = DiffKind.Modified,
            NewValue = newStmt,
            Index = idx,
            OldIndex = oldIdx,
        });
        // Also recurse into sub-bodies for granular per-statement diffs.
        foreach (var c in DiffContainerBodies(oldStmt, newStmt, ChildPath(path, idx)))
            changes.Add(c);
    }

    /// <summary>
    /// Heuristic: two statements are "Modified-pairable" when they share the same Kind
    /// but differ in fingerprint (i.e. same statement shape, different content). This
    /// lets the diff report a Print("a") → Print("b") change as a single Modified
    /// instead of Remove+Add, preserving the canvas Layout.
    /// </summary>
    private static bool TryPairModified(Statement oldStmt, Statement newStmt)
    {
        if (oldStmt.Kind != newStmt.Kind) return false;
        // Same Kind but different fingerprint → Modified candidate.
        return !oldStmt.Fingerprint.Equals(newStmt.Fingerprint);
    }

    private static string ChildPath(string prefix, int index) =>
        prefix == "/" ? $"/{index}" : $"{prefix}/{index}";

    private static bool IsContainerStatement(Statement stmt) =>
        stmt is IfStatement or ForEachStatement or WhileStatement or SwitchStatement;

    private static IEnumerable<StatementChange> DiffContainerBodies(
        Statement oldStmt, Statement newStmt, string basePath)
    {
        return (oldStmt, newStmt) switch
        {
            (IfStatement o, IfStatement n) => DiffIfBodies(o, n, basePath),
            (ForEachStatement o, ForEachStatement n) => DiffBodyEnumerable(o.Body, n.Body, $"{basePath}/body"),
            (WhileStatement o, WhileStatement n) => DiffBodyEnumerable(o.Body, n.Body, $"{basePath}/body"),
            (SwitchStatement o, SwitchStatement n) => DiffSwitchArms(o, n, basePath),
            _ => []
        };
    }

    private static IEnumerable<StatementChange> DiffIfBodies(
        IfStatement o, IfStatement n, string basePath)
    {
        foreach (var c in DiffBodyEnumerable(o.ThenBody, n.ThenBody, $"{basePath}/then"))
            yield return c;
        foreach (var c in DiffBodyEnumerable(o.ElseBody, n.ElseBody, $"{basePath}/else"))
            yield return c;
    }

    private static IEnumerable<StatementChange> DiffSwitchArms(
        SwitchStatement o, SwitchStatement n, string basePath)
    {
        // Arms are identified by their LABEL value, not by their ordinal: inserting or
        // reordering a case must not diff every later arm as Modified+Added. Build the
        // label → new-arm-index map once, then diff each baseline arm against its label
        // counterpart; arms with no counterpart fall back to the same ordinal.
        var newByLabel = new Dictionary<int, int>();
        int labelCount = Math.Min(n.ArmLabels.Length, n.Arms.Length);
        for (int i = 0; i < labelCount; i++)
            newByLabel.TryAdd(n.ArmLabels[i], i);

        for (int i = 0; i < o.Arms.Length; i++)
        {
            int newIndex = i;
            if (i < o.ArmLabels.Length && newByLabel.TryGetValue(o.ArmLabels[i], out var mapped))
                newIndex = mapped;
            var oldArm = o.Arms[i];
            var newArm = newIndex < n.Arms.Length ? n.Arms[newIndex] : [];
            // Path stays index-based: BpRenderer/DebugCodegen assign scope paths by arm
            // ordinal, so index-keyed paths are the ones renderers can locate.
            foreach (var c in DiffBodyEnumerable(oldArm, newArm, $"{basePath}/arm/{i}"))
                yield return c;
        }
        foreach (var c in DiffBodyEnumerable(o.Default, n.Default, $"{basePath}/default"))
            yield return c;
    }

    private static IEnumerable<StatementChange> DiffBodyEnumerable(
        ImmutableArray<Statement> oldBody,
        ImmutableArray<Statement> newBody,
        string basePath)
    {
        var changes = new List<StatementChange>();
        DiffBody(oldBody, newBody, basePath, changes);
        return changes;
    }

    /// <summary>
    /// Computes the LCS over two fingerprint sequences. Returns the paired index lists
    /// (the indices that form the common subsequence in old and new respectively).
    /// Standard dynamic-programming LCS, O(n*m) time and space on the UNMATCHED middle
    /// only: identical prefixes/suffixes are stripped first, so the common single-line
    /// edit in a large body costs O(n) instead of allocating an (n+1)×(m+1) table.
    /// </summary>
    private static (List<int> oldIdx, List<int> newIdx) LongestCommonSubsequence(
        ImmutableArray<Statement> oldBody,
        ImmutableArray<Statement> newBody)
    {
        int n = oldBody.Length, m = newBody.Length;
        var oldIdx = new List<int>();
        var newIdx = new List<int>();

        // Common prefix and suffix are trivially part of every LCS.
        int start = 0;
        while (start < n && start < m
               && oldBody[start].Fingerprint.Equals(newBody[start].Fingerprint))
        {
            oldIdx.Add(start);
            newIdx.Add(start);
            start++;
        }

        int oldEnd = n - 1, newEnd = m - 1;
        var suffixOld = new List<int>();
        var suffixNew = new List<int>();
        while (oldEnd >= start && newEnd >= start
               && oldBody[oldEnd].Fingerprint.Equals(newBody[newEnd].Fingerprint))
        {
            suffixOld.Add(oldEnd);
            suffixNew.Add(newEnd);
            oldEnd--;
            newEnd--;
        }

        int dpN = oldEnd - start + 1;
        int dpM = newEnd - start + 1;
        if (dpN > 0 && dpM > 0)
        {
            // dp[i,j] = length of LCS of old[start..start+i) and new[start..start+j)
            var dp = new int[dpN + 1, dpM + 1];
            for (int i = 1; i <= dpN; i++)
            {
                for (int j = 1; j <= dpM; j++)
                {
                    if (oldBody[start + i - 1].Fingerprint.Equals(newBody[start + j - 1].Fingerprint))
                        dp[i, j] = dp[i - 1, j - 1] + 1;
                    else
                        dp[i, j] = Math.Max(dp[i - 1, j], dp[i, j - 1]);
                }
            }
            int ii = dpN, jj = dpM;
            var middleOld = new List<int>();
            var middleNew = new List<int>();
            while (ii > 0 && jj > 0)
            {
                if (oldBody[start + ii - 1].Fingerprint.Equals(newBody[start + jj - 1].Fingerprint))
                {
                    middleOld.Add(start + ii - 1);
                    middleNew.Add(start + jj - 1);
                    ii--; jj--;
                }
                else if (dp[ii - 1, jj] >= dp[ii, jj - 1])
                    ii--;
                else
                    jj--;
            }
            middleOld.Reverse();
            middleNew.Reverse();
            oldIdx.AddRange(middleOld);
            newIdx.AddRange(middleNew);
        }

        suffixOld.Reverse();
        suffixNew.Reverse();
        oldIdx.AddRange(suffixOld);
        newIdx.AddRange(suffixNew);
        return (oldIdx, newIdx);
    }
}