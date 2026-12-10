using System.Reflection;
using System.Text.Json;
using KitX.ToolKit.Compile;
using KitX.ToolKit.Contract;
using KitX.ToolKit.Contract.Declaration;
using KitX.ToolKit.Data;
using KitX.ToolKit.Instances;
using KitX.ToolKit.Perf.Fakes;
using KitX.ToolKit.Run;
using KitX.ToolKit.Storage;
using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Lens.KsTextLens;
using KitX.WorkflowV6.Serialization;
using Microsoft.Extensions.DependencyInjection;

namespace KitX.ToolKit.Perf.Benchmarks;

/// <summary>
/// Benchmark 5 · 真实链：编译后的 ToolKit、经管理器触发、带动态参数、连续跑很多次。
/// </summary>
/// <remarks>
/// <para><b>Why this exists next to the synthetic chain.</b> The other scheduler benchmark measures
/// node completion on a hand-built 100-node chain with an instant executor. That is the right shape
/// for "what does a node cost", and the wrong shape for two questions that only a whole flow can
/// answer: what a <i>triggered</i> flow costs end to end, and whether repeated execution leaves
/// anything behind.</para>
/// <para><b>What it prints besides time.</b> The data store's key count and the number of subscribers
/// on its change event, both measured before and after the run. A leak in either shows up as a
/// growing pair of numbers rather than as a slow test somewhere else; the subscription count is the
/// one that used to grow without bound, because every execution built its own wait registry and
/// subscribed it to the singleton store.</para>
/// </remarks>
public static class RealChainBenchmark
{
    private const int Flows = 2_000;
    private const int Rounds = 3;

    /// <summary>
    /// Where the compiled workflows are written.
    /// </summary>
    /// <remarks>
    /// Beside the benchmark's own output rather than under the system temp directory: a temp path can
    /// be redirected or unwritable in a confined environment, and the failure mode there is a whole
    /// benchmark row reading "BLOCKED: Access denied" instead of a measurement. The directory is
    /// created on demand and is not part of the repository (the results folder is not tracked).
    /// </remarks>
    private static readonly string StorageRoot =
        Path.Combine(AppContext.BaseDirectory, "perf-real-root");

    public static List<string> Run()
    {
        var toolkit = BuildToolkit();

        // The compiler checks that every declared workflow file exists — the same check a mount makes.
        // A benchmark that skipped it would measure a chain that could never run in production.
        WriteWorkflowFiles(toolkit);

        // Compiled once: a mount compiles once and then runs many flows, which is the relationship
        // this benchmark is shaped after.
        var compiled = ToolkitCompiler.Compile(toolkit, out var diagnostics, StorageRoot)
            ?? throw new InvalidOperationException(
                "real-chain toolkit did not compile: " + string.Join("; ", diagnostics.Select(d => d.Message)));

        var store = new DataStore();
        using var waits = new KeyWaitRegistry(store);
        var executor = new InstantExecutor(store);
        using var scheduler = new RunScheduler(compiled, executor, StorageRoot);

        // Warmup flows first, so the measured rounds do not include JIT and tiering.
        RunFlows(scheduler, 50);

        var keysBefore = store.Keys().Count();
        var handlersBefore = HandlerCount(store);

        var rows = new List<string>();
        var measurement = Benchmark.Measure(
            Benchmark.DefaultWarmup,
            Rounds,
            () => RunFlows(scheduler, Flows),
            perUnit: Flows);

        var keysAfter = store.Keys().Count();
        var handlersAfter = HandlerCount(store);

        rows.Add(measurement.Row(
            "真实链端到端",
            $"A→B→C · UIEvent 动态参数 · {Flows:n0} flow/轮 · 每 flow"));

        rows.Add($"| 泄漏核对 | DataStore 键 {keysBefore} → {keysAfter}；Changed 订阅 {handlersBefore} → {handlersAfter} | — | — | — | — |");

        return rows;
    }

