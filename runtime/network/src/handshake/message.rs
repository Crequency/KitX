//! KSH-1 握手消息的线格式（见 SESSION-PROTOCOL.md 的字段表）。
//!
//! 帧 = MAGIC(4) || msgType(1) || body。body 的 transcript 前缀（prefix）是
//! 「类型之后的字段、直到签名字段之前」的字节；签名覆盖对该 prefix 求出的 transcript 哈希，
//! 因此签名本身不能进入它自己的签名输入。

use crate::crypto::SuiteId;
use crate::error::{ErrorCode, NetworkError, Result};
use crate::identity::NodeId;
use crate::wire::{Reader, Writer, MAX_CERTIFICATE_LEN, MAX_SIGNATURE_LEN, MAX_SUITE_COUNT};

pub(crate) const MAGIC: &[u8; 4] = b"KXH1";

pub(crate) const MSG_CLIENT_HELLO: u8 = 0x01;
pub(crate) const MSG_SERVER_HELLO: u8 = 0x02;
pub(crate) const MSG_CLIENT_FINISHED: u8 = 0x03;

pub(crate) const LABEL_CLIENT_HELLO: &[u8] = b"kitx/ksh1/client-hello";
pub(crate) const LABEL_SERVER_HELLO: &[u8] = b"kitx/ksh1/server-hello";
pub(crate) const LABEL_CLIENT_FINISHED: &[u8] = b"kitx/ksh1/client-finished";

pub(crate) const NONCE_LEN: usize = 32;
pub(crate) const MAX_FINISHED_LEN: usize = 128;

/// 客户端第一条消息。
#[derive(Clone, Debug)]
pub(crate) struct ClientHello {
    pub version: u16,
    pub suites: Vec<SuiteId>,
    pub nonce: [u8; NONCE_LEN],
    pub ephemeral_public: [u8; 32],
    pub node_id: NodeId,
    pub certificate: Vec<u8>,
    pub signature: Vec<u8>,
}

impl ClientHello {
    /// 类型之后、签名字段之前的字节（transcript 输入）。
    pub(crate) fn encode_prefix(&self) -> Result<Vec<u8>> {
        if self.suites.is_empty() || self.suites.len() > MAX_SUITE_COUNT {
            return Err(NetworkError::new(
                ErrorCode::HandshakeSuite,
                "invalid suite count in client hello",
            ));
        }
        if self.certificate.is_empty() || self.certificate.len() > MAX_CERTIFICATE_LEN {
            return Err(NetworkError::new(
                ErrorCode::HandshakeCertificate,
                "invalid certificate length",
            ));
        }
        let mut writer = Writer::with_capacity(160 + self.certificate.len());
        writer.u16(self.version).u8(self.suites.len() as u8);
        for suite in self.suites.iter() {
            writer.u16(suite.as_u16());
        }
        writer
            .fixed(&self.nonce)
            .fixed(&self.ephemeral_public)
            .fixed(self.node_id.as_bytes())
            .sized(&self.certificate);
        Ok(writer.finish())
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        let prefix = self.encode_prefix()?;
        let mut writer = Writer::with_capacity(prefix.len() + 8 + self.signature.len());
        writer
            .fixed(MAGIC)
            .u8(MSG_CLIENT_HELLO)
            .fixed(&prefix)
            .sized(&self.signature);
        Ok(writer.finish())
    }

    /// 解析并返回 (消息, prefix 字节)。
    pub(crate) fn decode(frame: &[u8]) -> Result<(Self, Vec<u8>)> {
        let mut reader = open(frame, MSG_CLIENT_HELLO)?;
        let version = reader.u16()?;
        let suite_count = reader.u8()? as usize;
        if suite_count == 0 || suite_count > MAX_SUITE_COUNT {
            return Err(NetworkError::new(
                ErrorCode::HandshakeSuite,
                "invalid suite count",
            ));
        }
        let mut suites = Vec::with_capacity(suite_count);
        for _ in 0..suite_count {
            suites.push(SuiteId(reader.u16()?));
        }
        let nonce = reader.fixed_array::<NONCE_LEN>()?;
        let ephemeral_public = reader.fixed_array::<32>()?;
        let node_id = NodeId::from_bytes(reader.fixed_array::<32>()?);
        let certificate = reader.sized(MAX_CERTIFICATE_LEN)?.to_vec();
        let prefix_end = reader.position();
        let signature = reader.sized(MAX_SIGNATURE_LEN)?.to_vec();
        reader.finish()?;
        let prefix = frame[5..prefix_end].to_vec();
        Ok((
            ClientHello {
                version,
                suites,
                nonce,
                ephemeral_public,
                node_id,
                certificate,
                signature,
            },
            prefix,
        ))
    }
}

/// 服务端响应（含服务端 Finished）。
#[derive(Clone, Debug)]
pub(crate) struct ServerHello {
    pub version: u16,
    pub suite: SuiteId,
    pub nonce: [u8; NONCE_LEN],
    pub ephemeral_public: [u8; 32],
    pub node_id: NodeId,
    pub certificate: Vec<u8>,
    pub signature: Vec<u8>,
    pub finished: Vec<u8>,
}

impl ServerHello {
    pub(crate) fn encode_prefix(&self) -> Result<Vec<u8>> {
        if self.certificate.is_empty() || self.certificate.len() > MAX_CERTIFICATE_LEN {
            return Err(NetworkError::new(
                ErrorCode::HandshakeCertificate,
                "invalid certificate length",
            ));
        }
        let mut writer = Writer::with_capacity(160 + self.certificate.len());
        writer
            .u16(self.version)
            .u16(self.suite.as_u16())
            .fixed(&self.nonce)
            .fixed(&self.ephemeral_public)
            .fixed(self.node_id.as_bytes())
            .sized(&self.certificate);
        Ok(writer.finish())
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        let prefix = self.encode_prefix()?;
        let mut writer =
            Writer::with_capacity(prefix.len() + 16 + self.signature.len() + self.finished.len());
        writer
            .fixed(MAGIC)
            .u8(MSG_SERVER_HELLO)
            .fixed(&prefix)
            .sized(&self.signature)
            .sized(&self.finished);
        Ok(writer.finish())
    }

