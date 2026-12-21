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