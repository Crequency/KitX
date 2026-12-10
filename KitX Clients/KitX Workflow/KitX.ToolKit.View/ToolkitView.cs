using System.Text.Json;
using KitX.ToolKit.Contract.Surface;
using KitX.ToolKit.Contract.View;

namespace KitX.ToolKit.View;

/// <summary>
/// A View's local projection of one ToolKit: the values it has been told and the card layout.
/// </summary>
/// <remarks>
/// <para><b>It holds nothing the server did not say.</b> Every field here arrives in a message;
/// nothing is computed, defaulted from config, or remembered across a <c>welcome</c>. That is what
/// makes reconnecting a matter of throwing this away and folding a new <c>welcome</c> — there is no
/// client-side truth to reconcile (ADR-0014 D3).</para>
///
/// <para><b>Replacement, never merge — except where the server said to append.</b> A <c>welcome</c>
/// replaces the whole projection and a <c>surface</c> replaces the whole layout. Merging would keep a
/// value the server has since dropped, and the window in which the client shows a stale value is
/// exactly the window nobody looks at it. The cost is a visible flash on reconnect; the alternative
/// is a silent wrong value, which is worse.</para>
///
/// <para><b>Append is the one exception, and it is not a merge.</b> A delta with <c>appended</c> set
/// carries exactly one item <em>to be concatenated</em>; the server is stating "one more of those",
/// not "the new whole". Treating it as a replacement would leave the projection holding the last
/// line of a log the server holds in full, and nothing would ever correct it. So the projection
/// concatenates — from a value that a <c>welcome</c> gave it, which is why the next <c>welcome</c>
/// still overrides everything an append built.</para>
///
/// <para><b>Append is amortised constant, and bounded.</b> Rebuilding the whole array for every
/// appended item was quadratic in the length of a log, and it also let the projection grow without
/// any limit the server observed: the <c>DataStore</c> keeps the last
/// <see cref="AppendLimit"/> entries, so a client that kept every one of them was describing a value
/// the server no longer had. Both halves are the same defect seen from two sides, and the fix is the
/// same ring the store uses.</para>
///
/// <para><b>Thread-safe by lock.</b> Messages typically arrive on a transport thread and are read on
/// a UI thread. Making the caller responsible for that works until the first time it is forgotten,
/// and the failure is a torn dictionary read rather than an exception.</para>
///
/// <para><b>One snapshot, not four reads.</b> A window that reads <see cref="ToolkitId"/>,
/// <see cref="Surface"/> and <see cref="Values"/> in three calls can be handed three different
/// moments — the classic torn read, and here it renders as a card from one document holding values
/// from another. <see cref="Snapshot"/> answers all of it under one lock, and
/// <see cref="Version"/> is what a caller compares to know whether the snapshot it holds is current.</para>
/// </remarks>
public sealed class ToolkitView
{
    /// <summary>How many appended items one key keeps, matching the data plane's ring.</summary>
    /// <remarks>
    /// <c>DataStoreOptions.AppendLimit</c> defaults to the same number. The two are not shared
    /// through a reference because the View may not reference the implementation at all (ADR-0014
    /// D5); what keeps them equal is that both describe the same server-side ring, and this constant
    /// says so where a reader will look for it.
    /// </remarks>
    public const int AppendLimit = 1000;

    private readonly object _gate = new();
    private readonly Dictionary<string, JsonElement> _values = new(StringComparer.Ordinal);
    private readonly Dictionary<string, Ring> _appends = new(StringComparer.Ordinal);
    private readonly Dictionary<string, JsonElement> _materialised = new(StringComparer.Ordinal);

    private SurfaceDocument _surface = SurfaceDocument.Empty;
    private string? _toolkitId;
    private int _protocolVersion;
    private long _version;

    /// <summary>The ToolKit this projection belongs to, or <see langword="null"/> before any <c>welcome</c>.</summary>
    public string? ToolkitId
    {
        get { lock (_gate) return _toolkitId; }
    }

    /// <summary>The protocol version the server answered with.</summary>
    public int ProtocolVersion
    {
        get { lock (_gate) return _protocolVersion; }
    }

    /// <summary>Whether a <c>welcome</c> has been folded in.</summary>
    public bool IsAttached
    {
        get { lock (_gate) return _toolkitId is not null; }
    }

