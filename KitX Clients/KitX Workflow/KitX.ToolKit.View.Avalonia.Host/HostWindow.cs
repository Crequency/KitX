using Avalonia;
using Avalonia.Controls;
using Avalonia.Controls.Primitives;
using Avalonia.Controls.Templates;
using Avalonia.Layout;
using Avalonia.Markup.Xaml.MarkupExtensions;
using Avalonia.Media;
using Avalonia.Styling;
using Avalonia.Threading;
using KitX.ToolKit.Contract.View;
using KitX.ToolKit.View;
using KitX.ToolKit.View.Avalonia;

namespace KitX.ToolKit.View.Avalonia.Host;

/// <summary>
/// The window: a list on the left, the card on the right.
/// </summary>
/// <remarks>
/// <para><b>Thin on purpose.</b> Every decision worth asserting lives in <see cref="HostSession"/>;
/// this class arranges controls and forwards clicks. The one thing it owns that the session does not
/// is thread affinity — a message pushed from the server arrives on whatever thread the store
/// raised it on, and touching a control from there throws. <see cref="Dispatcher.UIThread"/> is the
/// only correct answer and it belongs where the controls are.</para>
/// </remarks>
internal sealed class HostWindow : Window
{
    /// <summary>Width of the mounted-ToolKit list on the left, in device-independent pixels.</summary>
    private const double SidebarWidth = 240;
    private const double SidebarMargin = 16;
    private const double CardMargin = 24;

    /// <summary>What this window would be if the screen were tall enough. Also its height cap.</summary>
    private const double DesiredCardHeight = SurfaceMetrics.CardHeight + (CardMargin * 2) + 48;

    private readonly IViewSession _session;

    /// <summary>
    /// The steps a server takes before the list is asked for, or <see langword="null"/> when this
    /// window is not the server.
    /// </summary>
    /// <remarks>
    /// <b><see langword="null"/> is a decision, not an omission.</b> A remote window talks to a
    /// server that already created, mounted and seeded whatever it is going to serve. Passing a
    /// prepare step there would mean the client tried to write a card it does not own — which is the
    /// boundary <c>RemoteSession</c> exists to keep. The in-process host passes
    /// <see cref="SampleSeed.PrepareAsync"/> and gets the behaviour it always had.
    /// </remarks>
    private readonly Func<Task<string?>>? _prepare;

    private readonly ListBox _list = new();
    private readonly SurfaceCard _card = new();
    private readonly TextBlock _status = new();

    /// <summary>
    /// Messages folded on another thread and waiting for the UI thread, with the version each was
    /// folded at.
    /// </summary>
    /// <remarks>
    /// <b>Bathed rather than posted one at a time.</b> A push arrives on the store's or the socket's
    /// thread, and posting one UI callback per message makes a burst of deltas cost one layout pass
    /// per delta. Collected here, the whole burst is one callback and one pass — the same pixels, a
    /// fraction of the work, and the ordering is still the order they were folded in.
    ///
    /// <para>Each entry carries the version the projection was at <em>after</em> that message was
    /// folded, which is what lets a delta that a later snapshot already contains be skipped instead of
    /// applied twice.</para>
    /// </remarks>
    private readonly List<(ViewMessage Message, long Version)> _pending = [];

    private readonly object _pendingGate = new();

    /// <summary>The projection's version when the card was last brought up to date.</summary>
    /// <remarks>
    /// The duplicate-append defect lived here. A <c>surface</c> message rebuilds the card, and the
    /// window then fills it from <see cref="IViewSession.View"/> — the projection as it is <em>now</em>,
    /// which may already include an append that is still queued for the UI thread. Applying that delta
    /// afterwards appended the same item a second time: the projection was right, the card showed the
    /// line twice, and nothing anywhere failed. Recording the version the fill used is what makes the
    /// queued delta recognisable as already reflected.
    /// </remarks>
    private long _renderedVersion;

    private bool _flushQueued;

    /// <summary>
    /// The in-flight connect, so a person moving down the list quickly does not leave ten of them
    /// racing.
    /// </summary>
    private CancellationTokenSource? _connecting;

