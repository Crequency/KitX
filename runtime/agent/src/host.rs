//! 宿主边界：系统底线（签名/吊销/平台/权限清单）与「安装 Provider / 申请 Grant」两类特权动作。
//!
//! Agent Runtime 不直接安装包、不签发 Grant：它把请求交给宿主实现（Node 的 Package Manager /
//! Governance），宿主在用户批准后执行，并把结果回传。这样「AI 不能给自己发权限」是结构性的，
//! 而不是靠提示词约束。

use kitx_standard::json::JsonValue;

use crate::approval::ActionRequest;
use crate::capability::{GrantOutcome, GrantRequest, InstallOutcome, InstallRequest};
use crate::error::AgentResult;
use crate::json::Obj;

/// 06 §4 的「系统底线」：无论自主性档位如何都必须满足。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaselineReport {
    pub signature_valid: bool,
    pub source_not_revoked: bool,
    pub platform_compatible: bool,
    pub permissions_parseable: bool,
    /// 具体说明（例如「发布者签名已吊销」），给审批卡与 Trace 用。
    pub notes: Vec<String>,
}

impl Default for BaselineReport {
    fn default() -> Self {
        Self::clear()
    }
}

impl BaselineReport {
    /// 检查全部通过。默认实现不假设任何特权信息，宿主应显式构造。
    pub fn clear() -> Self {
        Self {
            signature_valid: true,
            source_not_revoked: true,
            platform_compatible: true,
            permissions_parseable: true,
            notes: Vec::new(),
        }
    }

    /// 首个不满足的底线；`None` 表示可继续。
    pub fn first_violation(&self) -> Option<String> {
        let mut reasons: Vec<&str> = Vec::new();
        if !self.signature_valid {
            reasons.push("签名无效");
        }
        if !self.source_not_revoked {
            reasons.push("来源已吊销");
        }
        if !self.platform_compatible {
            reasons.push("平台不兼容");
        }
        if !self.permissions_parseable {
            reasons.push("权限清单无法解析");
        }
        if reasons.is_empty() {
            return None;
        }
        let mut message = reasons.join("、");
        if !self.notes.is_empty() {
            message.push_str("；");
            message.push_str(&self.notes.join("；"));
        }
        Some(message)
    }

    pub fn is_clear(&self) -> bool {
        self.first_violation().is_none()
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .bool("signatureValid", self.signature_valid)
            .bool("sourceNotRevoked", self.source_not_revoked)
            .bool("platformCompatible", self.platform_compatible)
            .bool("permissionsParseable", self.permissions_parseable)
            .value(
                "notes",
                JsonValue::Array(
                    self.notes
                        .iter()
                        .map(|note| JsonValue::String(note.clone()))
                        .collect(),
                ),
            )
            .build()
    }
}

/// 宿主提供的底线检查；每类动作都调用一次。
pub trait BaselineGuard {
    fn check(&self, action: &ActionRequest) -> BaselineReport;
}

/// 宿主特权动作。实现方必须保证：安装走包管理器的签名/隔离流程；Grant 由用户批准的签发方
/// 写入 GrantStore，而不是由 Agent 构造。
pub trait HostBridge {
    fn install_provider(&mut self, request: &InstallRequest) -> AgentResult<InstallOutcome>;
    fn request_grant(&mut self, request: &GrantRequest) -> AgentResult<GrantOutcome>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_reports_have_no_violation() {
        assert!(BaselineReport::clear().is_clear());
        assert!(BaselineReport::clear().first_violation().is_none());
    }

    #[test]
    fn violations_name_the_failed_checks() {
        let report = BaselineReport {
            signature_valid: false,
            source_not_revoked: true,
            platform_compatible: false,
            permissions_parseable: true,
            notes: vec!["示例说明".to_string()],
        };
        let message = report.first_violation().expect("violation");
        assert!(message.contains("签名无效"));
        assert!(message.contains("平台不兼容"));
        assert!(message.contains("示例说明"));
    }
}
