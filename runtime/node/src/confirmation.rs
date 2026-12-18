//! Node 侧 ConfirmationAuthority 适配（P1-5 / P1-R4-C 剩余接线，P1-R4-A 两阶段迁移）。
//!
//! 把 kitx_harness 的草稿确认权威 trait 接到 kitx_agent_session::MemoryStore 的一次性凭证：
//! - verify：调 verify_confirmation（只读、可重复），返回 ApprovalClaims，不消费、不改状态；
//! - consume：调 confirm_draft（memory.lock 内重校验 + 原子消费 + 落盘审计事实），返回 ()。
//! harness 的顺序是 verify → 自己的门禁（阻塞诊断/审查项/绑定完整）→ 通过后才 consume，
//! 所以门禁拒绝时凭证不会被烧掉（P1-R4-A）。
//!
//! 这是「Node 侧」生产 authority 的最薄实现，不包含任何 UI / 策略；Node CLI 还没有
//! 草稿确认命令（见 m4-node-link.md 的剩余项）。它与 workflow Engine 的 ApprovalBroker
//! 是两条线：workflow 审批是 per-node 的图确认；session 凭证是 Workflow 草稿确认。

use std::sync::Arc;

use kitx_agent_session::{ConfirmationChallenge, MemoryStore, NewConfirmation, SessionError};
use kitx_harness::{
    confirm_reason, ApprovalClaims, ConfirmationAuthority, ConfirmationCredential,
    ConfirmationRejection,
};

/// 用 kitx-agent-session 的一次性凭证实现 harness 的 ConfirmationAuthority。
pub struct SessionConfirmationAuthority {
    store: Arc<MemoryStore>,
}

impl SessionConfirmationAuthority {
    pub fn new(store: Arc<MemoryStore>) -> Self {
        Self { store }
    }

    pub fn store(&self) -> &Arc<MemoryStore> {
        &self.store
    }

    /// 宿主发起确认挑战：session 会校验草稿存在且 Pending，并落盘 token 摘要。
    pub fn begin(&self, new: NewConfirmation) -> Result<ConfirmationChallenge, SessionError> {
        self.store.begin_confirmation(new)
    }

    /// 宿主撤销挑战（用户取消）。
    pub fn revoke(&self, confirmation_id: &str) -> Result<bool, SessionError> {
        self.store.revoke_confirmation(confirmation_id)
    }
}

fn rejection_from_session(error: &SessionError) -> ConfirmationRejection {
    // 确认拒绝用稳定子码；其它 session 错误没有确认子码，归为 unknown（仍保留详情）。
    let code = error.confirmation_reason().unwrap_or("unknown");
    ConfirmationRejection::new(code, error.to_string())
}

fn to_session_credential(
    draft_id: &str,
    credential: &ConfirmationCredential,
) -> Result<kitx_agent_session::ConfirmationCredential, ConfirmationRejection> {
    // trait 的 draft_id 断言：凭证自己绑定的草稿必须就是调用方要确认的这张草稿。
    if credential.draft_id != draft_id {
        return Err(ConfirmationRejection::new(
            confirm_reason::DRAFT,
            format!(
                "credential is bound to draft {:?}, not the requested draft {:?}",
                credential.draft_id, draft_id
            ),
        ));
    }
    Ok(kitx_agent_session::ConfirmationCredential::new(
        credential.confirmation_id.clone(),
        credential.token.clone(),
        credential.principal.clone(),
        credential.draft_id.clone(),
        credential.scope.clone(),
    ))
}

fn claims_from_record(record: kitx_agent_session::ConfirmationRecord) -> ApprovalClaims {
    ApprovalClaims {
        confirmation_id: record.confirmation_id,
        draft_id: record.draft_id,
        principal: record.principal,
        scope: record.scope,
        issued_at_ms: record.issued_at_unix_ms.max(0) as u64,
        expires_at_ms: record.expires_at_unix_ms.max(0) as u64,
        acknowledge_review: record.acknowledge_review,
        display_digest: record.display_digest,
    }
}

impl ConfirmationAuthority for SessionConfirmationAuthority {
    /// 第一阶段（只读）：verify_confirmation 只校验不改状态 —— 与 harness 门禁配合，门禁拒绝不烧凭证。
    fn verify(
        &self,
        draft_id: &str,
        credential: &ConfirmationCredential,
    ) -> Result<ApprovalClaims, ConfirmationRejection> {
        let session_credential = to_session_credential(draft_id, credential)?;
        let record = self
            .store
            .verify_confirmation(draft_id, &session_credential)
            .map_err(|error| rejection_from_session(&error))?;
        Ok(claims_from_record(record))
    }

    /// 第二阶段：真正消费（confirm_draft 在 memory.lock 内重校验 + 原子消费 + 落盘）。
    fn consume(
        &self,
        draft_id: &str,
        credential: &ConfirmationCredential,
    ) -> Result<(), ConfirmationRejection> {
        let session_credential = to_session_credential(draft_id, credential)?;
        self.store
            .confirm_draft(&session_credential, None)
            .map_err(|error| rejection_from_session(&error))?;
        Ok(())
    }
}
