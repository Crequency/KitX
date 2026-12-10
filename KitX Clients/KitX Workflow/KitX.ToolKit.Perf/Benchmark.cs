using System.Diagnostics;
using System.Globalization;

namespace KitX.ToolKit.Perf;

/// <summary>A single measured round, per unit of work.</summary>
/// <param name="MeanMs">Mean elapsed time per unit, in milliseconds.</param>
/// <param name="P50Ms">Median, in milliseconds.</param>
/// <param name="P99Ms">99th percentile, in milliseconds.</param>
/// <param name="AllocatedBytesPerUnit">
/// Managed bytes allocated on the measuring thread per unit, or <see langword="null"/> when the
/// workload allocates on other threads (then this number would only describe the measuring thread
/// and would be a lie by omission).
/// </param>
public sealed record Measurement(
    double MeanMs,
    double P50Ms,
    double P99Ms,
    double? AllocatedBytesPerUnit = null)
{
    /// <summary>
    /// Formats a millisecond value, switching unit when the number is too small to read as
    /// milliseconds.
    /// </summary>
    /// <remarks>
    /// <para>Three significant digits, but the unit follows the magnitude: a per-node cost of a few
    /// hundred nanoseconds used to print as <c>0</c>, because three significant digits of
    /// <c>0.0002 ms</c> is <c>0</c> once rounding is applied by <see cref="Math.Round(double)"/> on
    /// the scaled value and the stopwatch's own ticks are coarser than the unit. A benchmark that
    /// reports "0" for a real cost is worse than one that reports a crude number: it cannot be
    /// compared with anything, and it looks like a bug in the code under test.</para>
    /// </remarks>
    public static string Format(double ms)
    {
        if (double.IsNaN(ms) || double.IsInfinity(ms))
            return "—";

        if (ms == 0)
            return "0";

        // Below 0.001 ms is below a microsecond: report microseconds; below 1 µs, nanoseconds.
        if (Math.Abs(ms) < 0.001)
        {
            var us = ms * 1000;
            return Math.Abs(us) < 1
                ? $"{Sig3(us * 1000)} ns"
                : $"{Sig3(us)} µs";
        }

        return $"{Sig3(ms)} ms";
    }

    /// <summary>Formats a number to 3 significant digits, invariantly.</summary>
    public static string Sig3(double value)
    {
        if (value == 0 || double.IsNaN(value) || double.IsInfinity(value))
            return "0";

        var mag = Math.Floor(Math.Log10(Math.Abs(value)));
        var scale = Math.Pow(10, 2 - mag);
        var rounded = Math.Round(value * scale) / scale;

        // Large magnitudes must not print in scientific notation inside a markdown table.
        return rounded.ToString(rounded >= 1000 ? "0" : "0.###", CultureInfo.InvariantCulture);
    }

    /// <summary>One markdown table row: <c>| name | scenario | mean | P50 | P99 | alloc |</c>.</summary>
    public string Row(string name, string scenario)
    {
        var alloc = AllocatedBytesPerUnit is { } bytes
            ? FormatBytes(bytes)
            : "n/a";

        return $"| {name} | {scenario} | {Format(MeanMs)} | {Format(P50Ms)} | {Format(P99Ms)} | {alloc} |";
    }

    /// <summary>Bytes per unit, as a size a reader can act on.</summary>
    private static string FormatBytes(double bytes)
        => bytes >= 1024
            ? $"{Sig3(bytes / 1024)} KiB"
            : $"{Sig3(bytes)} B";
}

/// <summary>
/// A minimal Stopwatch benchmark fixture. Runs <c>warmupRounds</c> un-timed rounds, then
/// <c>iterations</c> timed rounds collecting mean / P50 / P99 in milliseconds. Each timed
/// round runs <paramref name="round"/> once; the elapsed time is divided by
/// <paramref name="perUnit"/> so callers can report per-unit (e.g. per-message) cost.
/// </summary>
/// <remarks>
/// <para><b>Why the allocation counter is here.</b> Time alone cannot tell a fixed cost apart from a
/// per-operation allocation that only hurts at scale — and several of the defects this harness exists
/// to catch were exactly that (a JSON node re-parsed per entry, an event-args object built per write
/// with no subscriber). <see cref="GC.GetAllocatedBytesForCurrentThread"/> is free to read and precise
/// to the byte for synchronous work on the calling thread, which is what these rounds are.</para>
/// <para><b>Why warmup is not 1.</b> The first round pays JIT, tiering and cold caches, so a single
/// warmup round leaves that cost mixed into the measurement. Five is a compromise that stays fast
/// for a suite meant to be run often.</para>
/// </remarks>
public static class Benchmark
{
    /// <summary>Un-timed rounds run before measuring, to get past JIT and cold caches.</summary>
    public const int DefaultWarmup = 5;

    /// <summary>Timed rounds in the default configuration.</summary>
    public const int DefaultIterations = 10;

    public static Measurement Measure(int warmupRounds, int iterations, Action round, double perUnit = 1.0)
        => Measure(warmupRounds, iterations, round, perUnit, measureAllocations: false);

    /// <summary>
    /// Measures a synchronous round, optionally reporting allocations per unit.
    /// </summary>
    /// <param name="warmupRounds">Un-timed rounds first.</param>
    /// <param name="iterations">Timed rounds; each sample is one round divided by <paramref name="perUnit"/>.</param>
    /// <param name="round">The work to run.</param>
    /// <param name="perUnit">How many units of work the round performs.</param>
    /// <param name="measureAllocations">
    /// Whether to read <see cref="GC.GetAllocatedBytesForCurrentThread"/>. Only meaningful when the
    /// round allocates on the calling thread; a benchmark whose round blocks on other threads would
    /// report the harness's own allocations and is better off passing <see langword="false"/>.
    /// </param>
    public static Measurement Measure(
        int warmupRounds,
        int iterations,
        Action round,
        double perUnit,
        bool measureAllocations)
    {
        for (var i = 0; i < warmupRounds; i++)
            round();

        var samples = new double[iterations];
        var allocated = measureAllocations ? new double[iterations] : [];

        for (var i = 0; i < iterations; i++)
        {
            var before = measureAllocations ? GC.GetAllocatedBytesForCurrentThread() : 0;
            var sw = Stopwatch.StartNew();
            round();
            sw.Stop();
            samples[i] = sw.Elapsed.TotalMilliseconds / perUnit;

            if (measureAllocations)
                allocated[i] = (GC.GetAllocatedBytesForCurrentThread() - before) / perUnit;
        }

        var meanAllocated = measureAllocations ? allocated.Average() : (double?)null;

        Array.Sort(samples);
        return new Measurement(
            samples.Average(),
            samples[(int)(iterations * 0.50)],
            samples[Math.Min(iterations - 1, (int)(iterations * 0.99))],
            meanAllocated);
    }
}
