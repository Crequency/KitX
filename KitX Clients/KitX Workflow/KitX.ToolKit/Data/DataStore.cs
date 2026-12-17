using System.Buffers;
using System.Collections.Concurrent;
using System.Text.Json;
using System.Threading;

namespace KitX.ToolKit.Data;

/// <summary>
/// Raised by <see cref="DataStore.Changed"/> when a key is written, removed or appended.
/// Fired outside the store's lock — subscribers must marshal to their own thread (the
/// desktop adapter marshals to the UI thread; the remote bridge filters by subscription).
///
/// <para>For <see cref="DataStore.Append"/> the event is incremental: <see cref="Appended"/>
/// is <c>true</c> and <see cref="NewValue"/> carries the single newly-appended entry rather
/// than the whole ring array. <see cref="Appended"/> defaults to <c>false</c> so existing
/// Set/Remove subscribers are source-compatible.</para>
/// </summary>
internal sealed record DataStoreChangedEventArgs(string Key, JsonElement? OldValue, JsonElement? NewValue, bool Removed, bool Appended = false);

/// <summary>
/// A batch deletion: several keys went away as one action.
/// </summary>
/// <remarks>
/// Deliberately distinct from <see cref="DataStoreChangedEventArgs"/> and from the store's
/// <c>Cleared</c> event. A batch is neither one change nor a wipe: it names the keys so a subscriber
/// can decide, and it cannot be mistaken for "everything is gone".
/// </remarks>
/// <param name="Keys">The keys that were asked for. Some may already have been absent.</param>
internal sealed record DataStoreRemovedManyEventArgs(IReadOnlyCollection<string> Keys);

/// <summary>
/// The ToolKit-held in-memory JSON data blackboard (Bench RFC §6). Workflow
/// instances read/write shared keys through it; data outlives the individual run.
///
/// <para>Blocking semantics follow the existing workflow execution model: the runtime
/// executes workflows synchronously, so <see cref="Wait"/> / <see cref="WaitAny"/>
/// block the calling workflow on a <see cref="TaskCompletionSource"/> until the
/// required keys are written (writer side <c>TrySetResult</c>). A timeout bounds the
/// block so a never-arriving writer cannot hang the workflow forever.</para>
///
/// <para>Scoping is purely key-based: callers control it. Explicit <c>DataStore*</c>
/// functions use plain global keys; the Bench scheduler derives instance-scoped edge
/// keys (e.g. <c>{toolkitId}/{instanceId}/{edgeId}</c>) so concurrent trigger paths
/// never pollute each other.</para>
///
/// <para><see cref="Changed"/> is the panel-projection / remote-push primitive: the
/// desktop renderer and (later) the WS bridge subscribe and filter by bound keys.</para>
///
/// <para><b>Locking, and why there is no global gate on the hot path.</b> The store is the most
/// frequently touched object in the runtime: every node write, every delta, every wait. It used to
/// carry one <c>object</c> around a plain <see cref="Dictionary{TKey,TValue}"/> of ring states, and
/// every read — scalar or not — took it, so unrelated keys serialized against each other. Now:</para>
/// <list type="bullet">
///   <item>Values live in a <see cref="ConcurrentDictionary{TKey,TValue}"/>. A scalar read is one
///   lock-free lookup, and a scalar write is one lock-free assignment.</item>
///   <item>Only keys that ever had <see cref="Append"/> called on them have ring state, and each
///   of those has its own lock. Two streams never contend.</item>
///   <item>The namespace index has its own small lock. Its keys are buckets, mutations are rare
///   (first write of a key, last removal of a bucket), and doing it lock-free was the source of a
///   lost-key race: one thread removed an "empty" bucket while another was inserting into it, and
///   the key became invisible to prefix queries while still present in the table.</item>
/// </list>
/// </summary>
internal sealed class DataStore : KitX.ToolKit.Contract.IKeyStore
{
    private readonly ConcurrentDictionary<string, JsonElement> _data = new();

