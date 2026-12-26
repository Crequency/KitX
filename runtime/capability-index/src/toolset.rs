//! 每轮 `ToolSet` 动态装卸载与候选工具视图收窄（RFC-0001 纯同步、确定性、纯加法）。
//!
//! `ToolSet` 只持有当前轮允许投递给模型的已隔离工具 schema（untrusted-data notice 与
//! defense-in-depth 文本缓解，**不是授权或执行安全边界**；真实授权与隔离严格由
//! `AgentRuntime → Kernel` 的 `AutonomyLevel` / `BaselineGuard` / `Grant` / `Approval` 保证）：
//! - 从 `CapabilityIndex` 按 `capability@major` 按需挂载净化后的完整 input/output schema；
//! - 超出 `ToolSetBudget` 时明确返回 `BudgetExceeded`，绝不静默截断 schema；
//! - `filter_authorized` 仅为候选工具视图收窄辅助方法，按当前 Agent principal 可见能力键
//!   收窄集合，不替代 Kernel 授权判定；
//! - `active_tools` 按 `capability` 再 `major` 升序输出，JSON 序列化确定/幂等，
//!   保护模型 prompt cache 前缀稳定。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use kitx_standard::json::{to_json_string as serialize_json, JsonValue, Number};

use crate::index::CapabilityIndex;
use crate::isolation::{
    sanitize_untrusted_text, IsolatedToolSchema, TrustOrigin, DATA_ONLY_NOTICE,
};
use crate::model::CapabilityKey;

/// 默认最多挂载 16 个工具。
pub const DEFAULT_MAX_TOOLS: usize = 16;
/// 默认全部工具 input/output schema JSON 字节预算 64 KiB。
pub const DEFAULT_MAX_SCHEMA_BYTES: usize = 65_536;
/// 单条工具摘要清理后的字符预算。
pub const DEFAULT_SUMMARY_MAX_CHARS: usize = 1_024;
/// ToolSet 序列化格式标识（不是 wire 协议）。
pub const TOOLSET_FORMAT: &str = "kitx.toolset/1";

/// 每轮工具挂载预算。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolSetBudget {
    pub max_tools: usize,
    pub max_schema_bytes: usize,
}

impl ToolSetBudget {
    pub fn new(max_tools: usize, max_schema_bytes: usize) -> Self {
        Self {
            max_tools,
            max_schema_bytes,
        }
    }

    pub fn with_max_tools(mut self, max_tools: usize) -> Self {
        self.max_tools = max_tools;
        self
    }

    pub fn with_max_schema_bytes(mut self, max_schema_bytes: usize) -> Self {
        self.max_schema_bytes = max_schema_bytes;
        self
    }
}

impl Default for ToolSetBudget {
    fn default() -> Self {
        Self {
            max_tools: DEFAULT_MAX_TOOLS,
            max_schema_bytes: DEFAULT_MAX_SCHEMA_BYTES,
        }
    }
}

/// 预算超限的具体维度。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolSetBudgetKind {
    MaxTools,
    MaxSchemaBytes,
}

impl ToolSetBudgetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ToolSetBudgetKind::MaxTools => "max_tools",
            ToolSetBudgetKind::MaxSchemaBytes => "max_schema_bytes",
        }
    }
}

/// ToolSet 挂载/装载错误（明确失败，不静默截断 schema）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolSetError {
    UnknownCapability {
        capability_id: String,
    },
    BudgetExceeded {
        kind: ToolSetBudgetKind,
        limit: usize,
        requested: usize,
    },
}

impl ToolSetError {
    pub fn is_budget_exceeded(&self) -> bool {
        matches!(self, ToolSetError::BudgetExceeded { .. })
    }
}

impl fmt::Display for ToolSetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ToolSetError::UnknownCapability { capability_id } => {
                write!(f, "unknown capability in index: {}", capability_id)
            }
            ToolSetError::BudgetExceeded {
                kind,
                limit,
                requested,
            } => write!(
                f,
                "toolset budget exceeded ({}): requested {}, limit {}",
                kind.as_str(),
                requested,
                limit
            ),
        }
    }
}

impl std::error::Error for ToolSetError {}

