using System.Buffers;
using System.Net;
using System.Net.Sockets;
using System.Net.WebSockets;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Threading.Channels;
using KitX.ToolKit.Contract.View;
using Serilog;

namespace KitX.ToolKit.View.Server;

/// <summary>
/// A WebSocket listener that turns each connection into one <see cref="IViewChannel"/> and pumps
/// frames between them.
/// </summary>
/// <remarks>
/// <para><b>One connection, one channel.</b> The channel owns a session, an attachment and an event
/// subscription into the <c>DataStore</c>. Sharing one between two sockets would deliver one client's
/// deltas to the other and make the second client's <c>connect</c> silently move the first one's
/// ToolKit — that is why <c>AddKitXToolKit</c> registers <see cref="Func{TResult}"/> rather than the
/// channel itself (<c>ServiceCollectionExtensions.cs</c> line 144ff), and this class is the consumer
/// that registration was waiting for: a channel is created at open and disposed at close.</para>
///
/// <para><b>It knows nothing about ToolKits.</b> This type may reference only
/// <c>KitX.ToolKit.Contract</c>; a transport that could name <c>DataStore</c> or the instance manager
/// would be able to answer a question the protocol never asked. The assertion is in
/// <c>ViewServerBoundaryTests</c>, reading the compiled metadata rather than this paragraph.</para>
///
/// <para><b>Why there is no WebSocket library here.</b> Fleck 1.2.0 was the previous tenant, and it
/// stopped receiving releases years ago. What a one-way, text-only, loopback protocol actually needs
/// from RFC 6455 is a handshake and a frame codec, both of which the BCL now carries
/// (<see cref="WebSocket.CreateFromStream"/> since .NET 7) — so the listener is a
/// <see cref="TcpListener"/>, the upgrade is a few headers, and the dependency is gone. It also
/// removes the reason <c>HttpListener</c> was rejected: no URL ACL, no elevation, and binding a
/// port outside the reserved range works for an ordinary user.</para>
///
/// <para><b>The handshake is where a browser can be refused.</b> A page on any origin can open a
/// WebSocket to <c>ws://127.0.0.1:port</c> and, because the browser attaches the page's cookies and
/// the protocol carries no preflight, read whatever the server pushes back. That is cross-site
/// WebSocket hijacking, and the only defence a WS server has is the <c>Origin</c> header: a native
/// client (this repository's own <see cref="SocketChannel"/>) sends none, so "reject every request
/// that carries an Origin" costs nothing legitimate and closes the browser path. A host that really
/// does want a browser supplies <c>allowedOrigins</c>.</para>
///
/// <para><b>Bounded, because a listener is reachable by anything on the loopback.</b> Connections
/// are capped, a single message is capped, binary frames are refused, and each connection's work
/// queue is bounded: reading is paused while the channel is still answering. Without the last one a
/// client that sends a thousand <c>connect</c> frames gets a thousand channels' worth of concurrent
/// work, and without the first two it gets a thousand sockets.</para>
///
/// <para><b>Failures are frames.</b> A refusal from the channel already arrives as
/// <see cref="ChannelReply.Rejected"/>, so it becomes a <c>rejected</c> message with the same id.
/// A frame that cannot even be parsed cannot be answered with its own id — it has none we can
/// trust — so it is answered with a null id and the connection stays open: a client that sent
/// garbage once may send something valid next, and dropping the socket turns a typo into a
/// reconnect.</para>
/// </remarks>
public sealed class ViewServer : IDisposable
{
    /// <summary>How many sockets may be open at once by default.</summary>
    /// <remarks>
    /// A View client is one person's window. Sixty-four is far past that and still small enough that
    /// a runaway loop on the loopback cannot take the process's memory with it.
    /// </remarks>
    public const int DefaultMaxConnections = 64;

    /// <summary>How large one message may be, in bytes, by default.</summary>
    /// <remarks>
    /// Four megabytes is roughly a thousand times the largest frame this protocol produces today
    /// (a whole <c>surface</c> document). The limit exists to stop a peer asking for unbounded
    /// memory, not to constrain the protocol — a message that reaches it is a bug on the sending
    /// side or an attack, and either way the connection is closed rather than grown.
    /// </remarks>
    public const int DefaultMaxMessageBytes = 4 * 1024 * 1024;

