using KitX.ToolKit.Contract.View;
using KitX.ToolKit.View;

namespace KitX.ToolKit.View.Avalonia.Host;

/// <summary>
/// What every session does: own a projection, fold what the server says into it, and make the four
/// requests a window makes — list, connect, send, dispose.
/// </summary>
/// <remarks>
/// <para><b>Why this is a base class and not a helper.</b> <see cref="HostSession"/> and
/// <see cref="RemoteSession"/> had the same four methods, the same event, the same projection and the
/// same failure to unsubscribe from the channel they were given. The first three are duplication that
/// has to be kept in step by hand; the fourth was a leak in one of the two. What actually differs is
/// where the channel comes from and what else the object can answer — the server's container, the last
/// acknowledgement — and those stay in the subclasses.</para>
///
/// <para><b>It still owns no control.</b> A push arrives on whatever thread raised it — a store
/// callback for the in-process session, a socket's receive loop for the remote one — and an Avalonia
/// control touched from there throws. Subscribers to <see cref="MessageApplied"/> marshal themselves;
/// this class only announces.</para>
///
/// <para><b>The channel is created once, under a lock.</b> Two requests racing on first use used to
/// build two channels for one session: one of them was subscribed and used, and the other was dropped
/// on the floor with its subscription still attached, so its messages went nowhere and its socket was
/// never closed. A double-checked lock is the whole fix, and it is written plainly rather than with a
/// <c>Lazy</c> because the exception it throws on a disposed session has to be the one the caller
/// expects.</para>
/// </remarks>
public abstract class ViewSessionClientBase : IViewSession, IDisposable
{
    private readonly object _channelGate = new();

    private IViewChannel? _channel;
    private int _disposed;

    /// <summary>The client-side projection folded from what the server said.</summary>
    public ToolkitView View { get; } = new();

    /// <summary>The ToolKit this session is attached to, or <see langword="null"/>.</summary>
    public string? AttachedToolkitId { get; protected set; }

    /// <summary>Raised after every server→client message was folded into the projection.</summary>
    /// <remarks>
    /// On whatever thread the message arrived on. A subscriber that owns controls has to marshal; the
    /// window does.
    /// </remarks>
    public event EventHandler<ViewMessage>? MessageApplied;

    /// <summary>Whether <see cref="Dispose"/> has run.</summary>
    protected bool IsDisposed => Volatile.Read(ref _disposed) != 0;

    /// <summary>The channel every request goes through, created on first use.</summary>
    protected IViewChannel Channel
    {
        get
        {
            ObjectDisposedException.ThrowIf(IsDisposed, this);

            lock (_channelGate)
            {
                ObjectDisposedException.ThrowIf(IsDisposed, this);

                return _channel ??= Subscribe(CreateChannel());
            }
        }
    }

    /// <summary>Asks the server which ToolKits a View may attach to.</summary>
    /// <returns>The rows, or a refusal's message.</returns>
    public async Task<(IReadOnlyList<ToolkitSummary> Rows, string? Error)> ListAsync()
    {
        var reply = await Channel.SendAsync(new ListMessage());

        if (!reply.Succeeded)
            return ([], reply.ErrorMessage ?? reply.ErrorCode);

        return (Narrow<ToolkitsMessage>(reply.Answer).Toolkits, null);
    }

    /// <summary>Attaches to one ToolKit and folds the handshake into the projection.</summary>
    /// <param name="toolkitId">The ToolKit to attach to.</param>
    /// <param name="cancellationToken">
    /// Abandons the request. A window starts one of these per row the person selects, so a quick
    /// change of mind leaves earlier handshakes in flight; cancelling them is what stops an older
    /// answer from attaching the session after a newer one already did.
    /// </param>
    /// <returns><see langword="null"/> on success, otherwise the refusal's message.</returns>
    public async Task<string?> ConnectAsync(string toolkitId, CancellationToken cancellationToken = default)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(toolkitId);

        var reply = await Channel.SendAsync(new ConnectMessage(toolkitId), cancellationToken);

        if (!reply.Succeeded)
            return reply.ErrorMessage ?? reply.ErrorCode;

        AttachedToolkitId = toolkitId;

        Apply(Narrow<WelcomeMessage>(reply.Answer));

        return null;
    }

    /// <summary>Sends one command and reports a refusal.</summary>
    public async Task<string?> SendAsync(CommandMessage command)
    {
        ArgumentNullException.ThrowIfNull(command);

        var reply = await Channel.SendAsync(command);

        OnReply(reply);

        return reply.Succeeded ? null : reply.ErrorMessage ?? reply.ErrorCode;
    }

    /// <summary>Folds one server→client message into the projection, then announces it.</summary>
    /// <remarks>
    /// <b>The projection is folded here; the renderer is not.</b> Applying to a control from this
    /// callback breaks the window — it runs on the store's or the socket's thread. Subscribers that own
    /// controls listen on <see cref="MessageApplied"/> and marshal themselves.
    /// </remarks>
    protected void Apply(ViewMessage message)
    {
        View.Apply(message);

        MessageApplied?.Invoke(this, message);
    }

    /// <summary>Subscribes to a channel this session will own and dispose.</summary>
    /// <remarks>
    /// <b>Taking a channel means taking its lifetime.</b> A remote session is handed one by whoever
    /// connected; leaving it undisposed would leak a socket per window, and leaving it subscribed would
    /// keep this object alive after it was closed. Both are undone in <see cref="Dispose"/>.
    /// </remarks>
    protected void Attach(IViewChannel channel)
    {
        ArgumentNullException.ThrowIfNull(channel);

        lock (_channelGate)
            _channel = Subscribe(channel);
    }

    /// <summary>Builds the channel on first use. Never called when the channel was attached.</summary>
    protected abstract IViewChannel CreateChannel();

    /// <summary>Reads one reply, for the subclasses that keep something out of it.</summary>
    protected virtual void OnReply(ChannelReply reply)
    {
    }

    /// <summary>Releases whatever the subclass owns beside the channel.</summary>
    protected virtual void DisposeCore()
    {
    }

    /// <inheritdoc/>
    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0)
            return;

        IViewChannel? channel;

        lock (_channelGate)
        {
            channel = _channel;
            _channel = null;
        }

        if (channel is not null)
        {
            channel.Received -= OnReceived;

            (channel as IDisposable)?.Dispose();
        }

        DisposeCore();
    }

    private IViewChannel Subscribe(IViewChannel channel)
    {
        channel.Received += OnReceived;

        return channel;
    }

    private void OnReceived(object? sender, ViewMessage message) => Apply(message);

    /// <summary>Narrows a reply to the type the request is documented to answer with.</summary>
    protected static T Narrow<T>(ViewMessage? answer) where T : ViewMessage =>
        answer as T ?? throw new InvalidOperationException(
            $"expected {typeof(T).Name}, got {answer?.GetType().Name ?? "nothing"}");
}
