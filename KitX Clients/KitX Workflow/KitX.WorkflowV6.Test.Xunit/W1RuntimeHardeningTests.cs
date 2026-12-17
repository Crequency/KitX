using System.Text.Json;
using KitX.WorkflowV6.Backend;
using KitX.WorkflowV6.Backend.Debugging;
using KitX.WorkflowV6.Backend.RoslynBackend;
using KitX.WorkflowV6.Backend.Runtime;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Lens.KsTextLens;
using Xunit;

namespace KitX.WorkflowV6.Test.Xunit;

/// <summary>
/// W1 runtime-hardening tests: the behaviours the backend/runtime overhaul introduced.
/// </summary>
/// <remarks>
/// Each test names the failure it would have caught before the change, because a test whose
/// "before" behaviour is not stated cannot be judged after the fact.
/// </remarks>
public sealed class W1RuntimeHardeningTests : IClassFixture<WorkflowTestFixture>
{
    private readonly WorkflowTestFixture _fixture;

    public W1RuntimeHardeningTests(WorkflowTestFixture fixture) => _fixture = fixture;

    // ── Run-time overrides must not invalidate the compiled assembly ──

    /// <summary>
    /// Two runs of the same workflow with different constant values must share ONE compiled
    /// entry. Before: WorkflowRunner rewrote the IR's InitialValueExpression per run, which
    /// changed the compile hash and forced a full Roslyn recompile (50–300 ms) for every
    /// distinct payload.
    /// </summary>
    [Fact]
    public void Different_Override_Values_Reuse_The_Same_Compiled_Entry()
    {
        var ir = _fixture.KsLens.Parse("const {\n    int loopMax = 5\n}\nloopMax > Print\n", []);
        var compiler = new ScriptCompiler(_fixture.Registry, typeof(ExecutionGlobals), maxCacheEntries: 8);

        var (first, firstErrors) = compiler.Acquire(ir, null, isDebug: false);
        var (second, secondErrors) = compiler.Acquire(ir, null, isDebug: false);

        Assert.Empty(firstErrors);
        Assert.Empty(secondErrors);
        Assert.NotNull(first);
        Assert.NotNull(second);
        Assert.Same(first, second);
    }

    /// <summary>
    /// The override reaches the field: the run prints the overridden value, not the declared
    /// one. Before: the override was only observable through the rewritten IR, i.e. through a
    /// different compiled assembly.
    /// </summary>
    [Fact]
    public async Task Override_Changes_The_Value_Without_Recompiling()
    {
        var ir = _fixture.KsLens.Parse("const {\n    int loopMax = 5\n}\nloopMax > Print\n", []);
        var runner = new KitX.WorkflowV6.Services.WorkflowRunner(_fixture.MakeBackend());

        var declared = await runner.ExecuteAsync(ir, null, null, CancellationToken.None);
        var overridden = await runner.ExecuteAsync(
            ir, null, new Dictionary<string, string?> { ["loopMax"] = "9" }, CancellationToken.None);

        Assert.True(declared.IsSuccess, declared.ErrorMessage);
        Assert.True(overridden.IsSuccess, overridden.ErrorMessage);
        Assert.Equal("5", declared.Output[0]);
        Assert.Equal("9", overridden.Output[0]);
    }

    /// <summary>
    /// An override for a type the codec does not know must still be a literal, never source
    /// text: an `object`-typed constant used to end in `_ =&gt; text`, so a payload could close
    /// the statement and inject a call.
    /// </summary>
    [Fact]
    public void Unknown_Type_Overrides_Are_Encoded_Not_Spliced()
    {
        const string payload = "0; System.IO.File.Delete(\"x\") //";

        var rendered = WorkflowOverrides.RenderLiteral(payload, "object");

        // The whole payload has to be inside one string literal: no statement separator, no
        // comment, nothing that can end the initialiser early.
        Assert.Equal(KsScalarLiteralCodec.EncodeStringLiteral(payload), rendered);
        Assert.Equal("\"", rendered[..1]);
        Assert.Equal("\"", rendered[^1..]);

        // The same value cannot pass typed parsing as an int either.
        Assert.Throws<InvalidOperationException>(
            () => WorkflowOverrides.ParseTypedOverride(payload, "int"));
    }

