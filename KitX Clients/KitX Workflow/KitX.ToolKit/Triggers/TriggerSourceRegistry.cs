using KitX.ToolKit.Contract.Declaration;
using Microsoft.Extensions.DependencyInjection;

namespace KitX.ToolKit.Triggers;

/// <summary>
/// Maps a <see cref="TriggerType"/> to the <see cref="ITriggerSource"/> implementation
/// that handles it (Bench RFC §10: "TriggerManager 泛化为 ITriggerSource 集合（每
/// Trigger 类型一实现）"). The built-in types are registered by
/// <see cref="BuildDefault"/>/DI; a host can register its own factory to override a type.
/// </summary>
internal sealed class TriggerSourceRegistry
{
    private readonly Dictionary<TriggerType, Func<Trigger, IServiceProvider, ITriggerSource>> _factories = new();

    /// <summary>Registers a factory for a trigger type. Overwrites any prior factory for that type.</summary>
    public void Register(TriggerType type, Func<Trigger, IServiceProvider, ITriggerSource> factory)
        => _factories[type] = factory ?? throw new ArgumentNullException(nameof(factory));

    /// <summary>Creates the <see cref="ITriggerSource"/> for a trigger via its registered factory.</summary>
    public ITriggerSource Create(Trigger trigger, IServiceProvider services)
    {
        ArgumentNullException.ThrowIfNull(trigger);
        if (!_factories.TryGetValue(trigger.Type, out var factory))
            throw new InvalidOperationException($"No trigger source registered for type '{trigger.Type}'.");
        return factory(trigger, services);
    }

    /// <summary>True when a factory is registered for the given type.</summary>
    public bool IsRegistered(TriggerType type) => _factories.ContainsKey(type);

    /// <summary>
    /// Builds the registry with the default built-in source set: Manual / PluginEvent.
    /// </summary>
    /// <remarks>
    /// <para><b>No Timer.</b> Timer triggers are retired (user ruling): scheduling is a plugin's job,
    /// and a plugin fires <c>PluginEvent</c> on whatever cadence it likes. The source type is gone,
    /// not merely stopped, so a config that still declares one cannot be mounted — the compiler
    /// refuses it with <c>trigger.timer.retired</c> before a source would ever be created.</para>
    /// <para>The UIEvent and WorkflowCompletion "shadow" sources were retired earlier: UIEvent is
    /// wired per-instance by the manager's RaiseEvent (which reads the compiled trigger table), and
    /// WorkflowCompletion is a scheduler edge, so neither needs an ITriggerSource. The
    /// <see cref="TriggerType"/> enum keeps all five members (the config model is unchanged, and the
    /// retired one is a compatibility surface).</para>
    /// </remarks>
    public static TriggerSourceRegistry BuildDefault()
    {
        var registry = new TriggerSourceRegistry();

        registry.Register(TriggerType.Manual,
            (t, _) => new ManualTrigger(t.Id));

        registry.Register(TriggerType.PluginEvent,
            (t, sp) => new PluginEventTrigger(t.Id,
                sp.GetRequiredService<KitX.Core.Contract.Plugin.IPluginServer>(),
                t.Config));

        return registry;
    }
}
