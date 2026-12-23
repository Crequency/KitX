//! 签名 Announce：发现阶段唯一的数据结构（**只作线索，不产生信任**）。
//!
//! 报文是扁平、封闭的 KCJ JSON（canonical，便于逐字节签名与跨语言复算）：
//!
//! ```text
//!     {
//!       "version": 1,
//!       "nodeId": "<43 字符 base64url>",
//!       "signingPublicKey": "<43 字符 base64url>",
//!       "endpoints": ["192.168.1.20:24040"],
//!       "seq": 12,
//!       "timestamp": 1766000000000,
//!       "signature": "<86 字符 base64url>"
//!     }
//! ```
//!
//! 签名输入 = 签名域 kitx.node-announce.v1 包裹「去掉 signature 字段后的 KCJ 字节」。
//! NodeId 必须等于 signingPublicKey 的指纹；收到公告也不代表信任对端，
//! 身份、账户归属与授权只能来自握手与证书验证。

use std::net::SocketAddr;

use kitx_standard::json::{self, JsonValue};
use kitx_standard::kcj;

use crate::crypto::CryptoSuite;
use crate::error::{ErrorCode, NetworkError, Result};
use crate::identity::{signature_input, IdentityProvider, NodeId, DOMAIN_NODE_ANNOUNCE};

pub const ANNOUNCE_PROTOCOL_VERSION: u16 = 1;
/// 单个 UDP 数据报上限：留足多播 MTU 余量。
pub const ANNOUNCE_MAX_BYTES: usize = 1200;
/// 时间窗：超过该偏差的公告一律拒绝（配合 seq 单调）。
pub const ANNOUNCE_TIMESTAMP_WINDOW_MS: i64 = 120_000;
pub const MAX_ANNOUNCE_ENDPOINTS: usize = 8;

