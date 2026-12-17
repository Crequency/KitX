namespace KitX.WorkflowV6.Ir;

using KitX.Core.Contract.Workflow;

// ─────────────────────────────────────────────────────────────────────────────
// HelperFunctionValue — the ONE value-equality rule for Contract HelperFunction.
//
// HelperFunction is a mutable Contract class with reference equality. Everything that
// compares workflows or diffs them (Workflow.Equals, Workflow.GetHashCode,
// WorkflowDiffer.DiffHelperFunctions) must agree on what "the same helper" means, or a
// re-parse would look equal to one consumer and modified to another. Keeping the rule in
// one place is what makes those three consistent.
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>Field-wise value equality/hash for <see cref="HelperFunction"/>.</summary>
internal static class HelperFunctionValue
{
    public static bool Equals(HelperFunction? a, HelperFunction? b)
    {
        if (ReferenceEquals(a, b)) return true;
        if (a is null || b is null) return false;
        if (a.Name != b.Name || a.ReturnType != b.ReturnType || a.Code != b.Code) return false;
        if (a.Parameters.Count != b.Parameters.Count) return false;
        for (int i = 0; i < a.Parameters.Count; i++)
        {
            if (a.Parameters[i].Name != b.Parameters[i].Name) return false;
            if (a.Parameters[i].Type != b.Parameters[i].Type) return false;
        }
        return true;
    }

    public static int GetHashCode(HelperFunction h)
    {
        var hash = new HashCode();
        hash.Add(h.Name, StringComparer.Ordinal);
        hash.Add(h.ReturnType, StringComparer.Ordinal);
        hash.Add(h.Code, StringComparer.Ordinal);
        foreach (var p in h.Parameters)
        {
            hash.Add(p.Name, StringComparer.Ordinal);
            hash.Add(p.Type, StringComparer.Ordinal);
        }
        return hash.ToHashCode();
    }
}
