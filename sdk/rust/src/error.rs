//! KitX 错误模型（spec/07）与错误码表（`definitions/kitx-types.json` 的 `errors`）。

use std::fmt;

/// 跨语言可比的错误载体。`reason` 对应 `details.reason`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KitxError {
    pub code: String,
    pub reason: Option<String>,
    pub message: String,
}

impl KitxError {
    pub fn new(code: &str, reason: Option<&str>, message: impl Into<String>) -> Self {
        KitxError {
            code: code.to_string(),
            reason: reason.map(|s| s.to_string()),
            message: message.into(),
        }
    }

    pub fn invalid(reason: &str, message: impl Into<String>) -> Self {
        Self::new("invalid_argument", Some(reason), message)
    }

    pub fn invalid_plain(message: impl Into<String>) -> Self {
        Self::new("invalid_argument", None, message)
    }

    pub fn type_mismatch(message: impl Into<String>) -> Self {
        Self::invalid("type_mismatch", message)
    }

    pub fn missing(what: &str) -> Self {
        Self::invalid("missing", format!("missing required field: {}", what))
    }

    pub fn unknown_field(what: &str) -> Self {
        Self::invalid("unknown_field", format!("unknown field: {}", what))
    }

    pub fn null_not_allowed() -> Self {
        Self::invalid("null_not_allowed", "null is not allowed")
    }

    pub fn out_of_range(message: impl Into<String>) -> Self {
        Self::invalid("out_of_range", message)
    }

    pub fn protocol(code: &str, message: impl Into<String>) -> Self {
        Self::new(code, None, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("internal", None, message)
    }
}

impl fmt::Display for KitxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.reason {
            Some(r) => write!(f, "{} ({})", self.code, r),
            None => write!(f, "{}", self.code),
        }
    }
}

impl std::error::Error for KitxError {}

#[derive(Debug, Clone, Copy)]
pub struct CodeInfo {
    pub code: &'static str,
    pub layer: &'static str,
    pub exit_code: u8,
    pub retryable: bool,
}

/// 契约层 wire 码全集（可出现在结果信封的 error 中，不是全部都能写进契约 errors）。
pub const CONTRACT_WIRE: &[CodeInfo] = &[
    CodeInfo {
        code: "invalid_argument",
        layer: "contract",
        exit_code: 2,
        retryable: false,
    },
    CodeInfo {
        code: "capability_unavailable",
        layer: "contract",
        exit_code: 3,
        retryable: false,
    },
    CodeInfo {
        code: "version_not_supported",
        layer: "contract",
        exit_code: 4,
        retryable: false,
    },
    CodeInfo {
        code: "contract_mismatch",
        layer: "contract",
        exit_code: 4,
        retryable: false,
    },
    CodeInfo {
        code: "execution_failed",
        layer: "contract",
        exit_code: 5,
        retryable: false,
    },
    CodeInfo {
        code: "budget_exceeded",
        layer: "contract",
        exit_code: 5,
        retryable: false,
    },
    CodeInfo {
        code: "cancelled",
        layer: "contract",
        exit_code: 6,
        retryable: false,
    },
    CodeInfo {
        code: "timed_out",
        layer: "contract",
        exit_code: 7,
        retryable: false,
    },
    CodeInfo {
        code: "idempotency_conflict",
        layer: "contract",
        exit_code: 12,
        retryable: false,
    },
    CodeInfo {
        code: "outcome_unknown",
        layer: "contract",
        exit_code: 13,
        retryable: false,
    },
    CodeInfo {
        code: "internal",
        layer: "contract",
        exit_code: 70,
        retryable: false,
    },
];

pub const LAYERED: &[CodeInfo] = &[
    CodeInfo {
        code: "protocol.error",
        layer: "protocol",
        exit_code: 10,
        retryable: false,
    },
    CodeInfo {
        code: "protocol.frame_too_large",
        layer: "protocol",
        exit_code: 10,
        retryable: false,
    },
    CodeInfo {
        code: "protocol.duplicate_key",
        layer: "protocol",
        exit_code: 10,
        retryable: false,
    },
    CodeInfo {
        code: "protocol.version_unsupported",
        layer: "protocol",
        exit_code: 10,
        retryable: false,
    },
    CodeInfo {
        code: "transport.closed",
        layer: "transport",
        exit_code: 10,
        retryable: true,
    },
    CodeInfo {
        code: "transport.timeout",
        layer: "transport",
        exit_code: 10,
        retryable: true,
    },
    CodeInfo {
        code: "transport.unreachable",
        layer: "transport",
        exit_code: 10,
        retryable: true,
    },
    CodeInfo {
        code: "lifecycle.not_ready",
        layer: "lifecycle",
        exit_code: 11,
        retryable: true,
    },
    CodeInfo {
        code: "lifecycle.stopping",
        layer: "lifecycle",
        exit_code: 11,
        retryable: false,
    },
    CodeInfo {
        code: "lifecycle.shutdown_timeout",
        layer: "lifecycle",
        exit_code: 11,
        retryable: false,
    },
    CodeInfo {
        code: "lifecycle.unsupported_operation",
        layer: "lifecycle",
        exit_code: 11,
        retryable: false,
    },
    CodeInfo {
        code: "permission.denied",
        layer: "permission",
        exit_code: 8,
        retryable: false,
    },
    CodeInfo {
        code: "permission.revoked",
        layer: "permission",
        exit_code: 8,
        retryable: false,
    },
    CodeInfo {
        code: "permission.scope_exceeded",
        layer: "permission",
        exit_code: 8,
        retryable: false,
    },
    CodeInfo {
        code: "permission.approval_denied",
        layer: "permission",
        exit_code: 8,
        retryable: false,
    },
    CodeInfo {
        code: "resource.not_found",
        layer: "resource",
        exit_code: 9,
        retryable: false,
    },
    CodeInfo {
        code: "resource.expired",
        layer: "resource",
        exit_code: 9,
        retryable: false,
    },
    CodeInfo {
        code: "resource.denied",
        layer: "resource",
        exit_code: 9,
        retryable: false,
    },
    CodeInfo {
        code: "resource.unavailable",
        layer: "resource",
        exit_code: 9,
        retryable: true,
    },
    CodeInfo {
        code: "resource.digest_mismatch",
        layer: "resource",
        exit_code: 9,
        retryable: true,
    },
];

pub fn lookup_code(code: &str) -> Option<CodeInfo> {
    for c in CONTRACT_WIRE.iter().chain(LAYERED.iter()) {
        if c.code == code {
            return Some(*c);
        }
    }
    None
}

pub fn exit_code_for(code: &str) -> Option<u8> {
    lookup_code(code).map(|c| c.exit_code)
}

/// Lead 裁决（spec/04 §4）：契约文档的 errors 只能声明这两个码。
pub fn is_declarable_in_contract(code: &str) -> bool {
    matches!(code, "invalid_argument" | "execution_failed")
}

pub fn is_known_code(code: &str) -> bool {
    lookup_code(code).is_some()
}
