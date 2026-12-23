//! 可审计的用户确认：一次性凭证（P1-5）。
//!
//! 背景：旧接口 `confirm_draft(draft_id, by, note)` 与 harness 的 `user_confirmed: bool` 都只是
//! 「调用方声称用户点了确认」，既没有凭证、也没有一次性、没有过期、没有主体绑定，事后无法审计。
//!
//! 本模块给出最小可审计模型（两阶段，凭证**只能由宿主签发**）：
//!
//! 1. 宿主在「用户看着草稿点确认」的那一刻调用 `MemoryStore::begin_confirmation`，得到
//!    [`ConfirmationChallenge`]：一次性 64 hex token、`confirmation_id`、principal、scope、`expires_at`。
//!    token 只在返回值里出现一次，落盘只存 SHA-256 摘要 —— 读 `memory.json` 无法重放。
//! 2. 宿主把凭据（`confirmation_id` + token + 断言的主体/草稿/范围）交回 `MemoryStore::confirm_draft`；
//!    本模块按「token 摘要 → 一次性消费 → 过期 → principal → draft → scope → 草稿内容未变」逐项核对，
//!    全部通过才把 `confirmed` 事实（principal、时间、confirmationId、scope、签发/过期时间）写进记忆。
//!
//! 信任边界（重要）：本 crate 不鉴权，它只保证「**这张凭证**确实由某个宿主签发、只对某个 principal、
//! 某个草稿、某个 scope、某段时间有效，且只能成功一次」。凭证不能被模型 / 调用方自签，这一点由
//! 「token 是 32 字节随机串、且只在 `begin_confirmation` 的返回值里出现一次」保证；
//! 「谁有权调用 `begin_confirmation`」是 host（Node / CLI）的职责，不在本 crate 范围内。
//!
//! 熵源（诚实说明）：token 用 `ids::fresh_secret_hex` 生成，随机性来自 std `RandomState` 的键
//! （OS 熵源播种），因此进程外无法由时间 / pid 预测；但它**不是**密码学 RNG。生产接线时
//! 宿主应注入自己的 CSPRNG（Node 侧 `getrandom` / `BCryptGenRandom`）并替换这一处。

use std::fmt;

use kitx_standard::sha256::sha256_hex;

use crate::error::SessionError;

/// 本模块唯一支持的确认范围：确认一个 Workflow 草稿。
///
/// 范围字符串是凭证的一部分，后续若要扩展（例如「确认安装包」），必须另开范围，
/// 不能复用 `draft.confirm` —— 否则一张针对草稿的凭证可以拿去批准别的事情。
pub const CONFIRM_DRAFT_SCOPE: &str = "draft.confirm";

/// 默认凭证有效期：5 分钟（用户看着确认框点确认的时间尺度）。
pub const DEFAULT_CONFIRMATION_TTL_MS: i64 = 5 * 60 * 1_000;

/// 凭证有效期上限：1 小时（超过这个长度的「确认」不能算当场确认）。
pub const MAX_CONFIRMATION_TTL_MS: i64 = 60 * 60 * 1_000;

/// 一次性 token 的十六进制字符数（32 字节随机材料，SHA-256 摘要出 64 hex）。
pub const CONFIRMATION_TOKEN_HEX_CHARS: usize = 64;

/// `confirm` 之后的 credential 里 token 的长度（必须等于摘要长度）。
pub const CONFIRMATION_TOKEN_DIGEST_HEX_CHARS: usize = 64;

/// confirmationId 最大字符数。
pub const MAX_CONFIRMATION_ID_LEN: usize = 128;

/// scope 最大字符数。
pub const MAX_CONFIRMATION_SCOPE_CHARS: usize = 128;

/// 宿主展示摘要（例如审批卡 id / UI 快照摘要）最大字符数。
pub const MAX_DISPLAY_DIGEST_CHARS: usize = 256;

