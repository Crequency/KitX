//! Harness 依赖的最小 trait 集合。
//!
//! 这些 trait 刻意**只描述 harness 需要的形状**，不绑定 M4 其它 crate 的具体类型：
//! 真实模块接线时用薄适配器实现它们（映射表见 README §7）。
//! 所有实现都在单线程内存假实现里验证；真实实现必须自己保证线程安全。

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
