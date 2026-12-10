namespace KitX.WorkflowV6.Backend.Runtime;

using Serilog;

// ─────────────────────────────────────────────────────────────────────────────
// ExecutionGlobals.Plugin — plugin invocation entry points
// (PluginCall / PluginCallWithTarget / TryGetDevice).
// Partial of ExecutionGlobals (see ExecutionGlobals.cs).
// ─────────────────────────────────────────────────────────────────────────────

public partial class ExecutionGlobals
{
    /// <summary>PluginCall: invokes a method on a local plugin. Returns JsonElement.</summary>
    public object? PluginCall(string pluginName, string methodName, params object[] args)
    {
        if (PluginHost is null) return null;
        try { return AsJsonElement(PluginHost.Call(pluginName, methodName, args)); }
        catch (OperationCanceledException)
        {
            // Cancellation is a control signal, not a plugin failure: the run is being
            // stopped. Swallowing it made Stop look like "the plugin returned null" and
            // the workflow kept executing the rest of its body.
            throw;
        }
        catch (Exception ex)
        {
            // The null return is load-bearing (generated code treats it as "no value"),
            // but the failure itself must be audible: log with the full call context
            // (W-8). Without this a silently-failing plugin call looks like a null result.
            Log.Warning(ex, "[ExecutionGlobals] PluginCall failed for plugin '{PluginName}' method '{MethodName}' (args: {ArgCount})",
                pluginName, methodName, args.Length);
            return null;
        }
    }

    /// <summary>
    /// PluginNotify: sends a plugin method invocation WITHOUT waiting for a response.
    /// For void/side-effect plugin functions the workflow continues immediately.
    /// </summary>
    public void PluginNotify(string pluginName, string methodName, params object[] args)
    {
        if (PluginHost is null)
            return;
        try
        {
            PluginHost.Notify(pluginName, methodName, args);
        }
        catch (OperationCanceledException)
        {
            throw;
        }
        catch (Exception ex)
        {
            Log.Warning(ex, "[ExecutionGlobals] PluginNotify failed for plugin '{PluginName}' method '{MethodName}' (args: {ArgCount})",
                pluginName, methodName, args.Length);
        }
    }

    /// <summary>
    /// PluginCallWithTarget: invokes a method on a target device's plugin.
    /// </summary>
    /// <param name="targetDevice">
    /// The device name. Declared <c>object?</c> on purpose: the workflow side reaches it
    /// either from a string constant or from <c>TryGetDevice</c> (which returns object?),
    /// and a <c>string</c> parameter made that second wiring a CS1503 at compile time.
    /// The value is converted to its text form here.
    /// </param>
    public object? PluginCallWithTarget(string pluginName, string methodName, object? targetDevice, params object[] args)
    {
        if (PluginHost is null) return null;
        var device = targetDevice?.ToString() ?? string.Empty;
        try { return AsJsonElement(PluginHost.CallWithTarget(pluginName, methodName, device, args)); }
        catch (OperationCanceledException)
        {
            throw;
        }
        catch (Exception ex)
        {
            Log.Warning(ex, "[ExecutionGlobals] PluginCallWithTarget failed for plugin '{PluginName}' method '{MethodName}' target '{TargetDevice}' (args: {ArgCount})",
                pluginName, methodName, device, args.Length);
            return null;
        }
    }

    /// <summary>TryGetDevice: finds an online device by name.</summary>
    public object? TryGetDevice(string deviceName) => PluginHost?.TryGetDevice(deviceName);
}