    /// <summary>Whether a command is on its way to the server.</summary>
    private bool _sending;

    private bool _detached;

    public HostWindow(IViewSession session, Func<Task<string?>>? prepare = null)
    {
        _session = session ?? throw new ArgumentNullException(nameof(session));
        _prepare = prepare;
        Title = "KitX · Surface 客户端";

        // The reference window is the card plus the padding around it, on the theme's subtle
        // background (Shots/Program.cs:248-249, :283-286). That window has no sidebar, so its width is
        // 390 + 24 + 24 = 438; this one does, and copying 438 verbatim clipped the card instead of
        // matching anything. The width is therefore derived from the three parts that are actually
        // on screen, so that adding a fourth later fails to compile rather than fails to look right.
        Background = null;
        SetDynamic(this, TemplatedControl.BackgroundProperty, "KitXSubtleBg");
        Width = SidebarWidth + (SidebarMargin * 2) + SurfaceMetrics.CardWidth + (CardMargin * 2);
        Height = DesiredCardHeight;
        MaxHeight = DesiredCardHeight;

        // The card is 845 DIP and the chrome around it adds another 96, so the natural height is 941.
        // On a 1024x768 screen the usable area is about 728, and the window used to open at 941: the
        // status line at the bottom sat below the screen edge and nothing said so. The clamp below is
        // what fixes that -- not a smaller card, because 845 is the design's phone size. The card does
        // not get shorter; the window stops pretending it fits.
        //
        // Done in Opened rather than here because Screens is only meaningful once the window has a
        // platform implementation.
        Opened += (_, _) => FitToScreen();

        Content = Compose();

        // The renderer ships English defaults for the confirmation dialog, on purpose: a host that
        // overrides nothing still gets a readable dialog rather than a blank one (KitX.axaml:93-103).
        // This host's own text is Chinese, so leaving them alone made the one dialog that appears
        // before an irreversible action the only English on the screen. Overriding them here is the
        // mechanism the theme documents; nothing in the renderer changes.
        //
        // The title is not overridden, and must not be: it is the label of the button that was
        // clicked, so it arrives translated already. These three have to stay action-neutral for the
        // same reason -- this dialog is drawn for every dangerous button, and words naming one
        // action ("清空") would be the question asked about a different one. That defect is what
        // KitXDangerTitle used to be: "确定要清空吗？" was correct only because the sample's only
        // dangerous button happens to be "清空记录".
        Resources["KitXDangerBody"] = "这一操作无法撤销。";
        Resources["KitXDangerConfirm"] = "确定";
        Resources["KitXDangerCancel"] = "取消";

        _session.MessageApplied += OnSessionMessage;

        // The card raises; this window is what carries it to the server. Without this line the
        // window is one-way — it could show every delta and still be unable to send one, and
        // `SomethingHappened` had no production subscriber at all until it was added here. The
        // gesture arrives on the UI thread, which is exactly where an `await` is safe: it returns
        // to the dispatcher rather than blocking it, so the click does not freeze the card.
        _card.SomethingHappened += OnCardGesture;

        // Both subscriptions above hold this window alive for as long as the session does, and the
        // session outlives a closed window in the remote case (it owns a socket the caller handed
        // over). Undoing them here is what makes closing the window stop the work rather than leaving
        // a closed card being updated forever.
        Closed += (_, _) => Detach();

        Opened += async (_, _) => await StartAsync();
    }

    /// <summary>
    /// Sets <paramref name="property"/> from a theme resource, so a host that redefines the key wins.
    /// </summary>
    /// <remarks>
    /// <b>A binding, not a lookup.</b> Asking the application for a brush by name returns nothing:
    /// the theme's colours live in dictionaries resolved per control against that control's own
    /// variant, which is the same reason Shots' <c>Themed</c> binds rather than reads. A one-shot
    /// lookup here leaves the frame transparent in both themes and the failure looks like "the
    /// border was never drawn", which is exactly the defect this method was added to fix.
    /// </remarks>
    private static void SetDynamic(AvaloniaObject target, AvaloniaProperty property, string key)
        => target.Bind(property, new DynamicResourceExtension(key));