    /// <summary>
    /// Writes a minimal but real <c>.kcs</c> for each declared workflow.
    /// </summary>
    /// <remarks>
    /// Parsed from KS rather than hand-built, so the IR has the shape the editor produces. The body is
    /// the empty pipeline: this benchmark measures the flow machinery (trigger → delivery → node
    /// gate → completion), not the script compiler, and a body that called builtins would fold Roslyn
    /// compile time into every measurement.
    /// </remarks>
    private static void WriteWorkflowFiles(Toolkit toolkit)
    {
        var directory = Path.Combine(StorageRoot, toolkit.GetId());
        Directory.CreateDirectory(directory);

        var lens = new KsTextLens(new BuiltinFunctionRegistry());

        foreach (var workflow in toolkit.Workflows)
        {
            var ir = lens.Parse("FlowIn(\"in\", \"\") > FlowOut(\"out\", _)\n", []);
            var kcs = new KcsFileFormat
            {
                Id = workflow.Id,
                Name = workflow.Name,
                IrData = WorkflowSerializer.Serialize(ir),
            };

            var path = Path.Combine(directory, workflow.File);
            var parent = Path.GetDirectoryName(path);
            if (!string.IsNullOrEmpty(parent))
                Directory.CreateDirectory(parent);

            File.WriteAllText(path, JsonSerializer.Serialize(kcs));
        }
    }

    /// <summary>
    /// Starts <paramref name="count"/> flows through a UIEvent trigger carrying a payload value, and
    /// waits for each to settle.
    /// </summary>
    private static void RunFlows(RunScheduler scheduler, int count)
    {
        for (var i = 0; i < count; i++)
        {
            var done = new TaskCompletionSource();
            var run = scheduler.StartRun(
                "ui",
                new { value = i.ToString(), items = new[] { i, i + 1 } },
                Initiator.Unknown,
                null,
                r => r.Completed += (_, _) => done.TrySetResult());

            if (run is null)
                throw new InvalidOperationException("StartRun returned null for a declared UIEvent trigger.");

            if (!done.Task.Wait(TimeSpan.FromSeconds(30)))
                throw new TimeoutException($"flow {i} did not settle in 30s");
        }
    }

    /// <summary>
    /// How many subscribers the store's change event has, read by reflection.
    /// </summary>
    /// <remarks>
    /// The event's backing field is the only observable for "did anything subscribe and never
    /// unsubscribe". Reflection is acceptable here because this project already has internals access
    /// and because the alternative — a counter on the store — would be production code that exists
    /// only for a benchmark.
    /// </remarks>
    private static int HandlerCount(DataStore store)
    {
        var field = typeof(DataStore).GetField("Changed", BindingFlags.Instance | BindingFlags.NonPublic);
        return field?.GetValue(store) is Delegate handler ? handler.GetInvocationList().Length : 0;
    }

    private static Toolkit BuildToolkit()
    {
        var workflows = new[]
        {
            new ToolkitWorkflow { Id = "A", Name = "A", File = "a.kcs" },
            new ToolkitWorkflow { Id = "B", Name = "B", File = "b.kcs" },
            new ToolkitWorkflow { Id = "C", Name = "C", File = "c.kcs" },
        };

        var triggers = new List<Trigger>
        {
            new()
            {
                Id = "ui",
                Type = TriggerType.UIEvent,
                Config = new TriggerConfig
                {
                    Event = "Submit",
                    Fields = [new TriggerField { Name = "value", Type = "string" }],
                },
                Bindings =
                {
                    new TriggerBinding
                    {
                        Workflow = "A",
                        // A dynamic parameter: the resolved value only exists at run time, which is
                        // what makes this a "real" chain rather than a static walk.
                        Params = new Dictionary<string, string?> { ["value"] = "$payload.value" },
                    },
                },
            },
        };

        for (var i = 0; i < workflows.Length - 1; i++)
        {
            triggers.Add(new Trigger
            {
                Id = $"e{i}",
                Type = TriggerType.WorkflowCompletion,
                Config = new TriggerConfig { From = workflows[i].Id },
                Bindings = { new TriggerBinding { Workflow = workflows[i + 1].Id } },
            });
        }

        return new Toolkit
        {
            Id = "real-chain",
            Meta = new ToolkitMeta { Name = "real-chain" },
            Workflows = [.. workflows],
            Triggers = triggers,
            Keys =
            [
                new KeyDeclaration("total", "number", KeyRole.Out),
            ],
        };
    }
}
