using KitX.Console.Node;

namespace KitX.Console.App;

/// <summary>Command line of the Console startup page. No machine-specific path is compiled in.</summary>
public sealed record AppCli
{
    public static AppCli Default { get; } = new();

    public static AppCli? Current { get; set; }

    /// <summary>Explicit --node value (may be relative to the current directory).</summary>
    public string? NodePath { get; init; }

    /// <summary>Set only by the explicit --dev-test-identity flag; null means the default u-local identity.</summary>
    public string? DevTestIdentityLabel { get; init; }

    /// <summary>Gated test-only opt-in: add --with-scenario-providers + --grant-resource media:image/* to the Node args.</summary>
    public bool DevTestScenarios { get; init; }

    /// <summary>Gated test-only opt-in for default u-local: add --with-scenario-providers only (no test identity/resource grant).</summary>
    public bool WithTestScenarios { get; init; }

    /// <summary>Headless startup flow (no window) for automated smoke.</summary>
    public bool Probe { get; init; }

    /// <summary>Headless real-Node approval flow (requires KITX_CONSOLE_SMOKE=1): run.start → pending → deny.</summary>
    public bool ProbeApproval { get; init; }

    /// <summary>Headless real-Node approval APPROVE flow (dev-test identity + KITX_CONSOLE_SMOKE=1): records the actual outcome.</summary>
    public bool ProbeApprovalApprove { get; init; }

    /// <summary>Headless real-Node run.authorize → approve → success probe (default u-local, KITX_CONSOLE_SMOKE=1).</summary>
    public bool ProbeApprovalAuthorize { get; init; }

    /// <summary>Headless real-Node workflow probe (validate -> run kind=workflow -> succeeded -> trace; gated).</summary>
    public bool ProbeWorkflow { get; init; }

    /// <summary>Headless real-Node scenario-wallpaper workflow approval probe (needs dev-test identity + scenarios).</summary>
    public bool ProbeWorkflowApproval { get; init; }

    /// <summary>Headless real-Node scenario-wallpaper workflow pending-cancel probe (needs dev-test identity + scenarios).</summary>
    public bool ProbeWorkflowCancel { get; init; }

    /// <summary>Headless real-Node default u-local system-info plan-consent probe (KITX_CONSOLE_SMOKE=1).</summary>
    public bool ProbeWorkflowPlan { get; init; }

    /// <summary>Headless real-Node default u-local scenario-wallpaper plan-consent + gated run.authorize probe (KITX_CONSOLE_SMOKE=1 + --with-test-scenarios).</summary>
    public bool ProbeWorkflowPlanApproval { get; init; }

    /// <summary>Headless real-Node default u-local negative: tampered planDigest must be authorization_plan_mismatch.</summary>
    public bool ProbeWorkflowWrongDigest { get; init; }

    /// <summary>--probe-expect denied|succeeded: explicitly assert the system.info invoke outcome (optional).</summary>
    public string? ProbeExpect { get; init; }

    /// <summary>KITX_CONSOLE_SMOKE=1 is required before any --auto-* smoke flag is accepted.</summary>
    public const string SmokeGateVariable = "KITX_CONSOLE_SMOKE";

    public static bool SmokeGateEnabled =>
        string.Equals(Environment.GetEnvironmentVariable(SmokeGateVariable)?.Trim(), "1", StringComparison.Ordinal);

    /// <summary>Close the window after this many milliseconds (short UI smoke only).</summary>
    public int? AutoCloseMs { get; init; }

    /// <summary>After a successful connect, invoke kitx.system.info@1 once (UI smoke convenience).</summary>
    public bool AutoInvoke { get; init; }

    /// <summary>Short UI smoke: after connect, visit grants / approvals / agentrun / audit / invocations pages via the UI path.</summary>
    public bool AutoPages { get; init; }

    /// <summary>Short UI smoke: after connect, open Agent run page and start a run through the UI handler, then wait for terminal.</summary>
    public bool AutoAgent { get; init; }

    /// <summary>Short UI smoke (real Node, default u-local): approval card through the existing approvals page handlers, then deny.</summary>
    public bool AutoApproval { get; init; }