    /// <summary>Sends one gesture to the server, or reports why it could not be turned into a command.</summary>
    /// <remarks>
    /// <b>An <c>async void</c> handler that throws takes the process down.</b> This is reached from a
    /// framework event, so nothing above it can catch; the try/catch here is the only backstop, and
    /// the status line is where a failure has to become visible, because a click that silently does
    /// nothing is indistinguishable from a card that refuses to respond.
    /// </remarks>
    private async Task RaiseAsync(SurfaceEvent raised)
    {
        var command = SurfaceEventCommand.ToCommand(raised);

        if (command is null)
        {
            // Not an event at all. The renderer only raises `event:` kinds today, so this means a
            // renderer bug — reporting it beats throwing, which would look like a channel failure.
            _status.Text = $"无法把「{raised.Kind}」变成一条命令。";
            return;
        }

        // A second click while the first command is still in flight is the same gesture twice, and
        // sending it twice would run the workflow twice. The refusal is said out loud on the status
        // line rather than enforced by disabling the control: a disabled button that silently does
        // nothing is indistinguishable from a card that has stopped responding.
        if (_sending)
        {
            _status.Text = $"「{command.EventName}」还在发送，这一次没有发出。";
            return;
        }

        _sending = true;

        try
        {
            var error = await _session.SendAsync(command);

            _status.Text = error ?? $"已发送 {command.EventName}";
        }
        catch (Exception ex)
        {
            _status.Text = $"{ex.GetType().Name}: {ex.Message}";
        }
        finally
        {
            _sending = false;
        }
    }

    /// <summary>Forwards a card gesture. A framework event, so nothing above can catch a throw.</summary>
    private async void OnCardGesture(object? sender, SurfaceEvent raised) => await RaiseAsync(raised);

    /// <summary>Forwards a session message from whatever thread the session raised it on.</summary>
    private void OnSessionMessage(object? sender, ViewMessage message) => OnMessage(message);

    /// <summary>Stops listening. Called once, when the window closes.</summary>
    private void Detach()
    {
        if (_detached)
            return;

        _detached = true;

        _session.MessageApplied -= OnSessionMessage;
        _card.SomethingHappened -= OnCardGesture;

        _connecting?.Cancel();
        _connecting?.Dispose();
        _connecting = null;
    }