    /// <summary>
    /// Increases on every change this projection accepts.
    /// </summary>
    /// <remarks>
    /// A counter rather than a timestamp: two messages in the same millisecond are ordinary, and a
    /// renderer asking "is what I drew still current" needs an answer that cannot tie. It starts at
    /// zero and only moves forward — including on a <c>welcome</c>, because a reconnect that replaced
    /// the projection is exactly a change.
    /// </remarks>
    public long Version
    {
        get { lock (_gate) return _version; }
    }

    /// <summary>A copy of the values, safe to hold after the call returns.</summary>
    public IReadOnlyDictionary<string, JsonElement> Values
    {
        get { lock (_gate) return MaterialiseAll(); }
    }

    /// <summary>The card layout. Never <see langword="null"/>; empty until one arrives.</summary>
    public SurfaceDocument Surface
    {
        get { lock (_gate) return _surface; }
    }

    /// <summary>Reads one value, if the projection has it.</summary>
    /// <param name="key">The key's local name.</param>
    /// <param name="value">Its value when present.</param>
    public bool TryGetValue(string key, out JsonElement value)
    {
        ArgumentNullException.ThrowIfNull(key);

        lock (_gate)
        {
            if (_appends.TryGetValue(key, out var ring))
            {
                value = Materialise(key, ring);

                return true;
            }

            return _values.TryGetValue(key, out value);
        }
    }

    /// <summary>
    /// Everything a renderer needs, read under one lock.
    /// </summary>
    /// <returns>
    /// The ToolKit id, the card, a copy of the values, and the <see cref="Version"/> the three belong
    /// to. Draw all three or draw none: reading them separately is how a card comes to show one
    /// document's layout over another document's values.
    /// </returns>
    public (string? ToolkitId, SurfaceDocument? Surface, IReadOnlyDictionary<string, JsonElement> Values, long Version)
        Snapshot()
    {
        lock (_gate)
        {
            return (_toolkitId, _surface, MaterialiseAll(), _version);
        }
    }

    /// <summary>
    /// Folds one message into the projection.
    /// </summary>
    /// <param name="message">The message to apply.</param>
    /// <returns>
    /// <see langword="true"/> when the projection changed. Messages that carry no state —
    /// acknowledgements, refusals, the ToolKit list — return <see langword="false"/>: they are
    /// answers to a request and belong to whoever made it, not to a projection.
    /// </returns>
    /// <remarks>
    /// A <c>delta</c> that arrives before any <c>welcome</c> is applied rather than refused. The
    /// server only sends deltas to an attached session, so one arriving here means a message was
    /// delivered out of order; recording it is more useful than dropping it, and the next
    /// <c>welcome</c> will settle the question either way.
    /// </remarks>
    public bool Apply(ViewMessage message)
    {
        ArgumentNullException.ThrowIfNull(message);

        lock (_gate)
        {
            switch (message)
            {
                case WelcomeMessage welcome:
                    // Whole replacement. Anything the previous session held is discarded, including
                    // keys this one does not mention — "not in welcome" means "has no value".
                    _toolkitId = welcome.ToolkitId;
                    _protocolVersion = welcome.ProtocolVersion;
                    _values.Clear();
                    _appends.Clear();
                    _materialised.Clear();

                    foreach (var (key, value) in welcome.Values)
                        _values[key] = value;

                    _surface = welcome.Surface ?? SurfaceDocument.Empty;
                    _version++;

                    return true;

                case DeltaMessage delta:
                    if (string.IsNullOrEmpty(delta.Key))
                        return false;

                    if (delta.Value is not { } incoming)
                    {
                        // Explicit removal. The message with a null value is how a key stops having
                        // one; the key is still declared, which is why this is not `cleared`.
                        var removed = _values.Remove(delta.Key);

                        if (_appends.Remove(delta.Key))
                            removed = true;

                        _materialised.Remove(delta.Key);

                        if (removed)
                            _version++;

                        return removed;
                    }

                    if (delta.Appended)
                    {
                        // One item, not a batch (ViewMessage.DeltaMessage). The projection keeps the
                        // sequence because the sequence *is* the server's value: a welcome states
                        // the whole array, and an append states "one more of those". Treating the
                        // frame as a replacement would leave the projection showing the last line of
                        // a log the server holds in full, and no later message would ever correct
                        // it — the next append only replaces that scalar with the next one.
                        var ring = RingFor(delta.Key);

                        ring.Add(incoming);

                        // The array a reader was handed is now one item out of date; the next read
                        // rebuilds it once and caches that until the append after this one.
                        _materialised.Remove(delta.Key);
                        _version++;

                        return true;
                    }

                    // A replacement ends any sequence the key had: the server has stated the whole
                    // value, and keeping the ring as well would make the next append concatenate onto
                    // a value that is no longer the server's.
                    _appends.Remove(delta.Key);
                    _materialised.Remove(delta.Key);
                    _values[delta.Key] = incoming;
                    _version++;

                    return true;

                case SurfaceMessage surface:
                    _surface = surface.Surface ?? SurfaceDocument.Empty;
                    _version++;

                    return true;

                case ClearedMessage cleared:
                    if (_toolkitId is not null
                        && !string.Equals(cleared.ToolkitId, _toolkitId, StringComparison.Ordinal))
                    {
                        // Another ToolKit's clear. Sessions are per-ToolKit, so this should not
                        // happen; ignoring it is safer than clearing the wrong projection.
                        return false;
                    }

                    // Values only. The layout is not data and is unaffected by a data clear.
                    if (_values.Count == 0 && _appends.Count == 0)
                        return false;

                    _values.Clear();
                    _appends.Clear();
                    _materialised.Clear();
                    _version++;

                    return true;

                default:
                    return false;
            }
        }
    }

