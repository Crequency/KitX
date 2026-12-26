//! KitX M4 · Capability Index（能力索引与动态工具发现）。
//!
//! 设计依据：讨论 06 §3（工具发现与动态 schema）与 08 §5（从能力发现到跨设备调度）。
//!
//! 这一层是 **确定性索引**，不是新的权限来源：
//! - 索引键是能力契约（`capability@major`），同一契约的多个实现只是 `CapabilityOffer` 列表；
//! - 契约/schema、摘要、副作用、权限需求来自 Capability Contract（事实源）；Provider manifest
//!   只补充实现身份/平台/信任等级/包摘要；本机 `Kernel::catalogue()` 与 M3 `RemoteDirectory`
//!   提供可用性观察；
//! - `search_capabilities` / `get_capability_schema` 供 Agent Runtime 做按需工具发现；
//!   `select_device` 把 location / available / provider trust / governance preview 作为选择依据，
//!   并给出选择理由；`explain_gap` 在找不到能力时给出 missing capability gap；
//! - 授权只调用 `kitx_governance::Authorizer::preview`（只读、不占额度）；真正调用前仍必须
//!   走 Kernel `authorize`；远端目录的 `available` 只是对端广告，调用时目标节点复核；
//! - 任何字段都不构成授权；不可用/被拒的能力不会被静默当成可用。
//! - `isolation` / `toolset` 只提供 untrusted-data notice 与 defense-in-depth 文本缓解
//!   （防注入提示、零宽/伪定界符中和、预算约束与候选视图收窄），**不是授权或执行安全边界**；
//!   真实授权与隔离边界严格由 `AgentRuntime → Kernel`（`AutonomyLevel` / `BaselineGuard` /
//!   `Grant` / `Approval`）保证；`ToolSet::filter_authorized` 仅为候选视图收窄辅助方法。
//!
//! 本 crate 不执行调用、不改 Grant、不写 Trace、不持久化；生命周期由集成层喂入。
#![forbid(unsafe_code)]

mod error;
mod index;
mod isolation;
mod model;
mod schema;
mod search;
mod selection;
mod toolset;

pub use error::{IndexError, SchemaError};
pub use index::{parse_contract_text, CapabilityIndex, ManifestIngest, RemoteSyncReport};
pub use isolation::{
    sanitize_untrusted_text, IsolatedToolSchema, SanitizedText, TrustOrigin, DATA_ONLY_NOTICE,
};
pub use model::{
    tool_name_for, CapabilityCard, CapabilityEntry, CapabilityKey, CapabilityOffer,
    CapabilitySchema, ContractRecord, DeviceInfo, DeviceKind, Effects, FieldBrief, Location,
    OfferOrigin, PermissionSpec, ResourceRole, ResourceSpec, ToolDefinition, TrustLevel,
};
pub use search::{
    CapabilityGap, CapabilityMatch, CapabilityNeed, CapabilityQuery, GapReason, SearchResult,
    DEFAULT_SEARCH_LIMIT,
};
pub use selection::{AuthorizationView, OfferAssessment, SelectionOutcome, SelectionRequest};
pub use toolset::{
    MountReport, ToolSet, ToolSetBudget, ToolSetBudgetKind, ToolSetError, DEFAULT_MAX_SCHEMA_BYTES,
    DEFAULT_MAX_TOOLS, DEFAULT_SUMMARY_MAX_CHARS, TOOLSET_FORMAT,
};

/// 本模块（记录/代码）使用的版本标识。
pub const CAPABILITY_INDEX_VERSION: &str = "0.1.0-m4";
/// 能力索引/搜索结果的格式版本（不是 wire 协议）。
pub const CAPABILITY_INDEX_FORMAT: &str = "kitx.capability-index/1";
/// 本索引接受的能力契约文档 schema。
pub const CONTRACT_SCHEMA_ID: &str = "kitx.capability-contract/1";
/// 本索引接受的 Provider manifest schema。
pub const MANIFEST_SCHEMA_ID: &str = "kitx.provider-manifest/1";
