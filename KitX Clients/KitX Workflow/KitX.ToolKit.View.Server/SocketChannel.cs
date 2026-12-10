using System.Buffers;
using System.Collections.Concurrent;
using System.Net.WebSockets;
using System.Text;
using System.Text.Json;
using KitX.ToolKit.Contract.View;
using Serilog;

namespace KitX.ToolKit.View.Server;

/// <summary>
/// The client end of the same envelope <see cref="ViewServer"/> writes: one connected socket becomes
/// an <see cref="IViewChannel"/> by putting the correlation id in a frame instead of in the message.
/// </summary>
/// <remarks>
/// <para><b>Why it lives next to the server rather than next to the renderer.</b> The two are the two
/// ends of one format. A client that computed its own ids and parsed its own replies would be a
/// second implementation of the envelope, and the first thing that would drift is
/// <see cref="ViewWire.Options"/> — which is exactly the defect the seam test found on 2026-11-20.
/// Sharing a project makes the wire's shape impossible to declare twice.</para>
///
/// <para><b>The id is the transport's, not the contract's.</b> Nothing in
/// <see cref="IViewChannel"/> mentions one: the return value of <see cref="SendAsync"/> is the
/// correlation for a caller in the same process, and this class recreates that property across a
/// socket by keeping a table of pending requests.</para>
///
/// <para><b>Timeouts are replies, not exceptions.</b> The contract says business failure arrives as
/// <see cref="ChannelReply.Rejected"/> and only <see cref="OperationCanceledException"/> escapes.
/// A server that stops answering is a failure of this request, so it comes back as
/// <see cref="TimeoutCode"/>; a caller that cancels is a caller changing its mind, so that one does
/// escape.</para>
///
/// <para><b>Nothing here may block the thread that calls <see cref="Dispose"/>.</b> The renderer's
/// window closes on the UI thread, and the previous version completed the WebSocket close handshake
/// there with <c>GetAwaiter().GetResult()</c>; a peer that never answered it kept the window from
/// closing for as long as the socket's own timeout, which on a dead loopback connection is the
/// operating system's, not ours.</para>
///
/// <para><b>A message that is not an answer is not a push.</b> A frame with no id is a push and goes
/// to <see cref="Received"/>; a <c>rejected</c>/<c>acked</c> with no id is neither — it is a bug on
/// the far side — and forwarding it as a push makes the renderer answer a question it was never
/// asked (<c>SurfaceCard.Apply</c> throws <c>NotSupportedException</c> on it).</para>
/// </remarks>
public sealed class SocketChannel : IViewChannel, IDisposable
{
    /// <summary>
    /// The code a request gets back when no answer arrived in time.
    /// </summary>
    /// <remarks>
    /// <b>Local to this class on purpose.</b> <see cref="ViewErrorCodes"/> is a list of codes a
    /// <em>server</em> sends; a timeout is synthesised by the client and never appears on the wire.
    /// Putting it in the contract would claim the server can produce it and invite a server-side
    /// branch that can never run.
    /// </remarks>
    public const string TimeoutCode = "view.timeout";

    /// <summary>The code a request gets back when the connection ended before an answer arrived.</summary>
    public const string DisconnectedCode = "view.disconnected";

    /// <summary>How large one message from the server may be before the connection is abandoned.</summary>
    /// <remarks>
    /// Matches <see cref="ViewServer.DefaultMaxMessageBytes"/>: the two ends of one protocol should
    /// refuse the same things, or one of them will happily build a message the other drops.
    /// </remarks>
    public const int DefaultMaxMessageBytes = ViewServer.DefaultMaxMessageBytes;

    /// <summary>How long a request waits for its answer by default.</summary>
    private static readonly TimeSpan DefaultAnswerPatience = TimeSpan.FromSeconds(30);

    /// <summary>How long <see cref="Dispose"/> allows a polite close before aborting.</summary>
    private static readonly TimeSpan ClosePatience = TimeSpan.FromMilliseconds(500);

    private readonly TimeSpan _answerPatience;
    private readonly ClientWebSocket _socket;
    private readonly SemaphoreSlim _sendGate = new(1, 1);
    private readonly ConcurrentDictionary<string, TaskCompletionSource<ChannelReply>> _pending = new();
    private readonly int _maxMessageBytes;

    private readonly CancellationTokenSource _closing = new();
    private readonly Task _reading;

    private int _nextId;
    private int _disposed;

