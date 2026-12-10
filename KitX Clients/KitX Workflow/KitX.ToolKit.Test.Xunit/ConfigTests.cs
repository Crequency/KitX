using KitX.ToolKit.Serialization;
using KitX.ToolKit.Contract.Declaration;
using KitX.ToolKit.Contract;
using Xunit;

namespace KitX.ToolKit.Test.Xunit;

[Trait("Category", "Unit")]
public class ConfigTests
{
    private static Toolkit Sample()
    {
        return new Toolkit
        {
            Meta = new ToolkitMeta { Name = "AI Assistant Toolkit", Version = "1.0.0", MinKitXVersion = "3.25.4.0" },
            Workflows =
            [
                new ToolkitWorkflow { Id = "wf-init", Name = "初始化", File = "workflows/init.kcs" },
                new ToolkitWorkflow { Id = "wf-trans", Name = "翻译", File = "workflows/translate.kcs" },
            ],
            Plugins = [new PluginRequirement { Name = "KitX.AI.Plugin", Version = ">=1.0.0", Source = "local" }],
            Triggers =
            [
                new Trigger
                {
                    Id = "trg-plugin",
                    Type = TriggerType.PluginEvent,
                    Config = new TriggerConfig { PluginName = "KitX.AI.Plugin", TriggerName = "TranslateRequest" },
                    Bindings = [new TriggerBinding { Workflow = "wf-trans", Params = new() { ["text"] = "$payload.content" } }],
                },
                new Trigger
                {
                    Id = "trg-init-done",
                    Type = TriggerType.WorkflowCompletion,
                    Config = new TriggerConfig { From = "wf-init" },
                    // No params: an edge carries topology only (design Q44), so whatever
                    // wf-init publishes arrives as the packet's own property names.
                    Bindings = [new TriggerBinding { Workflow = "wf-trans" }],
                },
            ],
        };
    }

    [Fact]
    public void Serialize_Deserialize_RoundTrips_Config()
    {
        var json = ToolkitConfig.Serialize(Sample());

        var back = ToolkitConfig.Deserialize(json);

        Assert.NotNull(back);
        Assert.Equal("AI Assistant Toolkit", back.Meta.Name);
        Assert.Equal(2, back.Workflows.Count);
        Assert.Equal(2, back.Triggers.Count);
        Assert.Equal(TriggerType.PluginEvent, back.Triggers[0].Type);
        Assert.Equal("KitX.AI.Plugin", back.Triggers[0].Config.PluginName);
        Assert.Equal("$payload.content", back.Triggers[0].Bindings[0].Params["text"]);
    }

    [Fact]
    public void Deserialize_Handles_Comments_And_TrailingCommas()
    {
        const string json = """
        {
          "Name": "Demo",
          "Version": "1.0.0",
          "Workflows": [
            { "Id": "a", "Name": "A", "File": "a.kcs" },   // trailing comment
          ],
          "Triggers": [],
        }
        """;

        var toolkit = ToolkitConfig.Deserialize(json);

        Assert.NotNull(toolkit);
        Assert.Single(toolkit.Workflows);
        Assert.Empty(toolkit.Triggers);
    }

    [Fact]
    public void Validate_Accepts_Valid_Config()
    {
        var result = ToolkitConfig.Validate(Sample());
        Assert.True(result.IsValid, string.Join("; ", result.Errors));
    }

    [Fact]
    public void Validate_Rejects_Dangling_Binding()
    {
        var tk = Sample();
        tk.Triggers[0].Bindings[0].Workflow = "missing-wf";

        var result = new ConfigValidator().Validate(tk);

        Assert.False(result.IsValid);
        Assert.Contains(result.Errors, e => e.Contains("missing-wf"));
    }

    [Fact]
    public void Validate_Rejects_Cycle()
    {
        var tk = new Toolkit
        {
            Workflows =
            [
                new ToolkitWorkflow { Id = "A", Name = "A", File = "a.kcs" },
                new ToolkitWorkflow { Id = "B", Name = "B", File = "b.kcs" },
            ],
            Triggers =
            [
                new Trigger { Id = "e1", Type = TriggerType.WorkflowCompletion, Config = new() { From = "A" },
                    Bindings = [new TriggerBinding { Workflow = "B" }] },
                new Trigger { Id = "e2", Type = TriggerType.WorkflowCompletion, Config = new() { From = "B" },
                    Bindings = [new TriggerBinding { Workflow = "A" }] },
            ],
        };

        var result = new ConfigValidator().Validate(tk);

        Assert.False(result.IsValid);
        Assert.Contains(result.Errors, e => e.Contains("cycle", StringComparison.OrdinalIgnoreCase));
    }

    [Fact]
    public void Validate_Rejects_Duplicate_Ids()
    {
        var tk = Sample();
        tk.Workflows[1].Id = tk.Workflows[0].Id;

        var result = new ConfigValidator().Validate(tk);

        Assert.False(result.IsValid);
    }

    [Fact]
    public void Validate_Rejects_Unsafe_Toolkit_Id()
    {
        // The toolkit id becomes a directory name under the storage root — invalid
        // filename chars / traversal must fail at save time, not at runtime file IO.
        var traversal = Sample();
        traversal.Meta.Name = "../escape";
        Assert.False(new ConfigValidator().Validate(traversal).IsValid);

        var invalidChars = Sample();
        invalidChars.Meta.Name = "bad:name?";
        Assert.False(new ConfigValidator().Validate(invalidChars).IsValid);

        var rooted = Sample();
        rooted.Meta.Name = "/abs";
        Assert.False(new ConfigValidator().Validate(rooted).IsValid);
    }

    /// <summary>
    /// Timer triggers are retired, so <i>any</i> config that declares one is invalid — not just the
    /// one whose interval was missing.
    /// </summary>
    /// <remarks>
    /// The previous two tests here asserted the numeric rules (a periodic timer needs an interval, a
    /// non-empty Cron is refused). Both described a feature that no longer exists: keeping them would
    /// have said "a timer with a sane interval is fine", which is the one thing that is no longer
    /// true. The replacement asserts the retirement itself, on the shape that used to pass.
    /// </remarks>
    [Fact]
    public void Validate_Rejects_A_Well_Formed_Timer_As_Retired()
    {
        var tk = Sample();
#pragma warning disable CS0618 // Declaring the retired trigger is exactly what this test is about.
        tk.Triggers.Add(new Trigger
        {
            Id = "timer-ok",
            Type = TriggerType.Timer,
            Config = new TriggerConfig { IntervalMs = 1000, DueTimeMs = 0 },
        });
#pragma warning restore CS0618

        var result = new ConfigValidator().Validate(tk);

        Assert.False(result.IsValid);
        Assert.Contains(result.Errors, e => e.Contains("retired", StringComparison.OrdinalIgnoreCase));
    }

    [Fact]
    public void Validate_Rejects_Any_NonEmpty_Cron()
    {
        // Cron never worked and now cannot: the trigger type it belongs to is retired. The message
        // is the same single sentence the compiler emits, so the editor and the mount gate cannot
        // drift apart in what they say.
        var tk = Sample();
#pragma warning disable CS0618 // Declaring the retired trigger is exactly what this test is about.
        tk.Triggers.Add(new Trigger
        {
            Id = "timer-cron",
            Type = TriggerType.Timer,
            Config = new TriggerConfig { Cron = "0 9 * * 1" },
        });
#pragma warning restore CS0618

        var result = new ConfigValidator().Validate(tk);

        Assert.False(result.IsValid);
        Assert.Contains(result.Errors, e => e.Contains(ToolkitDiagnosticText.TimerRetired));
    }
}
