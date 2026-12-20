//! LAP 产品化：状态目录持久化 + 状态查询 + 选举 / 租约 / recover_from 的 Node 侧入口。
//!
//! 每个 Node 用 `--state-dir <dir>` 保存一份 `lap-state.json`（`kitx.lap-state/1`）：
//! `LapCache`（含 AccountReplica 的 confirmed snapshot / position / pending / sequence 水位）、
//! `Election`（term / 成员 / 候选 / 选票）与 `LeaseMonitor`（租约 / 冷却期）一起持久化。
//!
//! ## 认证边界（不是共识安全）
//! - 这里只是 07 §3.2 的 LAP 协调提议：`Election` 的选票、`LapLease` 都没有签名 / MAC；
//!   调用方只能把**已验证会话/发现**确认过的同账户成员放进 `members`，不能把任意字符串当投票人。
//! - 租约是软状态，不是 fencing token；允许多个有效 LAP（分区 / 双栈）；不延长证书 / Grant 期限。
//! - `recover_from` 只从本机可读的副本状态合并 confirmed 快照 + pending；它不验证其它 LAP 的选票。
//! - 本轮不接真实 CAP 同步之外的网络选举传输：`elect` 由 CLI 显式传入成员/选票（可替换接口）。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_account::{
    lap_state_from_json, lap_state_to_json, AccountAuthority, AccountReplica, AccountScope,
    Election, ElectionConfig, LapCache, LapLease, LapReceipt, LapState, LeaseMonitor, LeaseState,
    OperationEnvelope, SyncReport,
};
use kitx_standard::json::JsonValue;

use crate::wire::{self, WireError};

/// state dir 里的 LAP 状态文件名。
pub const LAP_STATE_FILE: &str = "lap-state.json";
/// `kitx lap status` 输出 schema。
pub const LAP_STATUS_SCHEMA: &str = "kitx.lap-status/1";

fn lap_error(message: impl Into<String>) -> WireError {
    WireError::from_code("invalid_argument", message)
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn quorum_text(rule: kitx_account::QuorumRule) -> &'static str {
    match rule {
        kitx_account::QuorumRule::Majority => "majority",
        kitx_account::QuorumRule::All => "all",
    }
}

/// 一份 state-dir 的 LAP 存储：文件 I/O + 状态查询 + 轻量协调操作。
#[derive(Clone, Debug)]
pub struct LapStore {
    pub state_dir: PathBuf,
    pub state: LapState,
}

impl LapStore {
    pub fn state_path(state_dir: &Path) -> PathBuf {
        state_dir.join(LAP_STATE_FILE)
    }

    /// 新建 state dir 的 LAP 状态。`replica` 若给出（例如从 `kitx account` state 文件加载），
    /// 则必须与 scope / node_id 一致；否则新建空副本。
    pub fn init(
        state_dir: &Path,
        scope: AccountScope,
        node_id: &str,
        lap_id: Option<&str>,
        term: u64,
        config: ElectionConfig,
        replica: Option<AccountReplica>,
    ) -> Result<Self, WireError> {
        let replica = match replica {
            Some(replica) => {
                if !replica.scope().same_as(&scope) {
                    return Err(lap_error(
                        "account state scope does not match --issuer-id/--account-id",
                    ));
                }
                if replica.node_id() != node_id {
                    return Err(lap_error(format!(
                        "account state nodeId {} does not match --node-id {node_id}",
                        replica.node_id()
                    )));
                }
                replica
            }
            None => AccountReplica::new(scope.clone(), node_id),
        };
        let cache = LapCache::from_replica(scope, node_id, term, replica)
            .map_err(|error| lap_error(format!("cannot build LAP cache: {error}")))?;
        let mut state = LapState::new(cache, config, now_unix_ms());
        if let Some(lap_id) = lap_id {
            if !lap_id.is_empty() {
                state.lap_id = lap_id.to_string();
            }
        }
        std::fs::create_dir_all(state_dir).map_err(|error| {
            lap_error(format!(
                "cannot create lap state dir {}: {error}",
                state_dir.display()
            ))
        })?;
        let store = Self {
            state_dir: state_dir.to_path_buf(),
            state,
        };
        store.save()?;
        Ok(store)
    }

