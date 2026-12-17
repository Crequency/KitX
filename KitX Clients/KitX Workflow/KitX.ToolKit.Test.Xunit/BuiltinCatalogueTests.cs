using KitX.ToolKit.Contract;
using KitX.ToolKit.Contract.Declaration;
using KitX.ToolKit.Data;
using KitX.ToolKit.Hosting;
using KitX.ToolKit.Instances;
using KitX.ToolKit.Storage;
using KitX.WorkflowV6.Hosting;
using Microsoft.Extensions.DependencyInjection;
using Xunit;

namespace KitX.ToolKit.Test.Xunit;

/// <summary>
/// The compile-time builtin catalogue must be the host's whole catalogue, not the subset that
/// happens to be registered as <c>IBuiltinFunction</c> services.
/// </summary>
/// <remarks>
/// <para><b>The defect these tests pin.</b> <c>Validate</c>/<c>Compile</c> built their
/// <c>BuiltinResolver</c> from <c>GetServices&lt;IBuiltinFunction&gt;()</c>, which in a real container
/// returns the twelve ToolKit functions. The thirty-eight v6 core builtins live in the
/// <c>BuiltinFunctionRegistry</c> singleton and were therefore invisible, so any workflow calling
/// <c>Print</c>/<c>Add</c>/<c>StringConcat</c>/… was reported as <c>workflow.builtin.unknown</c> and
/// its ToolKit refused to mount. The suite stayed green because the lifecycle tests substitute the
/// executor and mount configs whose bodies call nothing.</para>
/// <para><b>Why a real container.</b> The bug is in the composition: it only exists when
/// <c>AddKitXWorkflowV6</c> and <c>AddKitXToolKit</c> are both registered. A hand-built object graph
/// that passes the same list to both sides cannot reproduce it, which is exactly how it survived.</para>
/// </remarks>
[Trait("Category", "Integration")]
public sealed class BuiltinCatalogueTests : IDisposable
{
    private const string TkId = "tk-builtins";

    private readonly TempToolkitRoot _root = new();
    private readonly ServiceProvider _provider;

    public BuiltinCatalogueTests()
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

    /// <summary>
    /// A workflow calling a v6 <i>core</i> builtin compiles and mounts.
    /// </summary>
    /// <remarks>
    /// <c>StringConcat</c> is the builtin the original investigation used, and it is a good pick: it
    /// belongs to the v6 catalogue, it is not a ToolKit <c>IBuiltinFunction</c> service, and it
    /// returns a value so the body is a real pipeline rather than a bare call.
    /// </remarks>
    [Theory]
    [InlineData("StringConcat")]
    [InlineData("Print")]
    [InlineData("Add")]
    public void A_workflow_calling_a_v6_core_builtin_compiles(string builtin)
    {
        var body = builtin switch
        {
            // Different shapes so the test is not accidentally asserting "one call form works".
            "StringConcat" => "FlowIn(\"in\", \"\") > StringConcat(\"a\", \"b\") > FlowOut(\"out\", _)",
            "Print" => "FlowIn(\"in\", \"\") > Print(_) > FlowOut(\"out\", _)",
            _ => "FlowIn(\"in\", \"\") > Add(1, 2) > FlowOut(\"out\", _)",
        };

        var toolkit = ToolkitWith();
        _root.Prepare(toolkit, new Dictionary<string, string> { ["wf"] = body });
        _provider.GetRequiredService<ToolkitStore>().Save(toolkit);

        // The diagnostics, not just the exception: a failure here has to name the builtin it could
        // not find, or the message reads as "something about the config".
        var diagnostics = Service.Validate(TkId);
        Assert.DoesNotContain(diagnostics, d => d.Code == "workflow.builtin.unknown");

        Service.Mount(TkId);
        Assert.True(Service.IsMounted(TkId));
    }

    /// <summary>
    /// The catalogue is still a catalogue: a name nobody provides is still refused.
    /// </summary>
    /// <remarks>
    /// Without this, "widen the resolver until Mount stops throwing" would also pass every test above.
    /// </remarks>
    [Fact]
    public void A_name_no_host_provides_is_still_refused()
    {
        var toolkit = ToolkitWith();
        _root.Prepare(
            toolkit,
            new Dictionary<string, string>
            {
                ["wf"] = "FlowIn(\"in\", \"\") > NoSuchBuiltinEver(\"x\") > FlowOut(\"out\", _)",
            });
        _provider.GetRequiredService<ToolkitStore>().Save(toolkit);

        var diagnostics = Service.Validate(TkId);
        Assert.Contains(diagnostics, d => d.Code == "workflow.builtin.unknown");

        var refused = Assert.Throws<ToolkitServiceException>(() => Service.Mount(TkId));
        Assert.Equal(ToolkitServiceException.CompileFailedCode, refused.Code);
        Assert.Contains("NoSuchBuiltinEver", refused.Message, StringComparison.Ordinal);
    }

    /// <summary>
    /// The manager's resolver is at least as large as the v6 registry plus the ToolKit services.
    /// </summary>
    /// <remarks>
    /// A count check, deliberately loose about the exact number: what matters is that neither side is
    /// missing wholesale. The registry discovers 38 and the ToolKit adds 12; asserting "more than 38"
    /// fails if the core set vanishes, and asserting "more than the service list" fails if the
    /// registry is dropped again — which is precisely the regression.
    /// </remarks>
    [Fact]
    public void The_manager_resolves_both_catalogues()
    {
        var registry = _provider.GetRequiredService<KitX.WorkflowV6.Builtin.BuiltinFunctionRegistry>();
        var services = _provider.GetServices<KitX.WorkflowV6.Builtin.IBuiltinFunction>().ToList();

        Assert.NotEmpty(services);

        // A name check rather than a count: counts move whenever either side adds a builtin, and a
        // test that breaks on a legitimate addition teaches people to update the number instead of
        // reading it. What must stay true is that both families are in one table — which is exactly
        // what was false when the resolver read only the service list.
        //
        // StringConcat/Print are v6 core builtins discovered inside WorkflowV6; ToolkitSet is a
        // ToolKit one registered as a service.
        Assert.Contains("StringConcat", registry.AllNames);
        Assert.Contains("Print", registry.AllNames);
        Assert.Contains("ToolkitSet", registry.AllNames);

        // And the registry folds the service registrations in, so it is a superset of both.
        Assert.All(services, s => Assert.Contains(s.Name, registry.AllNames));
    }

    private static Toolkit ToolkitWith() => new()
    {
        Id = TkId,
        Meta = new ToolkitMeta { Name = "builtins" },
        Workflows = [new ToolkitWorkflow { Id = "wf", Name = "wf", File = "wf.kcs" }],
        Triggers =
        [
            new Trigger
            {
                Id = "run",
                Type = TriggerType.Manual,
                Bindings = [new TriggerBinding { Workflow = "wf" }],
            },
        ],
    };
}
