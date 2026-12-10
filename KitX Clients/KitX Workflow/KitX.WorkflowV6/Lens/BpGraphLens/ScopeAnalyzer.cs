namespace KitX.WorkflowV6.Lens.BpGraphLens;

using KitX.Core.Contract.Workflow;
using KitX.WorkflowV6.Ir;

// ─────────────────────────────────────────────────────────────────────────────
// ScopeAnalyzer — walks the Blueprint's exec topology to discover sub-scope regions.
//
// The analysis mirrors the structured-reduction walk (StructuralReducer.WalkStructured)
// and the reverse translator's WalkExecChain, but its sole purpose is to collect
// *which nodes belong to which sub-scope*. It does not validate or build IR.
//
// The traversal itself is shared: both this analyzer and StructuralReducer drive the
// ExecGraphWalker skeleton (sub-scope recursion + End-pin continuation), differing only
// in the per-node hooks. See ExecGraphWalker for the traversal contract.
//
// Algorithm:
//   1. Index exec edges via GraphIndex (loose exec index — source-pin-only filter,
//      matching the original IndexExecOut which never inspected the target pin).
//   2. Walk from EntryNode.Exec. Maintain a "current scope" node-set (null at top level).
//   3. At each node:
//        • Control-flow node (Branch/Each/While/Switch): belongs to current scope.
//          For each sub-scope output pin (True/False/Body/arms/Default) create a fresh
//          child scope-set + ScopeRegion and recurse at depth+1. Then continue from
//          the End pin into the current scope.
//        • Terminator (break/continue): belongs to current scope; chain ends.
//        • Ordinary node: belongs to current scope; continue from Exec out.
//   4. After walking, compute each region's bounding box from its nodes' coordinates.
//
// This is a full O(V+E) re-computation, called after every connectivity-changing BP
// edit. Workflows are far smaller than the BF-compiler demo, so latency is negligible.
// ─────────────────────────────────────────────────────────────────────────────

/// <summary>
/// Default <see cref="IScopeAnalyzer"/> implementation. Walks the exec topology to
/// produce one <see cref="ScopeRegion"/> per control-flow sub-scope.
/// </summary>
internal sealed class ScopeAnalyzer : IScopeAnalyzer
{
    private const double FramePadding = 24.0;

    /// <inheritdoc/>
    public IReadOnlyList<ScopeRegion> Analyze(Blueprint blueprint)
    {
        ArgumentNullException.ThrowIfNull(blueprint);
        if (blueprint.Nodes.Count == 0) return [];

        // Duplicate canvas ids are malformed; analysis keeps the first node instead of
        // throwing (the structural checker reports the duplicates).
        var byId = new Dictionary<string, BlueprintNode>(StringComparer.Ordinal);
        foreach (var node in blueprint.Nodes)
            byId.TryAdd(node.Id, node);
        var graph = new GraphIndex(blueprint);
        // Entry or PluginTrigger (trigger entry node replaces Entry when TriggerType=PluginEvent).
        var entry = blueprint.Nodes.FirstOrDefault(n => n is EntryNode or PluginTriggerNode);
        if (entry is null) return [];

        var regions = new List<ScopeRegion>();

        // Top-level walk: currentScope is null (top-level nodes are not framed).
        // Scope paths follow the ExecGraphWalker convention: root = NodePath.Top.
        var visitor = new ScopeCollectVisitor(regions);
        visitor.Walk(graph, entry.Id, BpPinNames.Exec, NodePath.Top);

        // Compute bounding boxes from node coordinates. A parent region's frame must
        // ENCLOSE all its nested sub-regions. The old implementation searched ALL regions
        // for each region's children (O(R²·N)); the parent→children map below is built in
        // one pass (O(R+N)) and walked bottom-up.
        var boxes = ComputeBoxes(regions, byId);
        return [.. regions.Select(r => r with { X = boxes[r.ScopeId].X, Y = boxes[r.ScopeId].Y, Width = boxes[r.ScopeId].Width, Height = boxes[r.ScopeId].Height })];
    }

    private readonly record struct Box(double X, double Y, double Width, double Height);

    private static Dictionary<string, Box> ComputeBoxes(
        IReadOnlyList<ScopeRegion> regions, Dictionary<string, BlueprintNode> byId)
    {
        // Which region owns each node (a node belongs to exactly one exec scope).
        var ownerRegionByNode = new Dictionary<string, string>(StringComparer.Ordinal);
        foreach (var r in regions)
            foreach (var nodeId in r.NodeIds)
                ownerRegionByNode.TryAdd(nodeId, r.ScopeId);

        // Parent = the region owning this region's control-flow node (empty key = root).
        var children = new Dictionary<string, List<ScopeRegion>>(StringComparer.Ordinal);
        foreach (var r in regions)
        {
            var parent = ownerRegionByNode.TryGetValue(r.OwnerNodeId, out var owner) && owner != r.ScopeId
                ? owner
                : string.Empty;
            if (!children.TryGetValue(parent, out var list))
                children[parent] = list = new List<ScopeRegion>();
            list.Add(r);
        }

        var boxes = new Dictionary<string, Box>(regions.Count, StringComparer.Ordinal);
        Compute(string.Empty);
        return boxes;

        void Compute(string parentKey)
        {
            if (!children.TryGetValue(parentKey, out var list)) return;
            foreach (var region in list)
            {
                Compute(region.ScopeId);
                boxes[region.ScopeId] = BoxOf(region);
            }
        }

        Box BoxOf(ScopeRegion region)
        {
            if (region.NodeIds.Count == 0)
            {
                // Empty body: place a minimal frame at the owner node's position.
                return byId.TryGetValue(region.OwnerNodeId, out var emptyOwner)
                    ? new Box(emptyOwner.X + emptyOwner.Width + FramePadding, emptyOwner.Y, 80, 50)
                    : default;
            }

            double minX = double.MaxValue, minY = double.MaxValue;
            double maxX = double.MinValue, maxY = double.MinValue;
            foreach (var nodeId in region.NodeIds)
            {
                if (!byId.TryGetValue(nodeId, out var n)) continue;
                minX = Math.Min(minX, n.X);
                minY = Math.Min(minY, n.Y);
                maxX = Math.Max(maxX, n.X + n.Width);
                maxY = Math.Max(maxY, n.Y + n.Height);
            }
            if (minX == double.MaxValue) return default;

            // Merge direct children's frames (they already include their descendants).
            if (children.TryGetValue(region.ScopeId, out var nested))
            {
                foreach (var child in nested)
                {
                    var cb = boxes[child.ScopeId];
                    minX = Math.Min(minX, cb.X);
                    minY = Math.Min(minY, cb.Y);
                    maxX = Math.Max(maxX, cb.X + cb.Width);
                    maxY = Math.Max(maxY, cb.Y + cb.Height);
                }
            }

            return new Box(
                minX - FramePadding,
                minY - FramePadding,
                (maxX - minX) + FramePadding * 2,
                (maxY - minY) + FramePadding * 2);
        }
    }

