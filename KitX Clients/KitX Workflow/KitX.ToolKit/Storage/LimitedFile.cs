using KitX.WorkflowV6.Serialization;

namespace KitX.ToolKit.Storage;

/// <summary>
/// Reads a ToolKit's JSON files under the same size cap the <c>.kcs</c> reader uses.
/// </summary>
/// <remarks>
/// <para><b>Why a cap at all.</b> Every one of these files is read whole and parsed whole: a
/// <c>toolkit.json</c> is the config, a <c>surface.json</c> is the layout, a <c>state.json</c> is a
/// snapshot of every declared value. A multi-gigabyte file — corrupted, hand-made, or produced by a
/// bug that kept appending — turns a listing into an out-of-memory failure of the whole process,
/// which takes every mounted ToolKit down with it. The <c>.kcs</c> path already refuses oversized
/// files for the same reason (<see cref="KcsFileIo.MaxFileBytes"/>); the three JSON files simply
/// never got the same guard, so the cheap-looking reads were the ones that could kill the host.</para>
/// <para><b>Why one number and not three.</b> They are all documents a person or a ToolKit writes,
/// and the same order of magnitude. A second constant would be a second thing to keep in sync
/// without a second reason.</para>
/// </remarks>
internal static class LimitedFile
{
    /// <summary>The largest JSON document this assembly will load into memory.</summary>
    internal const long MaxBytes = KcsFileIo.MaxFileBytes;

    /// <summary>
    /// Reads a text file, refusing one over <see cref="MaxBytes"/> and reporting I/O failures
    /// instead of throwing.
    /// </summary>
    /// <param name="path">The file to read.</param>
    /// <param name="json">The text, or an empty string when this returns <see langword="false"/>.</param>
    /// <param name="reason">A stable token (<c>missing</c> / <c>too-large</c> / <c>unreadable</c>)
    /// plus the detail, or null on success.</param>
    /// <returns>Whether the file was read.</returns>
    public static bool TryReadAllText(string path, out string json, out string? reason)
    {
        json = string.Empty;
        reason = null;

        try
        {
            var info = new FileInfo(path);
            if (!info.Exists)
            {
                reason = "missing";
                return false;
            }

            if (info.Length > MaxBytes)
            {
                reason = $"too-large ({info.Length} bytes > {MaxBytes})";
                return false;
            }

            json = File.ReadAllText(path);
            return true;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            reason = $"unreadable ({ex.Message})";
            return false;
        }
    }
}
