//! 统一网络错误模型：稳定的 code 字符串 + 人类可读消息。
//!
//! code 形状与 M1 错误模型一致（小写点分、前缀 net.），供 Node 日志、审计与
//! runtime/remote 的传输错误映射使用。**不要在信封里原样外泄给能力调用方。**

use std::fmt;

pub type Result<T, E = NetworkError> = std::result::Result<T, E>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    // 帧 / 传输
    MalformedFrame,
    FrameTooLarge,
    TransportClosed,
    TransportIo,
    Unsupported,
    DeadlineExceeded,
    // 发现
    AnnounceMalformed,
    AnnounceSignature,
    AnnounceStale,
    AnnounceReplay,
    // 握手
    HandshakeVersion,
    HandshakeSuite,
    HandshakeCertificate,
    HandshakeSignature,
    HandshakeFinished,
    HandshakeState,
    HandshakePeerPolicy,
    HandshakeExpired,
    HandshakeSelfConnect,
    // 会话
    SessionExpired,
    SessionClosed,
    SessionReplay,
    SessionCounterExhausted,
    SessionRekeyRequired,
    // 本地实现
    KeyUnavailable,
    CryptoFailure,
}

impl ErrorCode {
    /// 稳定字符串。新增值只追加，不复用旧字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::MalformedFrame => "net.frame.malformed",
            ErrorCode::FrameTooLarge => "net.frame.too_large",
            ErrorCode::TransportClosed => "net.transport.closed",
            ErrorCode::TransportIo => "net.transport.io",
            ErrorCode::Unsupported => "net.unsupported",
            ErrorCode::DeadlineExceeded => "net.deadline.exceeded",
            ErrorCode::AnnounceMalformed => "net.discovery.malformed",
            ErrorCode::AnnounceSignature => "net.discovery.signature",
            ErrorCode::AnnounceStale => "net.discovery.stale",
            ErrorCode::AnnounceReplay => "net.discovery.replay",
            ErrorCode::HandshakeVersion => "net.handshake.version",
            ErrorCode::HandshakeSuite => "net.handshake.suite",
            ErrorCode::HandshakeCertificate => "net.handshake.certificate",
            ErrorCode::HandshakeSignature => "net.handshake.signature",
            ErrorCode::HandshakeFinished => "net.handshake.finished",
            ErrorCode::HandshakeState => "net.handshake.state",
            ErrorCode::HandshakePeerPolicy => "net.handshake.peer_policy",
            ErrorCode::HandshakeExpired => "net.handshake.expired",
            ErrorCode::HandshakeSelfConnect => "net.handshake.self_connect",
            ErrorCode::SessionExpired => "net.session.expired",
            ErrorCode::SessionClosed => "net.session.closed",
            ErrorCode::SessionReplay => "net.session.replay",
            ErrorCode::SessionCounterExhausted => "net.session.counter_exhausted",
            ErrorCode::SessionRekeyRequired => "net.session.rekey_required",
            ErrorCode::KeyUnavailable => "net.key.unavailable",
            ErrorCode::CryptoFailure => "net.crypto.failure",
        }
    }

    /// 同一连接/同一对端重试是否可能成功。
    pub fn is_retryable(self) -> bool {
        matches!(
            self,
            ErrorCode::TransportIo
                | ErrorCode::TransportClosed
                | ErrorCode::DeadlineExceeded
                | ErrorCode::HandshakeExpired
                | ErrorCode::AnnounceStale
                | ErrorCode::SessionRekeyRequired
        )
    }

    /// 是否说明对端不可信（安全相关，应当记录审计）。
    pub fn is_security_relevant(self) -> bool {
        matches!(
            self,
            ErrorCode::AnnounceSignature
                | ErrorCode::AnnounceReplay
                | ErrorCode::HandshakeCertificate
                | ErrorCode::HandshakeSignature
                | ErrorCode::HandshakeFinished
                | ErrorCode::HandshakeSuite
                | ErrorCode::HandshakeVersion
                | ErrorCode::SessionReplay
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkError {
    code: ErrorCode,
    message: String,
}

impl NetworkError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        NetworkError {
            code,
            message: message.into(),
        }
    }

    pub fn code(&self) -> ErrorCode {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    /// 便于日志/审计的短形式：code: message。
    pub fn to_brief(&self) -> String {
        format!("{}: {}", self.code.as_str(), self.message)
    }

    pub fn io(message: impl Into<String>) -> Self {
        NetworkError::new(ErrorCode::TransportIo, message)
    }

    pub fn malformed(message: impl Into<String>) -> Self {
        NetworkError::new(ErrorCode::MalformedFrame, message)
    }

    pub fn closed(message: impl Into<String>) -> Self {
        NetworkError::new(ErrorCode::TransportClosed, message)
    }

    pub fn crypto(message: impl Into<String>) -> Self {
        NetworkError::new(ErrorCode::CryptoFailure, message)
    }

    pub fn handshake(code: ErrorCode, message: impl Into<String>) -> Self {
        NetworkError::new(code, message)
    }
}

impl fmt::Display for NetworkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for NetworkError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_stable_and_namespaced() {
        assert_eq!(ErrorCode::MalformedFrame.as_str(), "net.frame.malformed");
        assert_eq!(ErrorCode::SessionExpired.as_str(), "net.session.expired");
        assert!(ErrorCode::HandshakeCertificate.is_security_relevant());
        assert!(!ErrorCode::FrameTooLarge.is_retryable());
        assert!(ErrorCode::TransportIo.is_retryable());
    }

    #[test]
    fn display_includes_code_and_message() {
        let err = NetworkError::io("connection reset");
        assert_eq!(err.to_string(), "net.transport.io: connection reset");
        assert_eq!(err.code(), ErrorCode::TransportIo);
    }
}