    /// <summary>
    /// Authoritative ring state per array key. Only keys that have been appended to appear here.
    /// </summary>
    /// <remarks>
    /// Concurrent rather than guarded, so a scalar read can ask "is this a stream key?" without
    /// taking any lock — the overwhelmingly common answer is no.
    /// </remarks>
    private readonly ConcurrentDictionary<string, RingState> _rings = new();

    /// <summary>
    /// Inverted index from namespace bucket (first two key segments) to the keys in it.
    /// </summary>
    /// <remarks>
    /// Mutated under <see cref="_indexGate"/>. Nested concurrent dictionaries were tried and were
    /// faster, but the empty-bucket pruning was racy: <c>TryRemove</c> after <c>IsEmpty</c> can drop
    /// a bucket that a concurrent insert just filled, and the key then exists in <c>_data</c> while
    /// being invisible to <see cref="KeysByPrefix"/>. Writes here happen on first-write and
    /// last-removal only, so the lock is not on the per-value hot path.
    /// </remarks>
    private readonly ConcurrentDictionary<string, HashSet<string>> _nsIndex = new(StringComparer.Ordinal);
    private readonly object _indexGate = new();

    private readonly DataStoreOptions _options;

    public DataStore(DataStoreOptions? options = null)
    {
        _options = options ?? new DataStoreOptions();
    }

    /// <summary>Raised on Set/Remove/Append, outside the store lock. Subscribers marshal themselves.</summary>
    /// <remarks>
    /// This is the <i>internal</i> event, carrying the full change record. The contract's
    /// <see cref="KitX.ToolKit.Contract.IKeyStore.Changed"/> is a separate, narrower event that
    /// carries only the key — a per-change payload would allocate on every write, and the
    /// protocol the View is heading for streams deltas and re-reads rather than values.
    /// </remarks>
    public event EventHandler<DataStoreChangedEventArgs>? Changed;

    /// <summary>
    /// Raised by <see cref="Clear"/> after every key is gone.
    ///
    /// <para>Flows blocked on keys listen to this: a clear makes their condition permanently
    /// unsatisfiable, so releasing them is the only alternative to leaving each one to sit out its
    /// full timeout on data that is provably gone.</para>
    /// </summary>
    public event EventHandler? Cleared;

    /// <summary>
    /// Raised once by <see cref="RemoveMany"/> when at least one key was dropped.
    /// </summary>
    /// <remarks>
    /// Separate from <see cref="Cleared"/> on purpose. A subscriber that reacts to <c>Cleared</c> by
    /// treating every key as gone must not see it for a partial deletion — the other ToolKits' keys
    /// are still there, and releasing a flow waiting on them would hand it an empty object for data
    /// that exists.
    /// </remarks>
    public event EventHandler<DataStoreRemovedManyEventArgs>? RemovedMany;

    /// <inheritdoc/>
    event EventHandler<string>? KitX.ToolKit.Contract.IKeyStore.Changed
    {
        add => _keyChanged += value;
        remove => _keyChanged -= value;
    }

    private event EventHandler<string>? _keyChanged;

    /// <inheritdoc/>
    public bool TryGet(string key, out JsonElement value)
    {
        ArgumentNullException.ThrowIfNull(key);

        // Fast path: no ring, no work. A ring only exists for a key that has been appended to, so
        // for every ordinary key this is the whole read.
        if (!_rings.TryGetValue(key, out var ring))
            return _data.TryGetValue(key, out value);

        lock (ring.Sync)
        {
            if (ring.Dirty)
            {
                _data[key] = Materialize(ring);
                ring.Dirty = false;
            }
        }

        // _data.TryGetValue distinguishes "absent" from "present and JSON null": the latter
        // stores a JsonElement whose ValueKind is Null, so the out value is meaningful even
        // though the payload is null.
        if (_data.TryGetValue(key, out value))
            return true;

        value = default;
        return false;
    }

