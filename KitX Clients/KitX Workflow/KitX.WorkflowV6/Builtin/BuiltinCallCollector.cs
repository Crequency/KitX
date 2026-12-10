using System.Collections.Immutable;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Ir.Ast;
using KitX.WorkflowV6.Ir.Statements;

namespace KitX.WorkflowV6.Builtin;

/// <summary>
/// Collects every name a workflow body reveals statically, in a single walk (see
/// <see cref="WorkflowSurface"/> for why it is one walk and not three).
///
/// <para><b>What counts as a call.</b> A <see cref="KsCall"/> node, wherever it appears: as a
/// pipeline source, as a segment target with arguments, as an argument to another call, as a
/// condition, as a switch selector, or as a foreach source. A pipeline segment whose target is
/// a bare identifier with no arguments is a variable tap (<c>&gt; x</c>), not a call.</para>
///
/// <para>Member-access calls (<c>Plugin.Method(...)</c>) are plugin calls, not builtins, and are
/// excluded — they are resolved against the toolkit's declared plugins instead.</para>
/// </summary>
public static class BuiltinCallCollector
{
    /// <summary>
    /// Returns every builtin name <paramref name="workflow"/> calls, de-duplicated and ordinally
    /// sorted so the result is stable across runs.
    /// </summary>
    public static IReadOnlyList<string> Collect(Workflow workflow, Func<string, bool>? isBuiltin = null)
        => CollectSurface(workflow, isBuiltin).Builtins;

    /// <summary>
    /// Returns everything <paramref name="workflow"/> reveals statically: builtins called,
    /// plugins reached for, and output-packet names published.
    /// </summary>
    /// <param name="workflow">The workflow to walk.</param>
    /// <param name="isBuiltin">
    /// "Is this name a registered builtin?" — the classifier needs it to tell a variable tap
    /// (<c>&gt; x</c>) from a zero-argument builtin call (<c>&gt; Print</c>). When null, the
    /// core WorkflowV6 builtin set is used, so callers without a host registry still get the
    /// 0-argument core calls collected.
    /// </param>
    public static WorkflowSurface CollectSurface(Workflow workflow, Func<string, bool>? isBuiltin = null)
    {
        ArgumentNullException.ThrowIfNull(workflow);

        isBuiltin ??= IsCoreBuiltin;
        var helperNames = new HashSet<string>(
            workflow.HelperFunctions
                .Where(h => !string.IsNullOrEmpty(h.Name))
                .Select(h => h.Name!),
            StringComparer.Ordinal);

        var found = new HashSet<string>(StringComparer.Ordinal);
        var plugins = new HashSet<string>(StringComparer.Ordinal);
        var published = new HashSet<string>(StringComparer.Ordinal);
        var publishedAreStatic = true;

        CollectStatements(workflow.Body, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);

        // A helper is not a builtin. Leaving helper names in this list made the ToolKit
        // compiler report every workflow that calls its own helper as
        // "workflow.builtin.unknown".
        foreach (var helper in helperNames) found.Remove(helper);

        return new WorkflowSurface(
            Sorted(found),
            Sorted(plugins),
            Sorted(published),
            publishedAreStatic);
    }

    /// <summary>Core builtin names, discovered once (no host registry needed).</summary>
    private static readonly Lazy<HashSet<string>> CoreBuiltins = new(static () =>
    {
        var registry = BuiltinFunctionRegistry.Discover(typeof(BuiltinFunctionRegistry).Assembly);
        return new HashSet<string>(registry.AllNames, StringComparer.Ordinal);
    }, LazyThreadSafetyMode.ExecutionAndPublication);

    private static bool IsCoreBuiltin(string name) => CoreBuiltins.Value.Contains(name);

    private static IReadOnlyList<string> Sorted(HashSet<string> set)
    {
        var names = set.ToList();
        names.Sort(StringComparer.Ordinal);
        return names;
    }