    /// <summary>Wraps a socket that is already connected.</summary>
    /// <param name="socket">A connected, open <see cref="ClientWebSocket"/>.</param>
    /// <param name="answerTimeout">
    /// How long to wait for an answer. Exposed for tests, because the alternative is a suite that
    /// spends thirty seconds proving that a timeout happens, and a slow test is one people stop
    /// running. Production passes nothing and gets <see cref="DefaultAnswerPatience"/>.
    /// </param>
    /// <param name="maxMessageBytes">How large one incoming message may be.</param>
    public SocketChannel(
        ClientWebSocket socket,
        TimeSpan? answerTimeout = null,
        int maxMessageBytes = DefaultMaxMessageBytes)
    {
        ArgumentNullException.ThrowIfNull(socket);
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(maxMessageBytes);

        _socket = socket;
        _answerPatience = answerTimeout ?? DefaultAnswerPatience;
        _maxMessageBytes = maxMessageBytes;

        // Started here rather than by a Start() method: a channel over an already-open socket has
        // nothing to wait for, and a caller that could forget to start it would get a channel that
        // accepts requests and never answers them.
        _reading = Task.Run(ReadLoopAsync);
    }

    /// <inheritdoc/>
    public event EventHandler<ViewMessage>? Received;

    /// <summary>Raised once when the connection is over, whether by timeout, close or disposal.</summary>
    /// <remarks>
    /// A window that shows "connected" has to be told when that stops being true, and until this
    /// existed the only evidence was the next request coming back as
    /// <see cref="DisconnectedCode"/> — which is a fact about a request, not about the connection.
    /// </remarks>
    public event EventHandler? Closed;

    /// <summary>Whether this channel has been disposed.</summary>
    public bool IsDisposed => Volatile.Read(ref _disposed) != 0;

    /// <inheritdoc/>
    public async ValueTask<ChannelReply> SendAsync(
        ViewMessage message,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(message);
        ObjectDisposedException.ThrowIf(IsDisposed, this);

        var id = Interlocked.Increment(ref _nextId).ToString(System.Globalization.CultureInfo.InvariantCulture);

        // RunContinuationsAsynchronously: the receive loop completes this source, and the
        // continuation it wakes is the caller's — running it on the reader's thread would stall the
        // reader for as long as the caller's continuation takes.
        var waiter = new TaskCompletionSource<ChannelReply>(TaskCreationOptions.RunContinuationsAsynchronously);

        if (!_pending.TryAdd(id, waiter))
            throw new InvalidOperationException($"the id '{id}' is already waiting; the counter wrapped");

        try
        {
            await SendFrameAsync(id, message, cancellationToken);
        }
        catch (Exception ex) when (ex is WebSocketException or ObjectDisposedException or InvalidOperationException)
        {
            _pending.TryRemove(id, out _);

            // A socket that is gone is the same answer as a socket that never replied: this request
            // did not succeed. Letting it escape would contradict the interface, which promises that
            // a failure to do the thing arrives as ChannelReply.Rejected and only cancellation
            // escapes — a caller with no catch block would see a crashed card instead of a message.
            return ChannelReply.Rejected(DisconnectedCode, FirstSentenceOf(ex.Message));
        }
        catch
        {
            _pending.TryRemove(id, out _);
            throw;
        }

        // WaitAsync, not WhenAny: a cancellation has to propagate as OperationCanceledException,
        // which is the one exception the interface documents as escaping.
        try
        {
            return await waiter.Task.WaitAsync(_answerPatience, cancellationToken);
        }
        catch (TimeoutException)
        {
            _pending.TryRemove(id, out _);

            // The answer may still arrive later; the receive loop will find no waiter and say so.
            return ChannelReply.Rejected(
                TimeoutCode,
                $"no answer to '{message.GetType().Name}' within {_answerPatience.TotalSeconds:0.###} seconds");
        }
        catch (OperationCanceledException)
        {
            _pending.TryRemove(id, out _);
            throw;
        }
    }

    private async Task SendFrameAsync(string id, ViewMessage message, CancellationToken cancellationToken)
    {
        // SerialiseToUtf8Bytes, not Serialize + Encoding.UTF8.GetBytes: the text form is built,
        // thrown away and rebuilt into the same array otherwise, once per frame.
        var bytes = JsonSerializer.SerializeToUtf8Bytes(new ViewFrame(id, message), ViewWire.Options);

        // One send at a time: ClientWebSocket rejects overlapping sends with InvalidOperationException,
        // and two controls raising at once is an ordinary thing for a card to do.
        await _sendGate.WaitAsync(cancellationToken);

        try
        {
            await _socket.SendAsync(bytes, WebSocketMessageType.Text, endOfMessage: true, cancellationToken);
        }
        finally
        {
            _sendGate.Release();
        }
    }

