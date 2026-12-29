using System.Text.Json;
using KitX.Console.Node;
using KitX.Dashboard.Core;

namespace KitX.Dashboard.Presentation.Tests;

internal static class TestData
{
    public static NodeReadyInfo Ready(string instanceId = "node-test", string principalId = "u-local",
        bool isolated = false, int capabilityCount = 2, int? grantCount = 0, string kind = "local_user",
        string? accountId = "acct-1", string? deviceId = "dev-1") =>
        new(1, "1.0.0-test", "0.1.0-test", instanceId, capabilityCount,
            new NodePrincipalInfo(kind, principalId, accountId, deviceId, null), grantCount, isolated);

    public static NodeCapabilityInfo Capability(string capability, int major = 1, bool available = true,
        string? approval = "never", string? effects = "pure", string? summary = "test capability",
        int permissionCount = 0, bool testOnly = false, bool deprecated = false, bool experimental = false,
        string? providerId = "fake.provider", string? providerVersion = "1.0", string? digest = "digest",
        string? unavailableReason = null)
    {
        IReadOnlyList<NodePermission> permissions = permissionCount switch
        {
            >= 2 => new[] { new NodePermission("resource.read", "media:image/*"), new NodePermission("desktop.wallpaper.write", null) },
            1 => new[] { new NodePermission("resource.read", "media:image/*") },
            _ => Array.Empty<NodePermission>(),
        };
        return new NodeCapabilityInfo(
            capability + "@" + major, capability, major, summary, digest, providerId, providerVersion,
            available, unavailableReason, testOnly, deprecated, experimental, effects, approval, permissions);
    }

    public static NodeCapabilityInfo InfoCap() => Capability("kitx.system.info", 1, summary: "Return runtime info",
        providerId: "kitx.core", providerVersion: "1.0", digest: "sha256:info");

    public static NodeCapabilityInfo ImageCap() => Capability("kitx.media.image.read", 1, summary: "Read images from disk",
        providerId: "kitx.media", providerVersion: "2.0", digest: "sha256:image", permissionCount: 2);

    public static NodeCapabilityInfo ApprovalCap() => Capability("kitx.file.write", 1, approval: "required",
        summary: "Write a file", providerId: "kitx.files", providerVersion: "0.5", digest: "sha256:write");

    public static NodeCapabilityInfo UnavailableCap() => Capability("kitx.legacy", 1, available: false,
        summary: "Legacy provider", providerId: "kitx.legacy", providerVersion: "0.1", digest: "sha256:legacy",
        unavailableReason: "no_registered_provider");

    public static NodeCapabilitiesResult Caps(params NodeCapabilityInfo[] capabilities) =>
        new("0.1.0-test", "1.0.0-test", "node-test", capabilities);

    public static NodeGrantsResult NoGrants() => new(Array.Empty<NodeGrant>(), 0, 0);

    public static NodeDeviceSummary Device(string nodeId, string displayName = "", long nameRevision = 0,
        long preferenceRevision = 0, int renameConflictCount = 0) =>
        new(nodeId, displayName, nameRevision, preferenceRevision, renameConflictCount);

    public static NodeDevicesListResult DevicesResult(params NodeDeviceSummary[] devices) =>
        new(true, "account_replica", new NodeAccountScope("issuer.test", "acct-1"), "node-self", 12, devices, null);

    public static DashboardDevicesSnapshot DevicesAvailable(params NodeDeviceSummary[] devices) =>
        DashboardDevicesSnapshot.FromResult(DevicesResult(devices));

    public static DashboardDevicesSnapshot DevicesEmpty() => DevicesAvailable();

    public static NodeDevicesListResult DevicesUnavailableResult(string reason = "account_state_not_configured") =>
        new(false, "account_replica", null, null, null, Array.Empty<NodeDeviceSummary>(), reason);

    public static DashboardDevicesSnapshot DevicesUnavailable(string reason = "account_state_not_configured") =>
        DashboardDevicesSnapshot.FromResult(DevicesUnavailableResult(reason));

    public static DashboardDevicesSnapshot DevicesError(string code = "protocol.error", string message = "devices.list failed") =>
        DashboardDevicesSnapshot.FromError(code, message);

    public static NodeInvocationsListResult Invocations(params NodeInvocationSummary[] items) =>
        new(true, "memory", "1h", 100, items, items.Length, 50, 0, false);

    public static NodeInvocationSummary Invocation(string capability, string status, string? errorCode = null,
        long startedAtUnixMs = 1_700_000_000_000, int major = 1) =>
        new("inv-summary", "req", capability, major, status, "tr", null, startedAtUnixMs, null, false, null, errorCode);

    public static NodeAuditListResult Audit(int total = 0) =>
        new(Array.Empty<NodeAuditRecord>(), total, 50, 0, false, true);

    public static NodeInvokeResult SuccessInvoke(bool withBinding = true)
    {
        var output = JsonDocument.Parse("{\"ok\":true}").RootElement.Clone();
        var binding = withBinding ? JsonDocument.Parse("{\"adapter\":\"test\"}").RootElement.Clone() : (JsonElement?)null;
        return new NodeInvokeResult("console-test", "inv-ok", "succeeded", output, null, binding, "tr-2", false, null);
    }

    public static NodeInvokeResult FailedInvoke(string code = "permission.denied")
    {
        var error = code == "permission.denied"
            ? new NodeError("permission.denied", "permission", false, "no grant matches capability kitx.system.info@1", null)
            : new NodeError(code, "test", false, "synthetic failure", null);
        return new NodeInvokeResult("console-test", "inv-failed", "failed", null, error, null, "tr-1", false, null);
    }
}