    /// <inheritdoc/>
    void KitX.ToolKit.Contract.IKeyStore.Set(string key, JsonElement value) => Set(key, value);

    /// <summary>Writes a key. Blocked flows are released by <see cref="Cleared"/> / <see cref="Changed"/> subscribers.</summary>
    /// <param name="value">Any value — normalized to a <see cref="JsonElement"/> (JSON object / array / string / number).</param>
    public void Set(string key, object? value)
    {
        ArgumentNullException.ThrowIfNull(key);

        var newValue = Normalize(value);
        var hasRing = _rings.TryGetValue(key, out var ring);

        // The assignment and the ring update have to be one step for a stream key: a reader that
        // materializes the ring concurrently would otherwise write its array over the value that
        // just landed, and the write would vanish. For every other key the assignment is lock-free.
        JsonElement? oldValue;
        if (hasRing)
        {
            lock (ring!.Sync)
            {
                oldValue = _data.TryGetValue(key, out var previous) ? previous : null;
                _data[key] = newValue;

                if (newValue.ValueKind == JsonValueKind.Array)
                {
                    ring.Entries.Clear();
                    foreach (var el in newValue.EnumerateArray())
                        ring.Entries.Enqueue(el.Clone());
                    ring.Dirty = false;
                }
                else
                {
                    // Non-array write drops the ring; a later Append reopens [value].
                    _rings.TryRemove(key, out _);
                }
            }
        }
        else
        {
            oldValue = _data.TryGetValue(key, out var previous) ? previous : null;
            _data[key] = newValue;
        }

        var isNewKey = oldValue is null;
        if (isNewKey)
            IndexAdd(key);

        // No subscriber, no allocation: the change record is only built when somebody asked for it.
        RaiseChanged(key, oldValue, newValue, removed: false, appended: false);
    }

    /// <summary>
    /// Atomically appends a value to an array key. When the key is not an array it is
    /// replaced with <c>[value]</c>. When the array exceeds <paramref name="maxEntries"/>
    /// (or <see cref="DataStoreOptions.AppendLimit"/> when null), the oldest entries are
    /// dropped (ring buffer) — the log control's underlying primitive.
    ///
    /// <para>Append is O(1) amortized: the entry is enqueued into the authoritative ring
    /// and the array is only re-serialized lazily on the next <see cref="Get"/>. The
    /// <see cref="Changed"/> event carries the single new entry (<see cref="DataStoreChangedEventArgs.Appended"/>).</para>
    /// </summary>
    public void Append(string key, object? value, int? maxEntries = null)
    {
        ArgumentNullException.ThrowIfNull(key);

        var limit = maxEntries ?? _options.AppendLimit;
        var newValue = Normalize(value);
        JsonElement? oldValue;
        var ringCreated = false;

        var ring = _rings.GetOrAdd(key, _ =>
        {
            ringCreated = true;
            return new RingState();
        });

        lock (ring.Sync)
        {
            oldValue = _data.TryGetValue(key, out var existing) ? existing : null;

            // Only the thread that created the ring seeds it, and only if the key already held an
            // array. Doing this for an existing ring would re-add every entry on every append.
            if (ringCreated && oldValue is { ValueKind: JsonValueKind.Array } seed)
            {
                foreach (var el in seed.EnumerateArray())
                    ring.Entries.Enqueue(el.Clone());
            }

            ring.Entries.Enqueue(newValue.Clone());
            if (limit > 0)
            {
                while (ring.Entries.Count > limit)
                    ring.Entries.Dequeue();
            }
            ring.Dirty = true;

            // First append for this key: materialize once so ContainsKey/Keys see the
            // key immediately (and a prior scalar value is replaced by [value]).
            if (ringCreated)
            {
                _data[key] = Materialize(ring);
                ring.Dirty = false;
            }
        }

        var isNewKey = oldValue is null;
        if (isNewKey)
            IndexAdd(key);

        RaiseChanged(key, oldValue, newValue, removed: false, appended: true);
    }

