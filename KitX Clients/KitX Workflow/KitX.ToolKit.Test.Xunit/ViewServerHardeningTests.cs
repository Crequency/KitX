using System.Diagnostics;
using System.Net;
using System.Net.Sockets;
using System.Net.WebSockets;
using System.Text;
using System.Text.Json;
using KitX.ToolKit.Contract.View;
using KitX.ToolKit.View.Server;
using Xunit;

namespace KitX.ToolKit.Test.Xunit;

/// <summary>
/// What the transport refuses, and what it must never do while refusing it.
/// </summary>
/// <remarks>
/// <para><b>These are the four ways a loopback listener is attacked or broken.</b> A browser page can
/// open a socket to it (<c>Origin</c>), a peer can ask for unbounded memory (one huge message), a
/// peer can send well-formed JSON that carries nothing (<c>{"id":"1"}</c>), and a caller can dispose
/// a channel while a request is still in flight (the UI thread on window close). Each has a test
/// that fails on the behaviour it names rather than on an exception type.</para>
///
/// <para><b>Why a raw <see cref="TcpClient"/> for the origin test.</b> <see cref="ClientWebSocket"/>
/// will not let a client set <c>Origin</c>, and the claim is about what a <em>browser</em> sends. A
/// hand-written handshake is the only way to be the thing the defence is for.</para>
/// </remarks>
[Trait("Category", "Integration")]
public sealed class ViewServerHardeningTests
{
    [Fact]
    public async Task A_connection_that_sends_an_origin_is_refused_with_403()
    {
        using var server = new ViewServer(() => new SilentChannel(), port: 0);

        server.Start();

        using var client = new TcpClient();

        await client.ConnectAsync(IPAddress.Loopback, server.Port);

        var request = string.Concat(
            "GET / HTTP/1.1\r\n",
            "Host: 127.0.0.1:", server.Port.ToString(), "\r\n",
            "Upgrade: websocket\r\n",
            "Connection: Upgrade\r\n",
            "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
            "Sec-WebSocket-Version: 13\r\n",
            "Origin: http://an-opened-tab.example\r\n\r\n");

        await client.GetStream().WriteAsync(Encoding.ASCII.GetBytes(request));

        var statusLine = await ReadStatusLineAsync(client.GetStream());

        // Refused before the socket becomes a WebSocket: a browser that cannot read the response
        // still learns nothing, and the listener never hands it a channel.
        Assert.StartsWith("HTTP/1.1 403", statusLine, StringComparison.Ordinal);
        Assert.Equal(0, server.ConnectionCount);
    }

    [Fact]
    public async Task A_handshake_without_an_origin_is_accepted()
    {
        // The positive half of the same rule: the defence must not be "refuse everything", or the
        // native client this repository ships would stop connecting and the test above would pass
        // for the wrong reason.
        using var server = new ViewServer(() => new SilentChannel(), port: 0);

        server.Start();

        using var socket = new ClientWebSocket();

        await socket.ConnectAsync(new Uri($"ws://127.0.0.1:{server.Port}/"), CancellationToken.None);

        Assert.Equal(WebSocketState.Open, socket.State);
        Assert.Equal(1, server.ConnectionCount);
    }

    [Fact]
    public async Task A_message_larger_than_the_limit_closes_the_connection_instead_of_growing_memory()
    {
        // A 1 KB limit rather than the 4 MB default: the assertion is about the policy, and a test
        // that allocates four megabytes to prove a bound exists spends the memory it is testing for.
        using var server = new ViewServer(() => new SilentChannel(), port: 0, maxMessageBytes: 1024);

        server.Start();

        using var socket = new ClientWebSocket();

        await socket.ConnectAsync(new Uri($"ws://127.0.0.1:{server.Port}/"), CancellationToken.None);

        var oversized = Encoding.UTF8.GetBytes(new string('x', 4096));

        await socket.SendAsync(oversized, WebSocketMessageType.Text, endOfMessage: true, CancellationToken.None);

        var closed = await WaitForClosureAsync(socket, TimeSpan.FromSeconds(10));

        Assert.True(closed, "the server should have closed a connection that sent a message larger than the limit");
    }

    [Fact]
    public async Task A_frame_with_no_message_is_refused_under_its_own_id_rather_than_crashing_the_connection()
    {
        using var server = new ViewServer(() => new SilentChannel(), port: 0);

        server.Start();

        using var socket = new ClientWebSocket();

        await socket.ConnectAsync(new Uri($"ws://127.0.0.1:{server.Port}/"), CancellationToken.None);

        // `{"id":"1"}` deserialises to a frame whose Message is null. The old dispatch path called
        // `frame.Message.GetType()` on it from inside a catch block, so a request nobody could
        // answer became an unhandled exception on a background thread.
        var bytes = Encoding.UTF8.GetBytes("""{"id":"1"}""");

        await socket.SendAsync(bytes, WebSocketMessageType.Text, endOfMessage: true, CancellationToken.None);

        var reply = await ReceiveAsync(socket, TimeSpan.FromSeconds(10));

        Assert.Contains("\"id\":\"1\"", reply, StringComparison.Ordinal);
        Assert.Contains(ViewErrorCodes.Malformed, reply, StringComparison.Ordinal);

        // And the connection is still usable: a typo is not a reason to make someone reconnect.
        await socket.SendAsync(
            Encoding.UTF8.GetBytes("""{"id":"2","message":{"type":"list"}}"""),
            WebSocketMessageType.Text,
            endOfMessage: true,
            CancellationToken.None);

        var answer = await ReceiveAsync(socket, TimeSpan.FromSeconds(10));

        Assert.Contains("\"id\":\"2\"", answer, StringComparison.Ordinal);
    }

