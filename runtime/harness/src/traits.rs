//! Harness 依赖的最小 trait 集合。
//!
//! 这些 trait 刻意**只描述 harness 需要的形状**，不绑定 M4 其它 crate 的具体类型：
//! 真实模块接线时用薄适配器实现它们（映射表见 README §7）。
//! 所有实现都在单线程内存假实现里验证；真实实现必须自己保证线程安全。

use std::fmt;

use crate::autonomy::{
    ActionClass, ActionFacts, ApprovalDecision, ApprovalRequest, ApprovalScope, AutonomyLevel,
    PolicyOutcome,
};
use crate::capability::{
    BindingInfo, CapabilityCard, Device, Implementation, PackageOffer, Requirement, Resolution,
};
use crate::model::{ModelDescriptor, ModelError, ModelRunRequest, ModelRunResponse};

pub trait Clock {
    fn now_ms(&self) -> u64;
}

/// 确定性能力索引（06 §3）：按契约检索卡片；不充当权限依据，也不编造能力。
pub trait CapabilityIndex {
    fn search(&self, query: &str, limit: usize) -> Vec<CapabilityCard>;
    fn card(&self, capability: &str, major: u32) -> Option<CapabilityCard>;
}

/// Provider 可用性层：同契约多实现、可按设备列出；包目录给出可安装项。
pub trait Registry {
    fn implementations(&self, capability: &str, major: u32) -> Vec<Implementation>;
    fn offers(&self, capability: &str, major: u32) -> Vec<PackageOffer>;
}

pub trait DeviceDirectory {
    fn devices(&self) -> Vec<Device>;
    fn device(&self, id: &str) -> Option<Device>;
}

/// 解析：需求 → 绑定或明确的缺口（08 §5 的候选过滤）。
pub trait BindingResolver {
    fn resolve(
        &self,
        requirement: &Requirement,
        registry: &dyn Registry,
        devices: &dyn DeviceDirectory,
    ) -> Resolution;
}