/// 拒绝子码：confirmationId 不存在。
pub const REASON_UNKNOWN: &str = "unknown";
/// 拒绝子码：token 伪造 / 与签发记录摘要不匹配。
pub const REASON_FORGED: &str = "forged";
/// 拒绝子码：凭证过期。
pub const REASON_EXPIRED: &str = "expired";
/// 拒绝子码：确认人与凭证签发对象不一致。
pub const REASON_PRINCIPAL: &str = "principal_mismatch";
/// 拒绝子码：凭证绑定的草稿与本次要确认的草稿不一致。
pub const REASON_DRAFT: &str = "draft_mismatch";
/// 拒绝子码：范围不一致（或不是 `draft.confirm`）。
pub const REASON_SCOPE: &str = "scope_mismatch";
/// 拒绝子码：凭证已被消费（重放）。
pub const REASON_REPLAYED: &str = "replayed";
/// 拒绝子码：凭证已被吊销。
pub const REASON_REVOKED: &str = "revoked";
/// 拒绝子码：签发之后草稿内容被改过（必须重新签发）。
pub const REASON_DRAFT_CHANGED: &str = "draft_changed";

/// 宿主发起的一次确认挑战。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewConfirmation {
    /// 要确认的草稿 id。
    pub draft_id: String,
    /// 确认人 / 主体标识（宿主传入；本 crate 不鉴权）。
    pub principal: String,
    /// 确认范围；目前只接受 [`CONFIRM_DRAFT_SCOPE`]。
    pub scope: String,
    /// 有效期（毫秒）；`None` 用 [`DEFAULT_CONFIRMATION_TTL_MS`]，上限 [`MAX_CONFIRMATION_TTL_MS`]。
    pub ttl_ms: Option<i64>,
    /// 宿主断言「用户已看到并接受这些 Warning 级审查项」。
    ///
    /// 默认 `false`：fail-closed —— 宿主没说用户看过审查项，就只能在没有 Warning 时确认。
    pub acknowledge_review: bool,
    /// 宿主可附一段可审计的展示摘要（审批卡 id、被批准的输入摘要等）。
    pub display_digest: Option<String>,
}

impl NewConfirmation {
    /// 以草稿 id 与主体新建（默认范围 `draft.confirm`、默认有效期、未声明已读审查项）。
    pub fn new(draft_id: impl Into<String>, principal: impl Into<String>) -> Self {
        Self {
            draft_id: draft_id.into(),
            principal: principal.into(),
            scope: CONFIRM_DRAFT_SCOPE.to_string(),
            ttl_ms: None,
            acknowledge_review: false,
            display_digest: None,
        }
    }

    /// 指定有效期。
    pub fn with_ttl_ms(mut self, ttl_ms: i64) -> Self {
        self.ttl_ms = Some(ttl_ms);
        self
    }

    /// 声明用户已读过并接受 Warning 级审查项。
    pub fn with_acknowledge_review(mut self, acknowledge_review: bool) -> Self {
        self.acknowledge_review = acknowledge_review;
        self
    }

    /// 附带宿主侧展示摘要。
    pub fn with_display_digest(mut self, display_digest: impl Into<String>) -> Self {
        self.display_digest = Some(display_digest.into());
        self
    }
}

/// `begin_confirmation` 的返回值：token 的**唯一**副本（落盘只有摘要）。
#[derive(Clone, PartialEq, Eq)]
pub struct ConfirmationChallenge {
    /// 稳定确认 id（`conf_` + 24 hex）。
    pub confirmation_id: String,
    /// 一次性随机 token（32 字节材料的 hex）；只在本次返回值里出现。
    pub token: String,
    /// 绑定的草稿 id。
    pub draft_id: String,
    /// 绑定的确认主体。
    pub principal: String,
    /// 绑定的范围。
    pub scope: String,
    /// 签发时间（Unix 毫秒）。
    pub issued_at_unix_ms: i64,
    /// 过期时间（Unix 毫秒）；`now > expires_at` 即拒绝。
    pub expires_at_unix_ms: i64,
    /// 宿主声明用户已读审查项。
    pub acknowledge_review: bool,
}