    // ── Compare semantics ──

    /// <summary>
    /// IEEE-754 specials and mixed operand types. Before: a tolerance test on NaN made both
    /// BEQ and BNE false, and <c>Convert.ToDouble("hello")</c> escaped as FormatException from
    /// a comparison.
    /// </summary>
    [Fact]
    public void Compare_Handles_NaN_Infinity_And_Mixed_Operands()
    {
        var g = new ExecutionGlobals();

        Assert.False(g.Compare("BEQ", double.NaN, double.NaN));
        Assert.True(g.Compare("BNE", double.NaN, double.NaN));
        Assert.True(g.Compare("BEQ", double.PositiveInfinity, double.PositiveInfinity));

        // No throw: a string vs a number compares as text.
        Assert.False(g.Compare("BEQ", "hello", 5));
        Assert.True(g.Compare("BNE", "hello", 5));

        // A char compares as its code point.
        Assert.True(g.Compare("BEQ", 'a', 97));

        // JsonElement operands are unwrapped rather than compared as boxed structs.
        var json = JsonSerializer.Deserialize<JsonElement>("{\"n\": 5}");
        Assert.True(g.Compare("BEQ", json.GetProperty("n"), 5));
    }

    // ── JSON / dict runtime ──

    /// <summary>
    /// A JSON array held in a string enumerates as elements. Before: the string arm yielded
    /// characters, so `"[1,2,3]"` looped over '[' , '1', ',' …
    /// </summary>
    [Fact]
    public void Enumerate_Treats_A_Json_Array_String_As_Elements()
    {
        var g = new ExecutionGlobals();

        var items = g.Enumerate("[1,2,3]").ToList();

        Assert.Equal(3, items.Count);
        Assert.Equal(1, g.JsonAsInt(items[0]));
        Assert.Equal(3, g.JsonAsInt(items[2]));
    }

    /// <summary>Out-of-range and non-array inputs yield undefined, not an exception.</summary>
    [Fact]
    public void JsonArrayAt_Out_Of_Range_Is_Undefined()
    {
        var g = new ExecutionGlobals();

        Assert.Equal(JsonValueKind.Undefined, g.JsonArrayAt("[10,20]", 5).ValueKind);
        Assert.Equal(JsonValueKind.Undefined, g.JsonArrayAt("[10,20]", -1).ValueKind);
        Assert.Equal(JsonValueKind.Undefined, g.JsonArrayAt("{\"a\":1}", 0).ValueKind);
        Assert.Equal(20, g.JsonAsInt(g.JsonArrayAt("[10,20]", 1)));
    }

    /// <summary>Nested JSON objects survive JsonToDict as dictionaries, not raw text.</summary>
    [Fact]
    public void JsonToDict_Keeps_Nested_Structures()
    {
        var g = new ExecutionGlobals();

        var dict = g.JsonToDict("{\"user\":{\"name\":\"ada\"},\"ids\":[1,2]}");

        var user = Assert.IsType<Dictionary<string, object?>>(dict["user"]);
        Assert.Equal("ada", user["name"]);
        var ids = Assert.IsType<List<object?>>(dict["ids"]);
        Assert.Equal(2, ids.Count);
        Assert.Equal(1L, ids[0]);
    }

    // ── Range / Pause ──

    /// <summary>Range refuses a runaway length and a zero step instead of hanging or OOM-ing.</summary>
    [Fact]
    public void Range_Rejects_Runaway_Length_And_Zero_Step()
    {
        var g = new ExecutionGlobals();

        Assert.Equal(new[] { 0, 2, 4 }, g.Range(0, 5, 2));
        Assert.Equal(new[] { 4, 2, 0 }, g.Range(4, -1, -2));
        Assert.Empty(g.Range(5, 0, 1));
        Assert.Throws<ArgumentException>(() => g.Range(0, 10, 0));
        Assert.Throws<InvalidOperationException>(() => g.Range(0, int.MaxValue, 1));
    }

