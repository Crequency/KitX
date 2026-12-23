using System.Text;

namespace KitX.Standard.IO;

/// <summary>
/// spec/03 §6 的 NDJSON 读侧：按 \n 切帧、容忍 \r\n、忽略空行、限制单帧 4 MiB。
/// 返回原始字节；UTF-8 严格解码在 <see cref="NdjsonText"/>。
/// </summary>
public sealed class NdjsonFrameReader
{
    private readonly Stream _stream;
    private readonly int _maxFrameBytes;
    private readonly byte[] _buffer = new byte[16 * 1024];
    private readonly MemoryStream _frame = new();
    private int _position;
    private int _length;
    private bool _eof;

    public NdjsonFrameReader(Stream stream, int maxFrameBytes)
    {
        _stream = stream ?? throw new ArgumentNullException(nameof(stream));
        _maxFrameBytes = maxFrameBytes;
    }

    /// <summary>读取一帧。返回 false 表示 EOF；tooLarge 表示该帧超限（内容已被丢弃）。</summary>
    public bool TryRead(out byte[] frame, out bool tooLarge)
    {
        _frame.SetLength(0);
        tooLarge = false;
        var sawAny = false;

        while (true)
        {
            if (_position >= _length)
            {
                if (_eof)
                {
                    break;
                }

                _length = _stream.Read(_buffer, 0, _buffer.Length);
                _position = 0;
                if (_length == 0)
                {
                    _eof = true;
                    continue;
                }
            }

            var b = _buffer[_position++];
            sawAny = true;
            if (b == (byte)'\n')
            {
                break;
            }

            if (!tooLarge)
            {
                if (_frame.Length >= _maxFrameBytes)
                {
                    tooLarge = true;
                    _frame.SetLength(0);
                }
                else
                {
                    _frame.WriteByte(b);
                }
            }
        }

        if (!sawAny && _eof)
        {
            frame = Array.Empty<byte>();
            return false;
        }

        var bytes = _frame.ToArray();
        if (bytes.Length > 0 && bytes[^1] == (byte)'\r')
        {
            bytes = bytes[..^1];
        }

        frame = bytes;
        return true;
    }
}

public static class NdjsonText
{
    private static readonly UTF8Encoding StrictUtf8 = new(encoderShouldEmitUTF8Identifier: false, throwOnInvalidBytes: true);

    public static bool TryDecode(ReadOnlySpan<byte> bytes, out string text)
    {
        try
        {
            text = StrictUtf8.GetString(bytes);
            return true;
        }
        catch (DecoderFallbackException)
        {
            text = string.Empty;
            return false;
        }
    }

    public static byte[] EncodeLine(string text) => Encoding.UTF8.GetBytes(text + "\n");
}

/// <summary>逐行写 stdout，写后 flush（runner 按行等待）。</summary>
public sealed class NdjsonFrameWriter
{
    private readonly Stream _stream;

    public NdjsonFrameWriter(Stream stream)
    {
        _stream = stream ?? throw new ArgumentNullException(nameof(stream));
    }

    public void WriteLine(string line)
    {
        var bytes = NdjsonText.EncodeLine(line);
        _stream.Write(bytes, 0, bytes.Length);
        _stream.Flush();
    }
}