    /// <summary>Synchronous read; null when the key is absent. Lazily materializes a dirty ring.</summary>
    public JsonElement? Get(string key)
        => TryGet(key, out var value) ? value : null;

    /// <summary>Removes a key. Returns true when it existed.</summary>
    public bool Remove(string key)
    {
        ArgumentNullException.ThrowIfNull(key);

        if (!_data.TryRemove(key, out var old))
            return false;

        if (_rings.TryRemove(key, out var ring))
        {
            lock (ring.Sync)
                ring.Entries.Clear();
        }

        IndexRemove(key);
        RaiseChanged(key, old, null, removed: true, appended: false);
        return true;
    }

    /// <summary>All currently-present keys.</summary>
    public IEnumerable<string> Keys() => _data.Keys;

    /// <summary>True when the key is present.</summary>
    public bool Contains(string key)
    {
        ArgumentNullException.ThrowIfNull(key);
        return _data.ContainsKey(key);
    }

    /// <summary>
    /// Drops a whole set of keys and reports it once. Returns how many were actually there.
    /// </summary>
    /// <remarks>
    /// <para><b>Why this is not a loop of <see cref="Remove"/>.</b> Each <see cref="Remove"/> raises
    /// <see cref="Changed"/>, so deleting n keys as a single user action produced n deltas — a
    /// thousand-key table meant a thousand messages, and a client watching them could see the table
    /// half gone. One action, one notification.</para>
    ///
    /// <para><b>Why it does not raise <see cref="Cleared"/>.</b> That event means "the whole store is
    /// empty", and <see cref="Clear"/> is the only thing that can honestly say it. Callers of this
    /// method delete a <i>subset</i> — one ToolKit's declared keys — while other ToolKits' keys stay
    /// put. Telling blocked flows their keys are gone when they are not would wake them with an
    /// empty object for data that is still there, which is worse than letting them keep waiting.</para>
    ///
    /// <para><b>The narrow contract's <c>Changed</c> still fires per key.</b> A batch is one
    /// notification for the <i>View</i>, which has a message for it; it is not one notification for a
    /// subscriber that only knows individual keys (the contract exposes no batch event). Leaving
    /// those subscribers silent made a bulk delete invisible to them, which is the opposite of what
    /// "changed" means.</para>
    /// </remarks>
    /// <param name="fullKeys">Fully qualified keys to drop.</param>
    public int RemoveMany(IReadOnlyCollection<string> fullKeys)
    {
        ArgumentNullException.ThrowIfNull(fullKeys);

        if (fullKeys.Count == 0)
            return 0;

        var removed = new List<string>(fullKeys.Count);
        foreach (var key in fullKeys)
        {
            if (!_data.TryRemove(key, out _))
                continue;

            if (_rings.TryRemove(key, out var ring))
            {
                lock (ring.Sync)
                    ring.Entries.Clear();
            }

            IndexRemove(key);
            removed.Add(key);
        }

        if (removed.Count == 0)
            return 0;

        RemovedMany?.Invoke(this, new DataStoreRemovedManyEventArgs(fullKeys));

        foreach (var key in removed)
            _keyChanged?.Invoke(this, key);

        return removed.Count;
    }

    /// <summary>
    /// Drops every key. Flows blocked on those keys are released through
    /// <see cref="Cleared"/> — this type no longer knows who is waiting, which is the point
    /// (ADR-0004 D1: waiting is flow scheduling, not storage).
    /// </summary>
    public void Clear()
    {
        // The keys are collected before the wipe so the narrow contract can report each one; after
        // the wipe there is nothing left to enumerate.
        string[] keys = _keyChanged is null ? [] : _data.Keys.ToArray();

        _data.Clear();

        foreach (var (_, ring) in _rings)
        {
            lock (ring.Sync)
                ring.Entries.Clear();
        }

        _rings.Clear();

        lock (_indexGate)
            _nsIndex.Clear();

        Cleared?.Invoke(this, EventArgs.Empty);

        foreach (var key in keys)
            _keyChanged?.Invoke(this, key);
    }

