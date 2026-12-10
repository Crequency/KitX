using System.Text.Json;
using KitX.ToolKit.Contract;
using KitX.ToolKit.Contract.Declaration;
using KitX.ToolKit.Hosting;
using KitX.ToolKit.Run;
using KitX.ToolKit.Storage;
using KitX.WorkflowV6.Hosting;
using Microsoft.Extensions.DependencyInjection;
using Xunit;

namespace KitX.ToolKit.Test.Xunit;

/// <summary>
/// Storage hardening: a duplicated toolkit is a working copy, and no id can address a path outside
/// its own directory.
/// </summary>
/// <remarks>
/// <para><b>The duplicate defect.</b> <c>DuplicateToolkit</c> copied the config and nothing else, so the
/// copy listed correctly and then failed to mount with <c>workflow.file.missing</c>: its bindings
/// pointed at <c>workflows/*.kcs</c> that were never copied, and its card had no layout. A "copy" that
/// cannot run is worse than no copy button, because the failure appears at mount rather than at
/// duplicate time.</para>
/// <para><b>The path defect.</b> Ids become directory names in three stores. Each had its own rule or
/// none, and the rule that consulted <c>Path.GetInvalidFileNameChars</c> answered a different question
/// on Unix than on Windows. The shared guard is asserted through both consumers rather than in
/// isolation, because "the guard is right" and "the store uses it" are different facts.</para>
/// </remarks>
[Trait("Category", "Integration")]
public sealed class StorageHardeningTests : IDisposable
{
    private const string TkId = "tk-source";

    private readonly TempToolkitRoot _root = new();
    private readonly ServiceProvider _provider;

    public StorageHardeningTests()
    {
        _provider = new ServiceCollection()
            .AddKitXWorkflowV6()
            .AddKitXToolKit(_root.Root)
            .BuildServiceProvider();
    }

    public void Dispose()
    {
        _provider.Dispose();
        _root.Dispose();
    }

    private IToolkitService Service => _provider.GetRequiredService<IToolkitService>();
    private ToolkitStore Store => _provider.GetRequiredService<ToolkitStore>();

    private static Toolkit ToolkitWith(string id) => new()
    {
        Id = id,
        Meta = new ToolkitMeta { Name = id },
        Keys = [new KeyDeclaration("status", "string", KeyRole.Out)],
        Workflows = [new ToolkitWorkflow { Id = "wf", Name = "wf", File = "wf.kcs" }],
        Triggers =
        [
            new Trigger
            {
                Id = "run", Type = TriggerType.Manual,
                Bindings = [new TriggerBinding { Workflow = "wf" }],
            },
        ],
    };

    /// <summary>
    /// A duplicate carries the files its config points at, so the copy mounts on its own.
    /// </summary>
    [Fact]
    public void A_duplicate_is_mountable_because_its_workflows_came_with_it()
    {
        var toolkit = ToolkitWith(TkId);
        _root.Prepare(toolkit);
        Store.Save(toolkit);

        var copy = Service.DuplicateToolkit(TkId);
        var copyId = copy.GetId();

        Assert.NotEqual(TkId, copyId);

        // The declared relative path, not a hard-coded `workflows/` subdirectory: `File` is a path
        // relative to the toolkit directory and this fixture writes `wf.kcs` beside the config. The
        // copy has to reproduce whatever the config actually points at.
        Assert.True(File.Exists(Path.Combine(_root.Root, copyId, "wf.kcs")),
            "the copy has no workflow file, so it cannot mount");

        // The real assertion: it mounts. Everything above is a proxy for this one.
        Service.Mount(copyId);
        Assert.True(Service.IsMounted(copyId));

        Service.Unmount(copyId);
    }

    /// <summary>
    /// A duplicate does not inherit the source's runtime state.
    /// </summary>
    /// <remarks>
    /// The state file holds values that belong to an install, not to a configuration. Copying it would
    /// make a "fresh copy" arrive with the original's data, which is the one thing a duplicate must not
    /// do — and the config copy is what a user reads as "the same, minus what happened to it".
    /// </remarks>
    [Fact]
    public void A_duplicate_starts_with_no_values()
    {
        var toolkit = ToolkitWith(TkId);
        _root.Prepare(toolkit);
        Store.Save(toolkit);

        var sourceState = new ToolkitStateFile
        {
            State = LifecycleState.Enabled,
            Values = new Dictionary<string, JsonElement>(StringComparer.Ordinal)
            {
                ["status"] = JsonSerializer.SerializeToElement("from-the-source"),
            },
        };
        Store.SaveState(TkId, sourceState);

        var copy = Service.DuplicateToolkit(TkId);

        var statePath = Path.Combine(_root.Root, copy.GetId(), ToolkitStateFile.FileName);
        Assert.False(File.Exists(statePath), "a duplicate must not inherit the source's runtime state");

        Service.Mount(copy.GetId());
        Assert.False(_provider.GetRequiredService<Data.DataStore>()
            .TryGet($"{copy.GetId()}/status", out _));
        Service.Unmount(copy.GetId());
    }

    /// <summary>Creating a second toolkit with an existing id is refused, not an overwrite.</summary>
    [Fact]
    public void Creating_over_an_existing_id_is_refused()
    {
        var toolkit = ToolkitWith(TkId);

        // Create first: writing the workflow files would create the directory too, and the point of
        // this test is the store's check, not how the directory came to exist.
        Service.CreateToolkit(toolkit);

        var refused = Assert.Throws<ToolkitServiceException>(() => Service.CreateToolkit(toolkit));

        Assert.Equal(ToolkitServiceException.ExistsCode, refused.Code);
    }

