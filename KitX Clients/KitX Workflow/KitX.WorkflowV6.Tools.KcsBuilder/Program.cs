using System.Text.Json;
using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Builtin;
using KitX.WorkflowV6.Lens.KsTextLens;
using KitX.WorkflowV6.Serialization;

// ─────────────────────────────────────────────────────────────────────────────
// KitX.WorkflowV6.Tools.KcsBuilder — KS script → v6 .kcs file converter.
//
// Reads a KScript (v6 indented grammar) source file (or inline text), parses it
// into a V6 Workflow IR via KsTextLens, serialises the IR via WorkflowSerializer,
// and writes a .kcs file (KcsFileFormat with IrVersion = "v6").
//
// The resulting .kcs can be placed in the Dashboard's Data/Workflows/ directory;
// the Dashboard will detect IrVersion="v6" and open it in the v6 editor.
//
// Usage:
//   --from-ks <ksFile> <outKcs> [name] [description] [--helpers <helpersJson>]
//       Reads KS source from <ksFile>, writes a v6 .kcs to <outKcs>. Helper
//       functions (needed when the script calls custom helpers) are loaded from a
//       JSON array file: [ { "Name": ..., "Parameters": [ { "Name", "Type" } ],
//       "ReturnType": ..., "Code": ... } ].
//
//   --from-ks-text "inline KS" <outKcs> [name] [--helpers <helpersJson>]
//       Parses the inline KS text argument directly (no input file needed).
//
//   --help
//       Prints this usage.
// ─────────────────────────────────────────────────────────────────────────────

if (args.Length == 0 || args[0] == "--help" || args[0] == "-h")
{
    PrintUsage();
    return args.Length == 0 ? 1 : 0;
}

return args[0] switch
{
    "--from-ks" => await RunFromKsFileAsync(args),
    "--from-ks-text" => await RunFromKsTextAsync(args),
    _ => UnknownArgument(args[0]),
};

static int UnknownArgument(string arg)
{
    Console.Error.WriteLine($"Unknown argument: {arg}");
    PrintUsage();
    return 1;
}

// ─────────────────────────────────────────────────────────────────────────────

static void PrintUsage()
{
    Console.WriteLine("""
        KitX.WorkflowV6.Tools.KcsBuilder — KS script → v6 .kcs file converter

        Usage:
          --from-ks <ksFile> <outKcs> [name] [description] [--helpers <jsonFile>]
              Reads KS source from <ksFile>, writes a v6 .kcs to <outKcs>.

          --from-ks-text "inline KS" <outKcs> [name] [--helpers <jsonFile>]
              Parses the inline KS text argument directly.

          --helpers <jsonFile>
              Optional (appended to either mode): helper-function JSON array file.

          --help
              Prints this usage.
        """);
}

static async Task<int> RunFromKsFileAsync(string[] args)
{
    if (args.Length < 3)
    {
        Console.Error.WriteLine("Usage: --from-ks <ksFile> <outKcs> [name] [description] [--helpers <jsonFile>]");
        return 1;
    }
    var ksPath = args[1];
    var outPath = args[2];
    // Option/positional parsing starts AFTER the two required arguments: the old code
    // read args[3] as the name unconditionally and started the --helpers scan at args[4],
    // so `--from-ks in.ks out.kcs --helpers h.json` silently used "--helpers" as the name
    // and dropped the helper file.
    var opts = ParseTrailingOptions(args, 3, maxPositionals: 2);
    if (opts.Error is not null)
    {
        Console.Error.WriteLine($"Error: {opts.Error}");
        return 1;
    }
    var name = opts.Positionals.Count > 0 ? opts.Positionals[0] : Path.GetFileNameWithoutExtension(ksPath);
    var desc = opts.Positionals.Count > 1 ? opts.Positionals[1] : "";
    var helpers = LoadHelpers(opts.HelpersPath);
    if (helpers is null) return 1;

    if (!File.Exists(ksPath))
    {
        Console.Error.WriteLine($"Error: KS file not found: {ksPath}");
        return 1;
    }
    var ksSource = await File.ReadAllTextAsync(ksPath);
    return await BuildAndWriteAsync(ksSource, outPath, name, desc, helpers);
}