    // ── ExecGraphWalker visitor: sub-scope region collection ──
    //
    // Semantics preserved from the original WalkChain:
    //   • Global visited set — repeated visits are skipped silently.
    //   • Control-flow node itself belongs to the CURRENT scope; each sub-scope pin
    //     (except End) opens a fresh child scope-set + ScopeRegion placeholder whose
    //     NodeIds are back-filled on exit (nested regions append AFTER the placeholder,
    //     so the recorded index is stable — the regions[^1] clobbering regression).
    //   • Region Depth = nesting depth (0 = direct child of top-level), derived from
    //     the scope path: root NodePath.Top = 1 segment.

    private sealed class ScopeCollectVisitor : ExecGraphWalker
    {
        private readonly List<ScopeRegion> _regions;
        private readonly HashSet<string> _globalVisited = new();
        private readonly Stack<HashSet<string>?> _scopes = new();
        private readonly Stack<int> _regionIndexes = new();

        public ScopeCollectVisitor(List<ScopeRegion> regions)
        {
            _regions = regions;
            _scopes.Push(null);  // top level: no frame — nodes are not collected.
        }

        protected override VisitDecision OnNode(BlueprintNode node, string scopePath)
        {
            if (!_globalVisited.Add(node.Id)) return VisitDecision.Skip;
            _scopes.Peek()?.Add(node.Id);
            return VisitDecision.Visit;
        }

        protected override void OnEnterSubScope(BuiltinFunctionNode fn, string pinName, string childScopePath)
        {
            var childScope = new HashSet<string>();
            _scopes.Push(childScope);

            // Record the index BEFORE recursing: nested scopes append their own regions
            // afterwards, so regions[^1] would not reference this placeholder.
            var regionIndex = _regions.Count;
            _regions.Add(new ScopeRegion
            {
                ScopeId = $"{fn.Id}:{pinName}",
                OwnerNodeId = fn.Id,
                OwnerFunctionName = fn.FunctionName,
                ScopeKind = DeriveScopeKind(fn.FunctionName, pinName),
                Depth = NestedDepth(childScopePath),
                NodeIds = [],  // filled on exit, below
                X = 0, Y = 0, Width = 0, Height = 0,  // computed later
            });
            _regionIndexes.Push(regionIndex);
        }

        protected override void OnExitSubScope(BuiltinFunctionNode fn, string pinName, string childScopePath)
        {
            var childScope = _scopes.Pop()!;  // walker guarantees Push/Pop pairing
            var regionIndex = _regionIndexes.Pop();
            // Replace THIS placeholder region's NodeIds with the collected set.
            var placeholder = _regions[regionIndex];
            _regions[regionIndex] = placeholder with { NodeIds = [.. childScope] };
        }

        /// <summary>
        /// Nesting depth of a scope path (0 = direct child of top level). The root walk
        /// seeds NodePath.Top ("/top", 1 segment) and every sub-scope appends one
        /// segment: "/top/then" → 1 segment above root → depth 0.
        ///
        /// Switch arms are the exception: NodePath.Arm appends TWO segments
        /// ("/top/arm/0"), so a naive slash count made every arm one level deeper than a
        /// then/else/body scope at the same nesting. The arm index belongs to the "arm"
        /// segment and must not count as a level.
        /// </summary>
        private static int NestedDepth(string scopePath)
        {
            var parts = scopePath.Split('/', StringSplitOptions.RemoveEmptyEntries);
            int groups = 0;
            for (int i = 1; i < parts.Length; i++)   // skip the root "top"
            {
                if (i > 1 && parts[i - 1] == "arm" && int.TryParse(parts[i], out _))
                    continue;   // the numeric index of an arm segment
                groups++;
            }
            return Math.Max(0, groups - 1);
        }

        /// <summary>
        /// Maps a control-flow function name + sub-scope pin name to a human-readable label.
        /// </summary>
        private static string DeriveScopeKind(string functionName, string pinName) => functionName switch
        {
            "Branch" => pinName == BpPinNames.True ? "Then"
                        : pinName == BpPinNames.False ? "Else"
                        : pinName,
            "Each" or "While" => pinName == BpPinNames.Body ? "Body" : pinName,
            "Switch" => pinName == BpPinNames.Default ? "Default"
                        : int.TryParse(pinName, out _) ? $"Arm:{pinName}"
                        : pinName,
            _ => pinName,
        };
    }
}