    /// <summary>Short UI smoke (real Node, default u-local): authorize-this-run-and-approve via the approval page handlers.</summary>
    public bool AutoApprovalAuthorize { get; init; }

    /// <summary>Short UI smoke (gated): drive the Workflow page (validate/run/status/trace) through its handlers.</summary>
    public bool AutoWorkflow { get; init; }

    /// <summary>Short UI smoke (gated): real scenario-wallpaper workflow approval via Workflow + Approvals handlers.</summary>
    public bool AutoWorkflowApproval { get; init; }

    /// <summary>Short UI smoke (gated): default u-local production plan consent on the Workflow page (system-info).</summary>
    public bool AutoWorkflowPlan { get; init; }

    /// <summary>Short UI smoke (gated): default u-local production plan consent + gated run.authorize scenario-wallpaper.</summary>
    public bool AutoWorkflowPlanApproval { get; init; }

    /// <summary>Short UI smoke (gated): real Node wrong-planDigest negative through the Workflow Run handler.</summary>
    public bool AutoWorkflowPlanBadDigest { get; init; }

    public bool ShowHelp { get; init; }

    public bool UsesDevTestIdentity => !string.IsNullOrWhiteSpace(DevTestIdentityLabel);

    /// <summary>--node wins over KITX_NODE_PATH; relative values resolve against the process working directory.</summary>
    public string? ResolveNodePath()
    {
        var raw = NodePath;
        if (string.IsNullOrWhiteSpace(raw))
            raw = Environment.GetEnvironmentVariable("KITX_NODE_PATH");
        if (string.IsNullOrWhiteSpace(raw))
            return null;

        try
        {
            return Path.GetFullPath(raw.Trim());
        }
        catch
        {
            return raw.Trim();
        }
    }

    public NodeIpcOptions CreateNodeOptions(string executablePath)
    {
        var arguments = new List<string>();
        if (UsesDevTestIdentity)
        {
            arguments.Add("--identity");
            arguments.Add(DevTestIdentityLabel!);
        }
        if (DevTestScenarios || WithTestScenarios)
        {
            // Gated test-only opt-in: register the testOnly scenario providers. Never passed
            // by default / production. --dev-test-scenarios additionally adds the narrow test
            // resource grant its identity wildcard uses; --with-test-scenarios (u-local) does
            // NOT add any grant — the authorizationPlan digest is the only consent/grant path.
            arguments.Add("--with-scenario-providers");
        }
        if (DevTestScenarios)
        {
            arguments.Add("--grant-resource");
            arguments.Add("media:image/*");
        }
        return NodeIpcOptions.ForKitxNode(executablePath, arguments);
    }

