//! 宿主边界：「安装 Provider / 申请 Grant」两类特权动作，以及底线检查 trait。
//!
//! Agent Runtime 不直接安装包、不签发 Grant：它把请求交给宿主实现（Node 的 Package Manager /
//! Governance），宿主在用户批准后执行，并把结果回传。这样「AI 不能给自己发权限」是结构性的，
//! 而不是靠提示词约束。
//!
//! 系统底线（签名/来源吊销/平台兼容/权限清单可解析）的数据模型与判据在 `crate::baseline`：
//! 宿主填 `BaselineFacts`/实现 `BaselineFactSource`，由 `evaluate_baseline` 给出可解释的
//! `Pass / Fail / Unknown / NotApplicable` 报告。`BaselineGuard` 只是 Runtime 调用的 trait。

use crate::approval::{ActionRequest, GrantApproval};
use crate::baseline::BaselineReport;
use crate::capability::{GrantOutcome, GrantRequest, InstallOutcome, InstallRequest};
use crate::error::AgentResult;

/// 宿主提供的底线检查；每类动作都调用一次。实现方必须按真实事实返回 `BaselineReport`：
/// 缺事实时用 `Unknown`（阻断）并写 notes，不能默认 `clear()`。
pub trait BaselineGuard {
    fn check(&self, action: &ActionRequest) -> BaselineReport;
}

/// 宿主特权动作。实现方必须保证：安装走包管理器的签名/隔离流程；Grant 由用户批准的签发方
/// 写入 GrantStore，而不是由 Agent 构造。
///
/// `request_grant` 的 `approval` 是不可伪造的用户批准凭证：字段私有、无公开构造器，只能由
/// AgentRuntime 在逐次用户批准后构造。实现方必须校验 `approval.matches(request)`、
/// `approval.scope() == ApprovalScope::Once`、`approval.approved_for() == &request.subject`，
/// 再以用户/账户作为 issuer 写入 GrantStore；校验失败必须返回错误，不得签发。
pub trait HostBridge {
    fn install_provider(&mut self, request: &InstallRequest) -> AgentResult<InstallOutcome>;
    fn request_grant(
        &mut self,
        request: &GrantRequest,
        approval: &GrantApproval,
    ) -> AgentResult<GrantOutcome>;
}
