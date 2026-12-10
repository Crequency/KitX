namespace KitX.WorkflowV6.Backend.Runtime;

using System.Globalization;
using System.Text.Json;

// ─────────────────────────────────────────────────────────────────────────────
// ExecutionGlobals.Arithmetic — the numeric/string operator dispatchers
// (Compare / Add / Sub / Mul / Div / Mod / StringConcat / Range).
// Partial of ExecutionGlobals (see ExecutionGlobals.cs).
//
// Two shapes exist for every operator: an object?-based dispatcher (what a KS
// `a, b > Add` compiles to when the operand types are only known at run time) and
// strongly-typed overloads (what codegen binds when the static types are known).
// The overloads exist to keep the hot path free of boxing — `i < n` inside a loop
// is the most common thing a workflow does.
// ─────────────────────────────────────────────────────────────────────────────

public partial class ExecutionGlobals
{
    /// <summary>Relative tolerance for floating equality comparisons (Compare).</summary>
    private const double RelTol = 1e-9;

    /// <summary>Absolute tolerance for floating equality comparisons (Compare).</summary>
    private const double AbsTol = 1e-12;

    /// <summary>Upper bound on the element count Range will materialise.</summary>
    /// <remarks>
    /// A range is materialised eagerly, so <c>Range(0, int.MaxValue, 1)</c> used to be an
    /// out-of-memory kill rather than an error the workflow author can read. The cap is set
    /// at 100M elements (≈400 MB) — high enough for a real long-running loop, low enough
    /// that a runaway range fails fast instead of taking the process with it. Cancellation is
    /// also polled while the array is filled, so a range already in flight can be stopped.
    /// </remarks>
    private const int MaxRangeCount = 100_000_000;

    // ── Compare ──

    /// <summary>
    /// Compare dispatcher: compares a and b with the named operator.
    /// Op codes per §十二-B: BEQ/BNE/BLT/BLE/BGT/BGE.
    /// </summary>
    /// <remarks>
    /// <para>Semantics that callers depend on:</para>
    /// <list type="bullet">
    /// <item>Integral operands compare exactly (no tolerance — relative tolerance on large
    /// integers can equate distinct values).</item>
    /// <item>Floating operands use a combined relative+absolute tolerance for equality to
    /// absorb rounding, but IEEE-754 specials are preserved: <c>Infinity == Infinity</c> is
    /// true and <c>NaN != NaN</c> is true (a tolerance test on NaN is false for both BEQ and
    /// BNE, which made BEQ(nan, nan) false *and* BNE(nan, nan) false).</item>
    /// <item>Mixed IConvertible operands (a string and a number, a char and its code point)
    /// never throw: a failed numeric conversion falls back to text/code-point comparison.
    /// Previously <c>Convert.ToDouble("hello")</c> escaped as FormatException from a
    /// comparison, which the backend reported as an execution failure.</item>
    /// <item><see cref="JsonElement"/> operands are unwrapped before comparison instead of
    /// comparing as opaque boxed structs.</item>
    /// </list>
    /// </remarks>
    public bool Compare(string op, object? a, object? b)
    {
        a = Unwrap(a);
        b = Unwrap(b);

        // Both integral: exact.
        if (TryGetIntegral(a, out var la) && TryGetIntegral(b, out var lb))
            return CompareOrdered(op, la.CompareTo(lb));

        // Both bool: equality only, ordering falls back to text.
        if (a is bool ba && b is bool bb)
            return CompareOrdered(op, ba.CompareTo(bb));

        // Both strings: numeric when both sides parse ("5" == "5.0"), else ordinal.
        if (a is string sa && b is string sb)
        {
            if (double.TryParse(sa, NumberStyles.Float, CultureInfo.InvariantCulture, out var da)
                && double.TryParse(sb, NumberStyles.Float, CultureInfo.InvariantCulture, out var db))
                return CompareFloating(op, da, db);
            return CompareOrdered(op, string.CompareOrdinal(sa, sb));
        }

        // Numeric (or char-as-code-point, or numeric string vs number).
        if (TryGetDouble(a, out var fa) && TryGetDouble(b, out var fb))
            return CompareFloating(op, fa, fb);

        // One side text, the other something else: compare their text forms. This is the
        // ("hello", 5) case — a false/true answer, never a throw.
        if (a is string || b is string)
            return CompareOrdered(op, string.CompareOrdinal(Text(a), Text(b)));

        // Non-numeric fallback — only equality makes sense.
        return op switch
        {
            "BEQ" => object.Equals(a, b),
            "BNE" => !object.Equals(a, b),
            _ => throw new InvalidOperationException(
                $"Compare op {op} requires comparable operands, got {Describe(a)} and {Describe(b)}"),
        };
    }