const FIELDS: [&str; 7] = [
    "version",
    "nodeId",
    "signingPublicKey",
    "endpoints",
    "seq",
    "timestamp",
    "signature",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Announce {
    pub version: u16,
    pub node_id: NodeId,
    pub signing_public_key: [u8; 32],
    pub endpoints: Vec<SocketAddr>,
    pub seq: u64,
    pub timestamp_unix_ms: i64,
    pub signature: Vec<u8>,
}

impl Announce {
    /// 用本机身份签发一条公告。调用方负责维护 seq 单调与 timestamp 新鲜。
    pub fn sign(
        identity: &dyn IdentityProvider,
        node_id: NodeId,
        signing_public_key: [u8; 32],
        endpoints: Vec<SocketAddr>,
        seq: u64,
        timestamp_unix_ms: i64,
    ) -> Result<Self> {
        if endpoints.is_empty() || endpoints.len() > MAX_ANNOUNCE_ENDPOINTS {
            return Err(NetworkError::new(
                ErrorCode::AnnounceMalformed,
                "announce endpoint count out of range",
            ));
        }
        if !node_id.verify_public_key(&signing_public_key) {
            return Err(NetworkError::new(
                ErrorCode::AnnounceMalformed,
                "node id is not the fingerprint of the announce signing key",
            ));
        }
        let mut announce = Announce {
            version: ANNOUNCE_PROTOCOL_VERSION,
            node_id,
            signing_public_key,
            endpoints,
            seq,
            timestamp_unix_ms,
            signature: Vec::new(),
        };
        let payload = announce.signing_payload()?;
        announce.signature = identity.sign(DOMAIN_NODE_ANNOUNCE, &payload)?;
        Ok(announce)
    }

    /// 去掉 signature 的 KCJ 字节（签名输入）。
    pub fn signing_payload(&self) -> Result<Vec<u8>> {
        let value = self.to_json(false);
        let text = kcj::canonicalize(&value).map_err(|_| {
            NetworkError::new(
                ErrorCode::AnnounceMalformed,
                "announce is not canonicalizable",
            )
        })?;
        Ok(text.into_bytes())
    }

    fn to_json(&self, with_signature: bool) -> JsonValue {
        let mut pairs: Vec<(String, JsonValue)> = Vec::with_capacity(FIELDS.len());
        pairs.push((
            "version".to_string(),
            JsonValue::Number(json::Number::new(self.version.to_string())),
        ));
        pairs.push((
            "nodeId".to_string(),
            JsonValue::string(self.node_id.to_text()),
        ));
        pairs.push((
            "signingPublicKey".to_string(),
            JsonValue::string(crate::b64::encode(&self.signing_public_key)),
        ));
        pairs.push((
            "endpoints".to_string(),
            JsonValue::Array(
                self.endpoints
                    .iter()
                    .map(|addr| JsonValue::string(addr.to_string()))
                    .collect(),
            ),
        ));
        pairs.push((
            "seq".to_string(),
            JsonValue::Number(json::Number::new(self.seq.to_string())),
        ));
        pairs.push((
            "timestamp".to_string(),
            JsonValue::Number(json::Number::new(self.timestamp_unix_ms.to_string())),
        ));
        if with_signature {
            pairs.push((
                "signature".to_string(),
                JsonValue::string(crate::b64::encode(&self.signature)),
            ));
        }
        JsonValue::Object(pairs)
    }

    /// 编码为可发送的数据报（KCJ 字节，含 signature）。
    pub fn encode(&self) -> Result<Vec<u8>> {
        let text = kcj::canonicalize(&self.to_json(true)).map_err(|_| {
            NetworkError::new(
                ErrorCode::AnnounceMalformed,
                "announce is not canonicalizable",
            )
        })?;
        let bytes = text.into_bytes();
        if bytes.len() > ANNOUNCE_MAX_BYTES {
            return Err(NetworkError::new(
                ErrorCode::AnnounceMalformed,
                format!(
                    "announce of {} bytes exceeds {}",
                    bytes.len(),
                    ANNOUNCE_MAX_BYTES
                ),
            ));
        }
        Ok(bytes)
    }

    pub fn decode(datagram: &[u8]) -> Result<Self> {
        if datagram.is_empty() || datagram.len() > ANNOUNCE_MAX_BYTES {
            return Err(NetworkError::new(
                ErrorCode::AnnounceMalformed,
                "announce datagram size out of range",
            ));
        }
        let text = std::str::from_utf8(datagram).map_err(|_| {
            NetworkError::new(ErrorCode::AnnounceMalformed, "announce is not utf-8")
        })?;
        let value = json::parse_json(text).map_err(|_| {
            NetworkError::new(ErrorCode::AnnounceMalformed, "announce is not valid json")
        })?;
        let JsonValue::Object(pairs) = &value else {
            return Err(NetworkError::new(
                ErrorCode::AnnounceMalformed,
                "announce must be a json object",
            ));
        };
        if pairs.len() != FIELDS.len() {
            return Err(NetworkError::new(
                ErrorCode::AnnounceMalformed,
                "announce must have exactly the documented fields",
            ));
        }
        for (key, _) in pairs.iter() {
            if !FIELDS.contains(&key.as_str()) {
                return Err(NetworkError::new(
                    ErrorCode::AnnounceMalformed,
                    format!("unknown announce field {}", key),
                ));
            }
        }

        let get = |name: &str| -> Result<&JsonValue> {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value)
                .ok_or_else(|| {
                    NetworkError::new(
                        ErrorCode::AnnounceMalformed,
                        format!("missing field {}", name),
                    )
                })
        };
        let text_of = |name: &str| -> Result<String> {
            match get(name)? {
                JsonValue::String(value) => Ok(value.clone()),
                _ => Err(NetworkError::new(
                    ErrorCode::AnnounceMalformed,
                    format!("field {} must be a string", name),
                )),
            }
        };
        let integer_of = |name: &str| -> Result<i128> {
            match get(name)? {
                JsonValue::Number(number) => number.as_i128().ok_or_else(|| {
                    NetworkError::new(
                        ErrorCode::AnnounceMalformed,
                        format!("field {} must be an integer", name),
                    )
                }),
                _ => Err(NetworkError::new(
                    ErrorCode::AnnounceMalformed,
                    format!("field {} must be a number", name),
                )),
            }
        };

        let version = integer_of("version")?;
        if version != ANNOUNCE_PROTOCOL_VERSION as i128 {
            return Err(NetworkError::new(
                ErrorCode::AnnounceMalformed,
                format!("unsupported announce version {}", version),
            ));
        }
        let node_id = NodeId::parse(&text_of("nodeId")?).map_err(|_| {
            NetworkError::new(ErrorCode::AnnounceMalformed, "invalid announce node id")
        })?;
        let signing_public_key = crate::b64::decode_array::<32>(&text_of("signingPublicKey")?)
            .map_err(|reason| NetworkError::new(ErrorCode::AnnounceMalformed, reason))?;
        let endpoints = match get("endpoints")? {
            JsonValue::Array(items) => {
                if items.is_empty() || items.len() > MAX_ANNOUNCE_ENDPOINTS {
                    return Err(NetworkError::new(
                        ErrorCode::AnnounceMalformed,
                        "announce endpoint count out of range",
                    ));
                }
                let mut parsed = Vec::with_capacity(items.len());
                for item in items {
                    let JsonValue::String(text) = item else {
                        return Err(NetworkError::new(
                            ErrorCode::AnnounceMalformed,
                            "announce endpoint must be a string",
                        ));
                    };
                    let addr: SocketAddr = text.parse().map_err(|_| {
                        NetworkError::new(
                            ErrorCode::AnnounceMalformed,
                            "announce endpoint must be ip:port",
                        )
                    })?;
                    parsed.push(addr);
                }
                parsed
            }
            _ => {
                return Err(NetworkError::new(
                    ErrorCode::AnnounceMalformed,
                    "announce endpoints must be an array",
                ))
            }
        };
        let seq = integer_of("seq")?;
        if seq < 0 || seq > u64::MAX as i128 {
            return Err(NetworkError::new(
                ErrorCode::AnnounceMalformed,
                "announce seq out of range",
            ));
        }
        let timestamp = integer_of("timestamp")?;
        if timestamp < i64::MIN as i128 || timestamp > i64::MAX as i128 {
            return Err(NetworkError::new(
                ErrorCode::AnnounceMalformed,
                "announce timestamp out of range",
            ));
        }
        let signature = crate::b64::decode(&text_of("signature")?)
            .map_err(|reason| NetworkError::new(ErrorCode::AnnounceMalformed, reason))?;

        Ok(Announce {
            version: ANNOUNCE_PROTOCOL_VERSION,
            node_id,
            signing_public_key,
            endpoints,
            seq: seq as u64,
            timestamp_unix_ms: timestamp as i64,
            signature,
        })
    }

    /// 验签 + NodeId 一致性。失败即说明该公告不可采信（但仍不代表信任）。
    pub fn verify_signature(&self, crypto: &dyn CryptoSuite) -> Result<()> {
        if !self.node_id.verify_public_key(&self.signing_public_key) {
            return Err(NetworkError::new(
                ErrorCode::AnnounceSignature,
                "announce node id is not the fingerprint of its signing key",
            ));
        }
        let payload = self.signing_payload()?;
        let input = signature_input(DOMAIN_NODE_ANNOUNCE, &payload)?;
        if !crypto.ed25519_verify(&self.signing_public_key, &input, &self.signature)? {
            return Err(NetworkError::new(
                ErrorCode::AnnounceSignature,
                "announce signature verification failed",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::test_support::{InsecureTestCrypto, TestIdentity};
    use std::net::Ipv4Addr;

    fn identity() -> TestIdentity {
        TestIdentity::from_byte(11, "issuer.test", "account-1", 0, 9_999_999_999_999)
    }

    fn announce() -> Announce {
        let identity = identity();
        let view = identity.view();
        Announce::sign(
            &identity,
            view.node_id,
            view.signing_public_key,
            vec![SocketAddr::from((Ipv4Addr::new(192, 168, 1, 20), 24040))],
            7,
            1_700_000_000_000,
        )
        .unwrap()
    }

    #[test]
    fn sign_encode_decode_verify_roundtrip() {
        let announce = announce();
        let datagram = announce.encode().unwrap();
        assert!(datagram.len() < ANNOUNCE_MAX_BYTES);
        let decoded = Announce::decode(&datagram).unwrap();
        assert_eq!(decoded, announce);
        decoded
            .verify_signature(&InsecureTestCrypto::new())
            .unwrap();
    }

    #[test]
    fn canonical_bytes_are_stable() {
        let announce = announce();
        assert_eq!(announce.encode().unwrap(), announce.encode().unwrap());
        // 手工构造的等价对象也必须得到完全相同的 KCJ 字节（跨语言复算的前提）。
        let reordered = JsonValue::Object(vec![
            (
                "signature".to_string(),
                JsonValue::string(crate::b64::encode(&announce.signature)),
            ),
            (
                "nodeId".to_string(),
                JsonValue::string(announce.node_id.to_text()),
            ),
            (
                "version".to_string(),
                JsonValue::Number(json::Number::new("1")),
            ),
        ]);
        // 只验证 KCJ 排序（避免拼接不完整对象导致语义混淆）。
        let canonical = kcj::canonicalize(&reordered).unwrap();
        assert!(canonical.starts_with('{'));
        assert!(canonical.find("nodeId").unwrap() < canonical.find("signature").unwrap());
    }

    #[test]
    fn tampered_payload_is_rejected() {
        let mut announce = announce();
        announce.seq += 1;
        let err = announce
            .verify_signature(&InsecureTestCrypto::new())
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::AnnounceSignature);
    }

    #[test]
    fn mismatched_node_id_is_rejected_before_signature() {
        let mut announce = announce();
        announce.signing_public_key = [0xAAu8; 32];
        let err = announce
            .verify_signature(&InsecureTestCrypto::new())
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::AnnounceSignature);
    }

    #[test]
    fn unknown_fields_and_bad_versions_are_rejected() {
        let announce = announce();
        let text = String::from_utf8(announce.encode().unwrap()).unwrap();
        let with_extra = text.replacen('{', "{\"extra\":1,", 1);
        assert!(Announce::decode(with_extra.as_bytes()).is_err());

        let bad_version = text.replace("\"version\":1", "\"version\":2");
        assert!(Announce::decode(bad_version.as_bytes()).is_err());
    }

    #[test]
    fn endpoint_count_is_bounded() {
        let identity = identity();
        let view = identity.view();
        let endpoints: Vec<SocketAddr> = (0..MAX_ANNOUNCE_ENDPOINTS + 1)
            .map(|port| SocketAddr::from((Ipv4Addr::LOCALHOST, 10_000 + port as u16)))
            .collect();
        assert!(Announce::sign(
            &identity,
            view.node_id,
            view.signing_public_key,
            endpoints,
            1,
            0
        )
        .is_err());
    }
}