    /// 读取 state dir 的 `lap-state.json`。
    pub fn load(state_dir: &Path) -> Result<Self, WireError> {
        let path = Self::state_path(state_dir);
        let text = std::fs::read_to_string(&path).map_err(|error| {
            lap_error(format!("cannot read lap state {}: {error}", path.display()))
        })?;
        let value = kitx_standard::json::parse_json(&text)
            .map_err(|error| lap_error(format!("lap state is not valid JSON: {error}")))?;
        let state = lap_state_from_json(&value)
            .map_err(|error| lap_error(format!("invalid lap state: {error}")))?;
        Ok(Self {
            state_dir: state_dir.to_path_buf(),
            state,
        })
    }

    /// 原子写入 `lap-state.json`（临时文件 + rename）。
    pub fn save(&self) -> Result<(), WireError> {
        std::fs::create_dir_all(&self.state_dir).map_err(|error| {
            lap_error(format!(
                "cannot create lap state dir {}: {error}",
                self.state_dir.display()
            ))
        })?;
        let path = Self::state_path(&self.state_dir);
        let text = kitx_standard::json::to_json_string(&lap_state_to_json(&self.state));
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, text.as_bytes())
            .map_err(|error| lap_error(format!("cannot write lap state: {error}")))?;
        std::fs::rename(&tmp, &path)
            .map_err(|error| lap_error(format!("cannot replace lap state: {error}")))?;
        Ok(())
    }

    /// 当前租约状态（只读，不改 monitor；不触发 observe 的过期清理/冷却）。
    pub fn lease_state_at(&self, now_ms: i64) -> LeaseState {
        match self.state.monitor.current() {
            None => LeaseState::None,
            Some(lease) if lease.is_valid(now_ms) => LeaseState::Valid {
                holder: lease.holder.clone(),
                term: lease.term,
                expires_at_ms: lease.expires_at_ms,
            },
            Some(lease) => LeaseState::Expired {
                holder: lease.holder.clone(),
                term: lease.term,
            },
        }
    }

    /// `kitx lap status` 的 JSON（含 term / lease / owner / pendingCount）。
    pub fn status_json(&self, now_ms: i64) -> JsonValue {
        let state = &self.state;
        let cache = &state.cache;
        let replica = cache.replica();
        let position = replica.position();
        let lease = state.monitor.current();
        let lease_state = self.lease_state_at(now_ms);
        let lease_valid = matches!(&lease_state, LeaseState::Valid { .. });
        let role = if lease_valid {
            if lease.map(|value| value.holder.as_str()) == Some(state.node_id.as_str()) {
                "leader"
            } else {
                "follower"
            }
        } else {
            "candidate"
        };
        let pending_ids: Vec<JsonValue> = replica
            .pending_operations()
            .iter()
            .map(|operation| wire::string(&operation.operation_id))
            .collect();
        let lease_json = match lease {
            Some(lease) => wire::object(vec![
                ("holder", wire::string(&lease.holder)),
                ("term", wire::number(lease.term as i64)),
                ("issuedAtMs", wire::number(lease.issued_at_ms)),
                ("expiresAtMs", wire::number(lease.expires_at_ms)),
                ("valid", wire::boolean(lease.is_valid(now_ms))),
            ]),
            None => JsonValue::Null,
        };
        let election_json = match &state.election {
            Some(election) => {
                let tally = election.tally();
                let standings: Vec<JsonValue> = tally
                    .standings
                    .iter()
                    .map(|standing| {
                        wire::object(vec![
                            ("nodeId", wire::string(&standing.node_id)),
                            ("votes", wire::number(standing.votes as i64)),
                            ("rank", wire::number(standing.rank as i64)),
                        ])
                    })
                    .collect();
                wire::object(vec![
                    ("term", wire::number(election.term() as i64)),
                    ("memberCount", wire::number(tally.member_count as i64)),
                    ("quorum", wire::number(tally.quorum as i64)),
                    (
                        "candidateCount",
                        wire::number(election.candidates().count() as i64),
                    ),
                    ("voteCount", wire::number(election.votes().count() as i64)),
                    (
                        "winner",
                        match &tally.winner {
                            Some(winner) => wire::string(winner),
                            None => JsonValue::Null,
                        },
                    ),
                    ("standings", JsonValue::Array(standings)),
                ])
            }
            None => JsonValue::Null,
        };
        wire::object(vec![
            ("schema", wire::string(LAP_STATUS_SCHEMA)),
            ("nodeId", wire::string(&state.node_id)),
            ("lapId", wire::string(&state.lap_id)),
            (
                "scope",
                wire::object(vec![
                    ("issuerId", wire::string(&cache.scope().issuer_id)),
                    ("accountId", wire::string(&cache.scope().account_id)),
                ]),
            ),
            ("term", wire::number(cache.term() as i64)),
            ("holder", wire::string(cache.holder())),
            ("role", wire::string(role)),
            ("pendingCount", wire::number(replica.pending_count() as i64)),
            ("pendingOperationIds", JsonValue::Array(pending_ids)),
            ("revision", wire::number(position.revision as i64)),
            (
                "cursor",
                match &position.cursor {
                    Some(cursor) => wire::string(cursor),
                    None => JsonValue::Null,
                },
            ),
            ("lease", lease_json),
            (
                "leaseState",
                wire::string(match &lease_state {
                    LeaseState::Valid { .. } => "valid",
                    LeaseState::Expired { .. } => "expired",
                    LeaseState::None => "none",
                }),
            ),
            (
                "cooldownUntilMs",
                wire::number(state.monitor.cooldown_until_ms()),
            ),
            ("election", election_json),
            ("savedAtMs", wire::number(state.saved_at_ms)),
            (
                "config",
                wire::object(vec![
                    (
                        "quorumRule",
                        wire::string(quorum_text(state.config.quorum_rule)),
                    ),
                    ("leaseTtlMs", wire::number(state.config.lease_ttl_ms)),
                    (
                        "heartbeatIntervalMs",
                        wire::number(state.config.heartbeat_interval_ms),
                    ),
                    ("cooldownMs", wire::number(state.config.cooldown_ms)),
                ]),
            ),
        ])
    }

    /// 安装一轮选举结果（可选同时给胜者签发租约并装入 monitor）。
    pub fn install_election(
        &mut self,
        election: Election,
        now_ms: i64,
        grant_lease: bool,
    ) -> Result<Option<LapLease>, WireError> {
        if !election.scope().same_as(self.state.cache.scope()) {
            return Err(lap_error("election scope does not match LAP scope"));
        }
        if election.term() < self.state.cache.term() {
            return Err(lap_error(format!(
                "election term {} is older than current term {}",
                election.term(),
                self.state.cache.term()
            )));
        }
        let config = election.config().clone();
        let current_lease = self.state.monitor.current().cloned();
        let cooldown_until_ms = self.state.monitor.cooldown_until_ms();
        self.state.monitor = LeaseMonitor::from_parts(
            self.state.cache.scope().clone(),
            config.lease_ttl_ms,
            config.cooldown_ms,
            current_lease,
            cooldown_until_ms,
        );
        self.state.config = config;
        let mut granted = None;
        if grant_lease {
            if let Some(lease) = election.grant_lease(now_ms) {
                self.state
                    .monitor
                    .install(lease.clone())
                    .map_err(|error| lap_error(format!("cannot install lease: {error}")))?;
                granted = Some(lease);
            }
        }
        self.state.cache.set_term(election.term());
        self.state.election = Some(election);
        self.state.saved_at_ms = now_ms;
        Ok(granted)
    }

    /// `observe`：租约过期时清空租约并进入冷却期（会修改并应持久化）。
    pub fn observe_lease(&mut self, now_ms: i64) -> LeaseState {
        let lease_state = self.state.monitor.observe(now_ms);
        self.state.saved_at_ms = now_ms;
        lease_state
    }

    /// `heartbeat`：只有当前 holder + term 且租约仍有效才续租。
    pub fn heartbeat_lease(&mut self, now_ms: i64) -> Result<LapLease, WireError> {
        let holder = self.state.cache.holder().to_string();
        let term = self.state.cache.term();
        let renewed = self
            .state
            .monitor
            .heartbeat(&holder, term, now_ms)
            .map_err(|error| lap_error(format!("lease heartbeat failed: {error}")))?;
        self.state.saved_at_ms = now_ms;
        Ok(renewed)
    }

    /// 接替恢复：从 self 当前 replica + 其它来源副本取 confirmed 最全的快照，合并全部 pending。
    /// 生成新的 term（不能回退）；清空 election 与旧租约（旧 term 的租约不再使用）。
    pub fn recover_from_sources(
        &mut self,
        sources: &[AccountReplica],
        term: u64,
        now_ms: i64,
    ) -> Result<(), WireError> {
        if term < self.state.cache.term() {
            return Err(lap_error(format!(
                "recovery term {term} is older than current term {}",
                self.state.cache.term()
            )));
        }
        let scope = self.state.cache.scope().clone();
        let holder = self.state.cache.holder().to_string();
        let recovered = {
            let mut replicas: Vec<&AccountReplica> = Vec::with_capacity(sources.len() + 1);
            replicas.push(self.state.cache.replica());
            for source in sources {
                replicas.push(source);
            }
            LapCache::recover_from(&scope, &holder, term, &replicas, now_ms)
                .map_err(|error| lap_error(format!("LAP recovery failed: {error}")))?
        };
        self.state.cache = recovered;
        self.state.election = None;
        self.state.monitor = LeaseMonitor::new(
            scope,
            self.state.config.lease_ttl_ms,
            self.state.config.cooldown_ms,
        );
        self.state.saved_at_ms = now_ms;
        Ok(())
    }

    /// 接收一条（已签名的）未确认操作：只缓存 pending，不把它当 CAP 确认。
    pub fn receive_operation(
        &mut self,
        envelope: &OperationEnvelope,
        now_ms: i64,
    ) -> Result<LapReceipt, WireError> {
        let receipt = self
            .state
            .cache
            .receive(envelope, now_ms)
            .map_err(|error| lap_error(format!("cannot receive operation: {error}")))?;
        self.state.saved_at_ms = now_ms;
        Ok(receipt)
    }

    /// 走 `AccountAuthority`（如 HttpAccountAuthority）同步并更新 savedAtMs。
    pub fn sync_with<A: AccountAuthority + ?Sized>(
        &mut self,
        authority: &mut A,
        now_ms: i64,
    ) -> Result<SyncReport, kitx_account::AuthorityError> {
        let report = self.state.cache.sync_with(authority, now_ms)?;
        self.state.saved_at_ms = now_ms;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("kitx-lap-test-{tag}-{nanos}"))
    }

    #[test]
    fn init_status_and_reload_keep_identity_term_and_pending() {
        let dir = temp_dir("init");
        let scope = AccountScope::new("issuer.kitx.test", "acct-lap");
        let store = LapStore::init(
            &dir,
            scope.clone(),
            "node-a",
            Some("lap-a"),
            2,
            ElectionConfig::default(),
            None,
        )
        .expect("init");
        let status = store.status_json(1_000);
        assert_eq!(
            status.lookup("nodeId").and_then(JsonValue::as_str),
            Some("node-a")
        );
        assert_eq!(
            status.lookup("lapId").and_then(JsonValue::as_str),
            Some("lap-a")
        );
        assert_eq!(
            status.lookup("term").and_then(JsonValue::as_integer),
            Some(2)
        );
        assert_eq!(
            status
                .lookup("pendingCount")
                .and_then(JsonValue::as_integer),
            Some(0)
        );
        let loaded = LapStore::load(&dir).expect("load");
        assert_eq!(loaded.state.node_id, "node-a");
        assert_eq!(loaded.state.lap_id, "lap-a");
        assert_eq!(loaded.state.cache.term(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
