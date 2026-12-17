//! 远端能力目录与路由：目录内容只是「线索」（未验证），真正的安全判定永远在目标 Node。
//!
//! 发现 → 目录（按 nodeId 合并，只保留最近一次广告的可用能力）→ 路由选择
//! （capability/major/契约摘要/可用性过滤，确定性排序）→ 生成 CallRequest。
//! 发现 TTL / 会话存在 / 授权有效 / 能力就绪是不同概念（08 §9）；本目录只表达
//! “对端声称有这个能力”与最近刷新时间，`available` 是对方广告字段，不能当成信任。

use std::collections::HashMap;
use std::sync::RwLock;

use kitx_kernel::{CatalogueEntry, ErrorCode};
use kitx_standard::json::JsonValue;

use crate::error::RemoteError;
use crate::util::obj;

/// 对端发布的一条能力广告（来自它的本地 `Kernel::catalogue()`，经会话取得）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteCapabilityEntry {
    pub node_id: String,
    pub capability: String,
    pub major: u32,
    pub contract_digest: String,
    pub summary: String,
    pub available: bool,
    pub unavailable_reason: Option<String>,
    pub effects: String,
    pub permissions: Vec<String>,
    pub last_seen_unix_ms: i64,
}

impl RemoteCapabilityEntry {
    pub fn key(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }

    pub fn is_available(&self) -> bool {
        self.available
    }
}

/// 路由查询条件。
#[derive(Clone, Debug, Default)]
pub struct RouteQuery {
    pub capability: String,
    pub major: u32,
    /// 调用方期望的契约摘要（来自本地已知契约或上一次绑定）；只接受一致候选。
    pub expected_contract_digest: Option<String>,
    /// 用户/策略指定的首选 node；仍须通过能力过滤。
    pub preferred_node: Option<String>,
}

impl RouteQuery {
    pub fn new(capability: impl Into<String>, major: u32) -> Self {
        Self {
            capability: capability.into(),
            major,
            expected_contract_digest: None,
            preferred_node: None,
        }
    }

    pub fn with_expected_contract_digest(mut self, digest: impl Into<String>) -> Self {
        self.expected_contract_digest = Some(digest.into());
        self
    }

    pub fn with_preferred_node(mut self, node_id: impl Into<String>) -> Self {
        self.preferred_node = Some(node_id.into());
        self
    }
}

/// 路由结果：具体到 node + capability@major + 契约摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub node_id: String,
    pub capability: String,
    pub major: u32,
    pub contract_digest: String,
}

#[derive(Default)]
pub struct RemoteDirectory {
    entries: RwLock<HashMap<(String, String, u32), RemoteCapabilityEntry>>,
}

impl RemoteDirectory {
    pub fn new() -> Self {
        Self::default()
    }

    /// 用对端 `Kernel::catalogue()` 的快照整体替换该 node 的广告。
    pub fn upsert_catalogue(&self, node_id: &str, catalogue: &[CatalogueEntry], now_ms: i64) {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|(node, _, _), _| node != node_id);
        for entry in catalogue {
            let item = RemoteCapabilityEntry {
                node_id: node_id.to_string(),
                capability: entry.capability.clone(),
                major: entry.major,
                contract_digest: entry.contract_digest.clone(),
                summary: entry.summary.clone(),
                available: entry.available,
                unavailable_reason: entry.unavailable_reason.clone(),
                effects: entry.effects.as_str().to_string(),
                permissions: entry.permissions.iter().map(|p| p.scope.clone()).collect(),
                last_seen_unix_ms: now_ms,
            };
            guard.insert(
                (node_id.to_string(), item.capability.clone(), item.major),
                item,
            );
        }
    }

    pub fn remove_peer(&self, node_id: &str) -> usize {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = guard.len();
        guard.retain(|(node, _, _), _| node != node_id);
        before - guard.len()
    }

    /// 所有广告，确定性排序（capability, major, nodeId）。
    pub fn entries(&self) -> Vec<RemoteCapabilityEntry> {
        let guard = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut items: Vec<RemoteCapabilityEntry> = guard.values().cloned().collect();
        items.sort_by(|left, right| {
            (&left.capability, left.major, &left.node_id).cmp(&(
                &right.capability,
                right.major,
                &right.node_id,
            ))
        });
        items
    }

    pub fn find(&self, capability: &str, major: u32) -> Vec<RemoteCapabilityEntry> {
        self.entries()
            .into_iter()
            .filter(|entry| entry.capability == capability && entry.major == major)
            .collect()
    }

    /// 路由：过滤 capability/major →（可选）契约摘要 → 可用性；preferred_node 优先，
    /// 然后按 nodeId 字典序确定性选取。目录是线索，调用后仍由目标节点复核。
    pub fn route(&self, query: &RouteQuery) -> Result<Route, RemoteError> {
        let candidates = self.find(&query.capability, query.major);
        if candidates.is_empty() {
            return Err(RemoteError::new(
                ErrorCode::CAPABILITY_UNAVAILABLE,
                format!(
                    "no remote node advertises {}@{}",
                    query.capability, query.major
                ),
            )
            .with_reason("no_remote_candidate")
            .with_detail(
                "missing",
                JsonValue::Array(vec![JsonValue::String(format!(
                    "{}@{}",
                    query.capability, query.major
                ))]),
            ));
        }
        let mut ready: Vec<RemoteCapabilityEntry> = candidates
            .into_iter()
            .filter(|entry| entry.available)
            .filter(|entry| match &query.expected_contract_digest {
                Some(expected) => &entry.contract_digest == expected,
                None => true,
            })
            .collect();
        if ready.is_empty() {
            return Err(RemoteError::new(
                ErrorCode::CAPABILITY_UNAVAILABLE,
                format!(
                    "remote candidates for {}@{} are unavailable or have a different contract digest",
                    query.capability, query.major
                ),
            )
            .with_reason("remote_unavailable"));
        }
        ready.sort_by(|left, right| {
            let left_preferred = query.preferred_node.as_deref() == Some(left.node_id.as_str());
            let right_preferred = query.preferred_node.as_deref() == Some(right.node_id.as_str());
            right_preferred
                .cmp(&left_preferred)
                .then_with(|| left.node_id.cmp(&right.node_id))
        });
        let chosen = &ready[0];
        Ok(Route {
            node_id: chosen.node_id.clone(),
            capability: chosen.capability.clone(),
            major: chosen.major,
            contract_digest: chosen.contract_digest.clone(),
        })
    }

    /// 便于 UI/审计展示的 JSON 列表（不是 wire 协议的一部分）。
    pub fn entries_json(&self) -> JsonValue {
        JsonValue::Array(
            self.entries()
                .into_iter()
                .map(|entry| {
                    let mut pairs: Vec<(&str, JsonValue)> = vec![
                        ("nodeId", JsonValue::String(entry.node_id.clone())),
                        ("capability", JsonValue::String(entry.capability.clone())),
                        ("major", crate::util::u64_json(entry.major as u64)),
                        (
                            "contractDigest",
                            JsonValue::String(entry.contract_digest.clone()),
                        ),
                        ("summary", JsonValue::String(entry.summary.clone())),
                        ("available", JsonValue::Bool(entry.available)),
                        ("effects", JsonValue::String(entry.effects.clone())),
                        (
                            "lastSeenUnixMs",
                            crate::util::u64_json(entry.last_seen_unix_ms.max(0) as u64),
                        ),
                    ];
                    if let Some(reason) = &entry.unavailable_reason {
                        pairs.push(("unavailableReason", JsonValue::String(reason.clone())));
                    }
                    obj(pairs)
                })
                .collect(),
        )
    }
}
