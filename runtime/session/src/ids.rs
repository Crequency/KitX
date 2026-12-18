//! 标识符：SessionId（严格可作目录名）与不透明 id 生成器。
//!
//! 会话 id 只允许 ASCII 字母、数字、'-'、'_'，长度 1..=64。
//! 这样它可以直接作为 sessions/<id> 目录名，不会出现路径分隔符或 '.'/'..'。
//! entryId / group / draftId 的规则较宽（不参与路径拼接），在各调用点分别校验。

use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_standard::sha256::sha256_hex;

use crate::error::SessionError;

/// 会话 id 最大字节数（只允许 ASCII，故字节数 == 字符数）。
pub const MAX_SESSION_ID_LEN: usize = 64;
/// 调用方可提供的 draftId 最大字节数。
pub const MAX_DRAFT_ID_LEN: usize = 128;
/// 调用方可提供的 entryId 最大字符数。
pub const MAX_ENTRY_ID_LEN: usize = 128;

/// 会话标识（host 拥有的 Agent 会话 id）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(String);

impl SessionId {
    /// 按规则校验一个已有 id（也接受任何能转成 String 的值）。
    pub fn parse(value: impl Into<String>) -> Result<Self, SessionError> {
        let value = value.into();
        validate_token_field(&value, MAX_SESSION_ID_LEN).map_err(|reason| {
            SessionError::InvalidId {
                kind: "session",
                value: value.clone(),
                reason,
            }
        })?;
        Ok(SessionId(value))
    }

    /// 生成新的不透明 id：sess_ 加 24 个十六进制字符（96 位随机性材料）。
    pub fn generate() -> Self {
        SessionId(format!("sess_{}", fresh_hex(24)))
    }

    /// 借用为字符串（目录名前校验已通过）。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for SessionId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for SessionId {
    type Err = SessionError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        SessionId::parse(value)
    }
}

/// 校验一个可以直接当目录名的 token 字段。
pub(crate) fn validate_token_field(value: &str, max_chars: usize) -> Result<(), String> {
    let length = value.len();
    if length == 0 || length > max_chars {
        return Err(format!("length must be in 1..={max_chars}"));
    }
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err("only ASCII letters, digits, '-' and '_' are allowed".to_string());
    }
    Ok(())
}

/// 生成不透明 id 的随机性材料：时间（纳秒）+ 进程 id + 进程内计数器，经 SHA-256。
/// 本 crate 不持有 CSPRNG；该 id 仅用于区分实体，不是安全令牌。
pub(crate) fn fresh_hex(hex_chars: usize) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let seed = format!(
        "kitx-agent-session:{}:{}:{}",
        std::process::id(),
        nanos,
        counter
    );
    let digest = sha256_hex(seed.as_bytes());
    digest[..hex_chars.min(digest.len())].to_string()
}

/// 生成一次性 secret（确认 token）的随机性材料。
///
/// 与 [`fresh_hex`] 不同：这里不用「时间 + pid + 计数器」直接做种子，而是用 std
/// `RandomState` 的键 —— 它来自 std 内部的 OS 熵源（`hashmap_random_keys`），
/// 外部观察者无法由进程启动时间 / pid 预测。
///
/// 这仍然**不是**密码学 RNG（SipHash 输出、无抗侧信道承诺）。生产实现应由宿主注入
/// CSPRNG（Node 侧 `getrandom` / `BCryptGenRandom`），本 crate 只保证「同机同进程内不可预测」。
pub(crate) fn fresh_secret_hex(hex_chars: usize) -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let mut hex = String::with_capacity(hex_chars + 16);
    let mut round: u64 = 0;
    while hex.len() < hex_chars {
        round = round.wrapping_add(1);
        // 每一轮换一把新键（RandomState 的键来自 OS 熵源）。
        let state = RandomState::new();
        let mut hasher = state.build_hasher();
        hasher.write_u64(round);
        hasher.write_u128(nanos);
        hasher.write_u32(std::process::id());
        hasher.write_usize(&state as *const RandomState as usize);
        hex.push_str(&format!("{:016x}", hasher.finish()));
    }
    hex.truncate(hex_chars);
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_rejects_paths_and_unsafe_names() {
        for invalid in [
            "",
            "..",
            ".",
            "a/b",
            "a\\b",
            ".hidden",
            "name with space",
            "中文 id",
        ] {
            assert!(
                SessionId::parse(invalid).is_err(),
                "expected invalid session id: {invalid:?}"
            );
        }
        assert!(SessionId::parse("x".repeat(MAX_SESSION_ID_LEN + 1)).is_err());
        for valid in ["sess_demo", "a", "A-1_b2"] {
            assert!(
                SessionId::parse(valid).is_ok(),
                "expected valid session id: {valid:?}"
            );
        }
        let longest = "x".repeat(MAX_SESSION_ID_LEN);
        assert!(SessionId::parse(longest).is_ok());
    }

    #[test]
    fn fresh_secret_is_hex_and_does_not_repeat() {
        let first = fresh_secret_hex(64);
        let second = fresh_secret_hex(64);
        assert_eq!(first.len(), 64);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(first, second, "同一进程内的两次签发不得相同");
    }

    #[test]
    fn generated_session_ids_are_valid_and_distinct() {
        let first = SessionId::generate();
        let second = SessionId::generate();
        assert_ne!(first, second);
        for id in [first, second] {
            assert!(id.as_str().starts_with("sess_"));
            assert!(SessionId::parse(id.as_str()).is_ok());
        }
    }
}
