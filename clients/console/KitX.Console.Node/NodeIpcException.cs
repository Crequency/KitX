namespace KitX.Console.Node;

/// <summary>
/// A local IPC failure or a protocol/lifecycle error frame. Code uses the standard/spec/07 codes
/// (e.g. transport.closed, transport.unreachable, protocol.error, permission.denied).
/// </summary>
public sealed class NodeIpcException : Exception
{
    public NodeIpcException(string code, string message, NodeError? error = null, Exception? innerException = null)
        : base(message, innerException)
    {
        Code = code;
        Error = error;
    }

    public string Code { get; }

    public NodeError? Error { get; }
}
