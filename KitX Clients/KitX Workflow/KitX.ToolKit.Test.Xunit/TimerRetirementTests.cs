using KitX.ToolKit.Compile;
using KitX.ToolKit.Contract;
using KitX.ToolKit.Contract.Declaration;
using KitX.ToolKit.Triggers;
using Xunit;

namespace KitX.ToolKit.Test.Xunit;

/// <summary>
/// The retired Timer trigger: still a member, still a valid config shape, and refused by both gates.
/// </summary>
/// <remarks>
/// <para>Two facts are being pinned at once, and they pull in opposite directions on purpose. An
/// external module still names <c>TriggerType.Timer</c> and reads its three config fields to render a
/// config it did not write, so removing them would break that module's build. But a ToolKit that
/// <i>uses</i> one must not mount, so the refusal has to be a compile error with a stable code rather
/// than a warning or a silent no-op.</para>
/// <para>The tests below therefore check the contract surface (the member and the fields still
/// compile) and the refusal (both the editor-level validator and the mount-time compiler say the same
/// thing).</para>
/// </remarks>
[Trait("Category", "Unit")]
public class TimerRetirementTests
{
    private const string RetiredCode = "trigger.timer.retired";

    private static Toolkit ToolkitWithTimer(TriggerConfig config)
    {
        var toolkit = new Toolkit
        {
            Id = "timer-tk",
            Meta = new ToolkitMeta { Name = "timer-tk" },
            Workflows = [new ToolkitWorkflow { Id = "wf", Name = "wf", File = "wf.kcs" }],
        };

#pragma warning disable CS0618 // Declaring the retired trigger is what these tests are about.
        toolkit.Triggers.Add(new Trigger
        {
            Id = "tick",
            Type = TriggerType.Timer,
            Config = config,
            Bindings = [new TriggerBinding { Workflow = "wf" }],
        });
#pragma warning restore CS0618

        return toolkit;
    }

    /// <summary>
    /// A perfectly well-formed timer is still refused: "retired" is not "misconfigured".
    /// </summary>
    /// <remarks>
    /// This is the assertion that distinguishes a retirement from a validation rule. If the type were
    /// merely deprecated, a timer with a sane interval would pass — and someone would keep using it.
    /// </remarks>
    [Fact]
    public void Compiler_Refuses_A_Well_Formed_Timer()
    {
        var toolkit = ToolkitWithTimer(new TriggerConfig());

        var compiled = ToolkitCompiler.Compile(toolkit, out var diagnostics);

        Assert.Null(compiled);
        Assert.Contains(diagnostics, d => d.Code == RetiredCode);
    }

    [Fact]
    public void ConfigValidator_Refuses_A_Timer_With_The_Same_Sentence()
    {
        var result = new ConfigValidator().Validate(ToolkitWithTimer(new TriggerConfig()));

        Assert.False(result.IsValid);
        Assert.Contains(result.Errors, e => e.Contains(ToolkitDiagnosticText.TimerRetired, StringComparison.Ordinal));
    }

    /// <summary>
    /// The compatibility surface: the member and its three fields are still nameable.
    /// </summary>
    /// <remarks>
    /// A compile-time fact, written as a test so that deleting one of them fails here rather than in
    /// another repository's build. The values are read through <see cref="ObsoleteAttribute"/> warnings
    /// by design — the fields are deprecated, not absent.
    /// </remarks>
    [Fact]
    public void The_Contract_Still_Carries_The_Member_And_Its_Three_Fields()
    {
#pragma warning disable CS0618 // Reading the compatibility surface is the point.
        var config = new TriggerConfig
        {
            Cron = "0 9 * * 1",
            DueTimeMs = 100,
            IntervalMs = 1000,
        };

        Assert.Equal("0 9 * * 1", config.Cron);
        Assert.Equal(100, config.DueTimeMs);
        Assert.Equal(1000, config.IntervalMs);

        var member = Enum.Parse<TriggerType>("Timer");
        Assert.Equal(TriggerType.Timer, member);
#pragma warning restore CS0618

        // And the retirement is announced where a compile-time reader will see it.
        var field = typeof(TriggerType).GetField("Timer");
        Assert.NotNull(field);
        Assert.NotNull(field!.GetCustomAttributes(typeof(ObsoleteAttribute), inherit: false)
            .Cast<ObsoleteAttribute>()
            .FirstOrDefault());
    }

    /// <summary>
    /// No trigger source is registered for the retired type, so nothing can start one even if a
    /// config slipped past both gates.
    /// </summary>
    [Fact]
    public void No_Default_Trigger_Source_Handles_The_Retired_Type()
    {
        var registry = TriggerSourceRegistry.BuildDefault();

#pragma warning disable CS0618 // Asking about the retired type is the point.
        Assert.False(registry.IsRegistered(TriggerType.Timer));
#pragma warning restore CS0618

        Assert.True(registry.IsRegistered(TriggerType.Manual));
        Assert.True(registry.IsRegistered(TriggerType.PluginEvent));
    }
}