/// 一次 `mount_from_index` 的结果（计数与稳定排序后的挂载键）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountReport {
    pub mounted: Vec<CapabilityKey>,
    pub total_tools: usize,
    pub schema_bytes: usize,
}

/// 当前轮工具集合：只读确定性输出，显式预算与授权过滤。
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSet {
    budget: ToolSetBudget,
    entries: BTreeMap<CapabilityKey, IsolatedToolSchema>,
}

impl Default for ToolSet {
    fn default() -> Self {
        Self::new(ToolSetBudget::default())
    }
}

impl ToolSet {
    pub fn new(budget: ToolSetBudget) -> Self {
        Self {
            budget,
            entries: BTreeMap::new(),
        }
    }

    pub fn budget(&self) -> ToolSetBudget {
        self.budget
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, key: &CapabilityKey) -> bool {
        self.entries.contains_key(key)
    }

    /// 当前全部工具 input/output schema JSON 的字节总数（溢出时饱和为 `usize::MAX`）。
    pub fn schema_bytes(&self) -> usize {
        match compute_schema_bytes_checked(&self.entries) {
            Some(bytes) => bytes,
            None => usize::MAX,
        }
    }

    /// 按需从索引挂载完整工具 schema。
    ///
    /// - 原子语义：任一 key 未知/预算超限时整个调用失败，当前集合保持不变；
    /// - 重复挂载同 key 为幂等更新；
    /// - `origins` 缺少某个 key 时默认 `TrustOrigin::ThirdPartyManifest`（最不可信，fail-safe）；
    /// - 超出 `max_tools` 或 `max_schema_bytes` 返回 `ToolSetError::BudgetExceeded`。
    pub fn mount_from_index(
        &mut self,
        index: &CapabilityIndex,
        keys: &[CapabilityKey],
        origins: &BTreeMap<CapabilityKey, TrustOrigin>,
    ) -> Result<MountReport, ToolSetError> {
        // 前置工具数限额：超限立即失败，不做任何 schema 查找/净化/序列化。
        let mut target_keys: BTreeSet<CapabilityKey> = self.entries.keys().cloned().collect();
        target_keys.extend(keys.iter().cloned());
        if target_keys.len() > self.budget.max_tools {
            return Err(ToolSetError::BudgetExceeded {
                kind: ToolSetBudgetKind::MaxTools,
                limit: self.budget.max_tools,
                requested: target_keys.len(),
            });
        }
        let mut staged = self.entries.clone();
        let mut mounted: BTreeSet<CapabilityKey> = BTreeSet::new();
        let Some(mut schema_bytes) = compute_schema_bytes_checked(&staged) else {
            return Err(ToolSetError::BudgetExceeded {
                kind: ToolSetBudgetKind::MaxSchemaBytes,
                limit: self.budget.max_schema_bytes,
                requested: usize::MAX,
            });
        };
        if schema_bytes > self.budget.max_schema_bytes {
            return Err(ToolSetError::BudgetExceeded {
                kind: ToolSetBudgetKind::MaxSchemaBytes,
                limit: self.budget.max_schema_bytes,
                requested: schema_bytes,
            });
        }
        let mut bytes_by_key: BTreeMap<CapabilityKey, usize> = staged
            .iter()
            .filter_map(|(key, tool)| {
                let bytes = tool
                    .input_schema_json()
                    .len()
                    .checked_add(tool.output_schema_json().len())?;
                Some((key.clone(), bytes))
            })
            .collect();
        for key in keys {
            let schema = index.get_capability_schema(key).ok_or_else(|| {
                ToolSetError::UnknownCapability {
                    capability_id: key.as_string(),
                }
            })?;
            let origin = origins
                .get(key)
                .copied()
                .unwrap_or(TrustOrigin::ThirdPartyManifest);
            let sanitized_summary =
                sanitize_untrusted_text(&schema.description, DEFAULT_SUMMARY_MAX_CHARS);
            let isolated = IsolatedToolSchema::new(
                schema.tool_definition(),
                schema.output_schema_json(),
                origin,
                sanitized_summary,
                DATA_ONLY_NOTICE.to_string(),
            );
            let Some(tool_bytes) = isolated
                .input_schema_json()
                .len()
                .checked_add(isolated.output_schema_json().len())
            else {
                return Err(ToolSetError::BudgetExceeded {
                    kind: ToolSetBudgetKind::MaxSchemaBytes,
                    limit: self.budget.max_schema_bytes,
                    requested: usize::MAX,
                });
            };
            let base_bytes = match bytes_by_key.get(key).copied() {
                Some(previous) => schema_bytes.saturating_sub(previous),
                None => schema_bytes,
            };
            let Some(next_bytes) = base_bytes.checked_add(tool_bytes) else {
                return Err(ToolSetError::BudgetExceeded {
                    kind: ToolSetBudgetKind::MaxSchemaBytes,
                    limit: self.budget.max_schema_bytes,
                    requested: usize::MAX,
                });
            };
            if next_bytes > self.budget.max_schema_bytes {
                return Err(ToolSetError::BudgetExceeded {
                    kind: ToolSetBudgetKind::MaxSchemaBytes,
                    limit: self.budget.max_schema_bytes,
                    requested: next_bytes,
                });
            }
            schema_bytes = next_bytes;
            bytes_by_key.insert(key.clone(), tool_bytes);
            staged.insert(key.clone(), isolated);
            mounted.insert(key.clone());
        }
        self.entries = staged;
        Ok(MountReport {
            mounted: mounted.into_iter().collect(),
            total_tools: self.entries.len(),
            schema_bytes,
        })
    }