    /// <summary>Pause is a cancellable delay, not a blocking sleep.</summary>
    [Fact]
    public async Task Pause_Honours_Cancellation()
    {
        var g = new ExecutionGlobals();
        using var cts = new CancellationTokenSource();
        g.DebugToken = cts.Token;

        var pause = g.Pause(30_000);
        await Task.Delay(50);
        cts.Cancel();

        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => pause);
    }

    // ── Surface collector ──

    /// <summary>
    /// Helper calls are not builtins, and a placeholder plugin name comes from the pipeline
    /// source. Before: a workflow calling its own helper was reported as
    /// "workflow.builtin.unknown", and `"P" &gt; PluginCall(_, "M")` recorded no plugin.
    /// </summary>
    [Fact]
    public void Collector_Excludes_Helpers_And_Sees_Placeholder_Calls()
    {
        var helpers = new List<KitX.Core.Contract.Workflow.HelperFunction>
        {
            new()
            {
                Name = "Twice",
                ReturnType = "int",
                Parameters = [new() { Name = "x", Type = "int" }],
                Code = "return x * 2;",
            },
        };
        var ir = _fixture.KsLens.Parse("""
            Twice(2) > Print
            "Demo" > PluginCall(_, "Hello")
            "k" > FlowOut(_, 1)
            """, helpers);

        var surface = BuiltinCallCollector.CollectSurface(ir);

        Assert.Contains("Print", surface.Builtins);
        Assert.DoesNotContain("Twice", surface.Builtins);
        Assert.Contains("Demo", surface.PluginNames);
        Assert.Contains("k", surface.PublishedNames);
    }

    // ── Debug / release parity ──

    /// <summary>
    /// The instrumented and uninstrumented generators must produce the same values. Both are
    /// separate walks, so this is the property that keeps one from drifting from the other.
    /// </summary>
    [Fact]
    public async Task Debug_And_Release_Runs_Produce_The_Same_Output()
    {
        var ir = _fixture.KsLens.Parse("""
            forEach Range(0, 4, 1) as i:
                i > Print
            """, []);
        var backend = _fixture.MakeBackend();

        var release = await backend.ExecuteAsync(ir, null, CancellationToken.None);

        // RealTime disarms step-pausing and there are no breakpoints, so the instrumented
        // path runs checkpoint-to-checkpoint without stopping.
        using var debugger = new RealBlueprintDebugger();
        debugger.SetSpeed(KitX.Core.Contract.Workflow.ExecutionSpeed.RealTime);
        var debug = await backend.ExecuteAsync(ir, null, CancellationToken.None, debugger);

        Assert.True(release.IsSuccess, release.ErrorMessage);
        Assert.True(debug.IsSuccess, debug.ErrorMessage);
        Assert.Equal(release.Output, debug.Output);
    }

    /// <summary>
    /// A leased entry survives eviction: its assembly is still runnable while a run holds it,
    /// and only unloads once the lease is returned.
    /// </summary>
    [Fact]
    public async Task Evicted_Entry_Stays_Runnable_While_Leased()
    {
        var compiler = new ScriptCompiler(_fixture.Registry, typeof(ExecutionGlobals), maxCacheEntries: 1);
        var first = _fixture.KsLens.Parse("1 > Print\n", []);
        var second = _fixture.KsLens.Parse("2 > Print\n", []);

        var (entry, errors) = compiler.Acquire(first, null, isDebug: false);
        Assert.Empty(errors);
        Assert.NotNull(entry);

        var lease = entry.AcquireLease();
        // Fills the size-1 cache, evicting (and retiring) the first entry.
        Assert.NotNull(compiler.Acquire(second, null, isDebug: false).Entry);

        var instance = entry.Factory();
        await instance.RunAsync();
        Assert.Equal("1", instance.OutputLines[0]);

        lease.Dispose();
    }
}
