using System.Text;
using System.Text.Json;

namespace KitX.Console.Smoke;

/// <summary>
/// Scripted protocol-1 stdio peer for the pending-map regression tests: duplicate in-flight id,
/// out-of-order responses, and a shutdown ack that precedes an in-flight invoke result.
/// Invoked as: KitX.Console.Smoke --fake-node duplicate|out-of-order|shutdown-race
/// (not a Node implementation; only the few frames these tests need).
/// </summary>
internal static class FakeNode
{
    public static int Run(string[] args)
    {
        var scenario = args.Length > 0 ? args[0] : "duplicate";

        using var output = new StreamWriter(System.Console.OpenStandardOutput(), new UTF8Encoding(false))
        {
            AutoFlush = true,
            NewLine = "\n",
        };

        Write(output, new Dictionary<string, object?>
        {
            ["protocol"] = 1,
            ["event"] = "ready",
            ["standardVersion"] = "1.0.0-test",
            ["nodeVersion"] = "0.0.0-fake",
            ["instanceId"] = "node-fake",
            ["capabilities"] = 0,
            ["principal"] = new Dictionary<string, object?> { ["kind"] = "local_user", ["id"] = "u-fake" },
            ["grants"] = 1,
            ["isolatedTestIdentity"] = true,
        });

        var parked = new List<JsonElement>();
        var releasedIds = new HashSet<string>(StringComparer.Ordinal);
        var invocationSequence = 0;

        // scenario "approvals-run": a tiny stateful approvals + agent-run peer (test only).
        var approvalResolved = false;
        var approvalDecision = "";
        var approvalReason = (string?)null;
        long approvalResolvedAt = 1700000100000L;
        var runCancelRequested = false;
        // scenario "approvals-slow": first approvals.list is immediate; later list calls sleep
        // so the Console timer tick is still awaiting when OnClosing fires (race test only).
        var approvalsManyListCalls = 0;
        // scenario "agentrun-polls": first two run.status polls = running, third+ = completed.
        var runStatusPolls = 0;
        // scenario "approvals-run": fake run.authorize grant state (test only).
        var fakeAuthorizeGrantIssued = false;
        // scenario "workflow-run": fake workflow approval state (test only).
        var workflowApprovalResolved = false;
        var workflowApprovalDecision = "";

        string? line;
        while ((line = System.Console.In.ReadLine()) is not null)
        {
            if (line.Length == 0)
                continue;

            JsonElement root;
            using (var document = JsonDocument.Parse(line))
                root = document.RootElement.Clone();

            var id = root.TryGetProperty("id", out var idProperty) ? idProperty.GetString() ?? string.Empty : string.Empty;
            var method = root.TryGetProperty("method", out var methodProperty) ? methodProperty.GetString() ?? string.Empty : string.Empty;
            var hasParams = root.TryGetProperty("params", out var paramsProperty) && paramsProperty.ValueKind == JsonValueKind.Object;

            switch (method)
            {
                case "ping":
                    if (scenario == "oversized")
                    {
                        // One line larger than the 4 MiB frame cap (the protocol violation under test).
                        var blob = new string('x', 4 * 1024 * 1024 + 96);
                        output.WriteLine("{\"protocol\":1,\"id\":\"" + id + "\",\"result\":{\"pong\":true,\"blob\":\"" + blob + "\"}}");
                        break;
                    }

                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["result"] = new Dictionary<string, object?>
                        {
                            ["pong"] = true,
                            ["state"] = "ready",
                            ["nodeVersion"] = "0.0.0-fake",
                            ["instanceId"] = "node-fake",
                            ["standardVersion"] = "1.0.0-test",
                        },
                    });
                    break;

                case "capabilities":
                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["result"] = new Dictionary<string, object?>
                        {
                            ["standardVersion"] = "1.0.0-test",
                            ["nodeVersion"] = "0.0.0-fake",
                            ["instanceId"] = "node-fake",
                            ["capabilities"] = new List<object>(),
                        },
                    });
                    break;

                case "invoke":
                    if (scenario == "out-of-order")
                    {
                        parked.Add(root);
                        if (parked.Count == 2)
                        {
                            // Answer the second request first, then the first one.
                            WriteInvokeResult(output, parked[1], ref invocationSequence);
                            WriteInvokeResult(output, parked[0], ref invocationSequence);
                            parked.Clear();
                        }
                    }
                    else if (scenario == "shutdown-race")
                    {
                        parked.Add(root);
                    }
                    else // duplicate
                    {
                        if (releasedIds.Contains(id))
                            WriteInvokeResult(output, root, ref invocationSequence);
                        else
                            parked.Add(root);
                    }
                    break;

                case "cancel":
                {
                    var requestId = hasParams && paramsProperty.TryGetProperty("requestId", out var requestIdProperty)
                        && requestIdProperty.ValueKind == JsonValueKind.String
                        ? requestIdProperty.GetString() ?? string.Empty
                        : string.Empty;

                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["cancelled"] = false,
                        ["reason"] = "not_found",
                    });

                    if (scenario == "duplicate")
                    {
                        var index = parked.FindIndex(item =>
                            item.TryGetProperty("id", out var parkedId)
                            && parkedId.ValueKind == JsonValueKind.String
                            && parkedId.GetString() == requestId);
                        if (index >= 0)
                        {
                            var item = parked[index];
                            parked.RemoveAt(index);
                            releasedIds.Add(requestId);
                            WriteInvokeResult(output, item, ref invocationSequence);
                        }
                    }
                    break;
                }

                case "shutdown":
                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["result"] = new Dictionary<string, object?> { ["shuttingDown"] = true },
                    });

                    if (scenario == "shutdown-race" && parked.Count > 0)
                    {
                        // The ack goes out first; the in-flight invoke result follows it.
                        var pending = parked[0];
                        parked.Clear();
                        WriteInvokeResult(output, pending, ref invocationSequence);
                    }
                    return 0;

                case "approvals.list":
                {
                    if (scenario == "workflow-run")
                    {
                        var wfListStatus = "pending";
                        if (hasParams && paramsProperty.TryGetProperty("status", out var wfListStatusProperty)
                            && wfListStatusProperty.ValueKind == JsonValueKind.String)
                            wfListStatus = wfListStatusProperty.GetString() ?? "pending";
                        var wfCardStatus = workflowApprovalResolved
                            ? (workflowApprovalDecision == "approve" ? "approved" : "denied")
                            : "pending";
                        var wfIncludeCard = wfListStatus == "all" || wfListStatus == wfCardStatus;
                        var wfCards = new List<object>();
                        if (wfIncludeCard)
                        {
                            wfCards.Add(new Dictionary<string, object?>
                            {
                                ["approvalId"] = "apr-wf-approve-1",
                                ["requestId"] = "apr-wf-approve-1",
                                ["source"] = "workflow",
                                ["kind"] = "workflow_approval",
                                ["status"] = wfCardStatus,
                                ["runId"] = "run-fake-workflow-0001",
                                ["traceId"] = "tr-fake-workflow-0001",
                                ["nodeId"] = "approve",
                                ["capability"] = "kitx.desktop.set-wallpaper@1",
                                ["provider"] = null,
                                ["summary"] = "fake workflow approval prompt",
                                ["reason"] = "",
                                ["permissions"] = new List<string> { "desktop.wallpaper.write" },
                                ["effects"] = "writes",
                                ["requiresApproval"] = true,
                                ["createdAtMs"] = 1700000400000L,
                                ["expiresAtMs"] = 1700000500000L,
                                ["resolvedAtMs"] = workflowApprovalResolved ? 1700000490000L : null,
                                ["resolution"] = workflowApprovalResolved
                                    ? new Dictionary<string, object?>
                                    {
                                        ["approvalId"] = "apr-wf-approve-1",
                                        ["status"] = wfCardStatus,
                                        ["decision"] = workflowApprovalDecision,
                                        ["scope"] = "once",
                                        ["resolvedAtMs"] = 1700000490000L,
                                        ["resolvedBy"] = "local-stdio",
                                        ["reason"] = approvalReason,
                                        ["alreadyResolved"] = false,
                                    }
                                    : null,
                                ["cardDigest"] = "sha256:fake-workflow-approval-digest",
                                ["action"] = null,
                                ["authorizationScope"] = null,
                                ["workflow"] = new Dictionary<string, object?>
                                {
                                    ["approvalId"] = "apr-wf-approve-1",
                                    ["runId"] = "run-fake-workflow-0001",
                                    ["traceId"] = "tr-fake-workflow-0001",
                                    ["nodeId"] = "approve",
                                    ["prompt"] = "fake workflow approval prompt",
                                    ["capability"] = "kitx.desktop.set-wallpaper@1",
                                    ["materialDigest"] = "sha256:fake-workflow-material-digest",
                                    ["permissions"] = new List<string> { "desktop.wallpaper.write" },
                                    ["effects"] = new List<string> { "writes" },
                                    ["gates"] = new List<string> { "wallpaper" },
                                    ["inputs"] = new List<object>
                                    {
                                        new Dictionary<string, object?>
                                        {
                                            ["node"] = "wallpaper",
                                            ["port"] = "image",
                                            ["type"] = "resourceRef",
                                            ["source"] = "style.image",
                                            ["resolved"] = true,
                                            ["digest"] = "sha256:fake-input-digest",
                                            ["description"] = "resourceRef - image/png - 2048 bytes",
                                        },
                                    },
                                    ["resources"] = new List<object>
                                    {
                                        new Dictionary<string, object?>
                                        {
                                            ["node"] = "wallpaper",
                                            ["port"] = "image",
                                            ["fileId"] = "file-fake-1",
                                            ["mediaType"] = "image/png",
                                            ["size"] = "2048",
                                            ["revision"] = "r1",
                                            ["digest"] = "sha256:fake-resource-digest",
                                        },
                                    },
                                },
                                ["extraCardNoise"] = "ignored-by-dto",
                            });
                        }
                        Write(output, new Dictionary<string, object?>
                        {
                            ["protocol"] = 1,
                            ["id"] = id,
                            ["result"] = new Dictionary<string, object?>
                            {
                                ["approvals"] = wfCards,
                                ["total"] = wfCards.Count,
                                ["pending"] = wfCardStatus == "pending" ? 1 : 0,
                                ["nowUnixMs"] = 1700000495000L,
                                ["hasMore"] = false,
                                ["retention"] = new Dictionary<string, object?> { ["terminal"] = 256, ["maxPending"] = 64 },
                            },
                        });
                        break;
                    }
                    if (scenario == "approvals-many" || scenario == "approvals-slow")
                    {
                        var manyStatus = "pending";
                        var manyIncludeResolved = false;
                        var manyRunId = (string?)null;
                        var manySource = (string?)null;
                        var manyLimit = 50;
                        var manyOffset = 0;
                        if (hasParams)
                        {
                            if (paramsProperty.TryGetProperty("status", out var manyStatusProperty) && manyStatusProperty.ValueKind == JsonValueKind.String)
                                manyStatus = manyStatusProperty.GetString() ?? "pending";
                            if (paramsProperty.TryGetProperty("includeResolved", out var manyIncludeProperty) && manyIncludeProperty.ValueKind == JsonValueKind.True)
                                manyIncludeResolved = true;
                            if (paramsProperty.TryGetProperty("runId", out var manyRunProperty) && manyRunProperty.ValueKind == JsonValueKind.String)
                                manyRunId = manyRunProperty.GetString();
                            if (paramsProperty.TryGetProperty("source", out var manySourceProperty) && manySourceProperty.ValueKind == JsonValueKind.String)
                                manySource = manySourceProperty.GetString();
                            if (paramsProperty.TryGetProperty("limit", out var manyLimitProperty) && manyLimitProperty.ValueKind == JsonValueKind.Number && manyLimitProperty.TryGetInt32(out var manyLimitValue) && manyLimitValue > 0)
                                manyLimit = Math.Min(manyLimitValue, 200);
                            if (paramsProperty.TryGetProperty("offset", out var manyOffsetProperty) && manyOffsetProperty.ValueKind == JsonValueKind.Number && manyOffsetProperty.TryGetInt32(out var manyOffsetValue) && manyOffsetValue >= 0)
                                manyOffset = manyOffsetValue;
                        }

                        var manyAll = new List<(int Index, string RunId, string Source)>();
                        for (var i = 1; i <= 120; i++)
                        {
                            var runId = "run-many-" + (i % 3);
                            var source = i % 2 == 0 ? "workflow" : "agent";
                            if (manyRunId is not null && runId != manyRunId)
                                continue;
                            if (manySource is not null && source != manySource)
                                continue;
                            manyAll.Add((i, runId, source));
                        }
                        if (manyStatus != "pending" && manyStatus != "all" && !manyIncludeResolved)
                            manyAll.Clear();

                        var manyPage = manyAll.Skip(manyOffset).Take(manyLimit).ToList();
                        var manyCards = new List<object>();
                        foreach (var entry in manyPage)
                        {
                            var i = entry.Index;
                            manyCards.Add(new Dictionary<string, object?>
                            {
                                ["approvalId"] = "apr-many-" + i.ToString("D3"),
                                ["requestId"] = "apr-many-" + i.ToString("D3"),
                                ["source"] = entry.Source,
                                ["kind"] = "tool",
                                ["status"] = "pending",
                                ["runId"] = entry.RunId,
                                ["traceId"] = "tr-many-" + i.ToString("D4"),
                                ["nodeId"] = null,
                                ["capability"] = "kitx.system.info@1",
                                ["provider"] = "kitx.fake",
                                ["summary"] = "many approval " + i,
                                ["reason"] = "fake many reason",
                                ["permissions"] = new List<string> { "desktop.wallpaper.write" },
                                ["effects"] = "writes",
                                ["requiresApproval"] = true,
                                ["createdAtMs"] = 1700000000000L + i * 1000L,
                                ["expiresAtMs"] = 1700003000000L + i * 1000L,
                                ["resolvedAtMs"] = null,
                                ["resolution"] = null,
                                ["cardDigest"] = "sha256:many-" + i.ToString("D4"),
                                ["action"] = new Dictionary<string, object?>
                                {
                                    ["inputDigest"] = "sha256:many-input-" + i.ToString("D4"),
                                },
                                ["workflow"] = null,
                            });
                        }

                        if (scenario == "approvals-slow")
                        {
                            approvalsManyListCalls++;
                            if (approvalsManyListCalls >= 2)
                                Thread.Sleep(3000);
                        }

                        Write(output, new Dictionary<string, object?>
                        {
                            ["protocol"] = 1,
                            ["id"] = id,
                            ["result"] = new Dictionary<string, object?>
                            {
                                ["approvals"] = manyCards,
                                ["total"] = manyAll.Count,
                                ["pending"] = manyAll.Count,
                                ["nowUnixMs"] = 1700000200000L,
                                ["hasMore"] = manyOffset + manyCards.Count < manyAll.Count,
                                ["retention"] = new Dictionary<string, object?> { ["terminal"] = 256, ["maxPending"] = 64 },
                            },
                        });
                        break;
                    }

                    if (scenario != "approvals-run")
                    {
                        WriteUnsupported(output, id, method);
                        break;
                    }

                    var statusFilter = "pending";
                    var includeResolved = false;
                    if (hasParams)
                    {
                        if (paramsProperty.TryGetProperty("status", out var statusProperty) && statusProperty.ValueKind == JsonValueKind.String)
                            statusFilter = statusProperty.GetString() ?? "pending";
                        if (paramsProperty.TryGetProperty("includeResolved", out var includeResolvedProperty) && includeResolvedProperty.ValueKind == JsonValueKind.True)
                            includeResolved = true;
                    }

                    var cardStatus = approvalResolved ? (approvalDecision == "approve" ? "approved" : "denied") : "pending";
                    var includeCard = includeResolved || statusFilter == "all" || statusFilter == cardStatus;
                    var cards = new List<object>();
                    if (includeCard)
                    {
                        var card = new Dictionary<string, object?>
                        {
                            ["approvalId"] = "apr-fake-0001",
                            ["requestId"] = "apr-fake-0001",
                            ["source"] = "agent",
                            ["kind"] = "tool",
                            ["status"] = cardStatus,
                            ["runId"] = "run-fake-0001",
                            ["traceId"] = "tr-fake-approval-1",
                            ["nodeId"] = null,
                            ["capability"] = "kitx.desktop.setWallpaper@1",
                            ["provider"] = "kitx.fake",
                            ["summary"] = "fake approval summary",
                            ["reason"] = "fake approval reason",
                            ["permissions"] = new List<string> { "desktop.wallpaper.write" },
                            ["effects"] = "writes",
                            ["requiresApproval"] = true,
                            ["createdAtMs"] = 1700000000000L,
                            ["expiresAtMs"] = 1700000300000L,
                            ["resolvedAtMs"] = approvalResolved ? approvalResolvedAt : null,
                            ["resolution"] = approvalResolved
                                ? new Dictionary<string, object?>
                                {
                                    ["approvalId"] = "apr-fake-0001",
                                    ["status"] = cardStatus,
                                    ["decision"] = approvalDecision,
                                    ["scope"] = "once",
                                    ["resolvedAtMs"] = approvalResolvedAt,
                                    ["resolvedBy"] = "local-stdio",
                                    ["reason"] = approvalReason,
                                    ["alreadyResolved"] = false,
                                }
                                : null,
                            ["cardDigest"] = "sha256:fake-digest-0001",
                            ["action"] = new Dictionary<string, object?>
                            {
                                ["inputDigest"] = "sha256:fake-input-digest",
                                ["summary"] = "fake approval summary",
                            },
                            ["workflow"] = null,
                            ["extraCardNoise"] = "ignored-by-dto",
                        };
                        if (cardStatus == "pending")
                        {
                            card["authorizationScope"] = new Dictionary<string, object?>
                            {
                                ["eligible"] = true,
                                ["reason"] = null,
                                ["subject"] = new Dictionary<string, object?>
                                {
                                    ["kind"] = "agent_session",
                                    ["id"] = "run-fake-0001",
                                    ["onBehalfOf"] = new Dictionary<string, object?>
                                    {
                                        ["kind"] = "local_user",
                                        ["id"] = "u-fake",
                                    },
                                },
                                ["capabilities"] = new List<string> { "kitx.desktop.setWallpaper@1" },
                                ["resources"] = new List<object>
                                {
                                    new Dictionary<string, object?>
                                    {
                                        ["kind"] = "desktop",
                                        ["pattern"] = "wallpaper",
                                        ["spec"] = "desktop:wallpaper",
                                    },
                                },
                                ["maxCalls"] = 1,
                                ["expiresAtMs"] = 1700000300000L,
                            };
                        }
                        cards.Add(card);
                    }

                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["result"] = new Dictionary<string, object?>
                        {
                            ["approvals"] = cards,
                            ["total"] = cards.Count,
                            ["pending"] = approvalResolved ? 0 : 1,
                            ["nowUnixMs"] = 1700000200000L,
                            ["hasMore"] = false,
                            ["retention"] = new Dictionary<string, object?>
                            {
                                ["terminal"] = 256,
                                ["maxPending"] = 64,
                            },
                        },
                    });
                    break;
                }

                case "approvals.resolve":
                {
                    if (scenario == "workflow-run")
                    {
                        var wfResolveApprovalId = hasParams && paramsProperty.TryGetProperty("approvalId", out var wfResolveApprovalProp)
                            && wfResolveApprovalProp.ValueKind == JsonValueKind.String
                            ? wfResolveApprovalProp.GetString() ?? string.Empty : string.Empty;
                        var wfResolveDecision = hasParams && paramsProperty.TryGetProperty("decision", out var wfResolveDecisionProp)
                            && wfResolveDecisionProp.ValueKind == JsonValueKind.String
                            ? wfResolveDecisionProp.GetString() ?? string.Empty : string.Empty;
                        var wfResolveDigest = hasParams && paramsProperty.TryGetProperty("expectedCardDigest", out var wfResolveDigestProp)
                            && wfResolveDigestProp.ValueKind == JsonValueKind.String
                            ? wfResolveDigestProp.GetString() : null;
                        var wfResolveReason = hasParams && paramsProperty.TryGetProperty("reason", out var wfResolveReasonProp)
                            && wfResolveReasonProp.ValueKind == JsonValueKind.String
                            ? wfResolveReasonProp.GetString() : null;
                        if (wfResolveApprovalId != "apr-wf-approve-1")
                        {
                            WriteError(output, id, "approval.not_found", "permission", "approval not found: " + wfResolveApprovalId,
                                new Dictionary<string, object?> { ["reason"] = "approval.not_found" });
                            break;
                        }
                        if (wfResolveDecision is not ("approve" or "deny"))
                        {
                            WriteError(output, id, "invalid_argument", "protocol", "approvals.resolve params.decision must be approve or deny",
                                new Dictionary<string, object?> { ["reason"] = "approvals.resolve.invalid_decision" });
                            break;
                        }
                        if (!string.IsNullOrEmpty(wfResolveDigest) && wfResolveDigest != "sha256:fake-workflow-approval-digest")
                        {
                            WriteError(output, id, "approval.stale", "permission", "approval card digest mismatch",
                                new Dictionary<string, object?> { ["reason"] = "approval.stale" });
                            break;
                        }
                        if (workflowApprovalResolved && wfResolveDecision != workflowApprovalDecision)
                        {
                            WriteError(output, id, "approval.already_resolved", "permission", "approval already resolved with the other decision",
                                new Dictionary<string, object?>
                                {
                                    ["reason"] = "approval.already_resolved",
                                    ["status"] = workflowApprovalDecision == "approve" ? "approved" : "denied",
                                });
                            break;
                        }
                        var wfAlready = workflowApprovalResolved;
                        if (!workflowApprovalResolved)
                        {
                            workflowApprovalResolved = true;
                            workflowApprovalDecision = wfResolveDecision;
                            approvalReason = wfResolveReason;
                        }
                        var wfResolvedStatus = workflowApprovalDecision == "approve" ? "approved" : "denied";
                        Write(output, new Dictionary<string, object?>
                        {
                            ["protocol"] = 1,
                            ["id"] = id,
                            ["result"] = new Dictionary<string, object?>
                            {
                                ["approvalId"] = "apr-wf-approve-1",
                                ["status"] = wfResolvedStatus,
                                ["decision"] = workflowApprovalDecision,
                                ["scope"] = "once",
                                ["resolvedAtMs"] = 1700000490000L,
                                ["resolvedBy"] = "local-stdio",
                                ["reason"] = approvalReason,
                                ["alreadyResolved"] = wfAlready,
                            },
                        });
                        break;
                    }
                    if (scenario != "approvals-run")
                    {
                        WriteUnsupported(output, id, method);
                        break;
                    }

                    var approvalId = hasParams && paramsProperty.TryGetProperty("approvalId", out var approvalIdProperty)
                        && approvalIdProperty.ValueKind == JsonValueKind.String
                        ? approvalIdProperty.GetString() ?? string.Empty
                        : string.Empty;
                    var decision = hasParams && paramsProperty.TryGetProperty("decision", out var decisionProperty)
                        && decisionProperty.ValueKind == JsonValueKind.String
                        ? decisionProperty.GetString() ?? string.Empty
                        : string.Empty;
                    var reason = hasParams && paramsProperty.TryGetProperty("reason", out var reasonProperty)
                        && reasonProperty.ValueKind == JsonValueKind.String
                        ? reasonProperty.GetString()
                        : null;
                    var digest = hasParams && paramsProperty.TryGetProperty("expectedCardDigest", out var digestProperty)
                        && digestProperty.ValueKind == JsonValueKind.String
                        ? digestProperty.GetString()
                        : null;

                    if (approvalId != "apr-fake-0001")
                    {
                        WriteError(output, id, "approval.not_found", "permission", "approval not found: " + approvalId,
                            new Dictionary<string, object?> { ["reason"] = "approval.not_found" });
                        break;
                    }
                    if (decision is not ("approve" or "deny"))
                    {
                        WriteError(output, id, "invalid_argument", "protocol", "approvals.resolve params.decision must be approve or deny",
                            new Dictionary<string, object?> { ["reason"] = "approvals.resolve.invalid_decision" });
                        break;
                    }
                    if (!string.IsNullOrEmpty(digest) && digest != "sha256:fake-digest-0001")
                    {
                        WriteError(output, id, "approval.stale", "permission", "approval card digest mismatch",
                            new Dictionary<string, object?> { ["reason"] = "approval.stale" });
                        break;
                    }

                    if (approvalResolved && decision != approvalDecision)
                    {
                        WriteError(output, id, "approval.already_resolved", "permission",
                            "approval already resolved with the other decision",
                            new Dictionary<string, object?>
                            {
                                ["reason"] = "approval.already_resolved",
                                ["status"] = approvalDecision == "approve" ? "approved" : "denied",
                            });
                        break;
                    }

                    var already = approvalResolved;
                    if (!approvalResolved)
                    {
                        approvalResolved = true;
                        approvalDecision = decision;
                        approvalReason = reason;
                    }
                    var resolvedStatus = approvalDecision == "approve" ? "approved" : "denied";
                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["result"] = new Dictionary<string, object?>
                        {
                            ["approvalId"] = "apr-fake-0001",
                            ["status"] = resolvedStatus,
                            ["decision"] = approvalDecision,
                            ["scope"] = "once",
                            ["resolvedAtMs"] = approvalResolvedAt,
                            ["resolvedBy"] = "local-stdio",
                            ["reason"] = approvalReason,
                            ["alreadyResolved"] = already,
                        },
                    });
                    break;
                }

                case "run.authorize":
                {
                    if (scenario == "workflow-run")
                    {
                        WriteError(output, id, "invalid_argument", "protocol",
                            "run.authorize is not eligible for workflow approval cards",
                            new Dictionary<string, object?> { ["reason"] = "run.authorize_not_eligible" });
                        break;
                    }
                    if (scenario != "approvals-run")
                    {
                        WriteUnsupported(output, id, method);
                        break;
                    }
                    if (!hasParams || paramsProperty.ValueKind != JsonValueKind.Object)
                    {
                        WriteError(output, id, "invalid_argument", "protocol", "run.authorize params must be an object",
                            new Dictionary<string, object?> { ["reason"] = "run.authorize.invalid_params" });
                        break;
                    }
                    var authorizeKeys = new List<string>();
                    foreach (var key in paramsProperty.EnumerateObject())
                        authorizeKeys.Add(key.Name);
                    authorizeKeys.Sort(StringComparer.Ordinal);
                    if (authorizeKeys.Count != 3 || authorizeKeys[0] != "approvalId"
                        || authorizeKeys[1] != "expectedCardDigest" || authorizeKeys[2] != "runId")
                    {
                        WriteError(output, id, "invalid_argument", "protocol", "run.authorize accepts exactly runId, approvalId, expectedCardDigest",
                            new Dictionary<string, object?> { ["reason"] = "run.authorize.invalid_params" });
                        break;
                    }
                    var authorizeRunId = paramsProperty.TryGetProperty("runId", out var authorizeRunProperty)
                        && authorizeRunProperty.ValueKind == JsonValueKind.String ? authorizeRunProperty.GetString() ?? string.Empty : string.Empty;
                    var authorizeApprovalId = paramsProperty.TryGetProperty("approvalId", out var authorizeApprovalProperty)
                        && authorizeApprovalProperty.ValueKind == JsonValueKind.String ? authorizeApprovalProperty.GetString() ?? string.Empty : string.Empty;
                    var authorizeDigest = paramsProperty.TryGetProperty("expectedCardDigest", out var authorizeDigestProperty)
                        && authorizeDigestProperty.ValueKind == JsonValueKind.String ? authorizeDigestProperty.GetString() ?? string.Empty : string.Empty;
                    if (authorizeRunId.Length == 0 || authorizeApprovalId.Length == 0 || authorizeDigest.Length == 0)
                    {
                        WriteError(output, id, "invalid_argument", "protocol", "run.authorize requires three non-empty strings",
                            new Dictionary<string, object?> { ["reason"] = "run.authorize.invalid_params" });
                        break;
                    }
                    if (authorizeRunId != "run-fake-0001")
                    {
                        WriteError(output, id, "run.not_found", "lifecycle", "run not found: " + authorizeRunId,
                            new Dictionary<string, object?> { ["reason"] = "run.not_found" });
                        break;
                    }
                    if (authorizeApprovalId != "apr-fake-0001")
                    {
                        WriteError(output, id, "approval.not_found", "permission", "approval not found: " + authorizeApprovalId,
                            new Dictionary<string, object?> { ["reason"] = "approval.not_found" });
                        break;
                    }
                    if (authorizeDigest != "sha256:fake-digest-0001")
                    {
                        WriteError(output, id, "approval.stale", "permission", "approval card digest mismatch",
                            new Dictionary<string, object?> { ["reason"] = "approval.stale" });
                        break;
                    }
                    if (approvalResolved)
                    {
                        WriteError(output, id, "approval.not_pending", "permission", "approval is not pending",
                            new Dictionary<string, object?>
                            {
                                ["reason"] = "approval.not_pending",
                                ["status"] = approvalDecision == "approve" ? "approved" : "denied",
                            });
                        break;
                    }
                    var authorizeReused = fakeAuthorizeGrantIssued;
                    fakeAuthorizeGrantIssued = true;
                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["result"] = new Dictionary<string, object?>
                        {
                            ["runId"] = "run-fake-0001",
                            ["approvalId"] = "apr-fake-0001",
                            ["grantId"] = "grant-fake-authorize-0001",
                            ["reused"] = authorizeReused,
                            ["issuer"] = new Dictionary<string, object?> { ["kind"] = "local_user", ["id"] = "u-fake" },
                            ["subject"] = new Dictionary<string, object?>
                            {
                                ["kind"] = "agent_session",
                                ["id"] = "run-fake-0001",
                                ["onBehalfOf"] = new Dictionary<string, object?> { ["kind"] = "local_user", ["id"] = "u-fake" },
                            },
                            ["capabilities"] = new List<string> { "kitx.desktop.setWallpaper@1" },
                            ["resources"] = new List<object>
                            {
                                new Dictionary<string, object?>
                                {
                                    ["kind"] = "desktop",
                                    ["pattern"] = "wallpaper",
                                    ["spec"] = "desktop:wallpaper",
                                },
                            },
                            ["constraints"] = new Dictionary<string, object?>
                            {
                                ["maxCalls"] = 1,
                                ["expiresAtMs"] = 1700000300000L,
                                ["requireApproval"] = true,
                            },
                        },
                    });
                    break;
                }

                case "run.start":
                {
                    if (scenario == "workflow-run")
                    {
                        var wfKind = hasParams && paramsProperty.TryGetProperty("kind", out var wfKindProperty)
                            && wfKindProperty.ValueKind == JsonValueKind.String
                            ? wfKindProperty.GetString() ?? string.Empty : string.Empty;
                        if (wfKind != "workflow")
                        {
                            WriteError(output, id, "invalid_argument", "protocol", "workflow-run fake only accepts kind=workflow",
                                new Dictionary<string, object?> { ["reason"] = "run.start.invalid_kind" });
                            break;
                        }
                        var wfId = "wf-cli-system-info";
                        if (hasParams && paramsProperty.TryGetProperty("workflow", out var wfProperty))
                        {
                            if (wfProperty.ValueKind == JsonValueKind.Object && wfProperty.TryGetProperty("id", out var wfIdProperty)
                                && wfIdProperty.ValueKind == JsonValueKind.String)
                                wfId = wfIdProperty.GetString() ?? wfId;
                        }
                        string? wfPlanDigest = null;
                        if (hasParams && paramsProperty.TryGetProperty("authorizationPlanDigest", out var wfPlanDigestProperty)
                            && wfPlanDigestProperty.ValueKind == JsonValueKind.String)
                            wfPlanDigest = wfPlanDigestProperty.GetString();
                        const string fakeWorkflowPlanDigest = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
                        if (wfPlanDigest is not null && wfPlanDigest != fakeWorkflowPlanDigest)
                        {
                            WriteError(output, id, "invalid_argument", "protocol", "authorizationPlanDigest does not match the fake plan",
                                new Dictionary<string, object?> { ["reason"] = "authorization_plan_mismatch", ["expectedPlanDigest"] = fakeWorkflowPlanDigest });
                            break;
                        }
                        Write(output, new Dictionary<string, object?>
                        {
                            ["protocol"] = 1,
                            ["id"] = id,
                            ["result"] = new Dictionary<string, object?>
                            {
                                ["runId"] = "run-fake-workflow-0001",
                                ["traceId"] = "tr-fake-workflow-0001",
                                ["status"] = "running",
                                ["workflowId"] = wfId,
                                ["workflowRevision"] = 1,
                                ["authorizationPlanDigest"] = wfPlanDigest,
                                ["authorizationGrants"] = wfPlanDigest is null ? 0 : 1,
                            },
                        });
                        break;
                    }
                    if (scenario != "approvals-run" && scenario != "agentrun-polls")
                    {
                        WriteUnsupported(output, id, method);
                        break;
                    }
                    var kind = hasParams && paramsProperty.TryGetProperty("kind", out var kindProperty)
                        && kindProperty.ValueKind == JsonValueKind.String
                        ? kindProperty.GetString() ?? string.Empty
                        : string.Empty;
                    var goal = hasParams && paramsProperty.TryGetProperty("goal", out var goalProperty)
                        && goalProperty.ValueKind == JsonValueKind.String
                        ? goalProperty.GetString() ?? string.Empty
                        : string.Empty;
                    var scriptOk = hasParams && paramsProperty.TryGetProperty("script", out var scriptProperty)
                        && scriptProperty.ValueKind == JsonValueKind.Array && scriptProperty.GetArrayLength() > 0;
                    if (kind != "agent")
                    {
                        WriteError(output, id, "lifecycle.unsupported_operation", "lifecycle",
                            "run.start only accepts kind=agent", new Dictionary<string, object?> { ["reason"] = "lifecycle.unsupported_operation" });
                        break;
                    }
                    if (goal.Length == 0 || !scriptOk)
                    {
                        WriteError(output, id, "agent.script_invalid", "lifecycle",
                            "script 不能为空，goal 不能为空", new Dictionary<string, object?> { ["reason"] = "agent.script_invalid" });
                        break;
                    }
                    runCancelRequested = false;
                    runStatusPolls = 0;
                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["result"] = new Dictionary<string, object?>
                        {
                            ["runId"] = "run-fake-0001",
                            ["traceId"] = "tr-fake-run-1",
                            ["status"] = "running",
                        },
                    });
                    break;
                }

                case "run.status":
                {
                    if (scenario == "workflow-run")
                    {
                        var wfStatusRunId = hasParams && paramsProperty.TryGetProperty("runId", out var wfStatusRunProperty)
                            && wfStatusRunProperty.ValueKind == JsonValueKind.String
                            ? wfStatusRunProperty.GetString() ?? string.Empty : string.Empty;
                        if (wfStatusRunId != "run-fake-workflow-0001")
                        {
                            WriteError(output, id, "run.not_found", "lifecycle", "run not found: " + wfStatusRunId,
                                new Dictionary<string, object?> { ["reason"] = "run.not_found", ["runId"] = wfStatusRunId });
                            break;
                        }
                        Write(output, new Dictionary<string, object?>
                        {
                            ["protocol"] = 1,
                            ["id"] = id,
                            ["result"] = new Dictionary<string, object?>
                            {
                                ["kind"] = "workflow",
                                ["runId"] = "run-fake-workflow-0001",
                                ["traceId"] = "tr-fake-workflow-0001",
                                ["status"] = "succeeded",
                                ["startedAtMs"] = 1700000400100L,
                                ["endedAtMs"] = 1700000400200L,
                                ["exitCode"] = 0,
                                ["error"] = null,
                                ["pendingApprovals"] = 0,
                                ["cancelRequested"] = false,
                                ["workflowId"] = "wf-cli-system-info",
                                ["workflowRevision"] = 1,
                                ["stepCount"] = 4,
                                ["steps"] = new List<object>
                                {
                                    new Dictionary<string, object?> { ["nodeId"] = "info", ["status"] = "succeeded", ["durationMs"] = 1, ["errorCode"] = null, ["capability"] = "kitx.system.info@1" },
                                    new Dictionary<string, object?> { ["nodeId"] = "has_cpu", ["status"] = "succeeded", ["durationMs"] = 0, ["errorCode"] = null, ["capability"] = null },
                                    new Dictionary<string, object?> { ["nodeId"] = "gate", ["status"] = "succeeded", ["durationMs"] = 0, ["errorCode"] = null, ["capability"] = null },
                                    new Dictionary<string, object?> { ["nodeId"] = "info_again", ["status"] = "skipped", ["durationMs"] = null, ["errorCode"] = null, ["capability"] = "kitx.system.info@1", ["skippedReason"] = "condition_false" },
                                },
                                ["usage"] = new Dictionary<string, object?> { ["calls"] = 1 },
                            },
                        });
                        break;
                    }
                    if (scenario != "approvals-run" && scenario != "agentrun-polls")
                    {
                        WriteUnsupported(output, id, method);
                        break;
                    }
                    var runId = hasParams && paramsProperty.TryGetProperty("runId", out var runIdProperty)
                        && runIdProperty.ValueKind == JsonValueKind.String
                        ? runIdProperty.GetString() ?? string.Empty
                        : string.Empty;
                    if (runId != "run-fake-0001")
                    {
                        WriteError(output, id, "run.not_found", "lifecycle", "run not found: " + runId,
                            new Dictionary<string, object?> { ["reason"] = "run.not_found", ["runId"] = runId });
                        break;
                    }
                    if (scenario == "agentrun-polls")
                    {
                        runStatusPolls++;
                        var pollDone = runStatusPolls >= 3;
                        Write(output, new Dictionary<string, object?>
                        {
                            ["protocol"] = 1,
                            ["id"] = id,
                            ["result"] = new Dictionary<string, object?>
                            {
                                ["runId"] = "run-fake-0001",
                                ["traceId"] = "tr-fake-run-1",
                                ["status"] = pollDone ? "completed" : "running",
                                ["startedAtMs"] = 1700000000100L,
                                ["endedAtMs"] = pollDone ? 1700000000900L : null,
                                ["exitCode"] = pollDone ? (object?)0 : null,
                                ["error"] = null,
                                ["pendingApprovals"] = 0,
                                ["cancelRequested"] = false,
                            },
                        });
                        break;
                    }
                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["result"] = new Dictionary<string, object?>
                        {
                            ["runId"] = "run-fake-0001",
                            ["traceId"] = "tr-fake-run-1",
                            ["status"] = runCancelRequested ? "cancelled" : "running",
                            ["startedAtMs"] = 1700000000100L,
                            ["endedAtMs"] = runCancelRequested ? 1700000000900L : null,
                            ["exitCode"] = null,
                            ["error"] = runCancelRequested ? "run_cancelled" : null,
                            ["pendingApprovals"] = approvalResolved ? 0 : 1,
                            ["cancelRequested"] = runCancelRequested,
                        },
                    });
                    break;
                }

                case "run.cancel":
                {
                    if (scenario != "approvals-run")
                    {
                        WriteUnsupported(output, id, method);
                        break;
                    }
                    var runId = hasParams && paramsProperty.TryGetProperty("runId", out var runIdProperty)
                        && runIdProperty.ValueKind == JsonValueKind.String
                        ? runIdProperty.GetString() ?? string.Empty
                        : string.Empty;
                    if (runId != "run-fake-0001")
                    {
                        WriteError(output, id, "run.not_found", "lifecycle", "run not found: " + runId,
                            new Dictionary<string, object?> { ["reason"] = "run.not_found", ["runId"] = runId });
                        break;
                    }
                    runCancelRequested = true;
                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["result"] = new Dictionary<string, object?>
                        {
                            ["runId"] = "run-fake-0001",
                            ["cancelled"] = true,
                            ["cancelRequested"] = true,
                            ["pendingApprovalsCancelled"] = 1,
                            ["status"] = "running",
                            ["note"] = "fake cancel note: pending approvals cancelled; in-flight work is not forcibly interrupted",
                        },
                    });
                    break;
                }

                case "invocations.list":
                {
                    if (scenario != "approvals-run")
                    {
                        WriteUnsupported(output, id, method);
                        break;
                    }
                    string? invStatus = null;
                    string? invCapability = null;
                    string? invTraceId = null;
                    string? invAgentRunId = null;
                    int? invMajor = null;
                    var invLimit = 50;
                    var invOffset = 0;
                    if (hasParams)
                    {
                        if (paramsProperty.TryGetProperty("status", out var invStatusProp) && invStatusProp.ValueKind == JsonValueKind.String)
                            invStatus = invStatusProp.GetString();
                        if (paramsProperty.TryGetProperty("capability", out var invCapProp) && invCapProp.ValueKind == JsonValueKind.String)
                            invCapability = invCapProp.GetString();
                        if (paramsProperty.TryGetProperty("traceId", out var invTraceProp) && invTraceProp.ValueKind == JsonValueKind.String)
                            invTraceId = invTraceProp.GetString();
                        if (paramsProperty.TryGetProperty("agentRunId", out var invAgentProp) && invAgentProp.ValueKind == JsonValueKind.String)
                            invAgentRunId = invAgentProp.GetString();
                        if (paramsProperty.TryGetProperty("major", out var invMajorProp) && invMajorProp.ValueKind == JsonValueKind.Number && invMajorProp.TryGetInt32(out var invMajorValue))
                            invMajor = invMajorValue;
                        if (paramsProperty.TryGetProperty("limit", out var invLimitProp) && invLimitProp.ValueKind == JsonValueKind.Number && invLimitProp.TryGetInt32(out var invLimitValue) && invLimitValue > 0)
                            invLimit = Math.Min(invLimitValue, 200);
                        if (paramsProperty.TryGetProperty("offset", out var invOffsetProp) && invOffsetProp.ValueKind == JsonValueKind.Number && invOffsetProp.TryGetInt32(out var invOffsetValue) && invOffsetValue >= 0)
                            invOffset = invOffsetValue;
                    }

                    var invAll = new List<Dictionary<string, object?>>
                    {
                        new()
                        {
                            ["invocationId"] = "inv-fake-agent-0001",
                            ["requestId"] = "agent-inv-fake-agent-0001",
                            ["capability"] = "kitx.system.info",
                            ["major"] = 1,
                            ["status"] = "succeeded",
                            ["traceId"] = "tr-fake-agent-0001",
                            ["principal"] = new Dictionary<string, object?>
                            {
                                ["kind"] = "agent_session",
                                ["id"] = "run-fake-0001",
                                ["onBehalfOf"] = new Dictionary<string, object?> { ["kind"] = "local_user", ["id"] = "u-fake" },
                            },
                            ["startedAtUnixMs"] = 1700000100000L,
                            ["timing"] = new Dictionary<string, object?> { ["durationMs"] = 7 },
                            ["replayed"] = false,
                            ["agentRunId"] = "run-fake-0001",
                        },
                        new()
                        {
                            ["invocationId"] = "inv-fake-normal-0002",
                            ["requestId"] = "smoke-invoke-normal",
                            ["capability"] = "kitx.system.info",
                            ["major"] = 1,
                            ["status"] = "succeeded",
                            ["traceId"] = "tr-fake-normal-0002",
                            ["principal"] = new Dictionary<string, object?> { ["kind"] = "local_user", ["id"] = "u-fake" },
                            ["startedAtUnixMs"] = 1700000000000L,
                            ["timing"] = new Dictionary<string, object?> { ["durationMs"] = 3 },
                            ["replayed"] = false,
                        },
                        new()
                        {
                            ["invocationId"] = "inv-fake-failed-0003",
                            ["requestId"] = "smoke-invoke-failed",
                            ["capability"] = "kitx.tmpfs.read",
                            ["major"] = 1,
                            ["status"] = "failed",
                            ["traceId"] = "tr-fake-failed-0003",
                            ["principal"] = new Dictionary<string, object?> { ["kind"] = "local_user", ["id"] = "u-fake" },
                            ["startedAtUnixMs"] = 1699999900000L,
                            ["timing"] = new Dictionary<string, object?> { ["durationMs"] = 1 },
                            ["replayed"] = false,
                            ["errorCode"] = "permission.denied",
                        },
                    };

                    bool InvMatches(Dictionary<string, object?> item)
                    {
                        if (invStatus is not null && !string.Equals(item["status"] as string, invStatus, StringComparison.Ordinal))
                            return false;
                        if (invCapability is not null && !string.Equals(item["capability"] as string, invCapability, StringComparison.Ordinal))
                            return false;
                        if (invTraceId is not null && !string.Equals(item.TryGetValue("traceId", out var traceValue) ? traceValue as string : null, invTraceId, StringComparison.Ordinal))
                            return false;
                        if (invAgentRunId is not null && !string.Equals(item.TryGetValue("agentRunId", out var agentValue) ? agentValue as string : null, invAgentRunId, StringComparison.Ordinal))
                            return false;
                        if (invMajor is not null && !Equals(item["major"], invMajor.Value))
                            return false;
                        return true;
                    }

                    var invFiltered = invAll.Where(InvMatches).ToList();
                    var invPage = invFiltered.Skip(invOffset).Take(invLimit).ToList();
                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["result"] = new Dictionary<string, object?>
                        {
                            ["available"] = true,
                            ["source"] = "in-memory",
                            ["retention"] = "in-memory; newest MAX_RECENT_INVOCATIONS; cleared on node restart",
                            ["maxRetained"] = 200,
                            ["invocations"] = invPage,
                            ["total"] = invFiltered.Count,
                            ["limit"] = invLimit,
                            ["offset"] = invOffset,
                            ["hasMore"] = invOffset + invPage.Count < invFiltered.Count,
                        },
                    });
                    break;
                }

                case "workflow.validate":
                {
                    if (scenario != "workflow-run")
                    {
                        WriteUnsupported(output, id, method);
                        break;
                    }
                    if (!hasParams || !paramsProperty.TryGetProperty("workflow", out var validateWorkflowProperty)
                        || validateWorkflowProperty.ValueKind is not (JsonValueKind.Object or JsonValueKind.String))
                    {
                        WriteError(output, id, "invalid_argument", "protocol", "workflow.validate requires workflow (object or JSON text)",
                            new Dictionary<string, object?> { ["reason"] = "workflow_parse_error" });
                        break;
                    }
                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["result"] = new Dictionary<string, object?>
                        {
                            ["workflowId"] = "wf-cli-system-info",
                            ["workflowRevision"] = 1,
                            ["valid"] = true,
                            ["errorCount"] = 0,
                            ["warningCount"] = 0,
                            ["issues"] = new List<object>
                            {
                                new Dictionary<string, object?>
                                {
                                    ["code"] = "workflow.normalized",
                                    ["severity"] = "info",
                                    ["message"] = "fake normalized info",
                                    ["nodeId"] = null,
                                    ["edgeId"] = null,
                                    ["path"] = null,
                                },
                            },
                            ["order"] = new List<string> { "info", "has_cpu", "gate", "info_again" },
                            ["requirements"] = new Dictionary<string, object?>
                            {
                                ["capabilities"] = new List<string> { "kitx.system.info@1" },
                                ["permissions"] = new List<string>(),
                                ["effects"] = new List<string> { "pure" },
                                ["resources"] = new List<string>(),
                                ["approvals"] = new List<string>(),
                                ["contractApproval"] = new List<string>(),
                                ["unresolved"] = new List<string>(),
                            },
                            ["normalizedEdges"] = 3,
                            ["availability"] = new List<object>
                            {
                                new Dictionary<string, object?>
                                {
                                    ["capability"] = "kitx.system.info@1",
                                    ["available"] = true,
                                    ["testOnly"] = false,
                                    ["reason"] = null,
                                },
                            },
                            ["runnable"] = true,
                            ["authorizationPlan"] = new Dictionary<string, object?>
                            {
                                ["schema"] = "kitx.workflow-authorization-plan/1",
                                ["planDigest"] = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                ["workflowId"] = "wf-cli-system-info",
                                ["workflowRevision"] = 1,
                                ["entries"] = new List<object>
                                {
                                    new Dictionary<string, object?>
                                    {
                                        ["capability"] = "kitx.system.info@1",
                                        ["resources"] = new List<string>(),
                                        ["maxCalls"] = 2,
                                        ["requireApproval"] = false,
                                    },
                                },
                                ["gated"] = new List<string>(),
                                ["empty"] = false,
                            },
                            ["authorizationPlanError"] = null,
                        },
                    });
                    break;
                }

                case "run.trace":
                {
                    if (scenario != "workflow-run")
                    {
                        WriteUnsupported(output, id, method);
                        break;
                    }
                    var traceRunId = hasParams && paramsProperty.TryGetProperty("runId", out var traceRunProperty)
                        && traceRunProperty.ValueKind == JsonValueKind.String
                        ? traceRunProperty.GetString() ?? string.Empty : string.Empty;
                    if (traceRunId != "run-fake-workflow-0001")
                    {
                        WriteError(output, id, "run.not_found", "lifecycle", "run not found: " + traceRunId,
                            new Dictionary<string, object?> { ["reason"] = "run.not_found", ["runId"] = traceRunId });
                        break;
                    }
                    var traceAfterSeq = 0L;
                    var traceHasAfterSeq = false;
                    var traceLimit = 50;
                    if (hasParams)
                    {
                        if (paramsProperty.TryGetProperty("afterSeq", out var traceAfterProperty)
                            && traceAfterProperty.ValueKind == JsonValueKind.Number
                            && traceAfterProperty.TryGetInt64(out var traceAfterValue) && traceAfterValue >= 0)
                        {
                            traceAfterSeq = traceAfterValue;
                            traceHasAfterSeq = true;
                        }
                        if (paramsProperty.TryGetProperty("limit", out var traceLimitProperty)
                            && traceLimitProperty.ValueKind == JsonValueKind.Number
                            && traceLimitProperty.TryGetInt32(out var traceLimitValue) && traceLimitValue > 0)
                            traceLimit = Math.Min(traceLimitValue, 2000);
                    }

                    var allTraceEvents = new List<Dictionary<string, object?>>();
                    for (var traceIndex = 1; traceIndex <= 7; traceIndex++)
                    {
                        var traceKind = traceIndex switch
                        {
                            1 => "run.started",
                            2 => "node.started",
                            3 => "node.succeeded",
                            4 => "node.started",
                            5 => "node.succeeded",
                            6 => "node.started",
                            _ => "run.finished",
                        };
                        var traceNodeId = traceIndex switch { 2 or 3 => "info", 4 or 5 => "has_cpu", 6 => "gate", _ => (string?)null };
                        var traceCapability = traceIndex is 2 or 3 ? "kitx.system.info" : null;
                        allTraceEvents.Add(new Dictionary<string, object?>
                        {
                            ["seq"] = traceIndex,
                            ["atMs"] = 1700000400100L + traceIndex * 10L,
                            ["runId"] = "run-fake-workflow-0001",
                            ["traceId"] = "tr-fake-workflow-0001",
                            ["kind"] = traceKind,
                            ["nodeId"] = traceNodeId,
                            ["capability"] = traceCapability,
                            ["detail"] = new Dictionary<string, object?> { ["sanitized"] = "fake-trace-detail-" + traceIndex },
                            ["detailDigest"] = "sha256:fake-trace-digest-" + traceIndex,
                        });
                    }
                    var traceFiltered = allTraceEvents.Where(e => Convert.ToInt64(e["seq"]) > traceAfterSeq).ToList();
                    var tracePage = traceFiltered.Take(traceLimit).ToList();
                    var traceResult = new Dictionary<string, object?>
                    {
                        ["runId"] = "run-fake-workflow-0001",
                        ["traceId"] = "tr-fake-workflow-0001",
                        ["available"] = true,
                        ["events"] = tracePage,
                        ["total"] = allTraceEvents.Count,
                        ["returned"] = tracePage.Count,
                        ["truncated"] = traceFiltered.Count > tracePage.Count,
                        ["redaction"] = new Dictionary<string, object?>
                        {
                            ["policy"] = "fake-redact-policy",
                            ["fields"] = new List<string> { "/events/0/detail" },
                        },
                    };
                    if (traceHasAfterSeq)
                        traceResult["afterSeq"] = traceAfterSeq;
                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["result"] = traceResult,
                    });
                    break;
                }

                default:
                    Write(output, new Dictionary<string, object?>
                    {
                        ["protocol"] = 1,
                        ["id"] = id,
                        ["error"] = new Dictionary<string, object?>
                        {
                            ["code"] = "protocol.error",
                            ["layer"] = "protocol",
                            ["retryable"] = false,
                            ["message"] = "fake node: unsupported method " + method,
                        },
                    });
                    break;
            }
        }

        return 0;
    }

    private static void Write(StreamWriter output, Dictionary<string, object?> frame) =>
        output.WriteLine(JsonSerializer.Serialize(frame));

    private static void WriteError(StreamWriter output, string id, string code, string layer, string message,
        Dictionary<string, object?> details) =>
        Write(output, new Dictionary<string, object?>
        {
            ["protocol"] = 1,
            ["id"] = id,
            ["error"] = new Dictionary<string, object?>
            {
                ["code"] = code,
                ["layer"] = layer,
                ["retryable"] = false,
                ["message"] = message,
                ["details"] = details,
            },
        });

    private static void WriteUnsupported(StreamWriter output, string id, string method) =>
        WriteError(output, id, "protocol.error", "protocol", "fake node: unsupported method " + method,
            new Dictionary<string, object?> { ["reason"] = "unsupported_method" });

    private static void WriteInvokeResult(StreamWriter output, JsonElement invokeRoot, ref int sequence)
    {
        sequence++;

        var id = invokeRoot.TryGetProperty("id", out var idProperty) ? idProperty.GetString() ?? string.Empty : string.Empty;

        JsonElement input = default;
        if (invokeRoot.TryGetProperty("params", out var paramsProperty) && paramsProperty.ValueKind == JsonValueKind.Object
            && paramsProperty.TryGetProperty("input", out var inputProperty))
        {
            input = inputProperty.Clone();
        }

        var echo = input.ValueKind == JsonValueKind.Undefined
            ? JsonSerializer.SerializeToElement(new Dictionary<string, object?>())
            : input;

        Write(output, new Dictionary<string, object?>
        {
            ["protocol"] = 1,
            ["id"] = id,
            ["invocationId"] = "inv-fake-" + sequence.ToString("D4"),
            ["status"] = "succeeded",
            ["output"] = echo,
            ["binding"] = new Dictionary<string, object?>
            {
                ["capability"] = "kitx.system.info",
                ["major"] = 1,
                ["contractDigest"] = "sha256:" + new string('0', 64),
                ["providerId"] = "kitx.fake",
                ["providerVersion"] = "0.0.0-fake",
                ["node"] = "node-fake",
            },
            ["traceId"] = "tr-fake-" + sequence.ToString("D4"),
            ["replayed"] = false,
            ["timing"] = new Dictionary<string, object?>
            {
                ["startedAt"] = "2026-12-21T00:00:00.000Z",
                ["endedAt"] = "2026-12-21T00:00:00.000Z",
                ["durationMs"] = 0,
            },
        });
    }
}