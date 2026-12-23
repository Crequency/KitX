//! 每次授权判定的可追溯记录（spec/09 §7）。只记录主体、模式、Grant、决定与摘要，不落输入原文。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditDecision {
    Allow,
    Deny,
    WaitingForApproval,
    /// 操作者显式撤销 Grant 的审计事件（不是 authorize 判定结果）。
    Revoked,
}

impl AuditDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            AuditDecision::Allow => "allow",
            AuditDecision::Deny => "deny",
            AuditDecision::WaitingForApproval => "waiting_for_approval",
            AuditDecision::Revoked => "revoked",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditRecord {
    pub at_ms: i64,
    pub principal_kind: &'static str,
    pub principal_id: String,
    /// onBehalfOf 链（不含自身），元素为 "kind:id"。
    pub on_behalf_of: Vec<String>,
    pub capability: String,
    pub major: u32,
    pub grant_id: Option<String>,
    pub capability_pattern: Option<String>,
    /// 命中的 Grant 资源模式（kind:pattern），不是实际路径全集。
    pub matched_resources: Vec<String>,
    /// 请求要求的资源模式（kind:pattern）。
    pub requested_resources: Vec<String>,
    pub decision: AuditDecision,
    pub error_code: Option<&'static str>,
    pub reason: Option<&'static str>,
    pub missing: Vec<String>,
    pub approval_id: Option<String>,
    pub input_digest: Option<String>,
    pub binding: Option<String>,
    /// 审批/追踪上下文（M4 R7-P2-1）；旧记录/旧构造方式不设置时为 None。
    pub trace_id: Option<String>,
    pub run_id: Option<String>,
    pub node_id: Option<String>,
}

impl AuditRecord {
    /// 单行摘要，适合日志（不含输入原文/绝对路径集合/凭据）。
    pub fn to_line(&self) -> String {
        format!(
            "at={} who={}:{} capability={}@{} grant={} decision={} code={} reason={} binding={}",
            self.at_ms,
            self.principal_kind,
            self.principal_id,
            self.capability,
            self.major,
            self.grant_id.as_deref().unwrap_or("-"),
            self.decision.as_str(),
            self.error_code.unwrap_or("-"),
            self.reason.unwrap_or("-"),
            self.binding.as_deref().unwrap_or("-")
        )
    }
}
