using KitX.ToolKit.Contract.Declaration;

namespace KitX.ToolKit.Contract;

/// <summary>
/// Validates a <see cref="Toolkit"/> config document: structural integrity (unique ids, dangling
/// references) and the strict-DAG constraint — no workflow-completion cycle.
/// </summary>
/// <remarks>
/// <para>In the contract rather than the implementation because the editor calls it directly, not
/// through DI: adding a completion edge runs a validation to decide whether to roll the edge back.
/// A host that had to reach into the implementation for that would be coupled to a type the
/// contract deliberately hides.</para>
/// <para>Validation is pure and side-effect free, so it is safe to call from a UI thread on every
/// keystroke — which is exactly what the editor does.</para>
/// </remarks>
public sealed class ConfigValidator
{
    /// <summary>Validates the config. Never throws — collects diagnostics instead.</summary>
    public ConfigValidationResult Validate(Toolkit toolkit)
    {
        ArgumentNullException.ThrowIfNull(toolkit);

        var errors = new List<string>();

        ValidateIdentity(toolkit, errors);
        ValidateComments(toolkit, errors);
        ValidateRuntimeParams(toolkit, errors);
        ValidateReferences(toolkit, errors);
        ValidateAcyclic(toolkit, errors);

        return new ConfigValidationResult(errors);
    }

    private static void ValidateIdentity(Toolkit toolkit, List<string> errors)
    {
        // The toolkit id (falls back to Meta.Name) becomes a directory name under the
        // storage root, so it must be a single valid path segment. The rule is shared with the
        // compiler and the stores (ToolkitIdGuard) rather than spelled again here: three copies of
        // it had already drifted apart, and the drift was a path-traversal hole on Unix.
        var id = toolkit.GetId();
        if (ToolkitIdGuard.Explain(id) is { } reason)
            errors.Add($"Toolkit Id '{toolkit.Id}' (or its fallback Meta.Name) must be a non-empty file-name-safe segment ({reason}).");

        // Workflow ids must be unique.
        var workflowIds = toolkit.Workflows.Select(w => w.Id).ToList();
        if (workflowIds.Any(string.IsNullOrWhiteSpace))
            errors.Add("All workflows must have a non-empty Id.");
        foreach (var dup in workflowIds.Where(id => !string.IsNullOrWhiteSpace(id)).GroupBy(id => id).Where(g => g.Count() > 1))
            errors.Add($"Duplicate workflow Id '{dup.Key}'.");

        // Trigger ids must be unique.
        var triggerIds = toolkit.Triggers.Select(t => t.Id).ToList();
        foreach (var dup in triggerIds.Where(id => !string.IsNullOrWhiteSpace(id)).GroupBy(id => id).Where(g => g.Count() > 1))
            errors.Add($"Duplicate trigger Id '{dup.Key}'.");
    }

    /// <summary>Runtime parameters (the retired Timer fields) must be refused before mount.
    /// </summary>
    /// <remarks>
    /// <para><b>Timer triggers are retired</b>, so the only thing left to say about them is that the
    /// config cannot be mounted. The three fields (<c>Cron</c>, <c>DueTimeMs</c>, <c>IntervalMs</c>)
    /// and the enum member stay on the contract as a compatibility surface — an external module still
    /// names them — but a <i>declaration</i> that uses the type is a hard error with one stable code,
    /// not a warning and not a silent no-op. Validating the old numeric ranges would be validating a
    /// feature that no longer exists: a config with a sane interval and a config with an insane one
    /// are both unmountable, and reporting them differently would suggest a fix exists.</para>
    /// <para>The concurrency cap is a machine-wide Core setting, not a per-ToolKit field, so it is not
    /// validated here.</para>
    /// </remarks>
    private static void ValidateRuntimeParams(Toolkit toolkit, List<string> errors)
    {
#pragma warning disable CS0618 // TriggerType.Timer is retired; matching it is how the retirement is enforced.
        foreach (var trigger in toolkit.Triggers.Where(t => t.Type == TriggerType.Timer))
            errors.Add(
                $"Timer trigger '{trigger.Id}': {ToolkitDiagnosticText.TimerRetired}");
#pragma warning restore CS0618
    }