    private async Task ReadLoopAsync()
    {
        var buffer = ArrayPool<byte>.Shared.Rent(16 * 1024);

        try
        {
            while (!_closing.IsCancellationRequested)
            {
                // Rented and truncated per message rather than kept in a MemoryStream field: the
                // buffer used to grow to the largest frame ever seen and stay that size for the life
                // of the channel, so one 3 MB surface made every later connection pay for it.
                var message = ArrayPool<byte>.Shared.Rent(4096);

                try
                {
                    var length = 0;
                    WebSocketReceiveResult result;

                    do
                    {
                        result = await _socket.ReceiveAsync(buffer, _closing.Token);

                        if (result.MessageType == WebSocketMessageType.Close)
                        {
                            await CompleteCloseAsync();
                            return;
                        }

                        if (result.MessageType == WebSocketMessageType.Binary)
                        {
                            Log.Warning("[SocketChannel] The server sent a binary frame; closing");

                            await _socket.CloseOutputAsync(
                                WebSocketCloseStatus.InvalidMessageType, "text frames only", CancellationToken.None);

                            return;
                        }

                        if (length + result.Count > _maxMessageBytes)
                        {
                            Log.Warning(
                                "[SocketChannel] A message larger than {Limit} bytes arrived; closing",
                                _maxMessageBytes);

                            await _socket.CloseOutputAsync(
                                WebSocketCloseStatus.MessageTooBig, "message too big", CancellationToken.None);

                            return;
                        }

                        if (length + result.Count > message.Length)
                        {
                            var bigger = ArrayPool<byte>.Shared.Rent(Math.Min((length + result.Count) * 2, _maxMessageBytes));

                            Buffer.BlockCopy(message, 0, bigger, 0, length);
                            ArrayPool<byte>.Shared.Return(message);
                            message = bigger;
                        }

                        Buffer.BlockCopy(buffer, 0, message, length, result.Count);
                        length += result.Count;
                    }
                    while (!result.EndOfMessage);

                    var text = Encoding.UTF8.GetString(message, 0, length);

                    Accept(text);
                }
                finally
                {
                    ArrayPool<byte>.Shared.Return(message);
                }
            }
        }
        catch (OperationCanceledException)
        {
            // Our own Dispose, which is the normal way out.
        }
        catch (Exception ex) when (ex is WebSocketException or IOException or ObjectDisposedException)
        {
            Log.Warning(ex, "[SocketChannel] The connection failed while reading");
        }
        catch (Exception ex)
        {
            Log.Warning(ex, "[SocketChannel] The reader failed");
        }
        finally
        {
            ArrayPool<byte>.Shared.Return(buffer);

            FailEverythingWaiting(DisconnectedCode, "the connection ended before an answer arrived");

            // Once, from the one place that knows the connection is over, so a host hears about a
            // dropped socket as well as a deliberate close.
            Closed?.Invoke(this, EventArgs.Empty);
        }
    }

    private async Task CompleteCloseAsync()
    {
        try
        {
            if (_socket.State == WebSocketState.CloseReceived)
            {
                await _socket.CloseOutputAsync(
                    WebSocketCloseStatus.NormalClosure, "closing", CancellationToken.None);
            }
        }
        catch (Exception ex) when (ex is WebSocketException or IOException or ObjectDisposedException)
        {
            Log.Debug(ex, "[SocketChannel] The close handshake failed");
        }
    }

    private void Accept(string text)
    {
        ViewFrame? frame;

        try
        {
            frame = JsonSerializer.Deserialize<ViewFrame>(text, ViewWire.Options);
        }
        catch (JsonException ex)
        {
            // The server writes this shape; anything else is a peer we cannot talk to. Dropping the
            // frame keeps the connection alive, which is the same choice ViewServer makes in the
            // other direction.
            Log.Warning("[SocketChannel] Unreadable frame: {Reason}", ex.Message);

            return;
        }

        if (frame?.Message is null)
        {
            // `{"id":"1"}` deserialises to a frame with no message; the old code called
            // GetType() on it three lines later and threw where nothing was listening.
            Log.Warning("[SocketChannel] A frame carried no message");

            return;
        }

        if (frame.Id is null)
        {
            if (frame.Message is RejectedReply or AckedReply)
            {
                // An answer that names no request is a server-side bug. Forwarding it as a push
                // makes the renderer apply a reply it cannot answer for, and SurfaceCard.Apply
                // throws NotSupportedException on exactly this shape.
                Log.Warning(
                    "[SocketChannel] A {Type} arrived with no id, so it answers nothing and was dropped",
                    frame.Message.GetType().Name);

                return;
            }

            // A push answers nothing, so nothing is waiting for it.
            Received?.Invoke(this, frame.Message);

            return;
        }

        if (!_pending.TryRemove(frame.Id, out var waiter))
        {
            // A reply to something nobody asked for, or a reply that arrived after its timeout.
            // Dropping it is the honest response: there is no request it belongs to.
            Log.Warning(
                "[SocketChannel] An answer arrived for id {Id} with nobody waiting: {Type}",
                frame.Id, frame.Message.GetType().Name);

            return;
        }

        waiter.TrySetResult(ToReply(frame.Message));
    }