    /// 卸载指定能力；返回是否确实存在并被移除。
    pub fn unmount(&mut self, key: &CapabilityKey) -> bool {
        self.entries.remove(key).is_some()
    }

    /// 清空当前轮全部工具。
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// 候选工具视图收窄辅助方法：仅保留当前 Agent principal 可见的能力键；不在集合内的
    /// 立即移除。不替代 Kernel 授权判定，也不构成授权边界。
    pub fn filter_authorized<'a, I>(&mut self, allowed_keys: I)
    where
        I: IntoIterator<Item = &'a CapabilityKey>,
    {
        let allowed: BTreeSet<CapabilityKey> = allowed_keys.into_iter().cloned().collect();
        self.entries.retain(|key, _| allowed.contains(key));
    }

    /// 严格按 `capability` 再 `major` 升序（即 `capability@major` 键序）输出。
    pub fn active_tools(&self) -> Vec<IsolatedToolSchema> {
        self.entries.values().cloned().collect()
    }

    /// 当前工具 schema 的确定性 JSON 数组（顺序稳定，可直接放入模型请求负载）。
    pub fn active_tools_json(&self) -> JsonValue {
        JsonValue::Array(
            self.entries
                .values()
                .map(IsolatedToolSchema::to_json)
                .collect(),
        )
    }

    pub fn active_tools_json_string(&self) -> String {
        serialize_json(&self.active_tools_json())
    }

    /// 含预算/计数/工具列表的确定性 JSON 对象。
    pub fn to_json(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                "format".to_string(),
                JsonValue::String(TOOLSET_FORMAT.to_string()),
            ),
            (
                "maxTools".to_string(),
                JsonValue::Number(Number::new(self.budget.max_tools.to_string())),
            ),
            (
                "maxSchemaBytes".to_string(),
                JsonValue::Number(Number::new(self.budget.max_schema_bytes.to_string())),
            ),
            (
                "schemaBytes".to_string(),
                JsonValue::Number(Number::new(self.schema_bytes().to_string())),
            ),
            (
                "toolCount".to_string(),
                JsonValue::Number(Number::new(self.entries.len().to_string())),
            ),
            ("tools".to_string(), self.active_tools_json()),
        ])
    }

    pub fn to_json_string(&self) -> String {
        serialize_json(&self.to_json())
    }
}

fn compute_schema_bytes_checked(
    entries: &BTreeMap<CapabilityKey, IsolatedToolSchema>,
) -> Option<usize> {
    let mut total = 0usize;
    for tool in entries.values() {
        let tool_bytes = tool
            .input_schema_json()
            .len()
            .checked_add(tool.output_schema_json().len())?;
        total = total.checked_add(tool_bytes)?;
    }
    Some(total)
}