static async Task<int> RunFromKsTextAsync(string[] args)
{
    if (args.Length < 3)
    {
        Console.Error.WriteLine("Usage: --from-ks-text \"inline KS\" <outKcs> [name] [--helpers <jsonFile>]");
        return 1;
    }
    var ksSource = args[1];
    var outPath = args[2];
    var opts = ParseTrailingOptions(args, 3, maxPositionals: 1);
    if (opts.Error is not null)
    {
        Console.Error.WriteLine($"Error: {opts.Error}");
        return 1;
    }
    var name = opts.Positionals.Count > 0 ? opts.Positionals[0] : "Inline Workflow";
    var helpers = LoadHelpers(opts.HelpersPath);
    if (helpers is null) return 1;
    return await BuildAndWriteAsync(ksSource, outPath, name, "", helpers);
}

/// <summary>
/// Parses the positional [name] / [description] arguments and the <c>--helpers</c>
/// option that follow the two required arguments. Every unrecognised <c>--flag</c> is an
/// error (never silently swallowed as a name/description).
/// </summary>
static (List<string> Positionals, string? HelpersPath, string? Error) ParseTrailingOptions(
    string[] args, int start, int maxPositionals)
{
    var positionals = new List<string>();
    string? helpersPath = null;
    for (int i = start; i < args.Length; i++)
    {
        var arg = args[i];
        if (arg == "--helpers")
        {
            if (i + 1 >= args.Length) return (positionals, null, "--helpers requires a JSON file path");
            helpersPath = args[++i];
            continue;
        }
        if (arg.StartsWith("--", StringComparison.Ordinal))
            return (positionals, null, $"unknown option '{arg}'");
        if (positionals.Count >= maxPositionals)
            return (positionals, null, $"unexpected argument '{arg}'");
        positionals.Add(arg);
    }
    return (positionals, helpersPath, null);
}

/// <summary>
/// Loads the helper-function array from the optional <c>--helpers</c> JSON file.
/// Returns null when the file is missing or malformed (the caller exits non-zero).
/// </summary>
static List<HelperFunction>? LoadHelpers(string? path)
{
    if (path is null) return [];

    if (!File.Exists(path))
    {
        Console.Error.WriteLine($"Error: helpers JSON file not found: {path}");
        return null;
    }
    try
    {
        var json = File.ReadAllText(path);
        var helpers = JsonSerializer.Deserialize<List<HelperFunction>>(json) ?? [];
        Console.WriteLine($"Loaded {helpers.Count} helper function(s) from {path}");
        return helpers;
    }
    catch (Exception ex)
    {
        Console.Error.WriteLine($"Error parsing helpers JSON: {ex.Message}");
        return null;
    }
}

static async Task<int> BuildAndWriteAsync(
    string ksSource, string outPath, string name, string desc, List<HelperFunction> helpers)
{
    try
    {
        // 1. Parse KS → V6 Workflow IR (with helpers when provided). Discover the
        // ToolKit assembly too so host-side Bench builtins (Ui*/DataStore*/BenchIn/
        // BenchOut) resolve at parse time. The anchor type is the one public type in that
        // assembly — it is public only because generated workflow code derives from it —
        // so it is also the only one this tool is allowed to name.
        var registry = BuiltinFunctionRegistry.Discover(
            typeof(BuiltinFunctionRegistry).Assembly,
            typeof(KitX.ToolKit.Builtin.ToolKitExecutionGlobals).Assembly);
        var ksTextLens = new KsTextLens(registry);
        var ir = ksTextLens.Parse(ksSource, helpers);

        // 2. Serialize IR via V6 WorkflowSerializer and build the .kcs envelope.
        var kcs = new KcsFileFormat
        {
            // Use the output file name (without extension) as the Id, so the .kcs
            // filename matches the internal Id.
            Id = Guid.TryParse(Path.GetFileNameWithoutExtension(outPath), out var g)
                ? g.ToString()
                : Guid.NewGuid().ToString(),
            Name = name,
            Description = desc,
            Author = "",
            CreatedTime = DateTime.UtcNow,
            LastModifiedTime = DateTime.UtcNow,
            VariableConstants = new Dictionary<string, object?>(),
            IrData = WorkflowSerializer.Serialize(ir),
            IrVersion = "v6",
        };

        // 3. Write through the shared atomic writer (size cap + unique temp + fsync).
        await KcsFileIo.WriteKcsAsync(outPath, kcs);

        Console.WriteLine($"✅ Wrote v6 .kcs: {outPath}");
        Console.WriteLine($"   Name: {name}");
        Console.WriteLine($"   IR: {ir.Body.Length} top-level statement(s), {ir.Constants.Count} const(s), {ir.GlobalVars.Count} var(s)");
        return 0;
    }
    catch (Exception ex)
    {
        Console.Error.WriteLine($"Error: {ex.Message}");
        if (ex.InnerException != null)
            Console.Error.WriteLine($"  Inner: {ex.InnerException.Message}");
        return 1;
    }
}