    /// <summary>
    /// Returns the keys whose namespace matches <paramref name="prefix"/> (ordinal prefix
    /// match on the full key). Uses the inverted index when the prefix has at least two
    /// segments; falls back to a full scan for shorter prefixes.
    /// </summary>
    public IReadOnlyList<string> KeysByPrefix(string prefix)
    {
        ArgumentNullException.ThrowIfNull(prefix);
        if (SegmentCount(prefix) < 2)
            return _data.Keys.Where(k => k.StartsWith(prefix, StringComparison.Ordinal)).ToList();

        var candidates = new List<string>();
        lock (_indexGate)
        {
            foreach (var set in BucketsFor(prefix))
                candidates.AddRange(set);
        }

        return candidates
            .Where(k => k.StartsWith(prefix, StringComparison.Ordinal))
            .ToList();
    }

    /// <summary>
    /// Removes every key whose full key starts with <paramref name="prefix"/> (ordinal).
    /// Fires <see cref="Changed"/> with <c>Removed: true</c> for each removed key, outside
    /// the store lock. Returns the number of keys removed.
    /// </summary>
    public int RemoveByPrefix(string prefix)
    {
        ArgumentNullException.ThrowIfNull(prefix);

        var toRemove = KeysByPrefix(prefix);
        if (toRemove.Count == 0)
            return 0;

        var removed = 0;
        foreach (var key in toRemove)
        {
            if (!_data.TryRemove(key, out var old))
                continue;

            if (_rings.TryRemove(key, out var ring))
            {
                lock (ring.Sync)
                    ring.Entries.Clear();
            }

            IndexRemove(key);
            removed++;
            RaiseChanged(key, old, null, removed: true, appended: false);
        }

        return removed;
    }

    /// <summary>
    /// Raises both change events for one key, skipping the payload allocation when nothing listens.
    /// </summary>
    /// <remarks>
    /// A store with no View, no waiter and no panel is the normal state of a headless run, and it
    /// used to allocate a <see cref="DataStoreChangedEventArgs"/> for every write anyway.
    /// </remarks>
    private void RaiseChanged(
        string key, JsonElement? oldValue, JsonElement? newValue, bool removed, bool appended)
    {
        var changed = Changed;
        var keyChanged = _keyChanged;

        if (changed is not null)
            changed(this, new DataStoreChangedEventArgs(key, oldValue, newValue, removed, appended));

        keyChanged?.Invoke(this, key);
    }

    private static JsonElement Normalize(object? value) => value switch
    {
        null => JsonSerializer.SerializeToElement<object?>(null),
        JsonElement je => je.Clone(),
        JsonDocument jd => jd.RootElement.Clone(),
        _ => JsonSerializer.SerializeToElement(value),
    };

    /// <summary>
    /// Serializes a ring's queue into a JSON array element.
    /// </summary>
    /// <remarks>
    /// Written straight into a UTF-8 buffer. The previous implementation built a
    /// <see cref="System.Text.Json.Nodes.JsonArray"/> by parsing every entry's raw text back into
    /// nodes and then serializing the array — two full copies and an allocation per entry, per
    /// materialization. With a thousand-entry stream that is a thousand parses to answer one read.
    /// </remarks>
    private static JsonElement Materialize(RingState ring)
    {
        var buffer = new ArrayBufferWriter<byte>(Math.Max(64, ring.Entries.Count * 14));
        using (var writer = new Utf8JsonWriter(buffer))
        {
            writer.WriteStartArray();
            foreach (var entry in ring.Entries)
                writer.WriteRawValue(entry.GetRawText(), skipInputValidation: true);
            writer.WriteEndArray();
        }

        using var document = JsonDocument.Parse(buffer.WrittenMemory);
        return document.RootElement.Clone();
    }