    /// <summary>How long a client has to finish its HTTP upgrade before the socket is dropped.</summary>
    private static readonly TimeSpan HandshakePatience = TimeSpan.FromSeconds(10);

    /// <summary>How long a refusal close frame may take to reach a peer before it is abandoned.</summary>
    /// <remarks>
    /// One second, not the handshake's ten: a peer that is being disconnected for sending a binary
    /// frame or an oversized message has already shown it is not co-operating, and the point of the
    /// close is to tell it why rather than to negotiate.
    /// </remarks>
    private static readonly TimeSpan RefusePatience = TimeSpan.FromSeconds(1);

    /// <summary>How many bytes of request headers are read before the request is refused.</summary>
    private const int MaxHeaderBytes = 16 * 1024;

    /// <summary>The RFC 6455 GUID, which is what makes the accept key a proof rather than a token.</summary>
    private const string WebSocketGuid = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

    /// <summary>How many received frames may wait for the channel before reading pauses.</summary>
    private const int InboundQueueDepth = 8;

    /// <summary>How many outgoing frames may wait for the socket before the client is dropped.</summary>
    private const int OutboundQueueDepth = 256;

    private readonly Func<IViewChannel> _newChannel;
    private readonly string _address;
    private readonly int _requestedPort;
    private readonly int _maxConnections;
    private readonly int _maxMessageBytes;
    private readonly HashSet<string>? _allowedOrigins;
    private readonly string[] _subProtocols;

    private readonly List<Connection> _connections = [];
    private readonly Lock _gate = new();

    private TcpListener? _listener;
    private CancellationTokenSource? _stopping;
    private Task? _accepting;
    private int _port;
    private bool _disposed;

    /// <summary>Starts listening.</summary>
    /// <param name="newChannel">
    /// Creates the channel for one connection. Called once per accepted socket, and the result is
    /// disposed when that socket closes.
    /// </param>
    /// <param name="port">
    /// The port to listen on, or 0 to let the operating system choose. When 0 is passed,
    /// <see cref="Port"/> carries the port that was actually bound — which is the only way a test
    /// can connect without reserving a number and racing for it.
    /// </param>
    /// <param name="address">The interface to bind. Loopback by default.</param>
    /// <param name="maxConnections">How many sockets may be open at once.</param>
    /// <param name="maxMessageBytes">How large one message may be before the connection is closed.</param>
    /// <param name="allowedOrigins">
    /// Browser origins allowed to connect, or <see langword="null"/>/empty to refuse every request
    /// that carries an <c>Origin</c> header. A native client sends none and is unaffected either way.
    /// </param>
    public ViewServer(
        Func<IViewChannel> newChannel,
        int port = 0,
        string address = "127.0.0.1",
        int maxConnections = DefaultMaxConnections,
        int maxMessageBytes = DefaultMaxMessageBytes,
        IReadOnlyCollection<string>? allowedOrigins = null)
    {
        ArgumentNullException.ThrowIfNull(newChannel);
        ArgumentException.ThrowIfNullOrWhiteSpace(address);
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(maxConnections);
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(maxMessageBytes);

        if (!IPAddress.TryParse(address, out _) && !string.Equals(address, "localhost", StringComparison.OrdinalIgnoreCase))
        {
            // Binding by name is a DNS question, and answering it here would make the listener's
            // failure a lookup failure nobody can act on. An IP literal (or "localhost") is what a
            // caller can actually mean, and anything else is a typo worth hearing about at
            // construction rather than at Start.
            throw new ArgumentException(
                $"'{address}' is not an IP address; the View transport binds an address, not a host name",
                nameof(address));
        }

        _newChannel = newChannel;
        _address = string.Equals(address, "localhost", StringComparison.OrdinalIgnoreCase) ? "127.0.0.1" : address;
        _requestedPort = port;
        _maxConnections = maxConnections;
        _maxMessageBytes = maxMessageBytes;
        _allowedOrigins = allowedOrigins is { Count: > 0 }
            ? new HashSet<string>(allowedOrigins, StringComparer.OrdinalIgnoreCase)
            : null;
        _subProtocols = [];
    }

