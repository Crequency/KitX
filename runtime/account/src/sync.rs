//! `kitx-account-sync/v1` 的 CAP↔LAP↔副本同步契约（与 m3-account-service 的 wire 1:1）。
//!
//! 单一端点：`AccountAuthority::sync(SyncRequest) -> SyncResponse`。一次往返里既拉增量
//! （`changes`）也补交本地未确认操作（`pending` → `receipts`）。HTTP 映射：`POST /v1/sync`，
//! JSON camelCase。快照走单独的 `fetch_snapshot`（`GET /v1/accounts/{accountId}/snapshot?revision=`）；
//! 默认实现在不支持时返回 `unsupported`，由调用方决定是否降级。
//!
//! 数值编码：wire 上 `sequence` / `baseRevision` / `revision` / `knownRevision` 是十进制字符串，
//! Rust 结构里是 `u64`（编解码由适配器负责，`from_json` 见 `wire` 模块）。

use std::fmt;

use kitx_standard::json::JsonValue;

use crate::error::AuthorityError;
use crate::operation::OperationEnvelope;
use crate::state::AccountSnapshot;

/// 同步协议版本。
pub const SYNC_PROTOCOL_VERSION: &str = "kitx-account-sync/v1";
/// `limit` 缺省值 / 上下界（`kitx-account-sync/v1`）。
pub const DEFAULT_SYNC_LIMIT: u32 = 200;
pub const MAX_SYNC_LIMIT: u32 = 500;

/// 副本的同步位置：已并入 `confirmed` 快照的最高权威修订 + CAP 签发的不透明游标。
///
/// `cursor` 是 CAP 的不透明串（当前编码 `s1.<revision>`）；客户端与 LAP **不得解析或重写**它。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncPosition {
    /// 已应用到 `confirmed` 快照的最高权威修订（u64，从 1 开始；0 = 尚未同步过）。
    pub revision: u64,
    /// CAP 返回的续传游标；首次同步前是 None。
    pub cursor: Option<String>,
}

impl SyncPosition {
    pub fn new(revision: u64, cursor: impl Into<String>) -> Self {
        Self {
            revision,
            cursor: Some(cursor.into()),
        }
    }
}

/// 同步请求（JSON 字段：protocolVersion, issuerId, accountId, actorNodeId, cursor, knownRevision,
/// limit, pending）。
#[derive(Clone, Debug, PartialEq)]
pub struct SyncRequest {
    pub protocol_version: String,
    pub issuer_id: String,
    pub account_id: String,
    pub actor_node_id: String,
    /// None = 首次（或要求从头拉）；否则用上次响应里的不透明 cursor。
    pub cursor: Option<String>,
    /// 本副本已确认的最高修订（十进制字符串编码于 wire）。
    pub known_revision: u64,
    /// 1..=500；缺省 200。
    pub limit: u32,
    /// 尚未确认的操作（原样转发，LAP 不改写 envelope）。
    pub pending: Vec<OperationEnvelope>,
}

impl SyncRequest {
    pub fn new(
        issuer_id: impl Into<String>,
        account_id: impl Into<String>,
        actor_node_id: impl Into<String>,
        cursor: Option<String>,
        known_revision: u64,
    ) -> Self {
        Self {
            protocol_version: SYNC_PROTOCOL_VERSION.to_string(),
            issuer_id: issuer_id.into(),
            account_id: account_id.into(),
            actor_node_id: actor_node_id.into(),
            cursor,
            known_revision,
            limit: DEFAULT_SYNC_LIMIT,
            pending: Vec::new(),
        }
    }

    pub fn with_pending(mut self, pending: Vec<OperationEnvelope>) -> Self {
        self.pending = pending;
        self
    }

    pub fn with_limit(mut self, limit: u32) -> Self {
        self.limit = limit;
        self
    }
}

/// CAP 已裁决的一条增量变更（JSON：revision, domain, kind, targetId, actorNodeId, atMs, payload）。
/// 注意：wire 的 change **不含 operationId**；去重靠 revision 严格升序与副本的修订水位。
#[derive(Clone, Debug, PartialEq)]
pub struct CloudChange {
    pub revision: u64,
    /// 领域标签（如 devices / preferences / account / security），仅作来源说明；合并按 `kind`。
    pub domain: String,
    pub kind: String,
    pub target_id: String,
    pub actor_node_id: String,
    pub at_ms: i64,
    pub payload: JsonValue,
}

