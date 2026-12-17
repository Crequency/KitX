//! Principal（spec/09 §1）：谁在调用、代表谁。

use std::fmt;

use crate::error::GovernanceError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrincipalKind {
    Account,
    Device,
    LocalUser,
    ProviderInstance,
    WorkflowInstance,
    AgentSession,
}

impl PrincipalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PrincipalKind::Account => "account",
            PrincipalKind::Device => "device",
            PrincipalKind::LocalUser => "local_user",
            PrincipalKind::ProviderInstance => "provider_instance",
            PrincipalKind::WorkflowInstance => "workflow_instance",
            PrincipalKind::AgentSession => "agent_session",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "account" => Some(PrincipalKind::Account),
            "device" => Some(PrincipalKind::Device),
            "local_user" => Some(PrincipalKind::LocalUser),
            "provider_instance" => Some(PrincipalKind::ProviderInstance),
            "workflow_instance" => Some(PrincipalKind::WorkflowInstance),
            "agent_session" => Some(PrincipalKind::AgentSession),
            _ => None,
        }
    }
}

impl fmt::Display for PrincipalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Principal 的身份锚（用于禁用名单；不含 onBehalfOf）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PrincipalKey {
    pub kind: PrincipalKind,
    pub id: String,
}

/// spec/09 §1。onBehalfOf 表示代理：实际发起者不等于权限来源。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Principal {
    pub kind: PrincipalKind,
    pub id: String,
    pub account_id: Option<String>,
    pub device_id: Option<String>,
    pub on_behalf_of: Option<Box<Principal>>,
}

impl Principal {
    pub fn new(kind: PrincipalKind, id: impl Into<String>) -> Self {
        Self {
            kind,
            id: id.into(),
            account_id: None,
            device_id: None,
            on_behalf_of: None,
        }
    }

    pub fn account(id: impl Into<String>) -> Self {
        Self::new(PrincipalKind::Account, id)
    }

    pub fn device(id: impl Into<String>) -> Self {
        Self::new(PrincipalKind::Device, id)
    }

    pub fn local_user(id: impl Into<String>) -> Self {
        Self::new(PrincipalKind::LocalUser, id)
    }

    pub fn provider_instance(id: impl Into<String>) -> Self {
        Self::new(PrincipalKind::ProviderInstance, id)
    }

    pub fn workflow_instance(id: impl Into<String>) -> Self {
        Self::new(PrincipalKind::WorkflowInstance, id)
    }

    pub fn agent_session(id: impl Into<String>) -> Self {
        Self::new(PrincipalKind::AgentSession, id)
    }

    pub fn with_account_id(mut self, account_id: impl Into<String>) -> Self {
        self.account_id = Some(account_id.into());
        self
    }

    pub fn with_device_id(mut self, device_id: impl Into<String>) -> Self {
        self.device_id = Some(device_id.into());
        self
    }

    pub fn with_on_behalf_of(mut self, source: Principal) -> Self {
        self.on_behalf_of = Some(Box::new(source));
        self
    }

    pub fn key(&self) -> PrincipalKey {
        PrincipalKey {
            kind: self.kind,
            id: self.id.clone(),
        }
    }

    /// 自身 + onBehalfOf 链（自身在首位）。
    pub fn chain(&self) -> Vec<&Principal> {
        let mut chain = Vec::new();
        let mut cursor = Some(self);
        while let Some(current) = cursor {
            chain.push(current);
            cursor = current.on_behalf_of.as_deref();
        }
        chain
    }

    /// Grant.subject 的匹配（spec/09 §2：subject 不含 onBehalfOf 链）。
    pub fn subject_eq(&self, subject: &Principal) -> bool {
        self.kind == subject.kind
            && self.id == subject.id
            && self.account_id == subject.account_id
            && self.device_id == subject.device_id
    }

    /// 校验形态：id 为 1..=128 个字符；链最深 8 层，防止构造环/失控深度。
    pub fn validate(&self) -> Result<(), GovernanceError> {
        let mut cursor = Some(self);
        let mut depth = 0usize;
        while let Some(current) = cursor {
            depth += 1;
            if depth > 8 {
                return Err(GovernanceError::invalid_argument(
                    "principal onBehalfOf chain is too deep",
                )
                .with_reason("out_of_range")
                .with_parameter("principal.onBehalfOf"));
            }
            let len = current.id.chars().count();
            if len == 0 || len > 128 {
                return Err(GovernanceError::invalid_argument(
                    "principal.id length must be in 1..=128",
                )
                .with_reason("out_of_range")
                .with_parameter("principal.id"));
            }
            if current
                .id
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace())
            {
                return Err(GovernanceError::invalid_argument(
                    "principal.id must not contain whitespace or control characters",
                )
                .with_reason("constraint_violation")
                .with_parameter("principal.id"));
            }
            for (field, value) in [
                ("principal.accountId", current.account_id.as_deref()),
                ("principal.deviceId", current.device_id.as_deref()),
            ] {
                if let Some(value) = value {
                    if value.is_empty() || value.chars().count() > 128 {
                        return Err(GovernanceError::invalid_argument(
                            "principal reference id length must be in 1..=128",
                        )
                        .with_reason("out_of_range")
                        .with_parameter(field));
                    }
                }
            }
            cursor = current.on_behalf_of.as_deref();
        }
        Ok(())
    }
}