    private Control Compose()
    {
        // The frame is the same three resources Shots uses to draw the reference images
        // (SurfaceCard/../Shots/Program.cs:243-249): background, border brush, corner radius, all
        // read through DynamicResource so a host can replace them the way KitX.axaml:14-17 documents.
        //
        // The previous version set BorderThickness=1 and CornerRadius=8 with no BorderBrush, which
        // draws a transparent line: the 1px edge the value asked for was never on screen. Hard-coding
        // 8 instead of KitXRadiusCard had the same shape — a value that looked like it came from the
        // theme and did not.
        var frame = new Border
        {
            Child = _card,
            BorderThickness = new Thickness(1),
            HorizontalAlignment = HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Top,
        };

        SetDynamic(frame, Border.BackgroundProperty, "KitXCardBg");
        SetDynamic(frame, Border.BorderBrushProperty, "KitXCardBorder");
        SetDynamic(frame, Border.CornerRadiusProperty, "KitXRadiusCard");

        var right = new StackPanel
        {
            Spacing = 12,
            Margin = new Thickness(CardMargin),
            Children = { frame, _status },
        };

        _list.SelectionChanged += OnListSelectionChanged;

        // Without a template the list renders `ToolkitSummary { Id = ..., ... }`: the record's
        // compiler-generated ToString. That is not "no styling" — it is the type's debug
        // representation shown to a person. The name is what the config calls the ToolKit; the id is
        // the directory name, and it belongs in a tooltip rather than in the row.
        _list.ItemTemplate = new FuncDataTemplate<ToolkitSummary>((row, _) => new TextBlock
        {
            Text = string.IsNullOrWhiteSpace(row.Name) ? row.Id : row.Name,
        });

        // The selected-row colour is this window's business, not the renderer's. `SurfaceCard` never
        // produces a ListBox, so the theme in KitX.axaml has no selector for one and adding it there
        // would put a style in the renderer for a control the renderer does not draw.
        //
        // So the chrome is declared here. It reads KitXAccent through DynamicResource, which is the
        // theme's documented extension point (KitX.axaml:14-17): the key comes from the renderer's
        // palette, the control comes from this window.
        //
        // /template/ is not decoration. A ListBoxItem's own Background is what the selection model
        // writes, not what gets painted: Fluent's template puts a ContentPresenter#PART_ContentPresenter
        // inside and binds its Background to the item's. Setting the item's Background with a plain
        // selector changes a property that is then covered by the template — measured: the row kept
        // Fluent's accent while the setter was applied.
        var selectedRow = new Style(x => x
            .OfType<ListBoxItem>()
            .Class(":selected")
            .Template()
            .Name("PART_ContentPresenter"));

        selectedRow.Setters.Add(new Setter(
            TemplatedControl.BackgroundProperty,
            new DynamicResourceExtension("KitXAccent")));
        selectedRow.Setters.Add(new Setter(
            TemplatedControl.ForegroundProperty,
            Brushes.White));

        Styles.Add(selectedRow);

        // Header above the list, list filling what is left. The previous version added the header
        // first and docked only the list, so the header took the default Dock.Left and the two were
        // laid out side by side: the caption was clipped to "已挂载的 ToolK" and the list got 152 of
        // the sidebar's 240 pixels. Measured, not guessed — the header measured 88 wide.
        var header = new TextBlock
        {
            Text = "已挂载的 ToolKit",
            FontSize = 12,
            Margin = new Thickness(0, 0, 0, 8),
        };

        var left = new DockPanel { Width = SidebarWidth, Margin = new Thickness(SidebarMargin) };
        DockPanel.SetDock(header, Dock.Top);
        left.Children.Add(header);
        left.Children.Add(_list);

        // The card is 845 DIP and cannot become shorter: that number is the design's phone size, and a
        // card that scrolled internally would say "this card is longer than a phone", which is false.
        // So the window scrolls instead -- but only the card side. The sidebar carries the one piece of
        // state this window shows (which ToolKit is attached), and a sidebar that scrolls away takes
        // that with it.
        //
        // Measured first, not assumed: SurfaceCard sets Width/Height and asks its parent for nothing,
        // so a ScrollViewer around it does not hand it an infinite height to lay out against --
        // `card.Bounds` stays 390x845 and its three row Grids stay 64/384/64. The thing being scrolled
        // is the viewport, not the card.
        var cardSide = new ScrollViewer
        {
            Content = right,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled,
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
        };

        var split = new Grid
        {
            ColumnDefinitions = new ColumnDefinitions("Auto,*"),
        };

        Grid.SetColumn(left, 0);
        Grid.SetColumn(cardSide, 1);

        split.Children.Add(left);
        split.Children.Add(cardSide);

        return split;
    }

