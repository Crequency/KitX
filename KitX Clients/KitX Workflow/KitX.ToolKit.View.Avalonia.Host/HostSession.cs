using KitX.ToolKit.Contract;
using KitX.ToolKit.Contract.Declaration;
using KitX.ToolKit.Contract.View;
using KitX.ToolKit.Hosting;
using KitX.WorkflowV6.Hosting;
using Microsoft.Extensions.DependencyInjection;

namespace KitX.ToolKit.View.Avalonia.Host;

/// <summary>
/// Everything the window does, minus the window: compose, mount, list, connect, apply.
/// </summary>
/// <remarks>
/// <para><b>Split out so the chain can be tested without a desktop.</b> If all of this lived in
/// <c>HostWindow</c>, the only way to check that a <c>delta</c> reaches a <see cref="SurfaceCard"/>
/// would be to open a window — which a test cannot do reliably and a headless runner cannot do at
/// all. The window becomes a thin view over this, and the assertions land here.</para>
///
/// <para><b>It touches only contract types.</b> <see cref="IToolkitService"/>, <see cref="ISurfaceStore"/>,
/// <see cref="IViewChannel"/> and <see cref="ToolkitView"/> are all on the public side. The
/// implementation assembly (<c>KitX.ToolKit</c>) is reached through the DI container and never named —
/// see <c>ProductBoundaryTests</c>, which asserts the compiled metadata of this assembly carries no
/// reference to it.</para>
///
/// <para><b>It owns no control, and that is a correctness rule rather than tidiness.</b> A
/// <c>delta</c> arrives on whatever thread <c>DataStore</c> raised it on — in practice a thread-pool
/// thread. An Avalonia control may only be touched on the UI thread. This class used to hold a
/// <see cref="SurfaceCard"/> and apply every message to it directly, so the card was written from the
/// store's thread: the projection filled in, the card stayed blank, and nothing reported an error,
/// because the throw happened inside a store callback where no caller was listening. Controls belong to
/// <c>HostWindow</c>, which marshals; this class only announces.</para>
///
/// <para><b>Order is load-bearing: mount, then list.</b> Since 2026-11-11 a View sees only mounted
/// ToolKits, so <c>list</c> on a fresh process returns nothing at all. <c>mount</c> is not a wire
/// command — it was removed for the same reason — so the host calls <see cref="IToolkitService.Mount"/>
/// itself. Doing it the other way round yields an empty list and no error, which is the shape of a bug
/// that takes an afternoon to find.</para>
///
/// <para><b>What is left here after the base class took the protocol half.</b> The container, the four
/// stores it exposes, and the sample-seeding steps — everything a <em>server</em> has and a remote
/// client does not. <see cref="ViewSessionClientBase"/> carries the projection, the channel lifetime and
/// the three requests, so the two sessions cannot drift apart in how they fold a message or forget to
/// unsubscribe.</para>
/// </remarks>
public sealed class HostSession : ViewSessionClientBase
{
    private readonly ServiceProvider _provider;
    private readonly Func<IViewChannel> _newChannel;

    /// <summary>Composes the server graph and prepares the sample ToolKit root.</summary>
    /// <param name="toolkitRoot">Where this session's ToolKits live.</param>
    public HostSession(string toolkitRoot)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(toolkitRoot);

        Root = toolkitRoot;

        _provider = new ServiceCollection()
            .AddKitXWorkflowV6()
            .AddKitXToolKit(toolkitRoot)
            .BuildServiceProvider();

        Toolkits = _provider.GetRequiredService<IToolkitService>();
        Surfaces = _provider.GetRequiredService<ISurfaceStore>();
        WorkflowFiles = _provider.GetRequiredService<IToolkitWorkflowFileStore>();
        Keys = _provider.GetRequiredService<IKeyStore>();
        _newChannel = _provider.GetRequiredService<Func<IViewChannel>>();
    }

    /// <summary>The storage root this session owns.</summary>
    public string Root { get; }

    /// <summary>The management facade — used to mount, and for nothing else.</summary>
    public IToolkitService Toolkits { get; }

    /// <summary>
    /// The data plane, for seeding the sample's opening values and for nothing else.
    /// </summary>
    /// <remarks>
    /// Keys handed to this are fully qualified (<c>{toolkitId}/{local}</c>) — that is the shape
    /// <see cref="IKeyStore"/> takes, and building the prefix is the caller's job by design
    /// (ADR-0004 D2). Workflows never see a prefixed key; a host that seeds one is playing the part of
    /// "the person typed something", which is the only role that writes a value the workflow did not.
    /// </remarks>
    public IKeyStore Keys { get; }

    /// <summary>The layout store — used to seed the sample's card.</summary>
    public ISurfaceStore Surfaces { get; }

    /// <summary>Resolves and writes the ToolKit's <c>.kcs</c> files.</summary>
    public IToolkitWorkflowFileStore WorkflowFiles { get; }

    /// <summary>Creates and mounts the sample ToolKit when it is not already on disk.</summary>
    /// <returns>The sample's id, and whether it had to be created.</returns>
    /// <remarks>
    /// <b>Async because writing the <c>.kcs</c> bodies is async, and this is called from a thread that
    /// has a <c>SynchronizationContext</c>.</b> It used to block internally
    /// (<c>SaveAsync(...).GetAwaiter().GetResult()</c>) and deadlocked the very first launch: the
    /// continuation of the file write was posted back to the Avalonia UI thread, which was sitting in
    /// <c>GetResult()</c> waiting for it. The symptom was a window that never drew and a
    /// <c>scan.kcs.tmp</c> on disk with no <c>scan.kcs</c>.
    /// </remarks>
    public Task<(string Id, bool Created)> EnsureSampleAsync() => SampleToolkit.EnsureAsync(this);

    /// <summary>Seeds the sample ToolKit's card, replacing anything the user edited.</summary>
    public void SeedSampleSurface(string toolkitId) => SampleToolkit.SeedSurface(this, toolkitId);

    /// <summary>Fills the keys the sample's card reads, skipping any that already hold a value.</summary>
    /// <remarks>
    /// Separate from <see cref="SeedSampleSurface"/> on purpose, and separate from the declaration: a
    /// layout is written once and a value is written until the person answers it. See
    /// <c>SampleToolkit.SeedValues</c> for the two candidates this was chosen over.
    /// </remarks>
    public void SeedSampleValues(string toolkitId) => SampleToolkit.SeedValues(this, toolkitId);

    /// <summary>Builds the channel on first use from the container's factory.</summary>
    /// <remarks>
    /// <b>Lazy because most sessions never send anything.</b> A window that is opened and closed without
    /// a click would otherwise have built a channel, subscribed to it and torn it down for nothing. The
    /// base class takes the first-use race; this only supplies the factory.
    /// </remarks>
    protected override IViewChannel CreateChannel() => _newChannel();

    /// <summary>Tears the container down after the channel is closed.</summary>
    /// <remarks>
    /// Order matters: the channel is a view over the container's stores, so disposing it first is what
    /// lets the store callbacks finish before the services they call disappear.
    /// </remarks>
    protected override void DisposeCore() => _provider.Dispose();
}