    /// <summary>The port actually bound. Meaningful after <see cref="Start"/>.</summary>
    public int Port
    {
        get
        {
            if (_listener is not null)
                return _port;

            return _requestedPort;
        }
    }

    /// <summary>How many connections are open right now.</summary>
    public int ConnectionCount
    {
        get
        {
            lock (_gate)
                return _connections.Count;
        }
    }

    /// <summary>Begins accepting connections.</summary>
    public void Start()
    {
        ObjectDisposedException.ThrowIf(_disposed, this);

        if (_listener is not null)
            throw new InvalidOperationException("this server is already listening; call Stop first");

        var address = IPAddress.Parse(_address);
        var listener = new TcpListener(address, _requestedPort);

        listener.Start();

        _listener = listener;
        _port = ((IPEndPoint)listener.LocalEndpoint).Port;
        _stopping = new CancellationTokenSource();
        _accepting = Task.Run(() => AcceptAsync(listener, _stopping.Token));

        // The address and port that were actually bound, not the ones that were asked for: the whole
        // point of port 0 is that the answer differs from the request.
        Log.Information("[ViewServer] Listening on ws://{Address}:{Port}/", _address, _port);
    }

    private async Task AcceptAsync(TcpListener listener, CancellationToken stopping)
    {
        while (!stopping.IsCancellationRequested)
        {
            TcpClient client;

            try
            {
                client = await listener.AcceptTcpClientAsync(stopping);
            }
            catch (OperationCanceledException)
            {
                return;
            }
            catch (Exception ex) when (ex is ObjectDisposedException or SocketException or InvalidOperationException)
            {
                // Stop() disposes the listener under this loop, which is the ordinary way it ends.
                if (!stopping.IsCancellationRequested)
                    Log.Warning(ex, "[ViewServer] The listener stopped accepting");

                return;
            }

            _ = HandleAsync(client, stopping);
        }
    }

    /// <summary>Runs the upgrade and then the two frame pumps for one socket.</summary>
    /// <remarks>
    /// Every failure past this point is a closed socket and a log line: a handshake that cannot be
    /// answered is a peer that is not a View client, and there is no id in an unreadable request to
    /// answer it under.
    /// </remarks>
    private async Task HandleAsync(TcpClient client, CancellationToken stopping)
    {
        Connection? connection = null;

        try
        {
            client.NoDelay = true;

            using var stream = client.GetStream();

            var request = await ReadRequestAsync(stream, stopping);

            if (request is null)
            {
                await RefuseAsync(stream, "400 Bad Request", "the request headers could not be read", stopping);
                return;
            }

            if (!IsUpgrade(request))
            {
                await RefuseAsync(stream, "400 Bad Request", "this endpoint speaks WebSocket only", stopping);
                return;
            }

            if (!IsOriginAllowed(request))
            {
                // Refused before the socket becomes a WebSocket, so the browser sees a plain 403 and
                // no data. Logged at warning because it is the shape of an attack, not a typo.
                Log.Warning(
                    "[ViewServer] Refused a browser connection from origin {Origin}",
                    request.Origin);

                await RefuseAsync(
                    stream,
                    "403 Forbidden",
                    "browser origins are not allowed; a native client sends no Origin header",
                    stopping);

                return;
            }

            if (!TryAccept(request, out var accept))
            {
                await RefuseAsync(stream, "400 Bad Request", "the handshake is missing a valid Sec-WebSocket-Key", stopping);
                return;
            }

            IViewChannel channel;

            lock (_gate)
            {
                // Inside the lock, not before it: a request that arrived while Stop was walking the
                // list would otherwise add itself to a list nobody looks at again, and leak a channel.
                if (_disposed || _connections.Count >= _maxConnections)
                {
                    channel = null!;
                }
                else
                {
                    channel = _newChannel();
                    connection = new Connection(channel, _maxMessageBytes, stopping);
                    _connections.Add(connection);
                }
            }

            if (connection is null)
            {
                Log.Warning(
                    "[ViewServer] Refused a connection: {Reason}",
                    _disposed ? "the server is stopping" : $"the limit of {_maxConnections} is reached");

                await RefuseAsync(stream, "503 Service Unavailable", "the connection limit is reached", stopping);

                return;
            }

            await WriteUpgradeAsync(stream, accept, stopping);

            var socket = WebSocket.CreateFromStream(stream, new WebSocketCreationOptions
            {
                IsServer = true,
                KeepAliveInterval = TimeSpan.FromSeconds(30),
                SubProtocol = _subProtocols.FirstOrDefault(),
            });

            connection.Attach(socket);

            Log.Debug("[ViewServer] Client connected from {Remote}", client.Client.RemoteEndPoint);

            await connection.RunAsync();
        }
        catch (Exception ex) when (ex is OperationCanceledException or IOException or SocketException or WebSocketException)
        {
            Log.Debug(ex, "[ViewServer] The connection ended");
        }
        catch (Exception ex)
        {
            Log.Warning(ex, "[ViewServer] The connection failed");
        }
        finally
        {
            if (connection is not null)
            {
                lock (_gate)
                    _connections.Remove(connection);

                connection.Dispose();
            }

            client.Dispose();
        }
    }