    /// <summary>
    /// The namespace bucket for a key: its first two segments (<c>a/b</c>). Keys with no
    /// slash or a single segment map to the whole key itself.
    /// </summary>
    private static string NamespaceBucketOf(string key)
    {
        var first = key.IndexOf('/');
        if (first < 0)
            return key;
        var second = key.IndexOf('/', first + 1);
        return second < 0 ? key : key[..second];
    }

    /// <summary>
    /// Every index bucket whose keys could start with <paramref name="prefix"/>.
    /// </summary>
    /// <remarks>
    /// <para>Buckets are keyed by a key's first two segments, but a prefix does not have to align
    /// with that: <c>"tk-life/"</c> spans the buckets <c>tk-life/status</c>, <c>tk-life/panel</c>
    /// and so on. Mapping the prefix to one bucket (<see cref="NamespaceBucketOf"/>) returned the
    /// literal <c>tk-life/</c>, which never exists as a bucket, so a whole-toolkit sweep silently
    /// found nothing.</para>
    /// <para>A prefix with at least two complete segments (<c>a/b/c</c>) pins the bucket exactly,
    /// which is the case every caller before S4 used. The shorter case is resolved by scanning the
    /// buckets of the one namespace it can name.</para>
    /// </remarks>
    private IEnumerable<HashSet<string>> BucketsFor(string prefix)
    {
        var second = prefix.IndexOf('/', prefix.IndexOf('/') + 1);
        if (second > 0)
        {
            // "a/b/..." — the bucket is fully determined.
            return _nsIndex.TryGetValue(prefix[..second], out var exact)
                ? [exact]
                : [];
        }

        // "a/..." — the namespace segment is known, the rest is not. The separator is hoisted out of
        // the comparison: it is the same two characters for every bucket in the loop.
        var separator = "/";
        var namespaceSegment = prefix[..prefix.IndexOf('/')] + separator;
        return _nsIndex
            .Where(kv => kv.Key.StartsWith(namespaceSegment, StringComparison.Ordinal))
            .Select(kv => kv.Value);
    }

    /// <summary>Number of '/' separated segments in a key (at least 1).</summary>
    private static int SegmentCount(string key)
    {
        var count = 1;
        foreach (var c in key)
            if (c == '/')
                count++;
        return count;
    }

    /// <summary>Adds a key to the inverted index (idempotent).</summary>
    private void IndexAdd(string key)
    {
        var bucket = NamespaceBucketOf(key);
        lock (_indexGate)
        {
            if (!_nsIndex.TryGetValue(bucket, out var set))
                _nsIndex[bucket] = set = new HashSet<string>(StringComparer.Ordinal);
            set.Add(key);
        }
    }

    /// <summary>
    /// Removes a key from the inverted index, dropping the bucket when empty.
    /// </summary>
    /// <remarks>
    /// The emptiness test and the removal happen under the same lock as insertion, which is the
    /// whole point: done concurrently, a thread could observe an empty bucket and remove it while
    /// another thread was adding a key to that very instance — the key stayed in the table and
    /// disappeared from every prefix query.
    /// </remarks>
    private void IndexRemove(string key)
    {
        var bucket = NamespaceBucketOf(key);
        lock (_indexGate)
        {
            if (!_nsIndex.TryGetValue(bucket, out var set))
                return;

            set.Remove(key);
            if (set.Count == 0)
                _nsIndex.TryRemove(bucket, out _);
        }
    }

    /// <summary>Authoritative ring-buffer state for an array key. Guarded by <see cref="Sync"/>.</summary>
    private sealed class RingState
    {
        /// <summary>
        /// This key's own lock. Streams do not contend with each other or with scalar traffic, which
        /// is what replaced the one store-wide gate.
        /// </summary>
        public object Sync { get; } = new();

        public Queue<JsonElement> Entries { get; } = new();

        public bool Dirty { get; set; }
    }
}
