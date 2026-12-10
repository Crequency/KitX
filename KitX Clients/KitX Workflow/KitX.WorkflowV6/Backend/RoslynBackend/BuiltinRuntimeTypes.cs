namespace KitX.WorkflowV6.Backend.RoslynBackend;

using System.Collections.Concurrent;
using System.Reflection;
using KitX.WorkflowV6.Backend.Runtime;

// ─────────────────────────────────────────────────────────────────────────────
// BuiltinRuntimeTypes — the ACTUAL C# signatures of the builtin dispatch surface.
//
// Builtin dispatch is by method-name convention: a KS call `Foo(...)` compiles to
// `this.Foo(...)` on ExecutionGlobals. The descriptor pin types (what the BP palette
// shows) do not always match those signatures — most notably PluginCall's Return pin
// is Json but the method returns object?. TypeInferer consumes this resolver so a
// var fed by such a builtin is typed from the real return type instead of the pin,
// keeping generated assignments compilable.
//
// Same-return overloads (UiLog's 1-arg / 2-arg forms) resolve to that shared type;
// mixed-return overloads degrade to object.
// ─────────────────────────────────────────────────────────────────────────────

internal static class BuiltinRuntimeTypes
{
    private static readonly ConcurrentDictionary<(Type, string), Type?> Cache = new();

    /// <summary>
    /// Resolves a builtin's ACTUAL C# return type by reflecting on <paramref name="baseType"/>
    /// (the generated G's base — <see cref="ExecutionGlobals"/> or a host subclass such as
    /// KitX.ToolKit's ToolKitExecutionGlobals). Reflecting on the base type (not a hardcoded
    /// ExecutionGlobals) keeps host-side builtins (Ui*/DataStore*/Bench*) correctly typed once
    /// their runtime methods move off ExecutionGlobals onto the host subclass.
    /// </summary>
    public static Type? Resolve(Type baseType, string functionName)
        => Cache.GetOrAdd((baseType, functionName), static key =>
        {
            var returns = key.Item1
                .GetMethods(BindingFlags.Public | BindingFlags.Instance)
                .Where(m => m.Name == key.Item2)
                .Select(m => UnwrapAwaitable(m.ReturnType))
                .Distinct()
                .ToArray();
            return returns.Length switch
            {
                0 => null,                     // not a dispatch method (pure descriptor)
                1 => returns[0],
                _ => PickRepresentative(returns),
            };
        });

    /// <summary>
    /// Maps an awaitable return type to the value type a caller actually gets:
    /// <c>Task</c> stays <c>Task</c> (no value), <c>Task&lt;T&gt;</c> becomes <c>T</c>,
    /// <c>ValueTask</c> becomes <c>Task</c> and <c>ValueTask&lt;T&gt;</c> becomes <c>T</c>.
    /// </summary>
    /// <remarks>
    /// Generated code awaits task-returning builtins (CodegenBase.IsTaskReturning), so the
    /// expression's static type is the *unwrapped* one. Without this a <c>Task&lt;int&gt;</c>
    /// builtin was typed as <c>Task&lt;int&gt;</c>, and the generated field or var that held the
    /// awaited value could not compile.
    /// </remarks>
    private static Type UnwrapAwaitable(Type type)
    {
        if (type == typeof(Task)) return type;
        if (!type.IsGenericType) return type;

        var definition = type.GetGenericTypeDefinition();
        if (definition == typeof(Task<>)) return type.GetGenericArguments()[0];
        if (definition == typeof(ValueTask)) return typeof(Task);
        if (definition == typeof(ValueTask<>)) return type.GetGenericArguments()[0];
        return type;
    }

    /// <summary>
    /// Chooses one static type for a name with several overloads.
    /// </summary>
    /// <remarks>
    /// <para>Overloads exist to drop boxing on the hot path (<c>Add(int,int)</c> next to
    /// <c>Add(object?,object?)</c>), and the set is therefore mixed. Answering "object" for
    /// the whole set was wrong in a way that is easy to miss: a var inferred as
    /// <c>object</c> is declared without an initialiser, so its default is <b>null</b> rather
    /// than 0 — and the next arithmetic or comparison against it failed with "requires
    /// numeric operands, got null".</para>
    /// <para>The representative is the narrowest concrete type the overloads share, in the
    /// order a KS author would expect. <c>object</c> is only chosen when it is all there is.</para>
    /// </remarks>
    private static Type PickRepresentative(Type[] returns)
    {
        var preferred = new[]
        {
            typeof(int), typeof(long), typeof(double), typeof(string), typeof(bool),
            typeof(System.Text.Json.JsonElement),
        };
        foreach (var candidate in preferred)
            if (returns.Contains(candidate))
                return candidate;

        var concrete = returns.FirstOrDefault(t => t != typeof(object));
        return concrete ?? typeof(object);
    }
}