    // Strongly-typed Compare overloads: codegen binds these when both operand types are
    // statically known, which removes the boxing from the hot loop.
    public bool Compare(string op, int a, int b) => CompareOrdered(op, a.CompareTo(b));
    public bool Compare(string op, long a, long b) => CompareOrdered(op, a.CompareTo(b));
    public bool Compare(string op, double a, double b) => CompareFloating(op, a, b);
    public bool Compare(string op, float a, float b) => CompareFloating(op, a, b);
    public bool Compare(string op, string? a, string? b)
        => a is null || b is null
            ? op switch
            {
                "BEQ" => a is null && b is null,
                "BNE" => !(a is null && b is null),
                _ => CompareOrdered(op, string.CompareOrdinal(a, b)),
            }
            : Compare(op, (object)a, (object)b);
    public bool Compare(string op, bool a, bool b) => CompareOrdered(op, a.CompareTo(b));

    private bool CompareFloating(string op, double a, double b)
    {
        // NaN is unordered: every ordering comparison is false and equality is false,
        // which makes BNE true — the IEEE-754 contract workflows expect.
        if (double.IsNaN(a) || double.IsNaN(b))
            return op switch
            {
                "BEQ" => false,
                "BNE" => true,
                "BLT" or "BLE" or "BGT" or "BGE" => false,
                _ => throw new ArgumentException($"Unknown compare op: {op}", nameof(op)),
            };

        // Infinity: == is true, ordering is exact (Infinity - Infinity is NaN, so the
        // tolerance path must not be used for the equality check).
        if (double.IsInfinity(a) || double.IsInfinity(b))
            return CompareOrdered(op, a.CompareTo(b));

        double absDiff = Math.Abs(a - b);
        double tol = Math.Max(Math.Max(Math.Abs(a), Math.Abs(b)) * RelTol, AbsTol);
        return op switch
        {
            "BEQ" => absDiff <= tol,
            "BNE" => absDiff > tol,
            "BLT" => a < b,
            "BLE" => a <= b,
            "BGT" => a > b,
            "BGE" => a >= b,
            _ => throw new ArgumentException($"Unknown compare op: {op}", nameof(op)),
        };
    }

    private static bool CompareOrdered(string op, int cmp) => op switch
    {
        "BEQ" => cmp == 0,
        "BNE" => cmp != 0,
        "BLT" => cmp < 0,
        "BLE" => cmp <= 0,
        "BGT" => cmp > 0,
        "BGE" => cmp >= 0,
        _ => throw new ArgumentException($"Unknown compare op: {op}", nameof(op)),
    };

    private static object? Unwrap(object? value)
        => value is JsonElement { ValueKind: JsonValueKind.Number } je
            ? (je.TryGetInt64(out var l) ? l : je.GetDouble())
            : value is JsonElement { ValueKind: JsonValueKind.String } js
                ? js.GetString()
                : value is JsonElement { ValueKind: JsonValueKind.True }
                    ? true
                    : value is JsonElement { ValueKind: JsonValueKind.False }
                        ? false
                        : value is JsonElement { ValueKind: JsonValueKind.Null or JsonValueKind.Undefined }
                            ? null
                            : value;

    private static bool TryGetIntegral(object? value, out long result)
    {
        switch (value)
        {
            case int i: result = i; return true;
            case long l: result = l; return true;
            case short s: result = s; return true;
            case byte b: result = b; return true;
            case sbyte sb: result = sb; return true;
            case ushort us: result = us; return true;
            case uint ui: result = ui; return true;
            case ulong ul when ul <= long.MaxValue: result = (long)ul; return true;
            case char c: result = c; return true;
            default: result = 0; return false;
        }
    }

    private static bool TryGetDouble(object? value, out double result)
    {
        switch (value)
        {
            case double d: result = d; return true;
            case float f: result = f; return true;
            case decimal m: result = (double)m; return true;
            case int or long or short or byte or sbyte or ushort or uint or ulong:
                result = Convert.ToDouble(value, CultureInfo.InvariantCulture);
                return true;
            case char c: result = c; return true;
            case string s when double.TryParse(s, NumberStyles.Float, CultureInfo.InvariantCulture, out var parsed):
                result = parsed;
                return true;
            default: result = 0; return false;
        }
    }

    private static string Text(object? value) => value switch
    {
        null => string.Empty,
        IFormattable formattable => formattable.ToString(null, CultureInfo.InvariantCulture),
        _ => value.ToString() ?? string.Empty,
    };

