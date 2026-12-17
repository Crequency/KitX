using System.Collections.Concurrent;
using KitX.WorkflowV6.Ir;
using KitX.WorkflowV6.Serialization;

namespace KitX.ToolKit.Run;

/// <summary>
/// The deserialized IR of a workflow file, keyed by the file's identity on disk.
/// </summary>
/// <remarks>
/// <para><b>The cost it removes.</b> Every node execution used to read its <c>.kcs</c> file from disk
/// and deserialize it twice — once for the <c>.kcs</c> wrapper, once for the IR inside it. A flow of
/// twenty nodes performing ten thousand executions therefore did twenty thousand file reads and forty
/// thousand JSON parses of files that had not changed since mount. The compiler had already read and
/// parsed each of them once, during mount, and threw the result away.</para>
///
/// <para><b>Why the key is the file's identity, not its path.</b> A path alone is wrong: a workflow
/// edited in the editor must be re-read, and a path reused by a different ToolKit (or after a copy)
/// must not serve the old IR. The entry records the last-write stamp and the length it was built
/// from, and a lookup re-stats the file (one metadata call, no reads) to see whether either moved.
/// That is the same freshness rule an editor-based save invalidates, at a fraction of the cost of
/// reading the bytes.</para>
///
/// <para><b>Why bounded.</b> Mounts come and go; a process that mounts thousands of ToolKits would
/// otherwise hold every workflow's IR forever. The table is cleared wholesale when it grows past the
/// limit — entries are pure functions of the file, so there is nothing to migrate.</para>
///
/// <para><b>Failures are not cached.</b> A missing or invalid file is reported by the caller each
/// time, because "it was broken a moment ago" is not evidence about now — the author may have just
/// fixed it.</para>
/// </remarks>
internal static class WorkflowIrCache
{
    /// <summary>How many workflow files are remembered before the table is dropped.</summary>
    private const int EntryLimit = 512;

    private static readonly ConcurrentDictionary<string, Entry> Entries = new(StringComparer.Ordinal);

    /// <summary>
    /// Returns the IR for <paramref name="absolutePath"/>, reading and deserializing only when the
    /// file is new or has changed. Null when the file is missing or its IR is unreadable.
    /// </summary>
    public static async Task<Workflow?> GetAsync(string absolutePath)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(absolutePath);

        FileInfo info;
        try
        {
            info = new FileInfo(absolutePath);
            if (!info.Exists)
                return null;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            return null;
        }

        var stamp = info.LastWriteTimeUtc;
        var length = info.Length;

        if (Entries.TryGetValue(absolutePath, out var cached)
            && cached.LastWriteUtc == stamp
            && cached.Length == length)
        {
            return cached.Ir;
        }

        var json = await KcsFileIo.ReadAllWithLimitAsync(absolutePath).ConfigureAwait(false);
        if (json is null)
            return null;

        var kcs = KcsFileIo.DeserializeTolerant(json);
        if (kcs is null || string.IsNullOrWhiteSpace(kcs.IrData) || kcs.IrData == "{}")
            return null;

        var ir = WorkflowSerializer.Deserialize(kcs.IrData);
        if (ir is null)
            return null;

        Remember(absolutePath, stamp, length, ir);
        return ir;
    }

    /// <summary>
    /// Seeds the cache with an IR that was already deserialized elsewhere — the compile step.
    /// </summary>
    /// <remarks>
    /// This is what makes the first run free as well: the compiler has to parse every declared
    /// workflow anyway to collect its builtins and published names, so handing that object over means
    /// mount and the first execution share one parse instead of two.
    /// </remarks>
    public static void Seed(string absolutePath, DateTime lastWriteUtc, long length, Workflow ir)
    {
        if (string.IsNullOrWhiteSpace(absolutePath) || ir is null)
            return;

        Remember(absolutePath, lastWriteUtc, length, ir);
    }

    /// <summary>Forgets every entry. For tests that rewrite a file within the same timestamp tick.</summary>
    internal static void Clear() => Entries.Clear();

    private static void Remember(string absolutePath, DateTime stamp, long length, Workflow ir)
    {
        if (Entries.Count >= EntryLimit)
            Entries.Clear();

        Entries[absolutePath] = new Entry(stamp, length, ir);
    }

    private sealed record Entry(DateTime LastWriteUtc, long Length, Workflow Ir);
}