    public static AppCli Parse(string[] args)
    {
        string? nodePath = null;
        string? devLabel = null;
        var devTestScenarios = false;
        var withTestScenarios = false;
        var probe = false;
        var probeApproval = false;
        var probeApprovalApprove = false;
        var probeApprovalAuthorize = false;
        var probeWorkflow = false;
        var probeWorkflowApproval = false;
        var probeWorkflowCancel = false;
        var probeWorkflowPlan = false;
        var probeWorkflowPlanApproval = false;
        var probeWorkflowWrongDigest = false;
        int? autoCloseMs = null;
        var autoInvoke = false;
        var autoPages = false;
        var autoAgent = false;
        var autoApproval = false;
        var autoApprovalAuthorize = false;
        var autoWorkflow = false;
        var autoWorkflowApproval = false;
        var autoWorkflowPlan = false;
        var autoWorkflowPlanApproval = false;
        var autoWorkflowPlanBadDigest = false;
        var help = false;
        string? probeExpect = null;

        for (var index = 0; index < args.Length; index++)
        {
            switch (args[index])
            {
                case "--node":
                    nodePath = NextValue(args, ref index, "--node");
                    break;
                case "--dev-test-identity":
                    devLabel = NextValue(args, ref index, "--dev-test-identity");
                    break;
                case "--dev-test-scenarios":
                    devTestScenarios = true;
                    break;
                case "--with-test-scenarios":
                    withTestScenarios = true;
                    break;
                case "--probe":
                    probe = true;
                    break;
                case "--probe-approval":
                    probeApproval = true;
                    break;
                case "--probe-approval-approve":
                    probeApprovalApprove = true;
                    break;
                case "--probe-approval-authorize":
                    probeApprovalAuthorize = true;
                    break;
                case "--probe-workflow":
                    probeWorkflow = true;
                    break;
                case "--probe-workflow-approval":
                    probeWorkflowApproval = true;
                    break;
                case "--probe-workflow-cancel":
                    probeWorkflowCancel = true;
                    break;
                case "--probe-workflow-plan":
                    probeWorkflowPlan = true;
                    break;
                case "--probe-workflow-plan-approval":
                    probeWorkflowPlanApproval = true;
                    break;
                case "--probe-workflow-wrong-digest":
                    probeWorkflowWrongDigest = true;
                    break;
                case "--probe-expect":
                    probeExpect = NextValue(args, ref index, "--probe-expect");
                    if (probeExpect is not ("denied" or "succeeded"))
                        throw new ArgumentException("--probe-expect must be denied or succeeded.");
                    break;
                case "--auto-invoke":
                    autoInvoke = true;
                    break;
                case "--auto-pages":
                    autoPages = true;
                    break;
                case "--auto-agent":
                    autoAgent = true;
                    break;
                case "--auto-approval":
                    autoApproval = true;
                    break;
                case "--auto-approval-authorize":
                    autoApprovalAuthorize = true;
                    break;
                case "--auto-workflow":
                    autoWorkflow = true;
                    break;
                case "--auto-workflow-approval":
                    autoWorkflowApproval = true;
                    break;
                case "--auto-workflow-plan":
                    autoWorkflowPlan = true;
                    break;
                case "--auto-workflow-plan-approval":
                    autoWorkflowPlanApproval = true;
                    break;
                case "--auto-workflow-plan-bad-digest":
                    autoWorkflowPlanBadDigest = true;
                    break;
                case "--auto-close-ms":
                    var value = NextValue(args, ref index, "--auto-close-ms");
                    if (!int.TryParse(value, out var milliseconds) || milliseconds < 100)
                        throw new ArgumentException("--auto-close-ms must be an integer >= 100.");
                    autoCloseMs = milliseconds;
                    break;
                case "--help":
                case "-h":
                    help = true;
                    break;
                default:
                    throw new ArgumentException("Unknown argument: " + args[index]);
            }
        }

        if (probeExpect is not null && !probe)
            throw new ArgumentException("--probe-expect requires --probe.");
        if (probeApproval && probe)
            throw new ArgumentException("--probe-approval cannot be combined with --probe.");
        if (probeApproval && !SmokeGateEnabled)
            throw new ArgumentException("--probe-approval requires environment variable " + SmokeGateVariable + "=1 (test / smoke only).");
        if (probeApprovalApprove && !SmokeGateEnabled)
            throw new ArgumentException("--probe-approval-approve requires environment variable " + SmokeGateVariable + "=1 (test / smoke only).");
        if (probeApprovalApprove && (probe || probeApproval))
            throw new ArgumentException("--probe-approval-approve cannot be combined with --probe or --probe-approval.");
        if (probeApprovalApprove && string.IsNullOrWhiteSpace(devLabel))
            throw new ArgumentException("--probe-approval-approve requires --dev-test-identity <label>.");
        if (devTestScenarios && !SmokeGateEnabled)
            throw new ArgumentException("--dev-test-scenarios requires environment variable " + SmokeGateVariable + "=1 (test / smoke only).");
        if (devTestScenarios && string.IsNullOrWhiteSpace(devLabel))
            throw new ArgumentException("--dev-test-scenarios requires --dev-test-identity <label> (dev-test only).");
        if (withTestScenarios && !SmokeGateEnabled)
            throw new ArgumentException("--with-test-scenarios requires environment variable " + SmokeGateVariable + "=1 (test / smoke only).");
        if (probeWorkflow && !SmokeGateEnabled)
            throw new ArgumentException("--probe-workflow requires environment variable " + SmokeGateVariable + "=1 (test / smoke only).");
        if (probeWorkflow && (probe || probeApproval || probeApprovalApprove || probeApprovalAuthorize))
            throw new ArgumentException("--probe-workflow cannot be combined with --probe or another --probe-approval* flag.");
        if (probeWorkflowApproval && !SmokeGateEnabled)
            throw new ArgumentException("--probe-workflow-approval requires environment variable " + SmokeGateVariable + "=1 (test / smoke only).");
        if (probeWorkflowApproval && (probe || probeApproval || probeApprovalApprove || probeApprovalAuthorize || probeWorkflow))
            throw new ArgumentException("--probe-workflow-approval cannot be combined with another probe.");
        if (probeWorkflowApproval && (string.IsNullOrWhiteSpace(devLabel) || !devTestScenarios))
            throw new ArgumentException("--probe-workflow-approval requires --dev-test-identity <label> and --dev-test-scenarios.");
        if (probeWorkflowCancel && !SmokeGateEnabled)
            throw new ArgumentException("--probe-workflow-cancel requires environment variable " + SmokeGateVariable + "=1 (test / smoke only).");
        if (probeWorkflowCancel && (probe || probeApproval || probeApprovalApprove || probeApprovalAuthorize || probeWorkflow || probeWorkflowApproval))
            throw new ArgumentException("--probe-workflow-cancel cannot be combined with another probe.");
        if (probeWorkflowCancel && (string.IsNullOrWhiteSpace(devLabel) || !devTestScenarios))
            throw new ArgumentException("--probe-workflow-cancel requires --dev-test-identity <label> and --dev-test-scenarios.");
        if (probeWorkflowPlan && !SmokeGateEnabled)
            throw new ArgumentException("--probe-workflow-plan requires environment variable " + SmokeGateVariable + "=1 (test / smoke only).");
        if (probeWorkflowPlan && (probe || probeApproval || probeApprovalApprove || probeApprovalAuthorize || probeWorkflow || probeWorkflowApproval || probeWorkflowCancel || probeWorkflowPlanApproval))
            throw new ArgumentException("--probe-workflow-plan cannot be combined with another probe.");
        if (probeWorkflowPlan && !string.IsNullOrWhiteSpace(devLabel))
            throw new ArgumentException("--probe-workflow-plan requires default u-local identity (do not pass --dev-test-identity).");
        if (probeWorkflowPlanApproval && !SmokeGateEnabled)
            throw new ArgumentException("--probe-workflow-plan-approval requires environment variable " + SmokeGateVariable + "=1 (test / smoke only).");
        if (probeWorkflowPlanApproval && (probe || probeApproval || probeApprovalApprove || probeApprovalAuthorize || probeWorkflow || probeWorkflowApproval || probeWorkflowCancel || probeWorkflowPlan))
            throw new ArgumentException("--probe-workflow-plan-approval cannot be combined with another probe.");
        if (probeWorkflowPlanApproval && !string.IsNullOrWhiteSpace(devLabel))
            throw new ArgumentException("--probe-workflow-plan-approval requires default u-local identity (do not pass --dev-test-identity).");
        if (probeWorkflowPlanApproval && !withTestScenarios)
            throw new ArgumentException("--probe-workflow-plan-approval requires --with-test-scenarios (testOnly scenario providers, env-gated).");
        if (probeWorkflowWrongDigest && !SmokeGateEnabled)
            throw new ArgumentException("--probe-workflow-wrong-digest requires environment variable " + SmokeGateVariable + "=1 (test / smoke only).");
        if (probeWorkflowWrongDigest && (probe || probeApproval || probeApprovalApprove || probeApprovalAuthorize || probeWorkflow || probeWorkflowApproval || probeWorkflowCancel || probeWorkflowPlan || probeWorkflowPlanApproval))
            throw new ArgumentException("--probe-workflow-wrong-digest cannot be combined with another probe.");
        if (probeWorkflowWrongDigest && !string.IsNullOrWhiteSpace(devLabel))
            throw new ArgumentException("--probe-workflow-wrong-digest requires default u-local identity (do not pass --dev-test-identity).");
        if (autoWorkflowPlan && !string.IsNullOrWhiteSpace(devLabel))
            throw new ArgumentException("--auto-workflow-plan requires default u-local identity (do not pass --dev-test-identity).");
        if (autoWorkflowPlanApproval && !string.IsNullOrWhiteSpace(devLabel))
            throw new ArgumentException("--auto-workflow-plan-approval requires default u-local identity (do not pass --dev-test-identity).");
        if (autoWorkflowPlanApproval && !withTestScenarios)
            throw new ArgumentException("--auto-workflow-plan-approval requires --with-test-scenarios (testOnly scenario providers, env-gated).");
        if (autoWorkflowPlanBadDigest && !string.IsNullOrWhiteSpace(devLabel))
            throw new ArgumentException("--auto-workflow-plan-bad-digest requires default u-local identity (do not pass --dev-test-identity).");
        if (autoWorkflowPlanBadDigest && (probe || probeApproval || probeApprovalApprove || probeApprovalAuthorize || probeWorkflow || probeWorkflowApproval || probeWorkflowCancel || probeWorkflowPlan || probeWorkflowPlanApproval || probeWorkflowWrongDigest))
            throw new ArgumentException("--auto-workflow-plan-bad-digest cannot be combined with a probe.");
        if (autoWorkflowPlanBadDigest && (autoInvoke || autoPages || autoAgent || autoApproval || autoApprovalAuthorize || autoWorkflow || autoWorkflowApproval || autoWorkflowPlan || autoWorkflowPlanApproval))
            throw new ArgumentException("--auto-workflow-plan-bad-digest cannot be combined with another auto action flag.");
        if (autoWorkflowApproval && (string.IsNullOrWhiteSpace(devLabel) || !devTestScenarios))
            throw new ArgumentException("--auto-workflow-approval requires --dev-test-identity <label> and --dev-test-scenarios.");
        if (probeApprovalAuthorize && !SmokeGateEnabled)
            throw new ArgumentException("--probe-approval-authorize requires environment variable " + SmokeGateVariable + "=1 (test / smoke only).");
        if (probeApprovalAuthorize && (probe || probeApproval || probeApprovalApprove))
            throw new ArgumentException("--probe-approval-authorize cannot be combined with --probe, --probe-approval or --probe-approval-approve.");
        if (probeApprovalAuthorize && !string.IsNullOrWhiteSpace(devLabel))
            throw new ArgumentException("--probe-approval-authorize requires default u-local identity (do not pass --dev-test-identity).");
        if ((autoCloseMs is not null || autoInvoke || autoPages || autoAgent || autoApproval || autoApprovalAuthorize || autoWorkflow || autoWorkflowApproval || autoWorkflowPlan || autoWorkflowPlanApproval || autoWorkflowPlanBadDigest) && !SmokeGateEnabled)
            throw new ArgumentException("--auto-* flags require environment variable " + SmokeGateVariable + "=1 (test / smoke only).");

        return new AppCli
        {
            NodePath = nodePath,
            DevTestIdentityLabel = devLabel,
            DevTestScenarios = devTestScenarios,
            WithTestScenarios = withTestScenarios,
            Probe = probe,
            ProbeApproval = probeApproval,
            ProbeApprovalApprove = probeApprovalApprove,
            ProbeApprovalAuthorize = probeApprovalAuthorize,
            ProbeWorkflow = probeWorkflow,
            ProbeWorkflowApproval = probeWorkflowApproval,
            ProbeWorkflowCancel = probeWorkflowCancel,
            ProbeWorkflowPlan = probeWorkflowPlan,
            ProbeWorkflowPlanApproval = probeWorkflowPlanApproval,
            ProbeWorkflowWrongDigest = probeWorkflowWrongDigest,
            ProbeExpect = probeExpect,
            AutoCloseMs = autoCloseMs,
            AutoInvoke = autoInvoke,
            AutoPages = autoPages,
            AutoAgent = autoAgent,
            AutoApproval = autoApproval,
            AutoApprovalAuthorize = autoApprovalAuthorize,
            AutoWorkflow = autoWorkflow,
            AutoWorkflowApproval = autoWorkflowApproval,
            AutoWorkflowPlan = autoWorkflowPlan,
            AutoWorkflowPlanApproval = autoWorkflowPlanApproval,
            AutoWorkflowPlanBadDigest = autoWorkflowPlanBadDigest,
            ShowHelp = help,
        };
    }