pub trait ModelGateway {
    fn catalog(&self) -> Vec<ModelDescriptor>;
    fn run(&self, request: ModelRunRequest) -> Result<ModelRunResponse, ModelError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallProposal {
    pub proposal_id: String,
    pub offer: PackageOffer,
    pub device_id: String,
    pub device_label: String,
    pub grants: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPackage {
    pub package_id: String,
    pub version: String,
    pub device_id: String,
    pub provides: Vec<String>,
    pub installed_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallError {
    Denied,
    SignatureInvalid,
    PlatformIncompatible { platform: String },
    MissingApproval,
}

impl InstallError {
    pub fn message(&self) -> String {
        match self {
            InstallError::Denied => "安装被拒绝".to_string(),
            InstallError::SignatureInvalid => "包签名无效或未签名".to_string(),
            InstallError::PlatformIncompatible { platform } => {
                format!("包不支持当前平台 {platform}")
            }
            InstallError::MissingApproval => "缺少用户批准".to_string(),
        }
    }
}

pub trait Installer {
    fn propose(&self, offer: &PackageOffer, device_id: &str) -> InstallProposal;
    fn install(
        &self,
        proposal: &InstallProposal,
        decision: &ApprovalDecision,
    ) -> Result<InstalledPackage, InstallError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrantStatus {
    Granted,
    NotGranted,
    Revoked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantRecord {
    pub device_id: String,
    pub permission: String,
    pub scope: ApprovalScope,
    pub session_id: Option<String>,
    pub approval_id: String,
    pub granted_at_ms: u64,
}

/// Grant 是「有没有资格」，与 AutonomyLevel 分开；AI 不能给自己发 Grant。
pub trait GrantStore {
    fn status(&self, device_id: &str, permission: &str, session_id: &str) -> GrantStatus;
    fn record(&self, grant: GrantRecord);
}

pub trait AutonomyPolicy {
    fn level(&self, class: ActionClass) -> AutonomyLevel;
    fn decide(&self, class: ActionClass, facts: &ActionFacts) -> PolicyOutcome;
}

pub trait Approver {
    fn review(&mut self, request: &ApprovalRequest) -> ApprovalDecision;
}

// ---------------------------------------------------------------------------
// 用户确认权威（P1-5：确认必须可审计）
// ---------------------------------------------------------------------------

/// 一次性确认凭证。
///
/// 凭证由宿主签发（真实实现 = `kitx-agent-session` 的 `MemoryStore::begin_confirmation`），
/// 模型 / 调用方**只能搬运**这五个字段，无法自签有效凭证：token 是 32 字节随机材料，
/// 宿主存储里只有它的摘要，且只能成功消费一次。
#[derive(Clone, PartialEq, Eq)]
pub struct ConfirmationCredential {
    /// 宿主签发的确认 id。
    pub confirmation_id: String,
    /// 一次性随机 token（64 hex）。
    pub token: String,
    /// 断言：本次确认人。
    pub principal: String,
    /// 断言：本次确认的草稿 id。
    pub draft_id: String,
    /// 断言：确认范围（草稿确认固定 `draft.confirm`）。
    pub scope: String,
}

impl ConfirmationCredential {
    /// 组装凭证（宿主从挑战里取字段用；伪造的 token 会在校验时被拒）。
    pub fn new(
        confirmation_id: impl Into<String>,
        token: impl Into<String>,
        principal: impl Into<String>,
        draft_id: impl Into<String>,
        scope: impl Into<String>,
    ) -> Self {
        Self {
            confirmation_id: confirmation_id.into(),
            token: token.into(),
            principal: principal.into(),
            draft_id: draft_id.into(),
            scope: scope.into(),
        }
    }
}

impl fmt::Debug for ConfirmationCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // token 就是凭证本身：Debug 必须脱敏，避免被日志 / Trace 带出去。
        formatter
            .debug_struct("ConfirmationCredential")
            .field("confirmation_id", &self.confirmation_id)
            .field("token", &"<redacted>")
            .field("principal", &self.principal)
            .field("draft_id", &self.draft_id)
            .field("scope", &self.scope)
            .finish()
    }
}

/// 权威实现核对通过后的批准声明（此时 token 已被消费）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalClaims {
    /// 被消费的确认 id。
    pub confirmation_id: String,
    /// 凭证绑定的草稿。
    pub draft_id: String,
    /// 确认主体。
    pub principal: String,
    /// 确认范围。
    pub scope: String,
    /// 凭证签发时间。
    pub issued_at_ms: u64,
    /// 凭证过期时间。
    pub expires_at_ms: u64,
    /// 宿主声明「用户已读并接受 Warning 审查项」。
    pub acknowledge_review: bool,
    /// 宿主展示给用户的材料摘要（审批卡 id / 输入摘要等，可选）。
    pub display_digest: Option<String>,
}

/// 确认被拒绝：`code` 是稳定子码（见 [`confirm_reason`]），`detail` 只描述事实、不含 token。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmationRejection {
    /// 稳定子码。
    pub code: String,
    /// 人类可读细节。
    pub detail: String,
}

impl ConfirmationRejection {
    /// 构造一次拒绝。
    pub fn new(code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            detail: detail.into(),
        }
    }
}

impl fmt::Display for ConfirmationRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "confirmation rejected ({}): {}",
            self.code, self.detail
        )
    }
}

/// 宿主确认权威：唯一能把「用户点了确认」变成可审计事实的缝。
///
/// **两阶段**（P1-R4-A 修复后）：`verify` 只校验、不改任何状态；`consume` 才真正消费凭证并落
/// confirmed 事实。harness 的 `WorkflowDraft::confirm` 会先 `verify` → 跑完自己的三道门禁
/// （阻塞诊断 / Warning 审查项 / 绑定完整）→ 只有在确定能返回 `Workflow` 时才 `consume`。
/// 所以草稿被 harness 拒绝时凭证不会被烧掉：宿主存储仍是 issued、草稿仍是 pending。
///
/// 两个实现都必须逐项核对：凭证存在、token 摘要匹配、未被消费 / 吊销、未过期、principal、
/// draft、scope 一致（`consume` 还应重核草稿内容摘要，因为消费与确认落盘在同一事务里）。
///
/// 生产实现是 Node 侧适配器，内部调 `kitx-agent-session` 的
/// `MemoryStore::begin_confirmation` + `verify_confirmation`（= verify，只读）/ `confirm_draft`
/// （= consume，原子重校验 + 消费 + 落盘审计事实）。harness 只依赖这个 trait，因此不引入对
/// session crate 的依赖；`fakes.rs` 里的
/// [`crate::fakes::DemoConfirmationAuthority`] 只是演示用的同语义替身。
pub trait ConfirmationAuthority {
    /// 第一阶段（只读）：校验凭证并返回批准声明。
    ///
    /// 实现**不得**消费凭证、不得修改任何状态；同一张未消费凭证可以被 `verify` 多次。
    fn verify(
        &self,
        draft_id: &str,
        credential: &ConfirmationCredential,
    ) -> Result<ApprovalClaims, ConfirmationRejection>;

