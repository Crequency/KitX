//! KitX M3 Account Replica / LAP（crate 名 `kitx-account`）。
//!
//! 范围（07-distributed-account）：
//! - Account Replica 最小模型：可见快照、增量 change 日志、同步位置（revision + 不透明 cursor）、
//!   未确认操作（pending outbox）、按领域合并、重复同步幂等；
//! - `kitx-account-sync/v1` 的 Rust 契约视图（与 m3-account-service 的 wire 1:1）：
//!   `AccountAuthority::sync(SyncRequest) -> SyncResponse` 单一端点 + `fetch_snapshot`；
//! - 内存 CAP 测试替身 [`InMemoryCap`]、两 LAP / 多副本内存场景；
//! - LAP 缓存 [`LapCache`]：接收 pending（回执只代表已缓存）、分发、从可用副本交接恢复；
//! - LAP 选举**提议** [`Election`]：候选资格与确定性排序、已验证成员投票、多数阈值、租约与冷却期；
//! - `kitx-account-sync/v1` 的 JSON 编解码（[`wire`]）、CAP snapshot JSON → `AccountSnapshot`（[`snapshot`]）、
//!   以及 `AccountAuthority` 的 HTTP/JSON 适配层（[`http`]：`HttpAccountAuthority` + `HttpTransport`，
//!   `StdHttpTransport` 是最小同步 HTTP/1.1 客户端：`https://` 走 rustls 0.23（[`tls::TlsClientConfig`]，
//!   CA PEM / trust anchor / webpki roots，证书链 + 主机名验证），明文 `http://` 只允许 loopback）；
//! - 明确**不做**：密码学验签（只提供被签名字节与摘要，验签归 identity / CAP）、完整共识 / 安全选举、
//!   服务端 TLS 终止、磁盘持久化（快照 JSON 编解码已提供，存储由调用方负责）、证书与 Grant 授权判定（归 governance）。
//!
//! 所有时间为调用方传入的 Unix epoch 毫秒（i64）；合并不使用设备墙钟。

#![forbid(unsafe_code)]

pub mod election;
pub mod error;
pub mod http;
pub mod ids;
pub mod lap;
pub mod lap_auth;
pub mod lap_state;
pub mod memory;
pub mod operation;
pub mod payload;
pub mod replica;
pub mod snapshot;
pub mod state;
pub mod sync;
pub mod tls;
pub mod wire;

pub use election::{
    rank_candidates, CandidateProfile, CandidateStanding, Election, ElectionConfig, ElectionError,
    ElectionVote, LapLease, LapPreference, LeaseMonitor, LeaseState, QuorumRule, TallyResult,
};
pub use error::{AuthorityError, ReplicaError};
pub use http::{
    parse_api_error, parse_http_response, percent_encode_path_segment, HttpAccountAuthority,
    HttpRequest, HttpResponse, HttpTransport, StdHttpTransport, DEFAULT_HTTP_TIMEOUT_MS,
    MAX_HTTP_RESPONSE_BYTES,
};
pub use ids::{validate_identifier, AccountScope, MAX_IDENTIFIER_CHARS};
/// 供 Node 版 LAP 认证接口签名（复用 identity 的设备私钥类型，不复制密码学）。
pub use kitx_identity::DeviceSecretKeys;
pub use lap::{LapCache, LapReceipt};
pub use lap_auth::{
    fresh_election_id, fresh_lease_id, fresh_vote_nonce, AuthElection, LapAuthState, LapMember,
    LapMemberBook, LapSecurityModel, LapTermCertificate, LapVote, SignedLapLease, SignedLapVote,
    LAP_AUTH_STATE_SCHEMA, LAP_LEASE_DOMAIN, LAP_LEASE_SCHEMA, LAP_MEMBER_BOOK_SCHEMA,
    LAP_SECURITY_AUTHENTICATED, LAP_SECURITY_COORDINATION_ONLY, LAP_VOTE_CLOCK_SKEW_MS,
    LAP_VOTE_DOMAIN, LAP_VOTE_MAX_AGE_MS, LAP_VOTE_SCHEMA,
};
pub use lap_state::{lap_state_from_json, lap_state_to_json, LapState, LAP_STATE_SCHEMA};
pub use memory::{CapConflictRecord, InMemoryCap};
pub use operation::{
    domain_for_kind, is_known_kind, offline_class, parse_u64_string, OfflineClass,
    OperationEnvelope, CAP_V1_ACCEPTED_KINDS, KNOWN_KINDS, OPERATION_SIGNATURE_DOMAIN,
    OPERATION_SIGNING_VERSION,
};
pub use replica::{
    pending_order_key, AccountReplica, IngestOutcome, NoticeOutcome, OperationRecord,
    OperationSource, OperationStatus, SyncNotice, SyncReport,
};
pub use snapshot::{
    account_snapshot_from_json, account_snapshot_to_json, snapshot_response_from_cap_json,
};
pub use state::{
    validate_operation_payload, AccountSnapshot, ApplyOutcome, DeviceRecord, DeviceRevocation,
    FavoriteRecord, GrantRecord, GrantStatus, PreferenceRecord, RenameConflict,
};
pub use sync::{
    snapshot_reasons, AccountAuthority, CloudChange, OperationReceipt, ReceiptStatus,
    SnapshotRequest, SnapshotRequired, SnapshotResponse, SyncPosition, SyncRequest, SyncResponse,
    DEFAULT_SYNC_LIMIT, MAX_SYNC_LIMIT, SYNC_PROTOCOL_VERSION,
};
pub use tls::TlsClientConfig;

pub use wire::{
    cloud_change_from_json, cloud_change_to_json, operation_receipt_from_json,
    operation_receipt_to_json, snapshot_required_from_json, snapshot_required_to_json,
    sync_request_from_json, sync_request_to_json, sync_response_from_json, sync_response_to_json,
};

/// 本 crate 实现的 M3 账户副本模块版本。
pub const ACCOUNT_REPLICA_VERSION: &str = "0.1.0-m3";