    /// <summary>Stops the window from opening taller than the screen it opens on.</summary>
    /// <remarks>
    /// <para>The card is 845 DIP plus 96 of chrome, which is taller than the usable area of a 768-high
    /// screen. Before this, the last lines of the window -- the status line, which is the only place a
    /// failure is ever reported -- were off the bottom of the screen, and the window itself said
    /// nothing about it.</para>
    ///
    /// <para><b>Shrink the window, not the card.</b> 845 is the design's phone size
    /// (<c>SurfaceMetrics.CardHeight</c>), so a shorter card would be a different product. What gives
    /// is the window, and <see cref="Compose"/> puts the card side in a <c>ScrollViewer</c> so the
    /// clamped case still reaches every part of it.</para>
    ///
    /// <para>Also caps the width, because the same argument applies sideways on a narrow screen, and
    /// a window wider than the screen is the failure that looks like a bug in the layout.</para>
    /// </remarks>
    private void FitToScreen()
    {
        if (Screens?.Primary is not { } screen)
            return;

        // WorkingArea, not Bounds: the taskbar is part of the screen and not part of the workspace.
        // ToRect(scaling) converts the physical rect into device-independent pixels, which is the
        // space Width and Height are measured in.
        var area = screen.WorkingArea.ToRect(screen.Scaling);

        // The clamp has to be about the whole window, not about its client area. Width and Height are
        // client sizes, and this window has a title bar and a border the system draws: measured on a
        // 1.25x screen, a 940.8 client was a 978 DIP window. Comparing the client against the
        // workspace therefore said "it fits" while 47 pixels of frame sat under the taskbar.
        var chrome = Bounds.Size - ClientSize;

        Height = Math.Min(Height, area.Height - chrome.Height);
        Width = Math.Min(Width, area.Width - chrome.Width);

        // Size alone was not enough. Windows places a new window by cascading it from the last one, so
        // the window opened at y=256 DIP on a 1104-DIP workspace and its bottom 124 DIP -- the status
        // line, which is where every failure is reported -- was below the screen edge.
        //
        // Position is in physical pixels and `area` is in DIPs, and mixing the two is what put the
        // window off-screen on any display whose scaling is not 1: on a 1.25x screen a position of
        // 782 physical pixels was compared against a 1104-DIP workspace and clamped as if it were
        // 782 DIP. Convert in, clamp in one space, convert back.
        var scaling = screen.Scaling;

        var left = Position.X / scaling;
        var top = Position.Y / scaling;

        left = Math.Clamp(left, area.X, Math.Max(area.X, area.Right - Bounds.Width));
        top = Math.Clamp(top, area.Y, Math.Max(area.Y, area.Bottom - Bounds.Height));

        Position = new PixelPoint((int)Math.Round(left * scaling), (int)Math.Round(top * scaling));
    }

    /// <summary>Seeds by proxy if this window owns the server, then lists. See the class remarks.</summary>
    /// <remarks>
    /// <para><b>The prepare step runs first, and its answer is the status line.</b> It is the only
    /// place the difference between "created this launch" and "already on disk" can be said; folding
    /// that into a log line would leave the window with nothing to explain itself with.</para>
    ///
    /// <para><b>A prepare that throws becomes a status line too.</b> A start-up failure that only
    /// reaches stderr is a window that never appears and no explanation — which for the remote case
    /// is exactly the wrong reading, because the window opened and the server simply was not there.</para>
    /// </remarks>
    private async Task StartAsync()
    {
        try
        {
            if (_prepare is not null)
                _status.Text = await _prepare() ?? string.Empty;

            var (rows, error) = await _session.ListAsync();

            _list.ItemsSource = rows;

            if (error is not null)
            {
                _status.Text = error;
                return;
            }

            if (rows.Count == 0)
            {
                // Nothing to draw is a state, not a failure. A blank window reads as a crash.
                _status.Text = "没有已挂载的 ToolKit。";
                return;
            }

            // Only overwrite the status when the prepare step said nothing: for the in-process host
            // its sentence is the answer ("created"/"already mounted"), and replacing it here would
            // delete the only evidence of which one happened.
            if (_prepare is null || string.IsNullOrEmpty(_status.Text))
                _status.Text = $"已挂载：{rows[0].Id}";

            _list.SelectedIndex = 0;
        }
        catch (Exception ex)
        {
            // A start-up failure that only reaches stderr is a window that never appears and no
            // explanation. The point of this host is to make the chain visible, including when it
            // breaks.
            _status.Text = $"{ex.GetType().Name}: {ex.Message}";
        }
    }