/// 回执状态：`accepted` | `duplicate` | `rejected` | `conflict`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiptStatus {
    Accepted,
    /// 同 operationId 且同内容，已在此前生效；`revision` 是首次生效修订。
    Duplicate,
    Rejected,
    Conflict,
}

impl ReceiptStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ReceiptStatus::Accepted => "accepted",
            ReceiptStatus::Duplicate => "duplicate",
            ReceiptStatus::Rejected => "rejected",
            ReceiptStatus::Conflict => "conflict",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "accepted" => Some(ReceiptStatus::Accepted),
            "duplicate" => Some(ReceiptStatus::Duplicate),
            "rejected" => Some(ReceiptStatus::Rejected),
            "conflict" => Some(ReceiptStatus::Conflict),
            _ => None,
        }
    }
}

impl fmt::Display for ReceiptStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 一条 pending 操作的回执。`details` 对 conflict 含 `current`（当前值）；对 rejected 为原因细节。
#[derive(Clone, Debug, PartialEq)]
pub struct OperationReceipt {
    pub operation_id: String,
    pub status: ReceiptStatus,
    pub revision: Option<u64>,
    pub reason: Option<String>,
    pub details: Option<JsonValue>,
}

/// CAP 在 `snapshotRequired` 里给出的原因码。
pub mod snapshot_reasons {
    pub const CURSOR_TOO_OLD: &str = "cursor_too_old";
    pub const HISTORY_COMPACTED: &str = "history_compacted";
    pub const UNKNOWN_CURSOR: &str = "unknown_cursor";
    pub const ACCOUNT_RESET: &str = "account_reset";
    pub const ISSUER_MISMATCH: &str = "issuer_mismatch";
}

/// CAP 拒绝增量、要求整取快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRequired {
    pub reason: String,
    pub snapshot_revision: u64,
    pub snapshot_path: String,
}

/// 同步响应（JSON：protocolVersion, issuerId, accountId, revision, cursor, serverTimeMs,
/// receipts, changes, hasMore, snapshotRequired, retryAfterMs）。
#[derive(Clone, Debug, PartialEq)]
pub struct SyncResponse {
    pub protocol_version: String,
    pub issuer_id: String,
    pub account_id: String,
    /// CAP 当前权威修订（u64，十进制字符串编码于 wire）。
    pub revision: u64,
    /// 本次响应后的续传游标（不透明）。
    pub cursor: String,
    pub server_time_ms: i64,
    pub receipts: Vec<OperationReceipt>,
    pub changes: Vec<CloudChange>,
    /// true = 用返回的 cursor 继续拉（还有更多变更）。
    pub has_more: bool,
    pub snapshot_required: Option<SnapshotRequired>,
    /// 服务端建议的退避（毫秒）；副本只上报，不自行 sleep。
    pub retry_after_ms: Option<u64>,
}

/// 整取快照的请求（对应 `GET /v1/accounts/{accountId}/snapshot?revision=`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRequest {
    pub issuer_id: String,
    pub account_id: String,
    pub actor_node_id: String,
    /// `snapshotRequired.snapshotRevision`；None = 取当前快照。
    pub revision: Option<u64>,
}

/// 整取快照的响应（副本侧的可见快照视图；CAP 原文档里的 certificates/auditTail 等字段由适配器
/// 裁剪映射到 [`AccountSnapshot`]，本库只消费可见的账户领域状态）。
#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotResponse {
    pub issuer_id: String,
    pub account_id: String,
    pub revision: u64,
    /// 快照对应的 CAP 游标；取完从它续拉。
    pub cursor: String,
    pub taken_at_ms: i64,
    pub snapshot: AccountSnapshot,
}

/// CAP 连接边界。实现者：真实 HTTP 适配器，或测试用 `InMemoryCap`。
pub trait AccountAuthority {
    /// 单一同步端点：拉增量 + 补交 pending（`kitx-account-sync/v1`）。
    fn sync(&mut self, request: SyncRequest) -> Result<SyncResponse, AuthorityError>;

    /// 取整快照。默认不支持，由适配器按需实现。
    fn fetch_snapshot(
        &mut self,
        request: SnapshotRequest,
    ) -> Result<SnapshotResponse, AuthorityError> {
        let _ = request;
        Err(AuthorityError::unsupported(
            "snapshot fetch is not implemented by this authority",
        ))
    }
}
