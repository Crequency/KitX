namespace KitX.ToolKit.Contract.Declaration;

/// <summary>
/// The unified set of trigger sources a <see cref="Toolkit"/> can declare.
/// Every trigger source collapses onto this single discriminant; the
/// per-type specifics live in <see cref="TriggerConfig"/>. This mirrors the
/// Bench RFC §4.2 (Manual / PluginEvent / UIEvent / WorkflowCompletion / Timer).
/// </summary>
public enum TriggerType
{
    /// <summary>Manual run from the canvas / panel / CLI. Never auto-fires.</summary>
    Manual,

    /// <summary>A plugin event (<c>PluginName</c> + <c>TriggerName</c>), routed by the
    /// existing plugin-event infrastructure.</summary>
    PluginEvent,

    /// <summary>A UI-panel control event (button click / input submit / switch toggle).
    /// Declared now; the runtime source is a skeleton until the GUI framework lands.</summary>
    UIEvent,

    /// <summary>Another workflow completing (the "canvas edge" in harness terms). Driven by
    /// the Bench scheduler, not by an external event pump.</summary>
    WorkflowCompletion,

    /// <summary>
    /// <b>Retired.</b> Was a timer — one-shot or periodic (Cron).
    /// </summary>
    /// <remarks>
    /// <para><b>Retired by user ruling, not by deprecation drift.</b> Scheduling is a plugin's job:
    /// a plugin fires <c>PluginEvent</c> on whatever cadence it likes, and the ToolKit side needs no
    /// timer, no Cron parser and no second clock. Keeping a timer source here meant a second
    /// scheduling authority beside that one.</para>
    /// <para><b>Why the member and its three config fields are still here.</b> They are the
    /// compatibility surface, not a feature: an external module (the Dashboard's canvas) still names
    /// <c>TriggerType.Timer</c> and reads <c>TriggerConfig.Cron</c>/<c>DueTimeMs</c>/<c>IntervalMs</c>
    /// to render an existing config. Removing them would break that module's build for a value it
    /// only displays. A config that <i>uses</i> them no longer mounts: <c>ConfigValidator</c> and
    /// <c>ToolkitCompiler</c> both refuse it with <c>trigger.timer.retired</c>.</para>
    /// </remarks>
    [Obsolete("Timer triggers are retired; use a timer plugin via PluginEvent.")]
    Timer,
}