    /// 第二阶段（一次性）：消费凭证，把 confirmed 事实写入宿主存储。
    ///
    /// 实现必须原子地**重新**校验（状态 / 过期 / 草稿内容摘要），重放返回 `replayed`、
    /// 过期返回 `expired`；未过期且未被消费才置 consumed。
    ///
    /// 不返回新的声明：批准事实取自已通过 `verify` 的 [`ApprovalClaims`]（签发记录里
    /// principal / draft / scope / expiresAt 一旦签发就不变，只有状态从 issued 变 consumed）。
    /// 这样 harness 在 `consume` 成功后**再没有可失败的步骤**，直接构造 `Workflow`。
    ///
    /// harness 只在「三门禁全过、马上返回 `Workflow`」时才调用本方法；若本方法失败，
    /// harness 不会返回 Workflow（实现保证失败时凭证不被置为 consumed）。
    fn consume(
        &self,
        draft_id: &str,
        credential: &ConfirmationCredential,
    ) -> Result<(), ConfirmationRejection>;
}

/// 确认拒绝子码（与 `kitx-agent-session::confirm::REASON_*` 保持同一组字符串）。
pub mod confirm_reason {
    /// 未知 confirmationId。
    pub const UNKNOWN: &str = "unknown";
    /// token 伪造 / 摘要不匹配。
    pub const FORGED: &str = "forged";
    /// 凭证过期。
    pub const EXPIRED: &str = "expired";
    /// 确认主体不符。
    pub const PRINCIPAL: &str = "principal_mismatch";
    /// 草稿不符。
    pub const DRAFT: &str = "draft_mismatch";
    /// 范围不符。
    pub const SCOPE: &str = "scope_mismatch";
    /// 凭证已被消费（重放）。
    pub const REPLAYED: &str = "replayed";
    /// 凭证已被吊销。
    pub const REVOKED: &str = "revoked";
    /// 签发后草稿内容被改动。
    pub const DRAFT_CHANGED: &str = "draft_changed";
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageRole {
    User,
    Agent,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageKind {
    Text,
    Approval,
    Notice,
    Result,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionMessage {
    pub role: MessageRole,
    pub kind: MessageKind,
    pub text: String,
    pub at_ms: u64,
}

/// 会话（06 §5）：harness 只需要追加消息与读回；持久化、锁与跨设备读由 session crate 负责。
pub trait Session {
    fn id(&self) -> &str;
    fn append(&mut self, message: SessionMessage);
    fn messages(&self) -> &[SessionMessage];
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindingStatus {
    Ready,
    /// 契约 revision / Provider 版本变化：必须重绑，不得静默替换。
    NeedsRebind {
        reason: String,
    },
    Unavailable {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExecuteRequest {
    pub capability: String,
    pub major: u32,
    pub revision: String,
    pub binding: BindingInfo,
    pub inputs: Vec<(String, crate::value::Value)>,
    pub run_id: String,
    pub principal: String,
    pub deadline_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExecuteResponse {
    pub outputs: Vec<(String, crate::value::Value)>,
    pub started_ms: u64,
    pub ended_ms: u64,
    pub cost_units: u64,
    pub model_usage: Option<crate::model::ModelUsage>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecuteError {
    Unavailable { reason: String },
    PermissionDenied { permission: String },
    Failed { code: String, message: String },
}

impl ExecuteError {
    pub fn message(&self) -> String {
        match self {
            ExecuteError::Unavailable { reason } => format!("实现不可用：{reason}"),
            ExecuteError::PermissionDenied { permission } => {
                format!("缺少权限：{permission}")
            }
            ExecuteError::Failed { code, message } => format!("{code}: {message}"),
        }
    }
}

/// 执行器：真实实现是 Capability Router + Provider Runtime + Kernel；
/// harness 只保证「按绑定执行、按 trace 记录」，不重实现路由与授权。
pub trait Executor {
    fn binding_status(&self, binding: &BindingInfo) -> BindingStatus;
    fn execute(&self, request: ExecuteRequest) -> Result<ExecuteResponse, ExecuteError>;
}
