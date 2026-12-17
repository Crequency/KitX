namespace KitX.WorkflowV6.Serialization;

using System.IO;
using System.Text;
using System.Text.Json;
using System.Threading.Tasks;
using KitX.Core.Contract.Workflow;
using Serilog;

// ─────────────────────────────────────────────────────────────────────────────
// KcsFileIo — shared .kcs load/write plumbing used by every workflow file store.
//
// Consolidates the "10 MB size cap + tolerant KcsFileFormat deserialize" logic
// used by the ToolKit WorkflowRunnerExecutor and the ToolKit ToolkitFileStore. It also
// owns the atomic write path (temp file + replace) so a crashed write never leaves
// a half-written .kcs in place of a good one. (The legacy WorkflowStorageService
// that once shared this plumbing was retired in the D2 cleanup.)
//
// Threat model (W-3): a .kcs file is executable code (its IrData compiles and runs).
// ReadAllWithLimitAsync enforces the 10 MB cap (a DoS guard against oversized files)
// and DeserializeTolerant swallows corrupt JSON. Only callers that already trust the
// source path should use these helpers.
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// Shared I/O for <c>.kcs</c> workflow files: the single 10 MB size cap, tolerant
/// <see cref="KcsFileFormat"/> deserialization, and atomic file replacement.
/// </summary>
public static class KcsFileIo
{
    /// <summary>Hard cap on a single .kcs file's size (10 MB). Files beyond this are
    /// rejected on read and on write instead of being processed.</summary>
    public const long MaxFileBytes = 10 * 1024 * 1024;

    private static readonly JsonSerializerOptions Options = new()
    {
        WriteIndented = true,
    };

    /// <summary>
    /// Reads the whole file as text, rejecting files over <see cref="MaxFileBytes"/>.
    /// Returns null when the file is missing or oversized (logging a warning with the
    /// path so an oversized load attempt is auditable).
    /// </summary>
    public static async Task<string?> ReadAllWithLimitAsync(string path)
    {
        if (!File.Exists(path))
            return null;

        var info = new FileInfo(path);
        if (info.Length > MaxFileBytes)
        {
            Log.Warning(
                "[KcsFileIo] Refusing to read oversized .kcs ({Bytes} bytes > {Max}): {Path}",
                info.Length, MaxFileBytes, path);
            return null;
        }

        return await File.ReadAllTextAsync(path);
    }

    /// <summary>
    /// Deserializes a JSON string into a <see cref="KcsFileFormat"/>, returning null for
    /// corrupt/malformed JSON instead of throwing.
    /// </summary>
    public static KcsFileFormat? DeserializeTolerant(string json)
    {
        try
        {
            return JsonSerializer.Deserialize<KcsFileFormat>(json, Options);
        }
        catch (JsonException)
        {
            return null;
        }
    }

    /// <summary>
    /// Serializes a <see cref="KcsFileFormat"/> and atomically writes it to
    /// <paramref name="path"/>. Throws <see cref="InvalidOperationException"/> when the
    /// serialized payload exceeds <see cref="MaxFileBytes"/> (the write-side twin of the
    /// read-side cap in <see cref="ReadAllWithLimitAsync"/>).
    /// </summary>
    public static async Task WriteKcsAsync(string path, KcsFileFormat kcs)
    {
        // Serialize straight to UTF-8 bytes: no intermediate string, no second byte
        // count, and the size check is the array length itself.
        var bytes = JsonSerializer.SerializeToUtf8Bytes(kcs, Options);
        if (bytes.Length > MaxFileBytes)
            throw new InvalidOperationException(
                $"Refusing to write oversized .kcs (> {MaxFileBytes} byte cap): {path}");
        await AtomicWriteAsync(path, bytes);
    }

    /// <summary>
    /// Atomically writes <paramref name="content"/> to <paramref name="path"/>: the bytes
    /// go to a UNIQUE sibling temp file which is then moved into place. The parent
    /// directory is created when absent. Any failure cleans up the temp file.
    ///
    /// Concurrency: the temp name carries a GUID, so two writers targeting the same path
    /// never share a temp file (the old fixed <c>path + ".tmp"</c> let one writer delete
    /// the other's half-written file). <c>File.Move(overwrite: true)</c> is a single
    /// atomic replace on the same volume, which removes the old check-then-act TOCTOU
    /// window of <c>File.Exists</c> + <c>File.Replace</c>.
    /// </summary>
    public static void AtomicWrite(string path, string content)
        => AtomicWrite(path, Encoding.UTF8.GetBytes(content));

    /// <summary>Byte-level overload of <see cref="AtomicWrite(string,string)"/>.</summary>
    public static void AtomicWrite(string path, byte[] bytes)
    {
        var tmp = EnsureParentAndGetTempPath(path);
        try
        {
            using (var stream = new FileStream(tmp, FileMode.CreateNew, FileAccess.Write, FileShare.None))
            {
                stream.Write(bytes);
                // Durability before the swap: a crash after Move must not leave a renamed
                // but empty file on disk.
                stream.Flush(flushToDisk: true);
            }
            SwapTempIntoPlace(tmp, path);
        }
        catch
        {
            TryDelete(tmp);
            throw;
        }
    }

    /// <summary>
    /// Asynchronous equivalent of <see cref="AtomicWrite(string,string)"/>.
    /// </summary>
    public static Task AtomicWriteAsync(string path, string content)
        => AtomicWriteAsync(path, Encoding.UTF8.GetBytes(content));

    /// <summary>Byte-level overload of <see cref="AtomicWriteAsync(string,string)"/>.</summary>
    public static async Task AtomicWriteAsync(string path, byte[] bytes)
    {
        var tmp = EnsureParentAndGetTempPath(path);
        try
        {
            await using (var stream = new FileStream(tmp, FileMode.CreateNew, FileAccess.Write, FileShare.None,
                bufferSize: 4096, useAsync: true))
            {
                await stream.WriteAsync(bytes);
                await stream.FlushAsync();
                stream.Flush(flushToDisk: true);
            }
            SwapTempIntoPlace(tmp, path);
        }
        catch
        {
            TryDelete(tmp);
            throw;
        }
    }

    private static string EnsureParentAndGetTempPath(string path)
    {
        var dir = Path.GetDirectoryName(path);
        if (!string.IsNullOrEmpty(dir))
            Directory.CreateDirectory(dir);
        return path + "." + Guid.NewGuid().ToString("N") + ".tmp";
    }

    private static void SwapTempIntoPlace(string tmp, string destination)
    {
        // Window's replace-existing move can transiently fail with sharing/access-denied
        // while another writer is replacing the same destination. The move itself is
        // atomic; retrying the swap gives concurrent writers a serialised outcome without
        // reintroducing the fixed temp name (each writer still owns its own temp file).
        const int maxAttempts = 30;
        for (int attempt = 0; ; attempt++)
        {
            try
            {
                File.Move(tmp, destination, overwrite: true);
                return;
            }
            catch (Exception ex) when (attempt < maxAttempts
                && ex is IOException or UnauthorizedAccessException)
            {
                // Back off up to 100 ms; a scanner holding the destination can take a
                // few hundred ms to release it under heavy parallel test load.
                Thread.Sleep(Math.Min(5 * (attempt + 1), 100));
            }
        }
    }

    private static void TryDelete(string path)
    {
        try
        {
            if (File.Exists(path))
                File.Delete(path);
        }
        catch
        {
            // Best-effort cleanup; the original exception is the one that matters.
        }
    }
}