    /// <summary>Turns the server's answer frame back into what the interface returns.</summary>
    /// <remarks>
    /// <para><b><c>acked</c> is handed back as itself.</b> It used to become <c>Accepted(null)</c>,
    /// justified by "an acknowledgement carries nothing the request did not already imply" — which
    /// stopped being true when the five value-bearing commands arrived: <c>flowId</c>,
    /// <c>started</c> and <c>removed</c> are answers to questions the request could not answer for
    /// itself.</para>
    ///
    /// <para><b>How that survived a suite.</b> <c>ViewChannel</c> returns
    /// <c>Accepted(AckedReply)</c> in process, and the wire carried the same frame — only this line
    /// discarded it, on one side. The test named "the same kind of reply the in-process channel
    /// gives" used <c>list</c>, the one request whose answer is a whole message rather than an
    /// acknowledgement, so it never had a chance to notice.</para>
    /// </remarks>
    private static ChannelReply ToReply(ViewMessage message) => message switch
    {
        RejectedReply rejected => ChannelReply.Rejected(rejected.Code, rejected.Message),

        // An acknowledgement is an answer, not a nod. Five commands reply with an `acked` whose
        // values carry something the request did not contain -- a spawned `flowId`, whether a
        // trigger `started`, how many keys `removed` -- and those values exist only in this frame.
        // Returning Accepted() here threw them away while the bytes sat in hand, so an in-process
        // caller could read what a remote caller could not.
        AckedReply => ChannelReply.Accepted(message),

        _ => ChannelReply.Accepted(message),
    };

    /// <summary>The first line of a message, for a status line that has one row to work with.</summary>
    private static string FirstSentenceOf(string message)
    {
        var cut = message.IndexOfAny(['\r', '\n']);

        return cut < 0 ? message : message[..cut];
    }

    private void FailEverythingWaiting(string code, string message)
    {
        foreach (var id in _pending.Keys)
        {
            if (_pending.TryRemove(id, out var waiter))
                waiter.TrySetResult(ChannelReply.Rejected(code, message));
        }
    }

    /// <inheritdoc/>
    /// <remarks>
    /// <para><b>Never blocks on the closing handshake.</b> The polite close is attempted on a
    /// background thread with a deadline and the socket is aborted if it misses it; the caller is
    /// free the moment the local state is torn down. This method runs on a window's UI thread when a
    /// user closes the window, which is the worst possible place to wait for a peer.</para>
    /// </remarks>
    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0)
            return;

        FailEverythingWaiting(DisconnectedCode, "the channel was closed");

        try
        {
            _closing.Cancel();
        }
        catch (ObjectDisposedException)
        {
        }

        // Deliberately not awaited and not waited for beyond the deadline: the close handshake is a
        // courtesy to the server, and a server that has stopped answering must not hold the caller.
        _ = Task.Run(async () =>
        {
            try
            {
                using var timeout = new CancellationTokenSource(ClosePatience);

                if (_socket.State is WebSocketState.Open or WebSocketState.CloseReceived)
                    await _socket.CloseOutputAsync(WebSocketCloseStatus.NormalClosure, "closing", timeout.Token);
            }
            catch (Exception ex)
            {
                Log.Debug(ex, "[SocketChannel] Close handshake failed");
            }
            finally
            {
                try
                {
                    _socket.Abort();
                }
                catch (ObjectDisposedException)
                {
                }
            }
        });

        // Not awaited: Dispose runs on a caller's thread, and the loop exits on the cancellation
        // above. Observed so an exception inside it cannot become an unobserved task exception.
        _ = _reading.ContinueWith(
            t => Log.Debug(t.Exception, "[SocketChannel] Reader ended with a fault"),
            TaskContinuationOptions.OnlyOnFaulted);

        // The gate is not disposed here: a SendAsync that is mid-flight would throw
        // ObjectDisposedException from Release() and turn a caller's request into a crash. It is
        // small, it is finalisable with the channel, and the disposed flag already refuses new work.
    }
}