    private static void CollectStatements(
        ImmutableArray<Statement> statements,
        HashSet<string> found,
        HashSet<string> plugins,
        HashSet<string> published,
        ref bool publishedAreStatic,
        Func<string, bool> isBuiltin,
        HashSet<string> helperNames)
    {
        foreach (var statement in statements)
            CollectStatement(statement, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
    }

    private static void CollectStatement(
        Statement statement,
        HashSet<string> found,
        HashSet<string> plugins,
        HashSet<string> published,
        ref bool publishedAreStatic,
        Func<string, bool> isBuiltin,
        HashSet<string> helperNames)
    {
        switch (statement)
        {
            case PipelineStatement pipeline:
                foreach (var source in pipeline.Sources)
                    CollectNode(source, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                CollectSegments(pipeline.Segments, pipeline.Sources, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                break;

            case IfStatement ifStatement:
                CollectNode(ifStatement.Condition, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                CollectStatements(ifStatement.ThenBody, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                CollectStatements(ifStatement.ElseBody, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                break;

            case WhileStatement whileStatement:
                CollectNode(whileStatement.Condition, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                CollectStatements(whileStatement.Body, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                break;

            case ForEachStatement forEach:
                CollectNode(forEach.Source, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                CollectStatements(forEach.Body, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                break;

            case SwitchStatement switchStatement:
                CollectNode(switchStatement.Selector, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                foreach (var arm in switchStatement.Arms)
                    CollectStatements(arm, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                CollectStatements(switchStatement.Default, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                break;

            // Break / Continue carry no expressions.
        }
    }

    /// <summary>
    /// Walks one pipeline's segments. Classification goes through
    /// <see cref="KsSegmentClassifier"/> rather than "has arguments": a segment with no
    /// bracket arguments is still a call when its target is a builtin or a helper
    /// (<c>&gt; Print</c>, <c>&gt; ToolkitGet</c>), and only a bare unknown target is a
    /// variable tap. The old <c>Arguments.Length &gt; 0</c> test skipped exactly those
    /// zero-argument builtin calls.
    /// </summary>
    private static void CollectSegments(
        ImmutableArray<Segment> segments,
        ImmutableArray<KsNode> sources,
        HashSet<string> found,
        HashSet<string> plugins,
        HashSet<string> published,
        ref bool publishedAreStatic,
        Func<string, bool> isBuiltin,
        HashSet<string> helperNames)
    {
        foreach (var segment in segments)
        {
            CollectOneSegment(
                segment.Target, segment.Arguments,
                KsSegmentClassifier.IsVariableTap(segment, isBuiltin, helperNames),
                sources, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
        }
    }

    /// <summary>AST overload: condition/source pipelines carry <see cref="KsPipelineSegment"/>.</summary>
    private static void CollectAstSegments(
        ImmutableArray<KsPipelineSegment> segments,
        ImmutableArray<KsNode> sources,
        HashSet<string> found,
        HashSet<string> plugins,
        HashSet<string> published,
        ref bool publishedAreStatic,
        Func<string, bool> isBuiltin,
        HashSet<string> helperNames)
    {
        foreach (var segment in segments)
        {
            CollectOneSegment(
                segment.Target, segment.Args,
                KsSegmentClassifier.IsVariableTap(segment, isBuiltin, helperNames),
                sources, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
        }
    }

    private static void CollectOneSegment(
        string target,
        ImmutableArray<KsNode> args,
        bool isVariableTap,
        ImmutableArray<KsNode> sources,
        HashSet<string> found,
        HashSet<string> plugins,
        HashSet<string> published,
        ref bool publishedAreStatic,
        Func<string, bool> isBuiltin,
        HashSet<string> helperNames)
    {
        if (!isVariableTap)
        {
            AddCall(target, found);
            CollectCallArguments(target, args, sources, plugins, published, ref publishedAreStatic);
        }

        foreach (var arg in args)
            CollectNode(arg, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
    }

    private static void CollectNode(
        KsNode node,
        HashSet<string> found,
        HashSet<string> plugins,
        HashSet<string> published,
        ref bool publishedAreStatic,
        Func<string, bool> isBuiltin,
        HashSet<string> helperNames)
    {
        switch (node)
        {
            case KsCall call:
                AddCall(call.MethodName, found);
                CollectCallArguments(call.MethodName, call.Args, ImmutableArray<KsNode>.Empty, plugins, published, ref publishedAreStatic);
                foreach (var arg in call.Args)
                    CollectNode(arg, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                break;

            case KsPipeline pipeline:
                // A pipeline used as an expression: `(a > F > x)`. Its sources and segments
                // are the same shapes as a pipeline statement's, so they get the same walk —
                // previously the nested form was invisible and its builtins were missed.
                foreach (var source in pipeline.Sources)
                    CollectNode(source, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                CollectAstSegments(pipeline.Segments, pipeline.Sources, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                break;

            case KsPipelineSegment segment:
                if (!KsSegmentClassifier.IsVariableTap(segment, isBuiltin, helperNames))
                {
                    AddCall(segment.Target, found);
                    CollectCallArguments(segment.Target, segment.Args, ImmutableArray<KsNode>.Empty, plugins, published, ref publishedAreStatic);
                }
                foreach (var arg in segment.Args)
                    CollectNode(arg, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                break;

            case KsDictLiteral dict:
                foreach (var entry in dict.Entries)
                {
                    CollectNode(entry.Key, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                    CollectNode(entry.Value, found, plugins, published, ref publishedAreStatic, isBuiltin, helperNames);
                }
                break;

            // KsPlaceholder, KsLiteral, KsIdentifier and the declaration nodes carry no
            // calls of their own.
        }
    }

    /// <summary>
    /// Records the literal names a call carries: the plugin a <c>PluginCall</c> reaches for, and
    /// the property a <c>FlowOut</c> publishes.
    /// </summary>
    /// <remarks>
    /// <para>A non-literal first argument is the interesting case. For <c>PluginCall</c> it simply
    /// means "we cannot name the plugin statically" and nothing is recorded — the runtime lookup
    /// still happens. For <c>FlowOut</c> it means the published set is unknowable, which is a
    /// property of the whole workflow and therefore flips <paramref name="publishedAreStatic"/>
    /// rather than being dropped. Silently dropping it would make "publishes nothing" and
    /// "publishes something unnamed" indistinguishable, which is the failure Q70 is about.</para>
    /// <para>The placeholder form is the common one in practice:
    /// <c>"P" &gt; PluginCall(_, "M")</c> and <c>"k" &gt; FlowOut(_, v)</c>. There the name is
    /// the pipeline's own source, not the segment's first argument — reading only the argument
    /// saw a placeholder and concluded the name was unknown.</para>
    /// </remarks>
    private static void CollectCallArguments(
        string target,
        ImmutableArray<KsNode> args,
        ImmutableArray<KsNode> pipelineSources,
        HashSet<string> plugins,
        HashSet<string> published,
        ref bool publishedAreStatic)
    {
        if (args.Length == 0)
            return;

        var isPluginCall = WorkflowSurface.PluginCallNames.Contains(target);
        var isPublish = string.Equals(target, WorkflowSurface.PublishBuiltin, StringComparison.Ordinal);

        if (!isPluginCall && !isPublish)
            return;

        KsNode? nameNode = args[0];
        if (nameNode is KsPlaceholder or null)
            nameNode = pipelineSources.Length > 0 ? pipelineSources[0] : null;

        if (nameNode is KsLiteral { Kind: KsLiteralKind.String, Value: string literal }
            && !string.IsNullOrWhiteSpace(literal))
        {
            if (isPluginCall)
                plugins.Add(literal);
            else
                published.Add(literal);

            return;
        }

        // A non-literal FlowOut key makes the published set unknown. PluginCall with a computed
        // plugin name is not an error — plugins are resolved at runtime by name anyway.
        if (isPublish)
            publishedAreStatic = false;
    }

    private static void AddCall(string target, HashSet<string> found)
    {
        if (string.IsNullOrWhiteSpace(target))
            return;

        // A dotted target would be a member-access call. KS has no such syntax today (plugin
        // methods go through PluginCall("Plugin", "Method")), but if one appears it is not a
        // catalogue name and must not be resolved against the builtin table.
        if (target.Contains('.'))
            return;

        found.Add(target);
    }
}