    private static string NextValue(string[] args, ref int index, string flag)
    {
        if (index + 1 >= args.Length)
            throw new ArgumentException(flag + " needs a value.");
        index++;
        return args[index];
    }

    public static string UsageText =>
        """
        KitX Console - startup page (Avalonia + relaunch Node protocol 1 stdio)

        Usage:
          KitX.Console.App [--node <path-to-kitx-node(.exe)>] [options]

        Node path:
          --node <path>             explicitly choose kitx-node (.exe). Relative paths resolve
                                    against the current directory. Without --node the app reads
                                    KITX_NODE_PATH. If neither is set, type the path in the page.

        Options:
          --dev-test-identity <label>
                                    DEV/TEST ONLY: start the child with --identity <label>.
                                    The Node gives an isolated test identity plus a wildcard
                                    test Grant (isolatedTestIdentity=true) and the page shows a
                                    permanent DEV/TEST banner. Not a production identity.
          --dev-test-scenarios       GATED TEST-ONLY OPT-IN (requires KITX_CONSOLE_SMOKE=1 AND
                                    --dev-test-identity): additionally starts Node with
                                    --with-scenario-providers and a test identity resource grant
                                    --grant-resource media:image/* (for scenario-wallpaper's
                                    testOnly providers). Never on by default; not production.
          --with-test-scenarios      GATED TEST-ONLY OPT-IN (requires KITX_CONSOLE_SMOKE=1 only):
                                    starts Node with --with-scenario-providers but WITHOUT any
                                    --identity/--grant-resource test grant. For default u-local
                                    production plan-consent probes: testOnly providers are
                                    visible, but execution requires the validated planDigest
                                    (ungated plan grants) and run.authorize for gated cards.
          --probe                   Run the same startup flow headless (no window), print the
                                    ready / capabilities / system.info result, then exit. Prints
                                    the system.info outcome (succeeded|denied). Exit 0 means the
                                    checks ran; use --probe-expect for a strict outcome assertion.
          --probe-expect denied|succeeded
                                    Optional with --probe: assert system.info outcome is denied
                                    (default u-local path) or succeeded (dev-test identity path).
                                    Mismatch exits 1.
          --probe-approval          TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1): on the real
                                    Node (default u-local) run search -> call_tool
                                    kitx.system.info@1 -> finish; wait for a real pending approval
                                    card; assert its DTO has no input field; do NOT auto-approve;
                                    deny once with expectedCardDigest; verify denied + run terminal
                                    and that no invocation/audit allow occurred (tool not executed).
          --probe-approval-approve  TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1 and
                                    --dev-test-identity <label>): same real pending script, then
                                    resolve approve with expectedCardDigest and report the actual
                                    outcome. Current observed blocker: approved, but agent_session
                                    governance still permission.denied (audit deny 1, invocations 0,
                                    grant usage unchanged) -> prints outcome=governance_denied.
                                    A real success (Allow audit + invocation) prints outcome=success.
          --probe-approval-authorize
                                    TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1; default u-local
                                    only, not combinable with other probes): real Node pending
                                    card -> assert authorizationScope (eligible, system.info@1,
                                    resources=[], maxCalls=1) -> wrong digest approval.stale with
                                    no grant -> run.authorize narrow agent_session grant ->
                                    repeat reused=true -> approvals.resolve approve -> assert
                                    completed exitCode=0, exactly 1 Allow with grantId,
                                    usage.callsUsed=1, revokedAt non-null. This is the real
                                    (not FakeNode) Console authorization + execution path.
          --probe-workflow          TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1; not combinable
                                    with other probes): real Node system-info workflow fixture.
                                    workflow.validate -> run.start kind=workflow -> run.status
                                    until terminal -> steps -> run.trace (sanitized, afterSeq
                                    paging). With --dev-test-identity expects succeeded exitCode=0;
                                    without identity (default u-local) expects a permission error.
          --probe-workflow-approval  GATED TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1,
                                    --dev-test-identity console-ui, --dev-test-scenarios; not
                                    combinable with other probes). Real dev-test scenario-wallpaper:
                                    validate authorizationPlan -> run.start with planDigest ->
                                    pending workflow card (eligible authorizationScope) ->
                                    run.authorize gated grant -> approvals.resolve approve ->
                                    succeeded exit0, set-wallpaper succeeded, trace approval.decided /
                                    node.succeeded / run.finished, audit Allow set-wallpaper exactly
                                    1, plan+card grants revoked. Second run is denied -> failed
                                    workflow.approval_denied, no new Allow. (Production u-local path
                                    is --probe-workflow-plan-approval.)
          --probe-workflow-cancel   GATED TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1,
                                    --dev-test-identity console-ui, --dev-test-scenarios; not
                                    combinable with other probes). Real scenario-wallpaper
                                    pending workflow: validate -> run.start -> pending card
                                    -> run.cancel (never approvals.resolve) -> assert cancel
                                    result kind=workflow/cancelled/pendingApprovalsCancelled>=1
                                    -> terminal cancelled exitCode6 pending0, card status
                                    cancelled, steps.wallpaper not succeeded, zero
                                    set-wallpaper Allow audit, trace cancel/failed semantics
                                    with redaction and no wallpaper success. Failure exit1.
          --probe-workflow-plan      GATED TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1;
                                    default u-local grants=0, no --dev-test-identity, not
                                    combinable with other probes). system-info: validate returns
                                    server-derived authorizationPlan -> explicit planDigest ->
                                    run.start authorizationPlanDigest -> authorizationGrants=1
                                    -> succeeded exit0 steps -> 2 governance Allows -> plan grant
                                    revoked after terminal -> trace. Tests explicit plan consent.
          --probe-workflow-plan-approval
                                    GATED TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1 +
                                    --with-test-scenarios; default u-local, no --dev-test-identity;
                                    not combinable with other probes). Production scenario:
                                    authorizationPlan entries gallery/style only (gated
                                    set-wallpaper) -> digest consent -> authorizationGrants=2 ->
                                    pending eligible authorizationScope -> run.authorize
                                    grant-workflow-* -> approvals.resolve approve -> succeeded
                                    exit0 usage -> audit Allow set-wallpaper=1 -> all 3 grants
                                    revoked. The real u-local grants0 authorization path.
          --probe-workflow-wrong-digest
                                    GATED TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1;
                                    default u-local, no --dev-test-identity; not combinable
                                    with other probes). Real Node system-info validate plan
                                    -> tampered planDigest -> StartWorkflowRunAsync with an
                                    explicit runId -> invalid_argument details.reason=
                                    authorization_plan_mismatch with expectedPlanDigest=real
                                    planDigest; run.status is run.not_found and zero grants
                                    remain. It is the real Node wrong-digest negative.
          --help                    Show this help.

        TEST / SMOKE-ONLY flags (--auto-* require KITX_CONSOLE_SMOKE=1; otherwise exit 2):
          --auto-close-ms <ms>      Short UI smoke: close the window after <ms> milliseconds.
          --auto-invoke             Short UI smoke: after connect, invoke kitx.system.info@1 once.
          --auto-pages              Short UI smoke: after connect, visit the grants / approvals /
                                    agentrun / audit / invocations pages (same handlers as the
                                    nav buttons) and print their totals. Combine with --auto-close-ms.
          --auto-agent              Short UI smoke: after connect, open the Agent run page, fill the
                                    default goal/script and press Start through the UI handler; wait
                                    for the run to reach a terminal status (fake host: agentrun-polls).
                                    Combine with --auto-close-ms (recommended 12000).
          --auto-approval           Short UI smoke (real Node, default u-local): start a run via the
                                    Agent run UI (search -> call_tool system.info -> finish), wait
                                    for the real pending approval, select the card on the approvals
                                    page, press Deny through the UI (two-step confirm), and print
                                    the denied/run/audit/invocation evidence. Requires
                                    KITX_CONSOLE_SMOKE=1; no grant is created; nothing auto-approves.
          --auto-approval-authorize Short UI smoke (real Node, default u-local, needs env gate):
                                    start the approval script via the Agent run page; wait for the
                                    real pending card + authorizationScope; select the card and
                                    open the primary "authorize this run and approve" two-step
                                    confirmation; call the real confirm handler = run.authorize
                                    -> approvals.resolve approve; hard-assert scope, grant,
                                    approved, completed exitCode=0, Allow exactly 1 with that
                                    grantId, usage.callsUsed=1, revokedAt non-null. Any mismatch
                                    sets process exit 1. No auto-authorize and no scope override.
          --auto-workflow           GATED TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1 +
                                    --dev-test-identity for its dev-test success smoke):
                                    system-info Workflow page validate authorizationPlan ->
                                    consent checkbox (default unchecked; definition or inputs
                                    change clears; pre-validate/unchecked fail-closed) -> run
                                    with planDigest -> succeeded exit0 -> plan grant revoked ->
                                    trace/afterSeq. Any mismatch exit1.
          --auto-workflow-approval  GATED TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1,
                                    --dev-test-identity console-ui, --dev-test-scenarios): real
                                    window scenario-wallpaper: validate authorizationPlan ->
                                    checkbox -> run with planDigest/grants2 -> pending workflow
                                    card (eligible authorizationScope) -> select row ->
                                    BeginApprovalConfirmation("authorize_approve") -> confirm
                                    run.authorize then approvals.resolve approve -> terminal
                                    succeeded exit0, steps/wallpaper, audit Allow=1, all grants
                                    revoked, trace14. Any mismatch -> exit1.
          --auto-workflow-plan      GATED TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1;
                                    default u-local grants=0, no --dev-test-identity; may
                                    include --with-test-scenarios though system-info needs no
                                    provider). Real window Workflow page: load system-info ->
                                    validate/display plan -> checkbox -> Run with digest ->
                                    succeeded exit0 -> plan grant revoked -> trace/afterSeq.
                                    Also asserts pre-validate/unchecked/definition-change/
                                    inputs-change fail-closed. Any mismatch -> exit1.
          --auto-workflow-plan-approval
                                    GATED TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1 +
                                    --with-test-scenarios; default u-local grants0, no
                                    --dev-test-identity). Real window production path
                                    scenario-wallpaper: validate plan -> checkbox -> run digest
                                    grants2 -> pending eligible authorizationScope ->
                                    authorize_approve -> run.authorize -> approve -> succeeded
                                    exit0 usage -> audit Allow set-wallpaper=1 -> 3 grants
                                    revoked -> trace14. Any mismatch -> exit1.
          --auto-workflow-plan-bad-digest
                                    GATED TEST/SMOKE ONLY (requires KITX_CONSOLE_SMOKE=1;
                                    default u-local grants0, no --dev-test-identity; cannot
                                    combine with probes or another auto action flag). Real
                                    window Workflow page: load system-info -> validate plan ->
                                    checkbox -> mutate ONLY the in-memory validation.
                                    AuthorizationPlan.PlanDigest last digit (definition JSON
                                    unchanged) -> press the real Run handler -> UI feedback
                                    must show real Node ErrorFrame error.code=invalid_argument
                                    / details reason=authorization_plan_mismatch +
                                    expectedPlanDigest; UI run state null, session
                                    AgentRunStarted null, run.status sentinel run.not_found,
                                    grants total0, no succeeded state. Any mismatch -> exit1.
          --probe                   Headless flow; with --dev-test-identity it also revokes the
                                    isolated test grant of the throwaway Node it spawned. Also
                                    checks approvals.list and a finish-only run.start/status/cancel.
        --auto-* flags are refused (exit 2) unless environment variable KITX_CONSOLE_SMOKE=1.
        --probe is an automated check and is not gated; exit 0 covers all checks, not system.info
        success — use --probe-expect for the explicit outcome. They are test/smoke only.

        Default identity is the plain u-local principal (grants:0): every invoke is expected to
        be refused with permission.denied. That is the Node's secure default, not a UI error.
        """;
}