    private static void ValidateComments(Toolkit toolkit, List<string> errors)
    {
        var commentIds = toolkit.Comments.Select(c => c.Id).ToList();
        if (commentIds.Any(string.IsNullOrWhiteSpace))
            errors.Add("All comments must have a non-empty Id.");
        foreach (var dup in commentIds.Where(id => !string.IsNullOrWhiteSpace(id)).GroupBy(id => id).Where(g => g.Count() > 1))
            errors.Add($"Duplicate comment Id '{dup.Key}'.");
    }

    private static void ValidateReferences(Toolkit toolkit, List<string> errors)
    {
        var workflowIdSet = toolkit.Workflows.Select(w => w.Id).ToHashSet();

        foreach (var trigger in toolkit.Triggers)
        {
            foreach (var binding in trigger.Bindings)
            {
                if (string.IsNullOrWhiteSpace(binding.Workflow))
                    errors.Add($"Trigger '{trigger.Id}' has a binding with an empty workflow id.");
                else if (!workflowIdSet.Contains(binding.Workflow))
                    errors.Add($"Trigger '{trigger.Id}' binds to unknown workflow '{binding.Workflow}'.");
            }

            if (trigger.Type == TriggerType.WorkflowCompletion)
            {
                var from = trigger.Config?.From;
                if (string.IsNullOrWhiteSpace(from))
                    errors.Add($"WorkflowCompletion trigger '{trigger.Id}' is missing Config.From.");
                else if (!workflowIdSet.Contains(from))
                    errors.Add($"WorkflowCompletion trigger '{trigger.Id}' references unknown predecessor '{from}'.");
            }
            else if (trigger.Type == TriggerType.PluginEvent)
            {
                if (string.IsNullOrWhiteSpace(trigger.Config?.PluginName))
                    errors.Add($"PluginEvent trigger '{trigger.Id}' is missing Config.PluginName.");
            }
        }
    }


    /// <summary>
    /// Builds the WorkflowCompletion edge graph (node = workflow id) and runs the shared cycle
    /// search over it. Non-completion triggers are sources, not edges, so they cannot create cycles
    /// by themselves.
    /// </summary>
    /// <remarks>
    /// <para><b>This decides what counts as an edge; <see cref="WorkflowCycle"/> decides what counts
    /// as a cycle.</b> The compiler runs the same search over its own edges — the compiled ones —
    /// and the two inputs really do differ: this one reads declarations, the other reads the result
    /// of compiling those declarations. Keeping the two adjacency rules apart is deliberate, because
    /// the editor must answer without compiling; sharing the search keeps the two from disagreeing
    /// about what a cycle <em>is</em>.</para>
    /// <para><b>Deterministic now, and that is a behaviour change.</b> Nodes are visited in ordinal
    /// order, so a config with several cycles always reports the same one. Before this the order
    /// came from wherever the triggers happened to be listed, so adding an unrelated trigger could
    /// change which cycle was named.</para>
    /// </remarks>
    private static void ValidateAcyclic(Toolkit toolkit, List<string> errors)
    {
        var edges = toolkit.Triggers
            .Where(t => t.Type == TriggerType.WorkflowCompletion && !string.IsNullOrWhiteSpace(t.Config?.From))
            .SelectMany(t => t.Bindings
                .Where(b => !string.IsNullOrWhiteSpace(b.Workflow))
                .Select(b => (From: t.Config!.From!, To: b.Workflow)))
            .ToList();

        if (WorkflowCycle.Find(nodes: [], edges) is { } cycle)
            errors.Add(ToolkitDiagnosticText.Cycle(string.Join(" -> ", cycle)));
    }
}