    /// 解析并返回 (消息, prefix 字节)。finished 在消息体内。
    pub(crate) fn decode(frame: &[u8]) -> Result<(Self, Vec<u8>)> {
        let mut reader = open(frame, MSG_SERVER_HELLO)?;
        let version = reader.u16()?;
        let suite = SuiteId(reader.u16()?);
        let nonce = reader.fixed_array::<NONCE_LEN>()?;
        let ephemeral_public = reader.fixed_array::<32>()?;
        let node_id = NodeId::from_bytes(reader.fixed_array::<32>()?);
        let certificate = reader.sized(MAX_CERTIFICATE_LEN)?.to_vec();
        let prefix_end = reader.position();
        let signature = reader.sized(MAX_SIGNATURE_LEN)?.to_vec();
        let finished = reader.sized(MAX_FINISHED_LEN)?.to_vec();
        reader.finish()?;
        let prefix = frame[5..prefix_end].to_vec();
        Ok((
            ServerHello {
                version,
                suite,
                nonce,
                ephemeral_public,
                node_id,
                certificate,
                signature,
                finished,
            },
            prefix,
        ))
    }
}

pub(crate) fn encode_client_finished(finished: &[u8]) -> Result<Vec<u8>> {
    if finished.is_empty() || finished.len() > MAX_FINISHED_LEN {
        return Err(NetworkError::new(
            ErrorCode::HandshakeFinished,
            "invalid finished length",
        ));
    }
    let mut writer = Writer::with_capacity(9 + finished.len());
    writer.fixed(MAGIC).u8(MSG_CLIENT_FINISHED).sized(finished);
    Ok(writer.finish())
}

pub(crate) fn decode_client_finished(frame: &[u8]) -> Result<Vec<u8>> {
    let mut reader = open(frame, MSG_CLIENT_FINISHED)?;
    let finished = reader.sized(MAX_FINISHED_LEN)?.to_vec();
    reader.finish()?;
    if finished.is_empty() {
        return Err(NetworkError::new(
            ErrorCode::HandshakeFinished,
            "empty finished payload",
        ));
    }
    Ok(finished)
}

fn open<'a>(frame: &'a [u8], expected_type: u8) -> Result<Reader<'a>> {
    let mut reader = Reader::new(frame);
    let magic = reader.fixed(4)?;
    if magic != MAGIC {
        return Err(NetworkError::new(
            ErrorCode::HandshakeState,
            "handshake frame magic mismatch",
        ));
    }
    let message_type = reader.u8()?;
    if message_type != expected_type {
        return Err(NetworkError::new(
            ErrorCode::HandshakeState,
            format!(
                "expected handshake message 0x{:02x}, got 0x{:02x}",
                expected_type, message_type
            ),
        ));
    }
    Ok(reader)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::NodeId;

    fn client_hello() -> ClientHello {
        ClientHello {
            version: 1,
            suites: vec![SuiteId::INSECURE_TEST],
            nonce: [1u8; 32],
            ephemeral_public: [2u8; 32],
            node_id: NodeId::from_signing_public_key(&[3u8; 32]),
            certificate: b"cert-bytes".to_vec(),
            signature: vec![4u8; 64],
        }
    }

    #[test]
    fn client_hello_roundtrips_with_prefix() {
        let hello = client_hello();
        let frame = hello.encode().unwrap();
        let (decoded, prefix) = ClientHello::decode(&frame).unwrap();
        assert_eq!(decoded.suites, hello.suites);
        assert_eq!(decoded.node_id, hello.node_id);
        assert_eq!(decoded.certificate, hello.certificate);
        assert_eq!(decoded.signature, hello.signature);
        // prefix 必须等于「类型之后、签名之前」，且不含签名字节。
        assert_eq!(prefix, hello.encode_prefix().unwrap());
        assert_eq!(frame[5..5 + prefix.len()], prefix[..]);
    }

    #[test]
    fn server_hello_roundtrips_with_finished() {
        let hello = ServerHello {
            version: 1,
            suite: SuiteId::INSECURE_TEST,
            nonce: [7u8; 32],
            ephemeral_public: [8u8; 32],
            node_id: NodeId::from_signing_public_key(&[9u8; 32]),
            certificate: b"server-cert".to_vec(),
            signature: vec![0xAB; 64],
            finished: vec![0xCD; 41],
        };
        let frame = hello.encode().unwrap();
        let (decoded, prefix) = ServerHello::decode(&frame).unwrap();
        assert_eq!(decoded.finished, hello.finished);
        assert_eq!(prefix, hello.encode_prefix().unwrap());
    }

    #[test]
    fn wrong_message_type_is_rejected() {
        let frame = client_hello().encode().unwrap();
        let err = ServerHello::decode(&frame).unwrap_err();
        assert_eq!(err.code(), ErrorCode::HandshakeState);
    }

    #[test]
    fn trailing_bytes_are_rejected() {
        let mut frame = client_hello().encode().unwrap();
        frame.push(0x00);
        assert!(ClientHello::decode(&frame).is_err());
    }

    #[test]
    fn client_finished_roundtrips() {
        let finished = vec![0x5Au8; 41];
        let frame = encode_client_finished(&finished).unwrap();
        assert_eq!(decode_client_finished(&frame).unwrap(), finished);
        assert!(encode_client_finished(&[]).is_err());
    }
}