    [Fact]
    public async Task Disposing_a_channel_with_a_request_in_flight_returns_instead_of_waiting_for_the_peer()
    {
        // The server never answers, which is the case the old Dispose handled by completing the close
        // handshake on the caller's thread with no deadline. On a window's UI thread that is a window
        // that will not close until the operating system gives up on the socket.
        using var server = new ViewServer(() => new HangingChannel(), port: 0);

        server.Start();

        var socket = new ClientWebSocket();

        await socket.ConnectAsync(new Uri($"ws://127.0.0.1:{server.Port}/"), CancellationToken.None);

        var channel = new SocketChannel(socket, answerTimeout: TimeSpan.FromMinutes(1));

        var request = channel.SendAsync(new ListMessage()).AsTask();

        // Let the request reach the server so the close really does happen with work outstanding.
        await Task.Delay(100);

        var clock = Stopwatch.StartNew();

        channel.Dispose();

        clock.Stop();

        Assert.True(
            clock.Elapsed < TimeSpan.FromSeconds(5),
            $"Dispose took {clock.Elapsed.TotalSeconds:0.0}s; it must not wait for the peer");

        // The in-flight request is answered, not lost: the caller is waiting on it.
        var reply = await request.WaitAsync(TimeSpan.FromSeconds(5));

        Assert.False(reply.Succeeded);
        Assert.Equal(SocketChannel.DisconnectedCode, reply.ErrorCode);

        // And the channel refuses new work afterwards rather than throwing from somewhere deep.
        await Assert.ThrowsAsync<ObjectDisposedException>(
            async () => await channel.SendAsync(new ListMessage()));
    }

    [Fact]
    public async Task A_channel_raises_Closed_once_when_the_socket_ends()
    {
        using var server = new ViewServer(() => new SilentChannel(), port: 0);

        server.Start();

        var socket = new ClientWebSocket();

        await socket.ConnectAsync(new Uri($"ws://127.0.0.1:{server.Port}/"), CancellationToken.None);

        using var channel = new SocketChannel(socket);

        var closed = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);

        channel.Closed += (_, _) => closed.TrySetResult(true);

        // CloseOutputAsync, not CloseAsync. Once SocketChannel is constructed its read loop owns
        // ReceiveAsync — that single-reader contract is what makes correlation ids work — so a
        // CloseAsync here would be a second reader competing for the peer's close frame, and the
        // test would fail with "the remote party closed without completing the close handshake"
        // while measuring the test's own race rather than the channel's Closed event.
        await socket.CloseOutputAsync(WebSocketCloseStatus.NormalClosure, "done", CancellationToken.None);

        Assert.True(
            await Task.WhenAny(closed.Task, Task.Delay(TimeSpan.FromSeconds(10))) == closed.Task,
            "a window that shows 'connected' has to be told when it stops being true");
    }

    private static async Task<string> ReadStatusLineAsync(NetworkStream stream)
    {
        var buffer = new byte[512];
        var read = await stream.ReadAsync(buffer);

        return Encoding.ASCII.GetString(buffer, 0, read).Split("\r\n")[0];
    }

    private static async Task<string> ReceiveAsync(WebSocket socket, TimeSpan patience)
    {
        using var timeout = new CancellationTokenSource(patience);

        var buffer = new byte[8192];
        var accumulated = new MemoryStream();

        while (true)
        {
            var result = await socket.ReceiveAsync(buffer, timeout.Token);

            accumulated.Write(buffer, 0, result.Count);

            if (result.EndOfMessage)
                return Encoding.UTF8.GetString(accumulated.ToArray());
        }
    }

    private static async Task<bool> WaitForClosureAsync(WebSocket socket, TimeSpan patience)
    {
        using var timeout = new CancellationTokenSource(patience);

        var buffer = new byte[1024];

        try
        {
            var result = await socket.ReceiveAsync(buffer, timeout.Token);

            return result.MessageType == WebSocketMessageType.Close;
        }
        catch (Exception ex) when (ex is WebSocketException or OperationCanceledException)
        {
            // A socket that was aborted rather than closed politely is still closed, but the claim
            // this test makes is about a close frame; an abort is a failure of the assertion.
            return false;
        }
    }

    /// <summary>A channel that is never asked to do anything, and answers immediately.</summary>
    private sealed class SilentChannel : IViewChannel, IDisposable
    {
        public event EventHandler<ViewMessage>? Received
        {
            add { }
            remove { }
        }

        public ValueTask<ChannelReply> SendAsync(
            ViewMessage message, CancellationToken cancellationToken = default) =>
            ValueTask.FromResult(ChannelReply.Accepted(message));

        public void Dispose()
        {
        }
    }

    /// <summary>A channel that accepts requests and never answers them.</summary>
    private sealed class HangingChannel : IViewChannel, IDisposable
    {
        public event EventHandler<ViewMessage>? Received
        {
            add { }
            remove { }
        }

        public async ValueTask<ChannelReply> SendAsync(
            ViewMessage message, CancellationToken cancellationToken = default)
        {
            await Task.Delay(Timeout.InfiniteTimeSpan, cancellationToken);

            throw new InvalidOperationException("unreachable");
        }

        public void Dispose()
        {
        }
    }
}