impl ConfirmationChallenge {
    /// 组装回传给 [`crate::memory::MemoryStore::confirm_draft`] 的凭据。
    pub fn credential(&self) -> ConfirmationCredential {
        ConfirmationCredential {
            confirmation_id: self.confirmation_id.clone(),
            token: self.token.clone(),
            principal: self.principal.clone(),
            draft_id: self.draft_id.clone(),
            scope: self.scope.clone(),
        }
    }
}

impl fmt::Debug for ConfirmationChallenge {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // token 是凭证本身：Debug 输出必须脱敏，避免被日志 / Trace 带出去。
        formatter
            .debug_struct("ConfirmationChallenge")
            .field("confirmation_id", &self.confirmation_id)
            .field("token", &"<redacted>")
            .field("draft_id", &self.draft_id)
            .field("principal", &self.principal)
            .field("scope", &self.scope)
            .field("issued_at_unix_ms", &self.issued_at_unix_ms)
            .field("expires_at_unix_ms", &self.expires_at_unix_ms)
            .field("acknowledge_review", &self.acknowledge_review)
            .finish()
    }
}

/// 宿主交回的确认凭据。
///
/// `principal` / `draft_id` / `scope` 是宿主的**断言**：`confirm_draft` 会逐项与签发记录核对，
/// 断言不符即拒绝（这也让「换个人来确认」「换张草稿确认」在错误码上可区分）。
#[derive(Clone, PartialEq, Eq)]
pub struct ConfirmationCredential {
    /// 确认 id（来自 [`ConfirmationChallenge`]）。
    pub confirmation_id: String,
    /// 一次性 token（来自 [`ConfirmationChallenge`]）。
    pub token: String,
    /// 断言：本次确认人。
    pub principal: String,
    /// 断言：本次确认的草稿。
    pub draft_id: String,
    /// 断言：确认范围。
    pub scope: String,
}

impl ConfirmationCredential {
    /// 从挑战的公开字段 + token 组装（等价于 [`ConfirmationChallenge::credential`]）。
    pub fn new(
        confirmation_id: impl Into<String>,
        token: impl Into<String>,
        principal: impl Into<String>,
        draft_id: impl Into<String>,
        scope: impl Into<String>,
    ) -> Self {
        Self {
            confirmation_id: confirmation_id.into(),
            token: token.into(),
            principal: principal.into(),
            draft_id: draft_id.into(),
            scope: scope.into(),
        }
    }
}

impl fmt::Debug for ConfirmationCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConfirmationCredential")
            .field("confirmation_id", &self.confirmation_id)
            .field("token", &"<redacted>")
            .field("principal", &self.principal)
            .field("draft_id", &self.draft_id)
            .field("scope", &self.scope)
            .finish()
    }
}

/// 凭证状态：签发 → 消费（或吊销）。已消费 / 已吊销的记录保留作审计。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConfirmationState {
    /// 已签发、未使用。
    Issued,
    /// 已消费（成功确认过一次）；重放必须失败。
    Consumed {
        /// 消费时间（Unix 毫秒）。
        at_unix_ms: i64,
    },
    /// 已吊销（用户取消 / 宿主撤销）。
    Revoked {
        /// 吊销时间（Unix 毫秒）。
        at_unix_ms: i64,
    },
}

impl ConfirmationState {
    /// 稳定字符串（落盘 / 日志用）。
    pub fn as_str(self) -> &'static str {
        match self {
            ConfirmationState::Issued => "issued",
            ConfirmationState::Consumed { .. } => "consumed",
            ConfirmationState::Revoked { .. } => "revoked",
        }
    }

    /// 状态变更时间（issued 为 None）。
    pub fn at_unix_ms(self) -> Option<i64> {
        match self {
            ConfirmationState::Issued => None,
            ConfirmationState::Consumed { at_unix_ms }
            | ConfirmationState::Revoked { at_unix_ms } => Some(at_unix_ms),
        }
    }
}

