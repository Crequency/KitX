using System.Net;
using System.Net.Sockets;
using KitX.ToolKit.Contract.View;
using KitX.ToolKit.View.Server;
using Serilog;
using Serilog.Core;
using Serilog.Events;
using Xunit;

namespace KitX.ToolKit.Test.Xunit;

/// <summary>
/// <see cref="ViewServer.Stop"/> says, on the way out, which port it gave back and how many sockets
/// it closed.
/// </summary>
/// <remarks>
/// <para><b>What was wrong without this.</b> A stopped server and a server that was never stopped
/// left the same log: the start line, then nothing. <c>ViewServerHost.Dispose</c> writes its own line
/// when stopping times out, so in practice silence had come to mean "fine" — but nothing had said so,
/// and a process that leaks its listener would have looked exactly like a clean exit.</para>
///
/// <para><b>Why this test collects log events instead of grepping a file.</b> The claim is "the line
/// is written", and the only observation of that is the logger itself. A test that passed with no
/// sink attached would pass for a build with the line deleted, which is the shape this project has
/// been bitten by before: an assertion nothing can make false is not an assertion. The mutation is
/// recorded in the commit: delete the <c>Log.Information</c> call and this test fails.</para>
///
/// <para><b>The global logger is replaced, so this class runs alone.</b> <c>Log.Logger</c> is
/// process-wide and xunit runs test classes in parallel; pointing it at a collecting sink while
/// another class writes would silently swallow that class's output. The collection below is declared
/// <c>DisableParallelization</c> for that reason, and the previous logger is put back in a
/// <c>finally</c> even when the assertions throw.</para>
/// </remarks>
[Collection(nameof(LogCapturingCollection))]
[Trait("Category", "Integration")]
public sealed class ViewServerStopLogTests
{
    [Fact]
    public void Stopping_says_which_port_it_released_and_how_many_sockets_it_closed()
    {
        var sink = new Collector();
        var previous = Log.Logger;
        Log.Logger = new LoggerConfiguration().MinimumLevel.Information().WriteTo.Sink(sink).CreateLogger();

        ViewServer? server = null;

        try
        {
            var port = FreePort();
            server = new ViewServer(() => new SilentChannel(), port);
            server.Start();

            server.Stop();

            var line = Assert.Single(sink.Lines, text => text.Contains("Stopped", StringComparison.Ordinal));

            Assert.Contains(port.ToString(), line, StringComparison.Ordinal);
            Assert.Contains("0 connection(s)", line, StringComparison.Ordinal);
        }
        finally
        {
            server?.Dispose();
            Log.Logger = previous;
        }
    }

    private static int FreePort()
    {
        using var probe = new TcpListener(IPAddress.Loopback, 0);

        probe.Start();

        var port = ((IPEndPoint)probe.LocalEndpoint).Port;

        probe.Stop();

        return port;
    }

    /// <summary>Collects rendered log lines so a test can read what was actually written.</summary>
    private sealed class Collector : ILogEventSink
    {
        private readonly List<string> _lines = [];

        public IReadOnlyList<string> Lines
        {
            get
            {
                lock (_lines)
                    return [.. _lines];
            }
        }

        public void Emit(LogEvent logEvent)
        {
            var text = logEvent.RenderMessage();

            lock (_lines)
                _lines.Add(text);
        }
    }

    /// <summary>A channel that is never asked to do anything.</summary>
    private sealed class SilentChannel : IViewChannel, IDisposable
    {
        public event EventHandler<ViewMessage>? Received
        {
            add { }
            remove { }
        }

        public ValueTask<ChannelReply> SendAsync(
            ViewMessage message, CancellationToken cancellationToken = default) =>
            ValueTask.FromResult(ChannelReply.Accepted(message));

        public void Dispose()
        {
        }
    }
}

/// <summary>
/// The collection that keeps the log-capturing class from running beside anything else.
/// </summary>
/// <remarks>
/// Not a style choice: it replaces <c>Log.Logger</c>, which is process-wide state. xunit's default is
/// to run test classes in parallel, and a class that swaps a global logger has to be the only one
/// running while it does.
/// </remarks>
[CollectionDefinition(nameof(LogCapturingCollection), DisableParallelization = true)]
public sealed class LogCapturingCollection;