    /// <summary>Reads the HTTP request line and headers, or <see langword="null"/> when they do not arrive.</summary>
    private static async Task<UpgradeRequest?> ReadRequestAsync(NetworkStream stream, CancellationToken stopping)
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(stopping);
        timeout.CancelAfter(HandshakePatience);

        var buffer = new byte[1024];
        var accumulated = new MemoryStream();

        try
        {
            while (accumulated.Length < MaxHeaderBytes)
            {
                var read = await stream.ReadAsync(buffer, timeout.Token);

                if (read == 0)
                    return null;

                accumulated.Write(buffer, 0, read);

                var text = Encoding.ASCII.GetString(accumulated.GetBuffer(), 0, (int)accumulated.Length);

                if (text.Contains("\r\n\r\n", StringComparison.Ordinal))
                    return UpgradeRequest.Parse(text);
            }
        }
        catch (OperationCanceledException)
        {
            return null;
        }
        catch (IOException)
        {
            return null;
        }

        return null;
    }

    /// <summary>Whether this is the upgrade this listener is willing to perform.</summary>
    private static bool IsUpgrade(UpgradeRequest request) =>
        request.Method == "GET"
        && request.Headers.TryGetValue("Upgrade", out var upgrade)
        && upgrade.Contains("websocket", StringComparison.OrdinalIgnoreCase)
        && request.Headers.TryGetValue("Connection", out var connection)
        && connection.Contains("upgrade", StringComparison.OrdinalIgnoreCase)
        && request.Headers.TryGetValue("Sec-WebSocket-Version", out var version)
        && version.Trim() == "13";

    /// <summary>Whether the request may become a connection at all.</summary>
    /// <remarks>
    /// No <c>Origin</c> header, or an origin this server was explicitly told to allow. Everything
    /// else is a browser page the user did not open this server for.
    /// </remarks>
    private bool IsOriginAllowed(UpgradeRequest request)
    {
        if (!request.Headers.TryGetValue("Origin", out var origin) || string.IsNullOrWhiteSpace(origin))
            return true;

        return _allowedOrigins?.Contains(origin.Trim()) == true;
    }

    private static bool TryAccept(UpgradeRequest request, out string accept)
    {
        accept = string.Empty;

        if (!request.Headers.TryGetValue("Sec-WebSocket-Key", out var key) || string.IsNullOrWhiteSpace(key))
            return false;

        var hash = SHA1.HashData(Encoding.ASCII.GetBytes(key.Trim() + WebSocketGuid));

        accept = Convert.ToBase64String(hash);

        return true;
    }

    private static async Task WriteUpgradeAsync(NetworkStream stream, string accept, CancellationToken stopping)
    {
        var response = string.Concat(
            "HTTP/1.1 101 Switching Protocols\r\n",
            "Upgrade: websocket\r\n",
            "Connection: Upgrade\r\n",
            "Sec-WebSocket-Accept: ", accept, "\r\n\r\n");

        var bytes = Encoding.ASCII.GetBytes(response);

        await stream.WriteAsync(bytes, stopping);
        await stream.FlushAsync(stopping);
    }

    private static async Task RefuseAsync(
        NetworkStream stream, string status, string reason, CancellationToken stopping)
    {
        var body = Encoding.UTF8.GetBytes(reason + "\n");

        var head = Encoding.ASCII.GetBytes(string.Concat(
            "HTTP/1.1 ", status, "\r\n",
            "Connection: close\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "Content-Length: ", body.Length.ToString(System.Globalization.CultureInfo.InvariantCulture), "\r\n\r\n"));

        try
        {
            await stream.WriteAsync(head, stopping);
            await stream.WriteAsync(body, stopping);
            await stream.FlushAsync(stopping);
        }
        catch (Exception ex) when (ex is IOException or OperationCanceledException or ObjectDisposedException)
        {
            // The peer is gone already; the refusal was for a socket that closed itself.
        }
    }

    /// <summary>Stops listening and closes every open connection.</summary>
    /// <remarks>
    /// <para><b>It says so when it finishes.</b> Until this line existed, a stopped server and a
    /// server nobody ever stopped left the same log: the start line, then nothing. That is
    /// undecidable from a log file, and the two cases are exactly the ones a shutdown bug looks like
    /// — <c>ViewServerHost.Dispose</c> has its own line for the timeout case, so silence had come to
    /// mean "fine" without anything having said that.</para>
    ///
    /// <para><b>The facts, not the reassurance.</b> The port and the number of sockets closed are
    /// both observable from outside; "stopped cleanly" is not.</para>
    /// </remarks>
    public void Stop()
    {
        List<Connection> open;

        lock (_gate)
        {
            open = [.. _connections];
            _connections.Clear();
        }

        var port = Port;
        var stopping = _stopping;
        var listener = _listener;

        // Nulled before the stop below, so a second Stop() is a no-op rather than a second attempt on
        // a listener that is already closed. The local is what gets stopped: clearing the field first
        // and then calling `_listener?.Stop()` stopped nothing, and the port stayed bound — which is
        // how "stopping releases the port" came to fail with "address already in use" on rebind.
        _stopping = null;
        _listener = null;

        try
        {
            stopping?.Cancel();
        }
        catch (ObjectDisposedException)
        {
        }

        listener?.Stop();

        foreach (var connection in open)
        {
            // Both, in this order, on purpose. Dispose releases the channel and unhooks the event;
            // Close is what tells the peer and ends the frame pumps.
            connection.Dispose();
        }

        stopping?.Dispose();

        Log.Information(
            "[ViewServer] Stopped: port {Port} released, {Count} connection(s) closed", port, open.Count);
    }

    /// <inheritdoc/>
    public void Dispose()
    {
        lock (_gate)
        {
            if (_disposed)
                return;

            _disposed = true;
        }

        Stop();
    }

    /// <summary>One socket and the channel behind it.</summary>
    /// <remarks>
    /// <para><b>Reading is serialised through a bounded queue, not fired and forgotten.</b> The
    /// previous transport started <c>AnswerAsync</c> per frame, which meant two frames could be
    /// handled concurrently — and a <c>connect</c> overtaking the <c>command</c> that depends on it
    /// is exactly the bug that makes a card look empty while the server insists it answered. One
    /// reader, one worker, one order.</para>
    ///
    /// <para><b>Pushing is bounded too.</b> <see cref="Received"/> fires on whichever thread the
    /// store chose, so the queue is the only place a slow socket can be told "no". When it is full
    /// the connection is dropped: a client that cannot keep up with pushes is one that will keep
    /// falling further behind, and dropping it is a fact the next <c>connect</c> repairs.</para>
    /// </remarks>
    private sealed class Connection : IDisposable
    {
        private readonly IViewChannel _channel;
        private readonly int _maxMessageBytes;
        private readonly CancellationToken _stopping;

        private readonly Channel<string> _inbound = Channel.CreateBounded<string>(
            new BoundedChannelOptions(InboundQueueDepth)
            {
                FullMode = BoundedChannelFullMode.Wait,
                SingleReader = true,
            });

        private readonly Channel<string> _outbound = Channel.CreateBounded<string>(
            new BoundedChannelOptions(OutboundQueueDepth)
            {
                FullMode = BoundedChannelFullMode.Wait,
                SingleReader = true,
                SingleWriter = false,
            });

        private readonly CancellationTokenSource _closing = new();

        private WebSocket? _socket;
        private Task? _reading;
        private Task? _writing;
        private int _disposed;

        public Connection(IViewChannel channel, int maxMessageBytes, CancellationToken stopping)
        {
            _channel = channel;
            _maxMessageBytes = maxMessageBytes;
            _stopping = stopping;

            _channel.Received += OnChannelReceived;
        }

        /// <summary>Raised once the connection is over, for hosts that want to count them.</summary>
        public event EventHandler? Closed;

        public void Attach(WebSocket socket)
        {
            _socket = socket;

            _reading = Task.Run(() => ReadLoopAsync(socket));
            _writing = Task.Run(() => WriteLoopAsync(socket));
        }

        public async Task RunAsync()
        {
            var stopping = CancellationTokenSource.CreateLinkedTokenSource(_stopping, _closing.Token);

            try
            {
                await foreach (var text in _inbound.Reader.ReadAllAsync(stopping.Token))
                    await AnswerAsync(text, stopping.Token);
            }
            catch (OperationCanceledException)
            {
                // The socket ended. The loop below already knows.
            }
            finally
            {
                stopping.Dispose();
            }

            if (_reading is not null)
            {
                try
                {
                    await _reading;
                }
                catch (Exception ex)
                {
                    Log.Debug(ex, "[ViewServer] The reader ended with a fault");
                }
            }
        }

        /// <summary>Reads whole messages until the socket ends, and enqueues the ones that parse.</summary>
        private async Task ReadLoopAsync(WebSocket socket)
        {
            var buffer = ArrayPool<byte>.Shared.Rent(16 * 1024);

            try
            {
                while (!_closing.IsCancellationRequested)
                {
                    using var message = new MemoryStream();
                    WebSocketReceiveResult result;

                    do
                    {
                        result = await socket.ReceiveAsync(buffer, _closing.Token);

                        if (result.MessageType == WebSocketMessageType.Close)
                        {
                            await CloseHandshakeAsync(socket);
                            return;
                        }

                        if (result.MessageType == WebSocketMessageType.Binary)
                        {
                            // This protocol is text. A binary frame is a peer that is not speaking it,
                            // and accepting one would mean guessing an encoding.
                            Log.Warning("[ViewServer] Closing a connection that sent a binary frame");
                            await RefuseAndCloseAsync(
                                socket, WebSocketCloseStatus.InvalidMessageType, "text frames only");

                            return;
                        }

                        if (message.Length + result.Count > _maxMessageBytes)
                        {
                            Log.Warning(
                                "[ViewServer] Closing a connection that sent more than {Limit} bytes in one message",
                                _maxMessageBytes);

                            await RefuseAndCloseAsync(
                                socket, WebSocketCloseStatus.MessageTooBig, "message too big");

                            return;
                        }

                        message.Write(buffer, 0, result.Count);
                    }
                    while (!result.EndOfMessage);

                    var text = Encoding.UTF8.GetString(message.GetBuffer(), 0, (int)message.Length);

                    // Waiting, not dropping: the queue is what pauses the socket while the channel is
                    // still busy, which is the backpressure. The wait ends when the connection does.
                    await _inbound.Writer.WriteAsync(text, _closing.Token);
                }
            }
            catch (OperationCanceledException)
            {
                // Our own Dispose.
            }
            catch (Exception ex) when (ex is WebSocketException or IOException or ObjectDisposedException)
            {
                Log.Debug(ex, "[ViewServer] The socket failed while reading");
            }
            catch (Exception ex)
            {
                Log.Warning(ex, "[ViewServer] The reader failed");
            }
            finally
            {
                ArrayPool<byte>.Shared.Return(buffer);
                _inbound.Writer.TryComplete();
                _outbound.Writer.TryComplete();
            }
        }

        /// <summary>Drains outgoing frames onto the socket, one at a time.</summary>
        private async Task WriteLoopAsync(WebSocket socket)
        {
            try
            {
                await foreach (var text in _outbound.Reader.ReadAllAsync(_closing.Token))
                {
                    if (socket.State != WebSocketState.Open)
                        return;

                    var bytes = Encoding.UTF8.GetBytes(text);

                    await socket.SendAsync(bytes, WebSocketMessageType.Text, endOfMessage: true, _closing.Token);
                }
            }
            catch (OperationCanceledException)
            {
            }
            catch (Exception ex) when (ex is WebSocketException or IOException or ObjectDisposedException)
            {
                Log.Debug(ex, "[ViewServer] The socket failed while writing");
            }
            finally
            {
                _outbound.Writer.TryComplete();
            }
        }

        /// <summary>Answers one frame, in the order it was received.</summary>
        private async Task AnswerAsync(string text, CancellationToken cancellationToken)
        {
            ViewFrame? frame;

            try
            {
                frame = JsonSerializer.Deserialize<ViewFrame>(text, ViewWire.Options);
            }
            catch (JsonException ex)
            {
                // No id: a frame we cannot parse is a frame whose id we cannot trust. Answering
                // with a null id still tells the client something happened, which is more than
                // silence does.
                Log.Information("[ViewServer] Unreadable frame: {Reason}", ex.Message);
                Send(null, new RejectedReply { Code = ViewErrorCodes.Malformed, Message = ex.Message });

                return;
            }

            if (frame is null || frame.Message is null)
            {
                // `{"id":"1"}` parses to a frame with no message, and the old code then dereferenced
                // it inside a catch block — turning a malformed request into an unhandled exception
                // on a background thread.
                Send(frame?.Id, new RejectedReply
                {
                    Code = ViewErrorCodes.Malformed,
                    Message = frame is null ? "The frame was empty." : "The frame carried no message.",
                });

                return;
            }

            ChannelReply reply;

            try
            {
                reply = await _channel.SendAsync(frame.Message, cancellationToken);
            }
            catch (OperationCanceledException)
            {
                // Documented as the one thing that escapes the channel, and it means the caller
                // changed its mind — there is nothing to report back to a caller that is gone.
                return;
            }
            catch (Exception ex)
            {
                // The channel is supposed to turn every refusal into a reply; anything that
                // escapes here is a server fault. It still has an id, so the client can tell its
                // own request failed rather than guessing.
                Log.Error(ex, "[ViewServer] The channel threw while handling {Type}", frame.Message.GetType().Name);

                Send(frame.Id, new RejectedReply { Code = ViewErrorCodes.Failed, Message = ex.Message });

                return;
            }

            if (!reply.Succeeded)
            {
                Send(frame.Id, new RejectedReply
                {
                    Code = reply.ErrorCode!,
                    Message = reply.ErrorMessage ?? reply.ErrorCode!,
                });

                return;
            }

            Send(frame.Id, reply.Answer ?? new AckedReply());
        }

        private void OnChannelReceived(object? sender, ViewMessage message) => Send(null, message);

        private void Send(string? id, ViewMessage message)
        {
            if (Volatile.Read(ref _disposed) != 0)
                return;

            var text = JsonSerializer.Serialize(new ViewFrame(id, message), ViewWire.Options);

            if (!_outbound.Writer.TryWrite(text))
            {
                // The writer is either gone or too far behind to catch up. Dropping the message
                // silently would leave a card that stops updating with no reason given, so the
                // connection ends and the next `welcome` rebuilds it.
                Log.Warning("[ViewServer] Closing a connection whose outgoing queue is full");

                Abort();
            }
        }

        /// <summary>Completes the closing handshake the peer started.</summary>
        private static async Task CloseHandshakeAsync(WebSocket socket)
        {
            try
            {
                if (socket.State == WebSocketState.CloseReceived)
                {
                    await socket.CloseOutputAsync(
                        WebSocketCloseStatus.NormalClosure, "closing", CancellationToken.None);
                }
            }
            catch (Exception ex) when (ex is WebSocketException or IOException or ObjectDisposedException)
            {
                Log.Debug(ex, "[ViewServer] The close handshake failed");
            }
        }

        /// <summary>Tells a peer why it is being disconnected, without waiting for it to agree.</summary>
        /// <remarks>
        /// <para><b>CloseOutputAsync, not CloseAsync.</b> This runs on the connection's only reader.
        /// <c>CloseAsync</c> sends the close frame <em>and then waits in ReceiveAsync</em> for the
        /// peer's own, which is exactly what a peer being thrown out for misbehaving is least likely
        /// to send — so the reader would sit on a socket it has already decided to abandon, and the
        /// channel behind the connection would not be released until the operating system gave up.</para>
        ///
        /// <para><b>Even the send gets a deadline.</b> A full send buffer blocks, and "the client is
        /// not reading" is the same client that just overflowed the message limit.</para>
        /// </remarks>
        private static async Task RefuseAndCloseAsync(WebSocket socket, WebSocketCloseStatus status, string reason)
        {
            try
            {
                using var timeout = new CancellationTokenSource(RefusePatience);

                await socket.CloseOutputAsync(status, reason, timeout.Token);
            }
            catch (Exception ex) when (
                ex is WebSocketException or IOException or OperationCanceledException or ObjectDisposedException)
            {
                // The peer is gone or not listening; either way this connection is finished, and the
                // caller returns to its finally block from here.
                Log.Debug(ex, "[ViewServer] The refusal close did not complete");
            }
        }

        /// <summary>Ends the connection now, without waiting for a handshake.</summary>
        private void Abort()
        {
            if (Interlocked.Exchange(ref _disposed, 1) != 0)
                return;

            _inbound.Writer.TryComplete();
            _outbound.Writer.TryComplete();

            try
            {
                _closing.Cancel();
            }
            catch (ObjectDisposedException)
            {
            }

            try
            {
                _socket?.Abort();
            }
            catch (ObjectDisposedException)
            {
            }

            Closed?.Invoke(this, EventArgs.Empty);
        }

        public void Dispose()
        {
            _channel.Received -= OnChannelReceived;

            Abort();

            if (_channel is IDisposable disposable)
            {
                // IViewChannel carries no Dispose, so this is a cast rather than a call. That is worth
                // stating instead of hiding: the contract describes a channel as a pair of members
                // and deliberately says nothing about lifetime, because a channel that could only be
                // used once would make the "one per connection" rule a matter of discipline rather
                // than of the type.
                disposable.Dispose();
            }

            _socket?.Dispose();
            _closing.Dispose();
        }
    }

    /// <summary>The HTTP request that asks for an upgrade, read from the socket by hand.</summary>
    private sealed record UpgradeRequest(string Method, Dictionary<string, string> Headers)
    {
        public static UpgradeRequest? Parse(string text)
        {
            var lines = text.Split("\r\n", StringSplitOptions.None);

            if (lines.Length == 0 || string.IsNullOrWhiteSpace(lines[0]))
                return null;

            var requestLine = lines[0].Split(' ', StringSplitOptions.RemoveEmptyEntries);

            if (requestLine.Length < 3)
                return null;

            var headers = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);

            foreach (var line in lines.Skip(1))
            {
                if (string.IsNullOrWhiteSpace(line))
                    break;

                var colon = line.IndexOf(':');

                if (colon <= 0)
                    continue;

                // Repeated headers (a proxy may send two `Connection` values as separate lines) are
                // joined rather than overwritten, because "upgrade" may be in either.
                var name = line[..colon].Trim();
                var value = line[(colon + 1)..].Trim();

                headers[name] = headers.TryGetValue(name, out var existing) ? $"{existing},{value}" : value;
            }

            return new UpgradeRequest(requestLine[0], headers);
        }

        public string? Origin => Headers.TryGetValue("Origin", out var origin) ? origin : null;
    }
}