    /// <summary>
    /// Attaches to the row the person picked, cancelling whatever connect was still in flight.
    /// </summary>
    /// <remarks>
    /// <para><b>An <c>async void</c> handler that throws takes the process down.</b> This is reached
    /// from a framework event, so nothing above it can catch; the try/catch is the only backstop, and
    /// the status line is where a failure has to become visible.</para>
    ///
    /// <para><b>Every selection supersedes the previous one.</b> A person holding the arrow key down
    /// the list starts a handshake per row, and the answer to row 3 can arrive after the answer to row
    /// 7 — the projection would then be attached to one ToolKit while the list says another. Cancelling
    /// the earlier token makes the in-flight request abandonable, and a cancellation is not an error to
    /// report: it is the person having moved on.</para>
    /// </remarks>
    private async void OnListSelectionChanged(object? sender, SelectionChangedEventArgs e)
    {
        if (_list.SelectedItem is not ToolkitSummary row || _detached)
            return;

        var connecting = new CancellationTokenSource();
        var superseded = Interlocked.Exchange(ref _connecting, connecting);

        if (superseded is not null)
        {
            superseded.Cancel();
            superseded.Dispose();
        }

        try
        {
            var error = await _session.ConnectAsync(row.Id, connecting.Token);

            if (error is not null)
                _status.Text = error;
        }
        catch (OperationCanceledException)
        {
            // The person moved on before this handshake finished. Not a failure, and not something to
            // report over the answer to the row they are actually looking at.
        }
        catch (Exception ex)
        {
            _status.Text = $"{ex.GetType().Name}: {ex.Message}";
        }
    }

    /// <summary>Queues a message for the UI thread, or applies it directly when already there.</summary>
    /// <remarks>
    /// <para><b>Everything to do with a control has to happen on the UI thread</b>, and that includes
    /// the very first paint. The session folds the projection on whatever thread raised it; this is
    /// where the fold stops and the controls begin.</para>
    ///
    /// <para><b>A burst is one callback, not one per message.</b> Messages are collected while a flush
    /// is already queued, so a hundred deltas from a fast workflow cost one dispatcher turn and one
    /// layout pass instead of a hundred. The order is preserved because the collection is a list.</para>
    /// </remarks>
    private void OnMessage(ViewMessage message)
    {
        // Read after the fold, so it names the version this message produced. That is what makes a
        // delta an earlier snapshot already covered recognisable.
        var version = _session.View.Version;

        if (Dispatcher.UIThread.CheckAccess())
        {
            Forward([(message, version)]);
            return;
        }

        lock (_pendingGate)
        {
            _pending.Add((message, version));

            if (_flushQueued)
                return;

            _flushQueued = true;
        }

        Dispatcher.UIThread.Post(FlushPending);
    }

    /// <summary>Takes everything queued and applies it in one UI-thread pass.</summary>
    private void FlushPending()
    {
        (ViewMessage Message, long Version)[] batch;

        lock (_pendingGate)
        {
            batch = [.. _pending];
            _pending.Clear();
            _flushQueued = false;
        }

        Forward(batch);
    }

    /// <summary>Applies messages to the card, in the order they were folded. UI thread only.</summary>
    /// <remarks>
    /// <para><b>The <c>surface</c> case needs more than a forward.</b> That message replaces the whole
    /// layout (Surface.md:818) and carries no values, so a card that just rebuilt its cells has nothing
    /// to show. The projection still holds the values, so they are re-sent after the rebuild —
    /// <em>from one snapshot</em>, because reading the surface and the values separately is how a card
    /// comes to show one document's layout over another document's values.</para>
    ///
    /// <para><b>And the snapshot's version is the answer to the duplicate-append bug.</b> The values it
    /// returns may already include an append whose delta is still queued; recording the version means
    /// that delta is skipped below instead of appending the same entry a second time. Without it the
    /// card showed one line twice while the projection was exactly right — no exception, no log, just
    /// a list that grew faster than the data plane.</para>
    /// </remarks>
    private void Forward(IReadOnlyList<(ViewMessage Message, long Version)> batch)
    {
        try
        {
            foreach (var (message, version) in batch)
            {
                if (message is SurfaceMessage)
                {
                    var snapshot = _session.View.Snapshot();

                    _card.Apply(message);

                    foreach (var (key, value) in snapshot.Values)
                        _card.SetValue(key, value);

                    _renderedVersion = snapshot.Version;

                    continue;
                }

                // Already reflected in the card by a snapshot taken after this message was folded.
                if (version <= _renderedVersion)
                    continue;

                _card.Apply(message);

                _renderedVersion = version;
            }
        }
        catch (Exception ex)
        {
            // A renderer that refuses a message is exactly the disagreement this host exists to
            // surface. Swallowing it would make a blank card look like a slow server.
            _status.Text = $"渲染失败：{ex.GetType().Name}: {ex.Message}";
        }
    }
}
