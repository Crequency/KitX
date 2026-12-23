using System.Text.Json;
using System.Threading.Tasks;
using KitX.Dashboard.Node;
using Xunit;

namespace KitX.Dashboard.Test.Xunit;

/// <summary>
/// M0 desktop &lt;-&gt; Node boundary: the placeholder must fail loudly (never fake a
/// greeting), and the experimental greet request must use the agreed input shape.
/// These are pure unit tests; no Node process or Avalonia app is started.
/// </summary>
public class NodeClientBoundaryTests
{
    [Fact]
    public async Task Stub_Connect_Reports_Transport_Not_Implemented()
    {
        var client = new UnavailableNodeClient();

        Assert.Equal(NodeConnectionState.Disconnected, client.State);

        var ex = await Assert.ThrowsAsync<NodeTransportException>(() => client.ConnectAsync());

        Assert.Equal(NodeErrorCodes.TransportNotImplemented, ex.ErrorCode);
    }

    [Fact]
    public async Task Stub_Invoke_Reports_Transport_Not_Implemented()
    {
        var client = new UnavailableNodeClient();
        var request = NodeInvocationRequest.ForGreet("Ada");

        var ex = await Assert.ThrowsAsync<NodeTransportException>(() => client.InvokeAsync(request));

        Assert.Equal(NodeErrorCodes.TransportNotImplemented, ex.ErrorCode);
    }

    [Fact]
    public void Greet_Request_Uses_Experimental_Contract()
    {
        var request = NodeInvocationRequest.ForGreet("Ada");

        Assert.Equal("kitx.example.greet@1", request.Capability);
        Assert.Equal(JsonValueKind.Object, request.Input.ValueKind);
        Assert.Equal("Ada", request.Input.GetProperty("name").GetString());
    }

    [Fact]
    public void Contract_Error_Codes_Match_M0_Runtime_Receipt()
    {
        Assert.Equal("invalid_argument", NodeErrorCodes.InvalidArgument);
        Assert.Equal("capability_unavailable", NodeErrorCodes.CapabilityUnavailable);
        Assert.Equal("version_not_supported", NodeErrorCodes.VersionNotSupported);
        Assert.Equal("execution_failed", NodeErrorCodes.ExecutionFailed);
        Assert.Equal("cancelled", NodeErrorCodes.Cancelled);
        Assert.Equal("timed_out", NodeErrorCodes.TimedOut);
        Assert.Equal("internal", NodeErrorCodes.Internal);
        Assert.Equal("protocol_error", NodeErrorCodes.ProtocolError);
        Assert.Equal("node_not_ready", NodeErrorCodes.NodeNotReady);
        Assert.Equal("node.unreachable", NodeErrorCodes.Unreachable);
    }

    [Fact]
    public async Task Stub_Cancel_Reports_Transport_Not_Implemented()
    {
        var client = new UnavailableNodeClient();

        var ex = await Assert.ThrowsAsync<NodeTransportException>(() => client.CancelAsync("desk-1"));

        Assert.Equal(NodeErrorCodes.TransportNotImplemented, ex.ErrorCode);
    }

    [Fact]
    public void Greet_Request_Can_Carry_Explicit_RequestId_For_Cancel()
    {
        var request = NodeInvocationRequest.ForGreet("Ada", "desk-7");

        Assert.Equal("desk-7", request.RequestId);
        Assert.Equal("kitx.example.greet@1", request.Capability);
    }
}