    /// <summary>
    /// A display name with symbols is fine: the id is assigned before validation, so the name is never
    /// mistaken for a path segment.
    /// </summary>
    /// <remarks>
    /// This is the ordering fix in <c>ToolkitStore.Save</c>. Validation used to run before the id was
    /// assigned, so <c>GetId()</c> fell back to <see cref="ToolkitMeta.Name"/> and an ordinary name like
    /// "Book Scanner (v2)" was rejected as an illegal path segment — the id the store would have
    /// written was never the thing being checked.
    /// </remarks>
    [Theory]
    [InlineData("Book Scanner (v2)")]
    [InlineData("扫描本 2.0")]
    [InlineData("a:b")]
    public void A_display_name_with_symbols_still_creates(string name)
    {
        var toolkit = new Toolkit
        {
            Id = string.Empty,
            Meta = new ToolkitMeta { Name = name },
            Workflows = [new ToolkitWorkflow { Id = "wf", Name = "wf", File = "wf.kcs" }],
            Triggers =
            [
                new Trigger
                {
                    Id = "run", Type = TriggerType.Manual,
                    Bindings = [new TriggerBinding { Workflow = "wf" }],
                },
            ],
        };

        // The workflow file is written under the id the store will assign, which is not known until it
        // is assigned — so the save happens first, then the file.
        var saved = Service.CreateToolkit(toolkit);
        _root.Prepare(saved);

        Assert.True(ToolkitIdGuard.IsValidSegment(saved.GetId()));
        Assert.NotEqual(name, saved.GetId());
    }

    /// <summary>
    /// The layout store refuses an id that would escape the storage root.
    /// </summary>
    /// <remarks>
    /// <c>SurfaceStore.PathFor</c> used to be a bare <c>Path.Combine</c>, justified by "the compiler
    /// already rejected bad ids" — a claim about a different code path. The store is reachable through
    /// <c>ISurfaceStore</c> with whatever id a caller has.
    /// </remarks>
    [Theory]
    [InlineData("../outside")]
    [InlineData("..")]
    [InlineData("a/b")]
    [InlineData("a\\b")]
    [InlineData("")]
    public void The_layout_store_refuses_an_escaping_toolkit_id(string id)
    {
        var surfaces = _provider.GetRequiredService<ISurfaceStore>();

        // Load reports it as a refused document rather than throwing; Save refuses to write at all.
        var loaded = surfaces.Load(id);
        if (!string.IsNullOrWhiteSpace(id))
            Assert.False(loaded.Errors.Count == 0 && id.Contains(".."), "an escaping id must not load as a normal card");

        Assert.ThrowsAny<Exception>(() => surfaces.Save(id, Contract.Surface.SurfaceDocument.Empty));
    }

    /// <summary>
    /// The workflow file store resolves inside the toolkit's own directory and refuses to leave it.
    /// </summary>
    [Theory]
    [InlineData("../other/workflows/x.kcs")]
    [InlineData("../../etc/passwd.kcs")]
    [InlineData("/abs/path.kcs")]
    public void A_workflow_path_cannot_escape_the_toolkit_directory(string relative)
    {
        Assert.ThrowsAny<Exception>(() => ToolkitFileStore.Resolve(_root.Root, TkId, relative));
    }

    /// <summary>
    /// A declared workflow file that resolves into another toolkit is a compile error, not a silent
    /// cross-toolkit read.
    /// </summary>
    /// <remarks>
    /// The weaker check only asked whether the path stayed inside the <i>storage root</i>, so
    /// <c>../tk-source/workflows/wf.kcs</c> from another toolkit passed. That lets one ToolKit execute
    /// another's bundled code — the exact boundary the per-toolkit directory exists to draw.
    /// </remarks>
    [Fact]
    public void A_workflow_escaping_into_a_sibling_toolkit_is_a_compile_error()
    {
        var toolkit = new Toolkit
        {
            Id = "tk-sibling",
            Meta = new ToolkitMeta { Name = "tk-sibling" },
            Workflows =
            [
                new ToolkitWorkflow { Id = "wf", Name = "wf", File = $"../{TkId}/workflows/wf.kcs" },
            ],
            Triggers =
            [
                new Trigger
                {
                    Id = "run", Type = TriggerType.Manual,
                    Bindings = [new TriggerBinding { Workflow = "wf" }],
                },
            ],
        };

        _root.Prepare(ToolkitWith(TkId));
        Store.Save(toolkit);

        var diagnostics = Service.Validate("tk-sibling");

        Assert.Contains(diagnostics, d => d.Code == "workflow.file.outside-toolkit");
    }

    /// <summary>
    /// A directory the store cannot read is skipped, and the others are still listed.
    /// </summary>
    /// <remarks>
    /// <c>List</c> used to let one bad directory abort the scan, which showed the user an empty
    /// catalogue — a far worse outcome than one missing row, and one that names nothing.
    /// </remarks>
    [Fact]
    public void One_unreadable_directory_does_not_hide_the_others()
    {
        var toolkit = ToolkitWith(TkId);
        _root.Prepare(toolkit);
        Store.Save(toolkit);

        // A directory whose name is a legal segment but whose config is not readable as a toolkit.
        var broken = Path.Combine(_root.Root, "tk-broken");
        Directory.CreateDirectory(broken);
        File.WriteAllText(Path.Combine(broken, ToolkitStore.ConfigFileName), "{ not a config");

        var listed = Store.List();

        Assert.Contains(listed, t => t.GetId() == TkId);
    }
}