    /// <summary>The ring for one key, seeded with whatever value the key had before the first append.</summary>
    /// <remarks>
    /// <para>A non-array value is <b>replaced</b> by <c>[item]</c> — the existing scalar is dropped, not
    /// kept. That is <c>DataStore.Append</c>: it copies the old elements into the ring only when the
    /// old value was an array (<c>DataStore.cs:202-206</c>), so appending to a scalar leaves the ring
    /// holding just the new item. Modelling that here rather than throwing keeps the projection
    /// equal to the server's value in the case the server permits.</para>
    ///
    /// <para>Seeding costs one pass over an array the server already sent, once per key, instead of
    /// one pass per appended item.</para>
    /// </remarks>
    private Ring RingFor(string key)
    {
        if (_appends.TryGetValue(key, out var existing))
            return existing;

        var ring = new Ring(AppendLimit);

        if (_values.Remove(key, out var previous) && previous.ValueKind == JsonValueKind.Array)
        {
            foreach (var element in previous.EnumerateArray())
                ring.Add(element);
        }

        _appends[key] = ring;

        return ring;
    }

    /// <summary>The value of one key, materialised and cached.</summary>
    private JsonElement Materialise(string key, Ring ring)
    {
        if (_materialised.TryGetValue(key, out var cached))
            return cached;

        var value = ring.ToElement();

        _materialised[key] = value;

        return value;
    }

    /// <summary>Every value, with the appended sequences materialised and copied.</summary>
    private Dictionary<string, JsonElement> MaterialiseAll()
    {
        var copy = new Dictionary<string, JsonElement>(_values, StringComparer.Ordinal);

        foreach (var (key, ring) in _appends)
            copy[key] = Materialise(key, ring);

        return copy;
    }

    /// <summary>
    /// A fixed-capacity sequence of the last <see cref="AppendLimit"/> items a key was sent.
    /// </summary>
    /// <remarks>
    /// The same shape as the store's ring for the same reason: a log is the one value that grows
    /// without bound, and "the newest N" is the only answer that is both cheap and honest about what
    /// the server kept. Overwriting the oldest entry is the whole policy.
    /// </remarks>
    private sealed class Ring(int capacity)
    {
        private readonly JsonElement[] _items = new JsonElement[capacity];

        private int _start;
        private int _count;

        public void Add(JsonElement item)
        {
            var index = (_start + _count) % capacity;

            _items[index] = item.Clone();

            if (_count < capacity)
            {
                _count++;
                return;
            }

            // Full: the write above landed on the oldest entry, so the window moves by one.
            _start = (_start + 1) % capacity;
        }

        public JsonElement ToElement()
        {
            var items = new JsonElement[_count];

            for (var i = 0; i < _count; i++)
                items[i] = _items[(_start + i) % capacity].Clone();

            return JsonSerializer.SerializeToElement(items);
        }
    }
}
