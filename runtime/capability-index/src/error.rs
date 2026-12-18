//! 能力索引的结构化错误（不是 wire ErrorObject；不替代调用层的统一错误模型）。

use std::fmt;

/// 契约/清单 ingestion 失败：不改变已有索引（冲突时保留已注册契约）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexError {
    InvalidContract {
        message: String,
    },
    ContractConflict {
        capability_id: String,
        existing_digest: String,
        incoming_digest: String,
    },
    InvalidManifest {
        message: String,
    },
    StandardRead {
        message: String,
    },
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IndexError::InvalidContract { message } => {
                write!(f, "invalid capability contract: {}", message)
            }
            IndexError::ContractConflict {
                capability_id,
                existing_digest,
                incoming_digest,
            } => write!(
                f,
                "capability {} already has a different contract digest (existing {}, incoming {}); replacement must be explicit",
                capability_id, existing_digest, incoming_digest
            ),
            IndexError::InvalidManifest { message } => {
                write!(f, "invalid provider manifest: {}", message)
            }
            IndexError::StandardRead { message } => {
                write!(f, "cannot read standard contracts: {}", message)
            }
        }
    }
}

impl std::error::Error for IndexError {}

/// KTM 类型 → AI tool JSON Schema 生成失败。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaError {
    MalformedType(String),
    UnknownKind(String),
    UnknownPrimitive(String),
    UnknownRef(String),
    UnsupportedReserved(String),
    DepthExceeded,
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SchemaError::MalformedType(message) => write!(f, "malformed KTM type: {}", message),
            SchemaError::UnknownKind(kind) => write!(f, "unknown KTM type kind: {}", kind),
            SchemaError::UnknownPrimitive(name) => write!(f, "unknown KTM primitive: {}", name),
            SchemaError::UnknownRef(name) => write!(f, "unknown named type ref: {}", name),
            SchemaError::UnsupportedReserved(kind) => {
                write!(f, "reserved KTM type kind is not supported yet: {}", kind)
            }
            SchemaError::DepthExceeded => {
                write!(f, "KTM type nesting exceeds the schema depth limit")
            }
        }
    }
}

impl std::error::Error for SchemaError {}
