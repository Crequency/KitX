namespace KitX.ToolKit.Instances;

/// <summary>
/// Reserved constant names injected into every workflow of a spawned instance, carrying
/// the initiating device's identity (ToolKit 实例模型定稿 D5). A workflow reads them via
/// the existing constant-override mechanism (<c>WorkflowOverrides.ApplyConstantOverrides</c>),
/// so it can know who asked for it without any v6 modification.
/// </summary>
internal static class InitiatorConstants
{
    /// <summary>Reserved constant carrying the initiator's device fingerprint.</summary>
    public const string DeviceId = "__KitXInitiatorDeviceId__";

    /// <summary>Reserved constant carrying the initiator's human-readable device name.</summary>
    public const string DeviceName = "__KitXInitiatorDeviceName__";

    /// <summary>
    /// Reserved constant carrying the id of the trigger that started this flow.
    /// </summary>
    /// <remarks>
    /// <para>
    /// A flow-level fact: it answers "what fired this", which no node in the flow could work out on
    /// its own, and it must NOT travel in the packet. A client-supplied property named <c>event</c>
    /// used to be able to collide with a workflow's own constant through the packet flattening
    /// (design Q89), which is why the trigger's identity is injected like the initiator's rather
    /// than carried as data.
    /// </para>
    /// <para>
    /// <b>One constant, two names.</b> This literal used to be written out here and again in
    /// <see cref="InstanceConstants"/>, which is the shape that drifts: change one and the run injects
    /// a constant under a name the workflow no longer reads, with nothing failing. It is defined once
    /// and aliased here for the call sites that group the initiator facts together.
    /// </para>
    /// </remarks>
    public const string TriggerId = InstanceConstants.TriggerId;
}