    private static string Describe(object? value) => value?.GetType().Name ?? "null";

    // ── Add / Sub / Mul / Div / Mod ──
    //
    // Object overloads keep the historical "numeric dispatcher" shape for operands whose
    // type is only known at run time; the strongly-typed overloads are what codegen binds.

    /// <summary>Add dispatcher: adds two integers.</summary>
    public int Add(int a, int b) => a + b;

    /// <summary>Add dispatcher: adds two 64-bit integers.</summary>
    public long Add(long a, long b) => a + b;

    /// <summary>Add dispatcher: adds two doubles.</summary>
    public double Add(double a, double b) => a + b;

    /// <summary>Add dispatcher for run-time-typed operands.</summary>
    public object? Add(object? a, object? b) => Arithmetic(a, b, "Add", static (x, y) => x + y, static (x, y) => x + y);

    /// <summary>Sub dispatcher: subtracts two integers.</summary>
    public int Sub(int a, int b) => a - b;

    /// <summary>Sub dispatcher: subtracts two 64-bit integers.</summary>
    public long Sub(long a, long b) => a - b;

    /// <summary>Sub dispatcher: subtracts two doubles.</summary>
    public double Sub(double a, double b) => a - b;

    /// <summary>Sub dispatcher for run-time-typed operands.</summary>
    public object? Sub(object? a, object? b) => Arithmetic(a, b, "Sub", static (x, y) => x - y, static (x, y) => x - y);

    /// <summary>Mul dispatcher: multiplies two integers.</summary>
    public int Mul(int a, int b) => a * b;

    /// <summary>Mul dispatcher: multiplies two 64-bit integers.</summary>
    public long Mul(long a, long b) => a * b;

    /// <summary>Mul dispatcher: multiplies two doubles.</summary>
    public double Mul(double a, double b) => a * b;

    /// <summary>Mul dispatcher for run-time-typed operands.</summary>
    public object? Mul(object? a, object? b) => Arithmetic(a, b, "Mul", static (x, y) => x * y, static (x, y) => x * y);

    /// <summary>Div dispatcher: integer division of two integers.</summary>
    /// <exception cref="DivideByZeroException">The divisor is zero.</exception>
    public int Div(int a, int b) => b == 0
        ? throw new DivideByZeroException("Div by zero")
        : a / b;

    /// <summary>Div dispatcher: 64-bit integer division.</summary>
    public long Div(long a, long b) => b == 0
        ? throw new DivideByZeroException("Div by zero")
        : a / b;

    /// <summary>Div dispatcher: floating division (IEEE semantics: x/0 is ±Infinity).</summary>
    public double Div(double a, double b) => a / b;

    /// <summary>Div dispatcher for run-time-typed operands.</summary>
    public object? Div(object? a, object? b) => Arithmetic(a, b, "Div", static (x, y) => x / y, static (x, y) => x / y);

    /// <summary>Mod dispatcher: modulo of two integers.</summary>
    /// <exception cref="DivideByZeroException">The divisor is zero.</exception>
    public int Mod(int a, int b) => b == 0
        ? throw new DivideByZeroException("Mod by zero")
        : a % b;

    /// <summary>Mod dispatcher: 64-bit modulo.</summary>
    public long Mod(long a, long b) => b == 0
        ? throw new DivideByZeroException("Mod by zero")
        : a % b;

    /// <summary>Mod dispatcher: floating remainder.</summary>
    public double Mod(double a, double b) => a % b;

    /// <summary>Mod dispatcher for run-time-typed operands.</summary>
    public object? Mod(object? a, object? b) => Arithmetic(a, b, "Mod", static (x, y) => x % y, static (x, y) => x % y);

    /// <summary>
    /// Shared run-time-typed arithmetic: integral operands stay integral (so `Add(1, 2)`
    /// yields a boxed int, not 3.0), anything else goes through doubles.
    /// </summary>
    private static object? Arithmetic(
        object? a, object? b, string op, Func<int, int, int> intOp, Func<decimal, decimal, decimal> decOp)
    {
        a = Unwrap(a);
        b = Unwrap(b);
        if (TryGetIntegral(a, out var la) && TryGetIntegral(b, out var lb)
            && la is >= int.MinValue and <= int.MaxValue && lb is >= int.MinValue and <= int.MaxValue)
            return intOp((int)la, (int)lb);
        if (TryGetDouble(a, out var da) && TryGetDouble(b, out var db))
            return op switch
            {
                "Add" => da + db,
                "Sub" => da - db,
                "Mul" => da * db,
                "Div" => da / db,      // IEEE: x/0 is ±Infinity
                "Mod" => da % db,
                _ => throw new ArgumentException($"Unknown arithmetic op: {op}", nameof(op)),
            };
        throw new InvalidOperationException(
            $"{op} requires numeric operands, got {Describe(a)} and {Describe(b)}");
    }