/// 落盘的挑战记录（token 只存 SHA-256 摘要 + 签发时草稿内容摘要）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmationRecord {
    /// 确认 id。
    pub confirmation_id: String,
    /// 绑定的草稿。
    pub draft_id: String,
    /// 绑定的确认主体。
    pub principal: String,
    /// 绑定的范围。
    pub scope: String,
    /// token 的 SHA-256 摘要（64 hex）；**从不**存明文 token。
    pub token_sha256: String,
    /// 签发时草稿内容的 SHA-256 摘要：确认时草稿被改过即拒绝。
    pub draft_digest: String,
    /// 宿主声明用户已读审查项。
    pub acknowledge_review: bool,
    /// 宿主展示摘要。
    pub display_digest: Option<String>,
    /// 签发时间（Unix 毫秒）。
    pub issued_at_unix_ms: i64,
    /// 过期时间（Unix 毫秒）。
    pub expires_at_unix_ms: i64,
    /// 状态。
    pub state: ConfirmationState,
}

/// 确认事实的来源：只有 `Credential` 才算可审计。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmationEvidence {
    /// 一次性凭证校验通过（可审计）：记录 confirmationId / scope / 签发与过期时间。
    Credential {
        /// 被消费的确认 id。
        confirmation_id: String,
        /// 确认范围。
        scope: String,
        /// 凭证签发时间（Unix 毫秒）。
        issued_at_unix_ms: i64,
        /// 凭证过期时间（Unix 毫秒）。
        expires_at_unix_ms: i64,
    },
    /// 旧路径（`confirm_draft_unverified`）：调用方直接声称已确认，平台未校验任何凭证。
    ///
    /// 该状态**不可用于验收**：审计时只能看到「有人这么写了」，看不到是谁在什么凭证下点的确认。
    LegacyUnverified,
}

impl ConfirmationEvidence {
    /// 是否可审计（凭证化）。
    pub fn is_audited(&self) -> bool {
        matches!(self, ConfirmationEvidence::Credential { .. })
    }

    /// 稳定字符串。
    pub fn as_str(&self) -> &'static str {
        match self {
            ConfirmationEvidence::Credential { .. } => "credential",
            ConfirmationEvidence::LegacyUnverified => "legacy-unverified",
        }
    }
}

/// 计算 token 摘要（落盘 / 比对用）。
pub(crate) fn token_digest(token: &str) -> String {
    sha256_hex(token.as_bytes())
}

/// 长度固定的十六进制串（token 形态校验；不通过就不必再算摘要）。
pub(crate) fn is_hex_token(token: &str) -> bool {
    token.len() == CONFIRMATION_TOKEN_HEX_CHARS
        && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// 常量时间比较：避免按字节提前返回把摘要差异泄漏成时序侧信道。
pub(crate) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (left_byte, right_byte) in left.iter().zip(right.iter()) {
        diff |= left_byte ^ right_byte;
    }
    diff == 0
}

/// 校验 scope：1..=128 个可见 ASCII 字符，只允许 `[A-Za-z0-9._-]`。
pub(crate) fn validate_confirmation_scope(scope: &str) -> Result<(), String> {
    let chars = scope.chars().count();
    if chars == 0 || chars > MAX_CONFIRMATION_SCOPE_CHARS {
        return Err(format!(
            "confirmation scope length must be in 1..={MAX_CONFIRMATION_SCOPE_CHARS}"
        ));
    }
    if !scope
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(
            "confirmation scope allows only ASCII letters, digits, '.', '_' and '-'".to_string(),
        );
    }
    Ok(())
}

/// 校验宿主展示摘要（可打印文本，不含控制字符）。
pub(crate) fn validate_display_digest(digest: &str) -> Result<(), String> {
    let chars = digest.chars().count();
    if chars == 0 || chars > MAX_DISPLAY_DIGEST_CHARS {
        return Err(format!(
            "confirmation display digest length must be in 1..={MAX_DISPLAY_DIGEST_CHARS}"
        ));
    }
    if digest.chars().any(char::is_control) {
        return Err("confirmation display digest must not contain control characters".to_string());
    }
    Ok(())
}

/// 构造统一的 `session.confirmation_rejected` 错误。
pub(crate) fn rejected(reason: &'static str, detail: String) -> SessionError {
    SessionError::ConfirmationRejected { reason, detail }
}