    // ── StringConcat ──

    /// <summary>StringConcat dispatcher: concatenates N string arguments.</summary>
    public string StringConcat(params object?[] args)
    {
        if (args.Length == 0) return string.Empty;
        if (args.Length == 1) return Text(args[0]);
        var sb = new System.Text.StringBuilder();
        foreach (var arg in args) sb.Append(Text(arg));
        return sb.ToString();
    }

    /// <summary>Two-argument StringConcat: no params array, no allocation.</summary>
    public string StringConcat(object? a, object? b) => Text(a) + Text(b);

    /// <summary>Three-argument StringConcat: no params array, no allocation.</summary>
    public string StringConcat(object? a, object? b, object? c) => string.Concat(Text(a), Text(b), Text(c));

    // ── Range / Pause / ToBool ──

    /// <summary>
    /// Range producer: returns the integers in <c>[from, to)</c> stepping by <c>step</c>.
    /// §十二-F: returns a strongly-typed <c>int[]</c>, not a JsonElement, so forEach
    /// binds a real int element (zero boxing).
    /// </summary>
    /// <remarks>
    /// The length is computed up front so the array is allocated once; the previous
    /// <c>for (i = from; i &lt; to; i += step)</c> loop could never terminate (and could
    /// wrap to negative) when <c>from + step</c> overflowed. Cancellation and a size cap
    /// are checked before the allocation, so a runaway range fails fast instead of
    /// exhausting memory.
    /// </remarks>
    public int[] Range(int from, int to, int step)
    {
        if (step == 0) throw new ArgumentException("Range step must not be zero", nameof(step));

        long distance = step > 0 ? (long)to - from : (long)from - to;
        long stride = step > 0 ? step : -(long)step;
        if (distance <= 0) return Array.Empty<int>();

        long count = (distance + stride - 1) / stride;   // ceiling division
        if (count > MaxRangeCount)
            throw new InvalidOperationException(
                $"Range({from}, {to}, {step}) would produce {count} elements (limit {MaxRangeCount})");

        RunToken.ThrowIfCancellationRequested();

        var result = new int[count];
        for (int i = 0; i < result.Length; i++)
        {
            // Poll the token while filling: a 100M-element range spends ~100 ms here, and a
            // cancelled run must not have to wait for the whole array to be built.
            if ((i & 0xFFFFF) == 0) RunToken.ThrowIfCancellationRequested();
            result[i] = (int)(from + i * (long)step);
        }
        return result;
    }

    /// <summary>
    /// Pause: asynchronously delays the workflow, honouring the run's cancellation token.
    /// Codegen awaits this (see <see cref="Backend.CodegenBase.IsTaskReturning"/>).
    /// </summary>
    /// <remarks>
    /// The old implementation was <c>Thread.Sleep</c>: it blocked a thread-pool thread for
    /// the whole delay and ignored cancellation, so a paused workflow could neither be
    /// stopped promptly nor scale past the pool size.
    /// </remarks>
    public Task Pause(int milliseconds)
        => milliseconds <= 0 ? Task.CompletedTask : Task.Delay(milliseconds, RunToken);

    /// <summary>
    /// Converts a run-time-typed value to the bool a condition needs. Used by codegen where
    /// the static type is <c>object?</c> (CS0266 otherwise).
    /// </summary>
    public bool ToBool(object? value)
    {
        switch (value)
        {
            case null: return false;
            case bool b: return b;
            case string s:
                return bool.TryParse(s, out var parsed) ? parsed : s.Length > 0;
            case JsonElement je:
                return je.ValueKind switch
                {
                    JsonValueKind.True => true,
                    JsonValueKind.False or JsonValueKind.Null or JsonValueKind.Undefined => false,
                    JsonValueKind.Number => je.TryGetDouble(out var number) && number != 0,
                    JsonValueKind.String => (je.GetString()?.Length ?? 0) > 0,
                    JsonValueKind.Array => je.GetArrayLength() > 0,
                    JsonValueKind.Object => je.EnumerateObject().Any(),
                    _ => false,
                };
            case IConvertible convertible when TryGetDouble(convertible, out var number):
                return number != 0;
            default:
                return true;
        }
    }
}
