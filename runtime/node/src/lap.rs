//! LAP 产品化：状态目录持久化 + 状态查询 + 旧 coordination-only proposer 与认证协调器（方案 B）。
//!
//! 每个 Node 用 `--state-dir <dir>` 保存一份 `lap-state.json`（`kitx.lap-state/1`）：
//! `LapCache`（含 AccountReplica 的 confirmed snapshot / position / pending / sequence 水位）、
//! 旧 `Election`（仅 coordination-only）或 `LapAuthState`（authenticated）、`LeaseMonitor` 一起持久化。
//!
//! ## 安全边界（R18P1-02 方案 B：认证协调器，不是共识/BFT）
//! - `securityModel=authenticated`：成员必须由 pinned issuer + DeviceCertificate 验证（scope/account/nodeId/
//!   certId/公钥派生/有效期/revoked snapshot）；投票与租约分别域分离签名 `kitx.lap.vote.v1` /
//!   `kitx.lap.lease.v1`；quorum TermCertificate；SignedLapLease 引用证书 digest；本地持久 high-water
//!   (lastSeenTerm/seenElectionIds/seenLeaseIds/seenVoteNonces) 拒低 term 与 replay。
//! - `securityModel=coordination-only`（缺省/旧无字段 state）：旧的无签名协调提议，非安全、test-only，
//!   不得作为验收主证据；认证模式拒绝旧 unsigned state（insecure_state）。
//! - 两种模式都不是共识、不是 BFT；high-water/fencing 只在本机，不约束 CAP/Resource 等消费方；
//!   成员证书/簿由调用方提供，不联网刷新；被攻陷的成员 key 可任意投票。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_account::{
    lap_state_from_json, lap_state_to_json, AccountAuthority, AccountReplica, AccountScope,
    CandidateProfile, DeviceSecretKeys, Election, ElectionConfig, LapAuthState, LapCache, LapLease,
    LapMemberBook, LapReceipt, LapSecurityModel, LapState, LapTermCertificate, LeaseMonitor,
    LeaseState, OperationEnvelope, SignedLapLease, SignedLapVote, SyncReport,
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

fn revoked_node_ids_of(state: &LapState) -> BTreeSet<String> {
    state
        .cache
        .replica()
        .confirmed_snapshot()
        .revoked_devices
        .keys()
        .cloned()
        .collect()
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

    /// CAP snapshot 的 revoked_devices 墓碑（membership 验证用）。
    pub fn revoked_node_ids(&self) -> BTreeSet<String> {
        revoked_node_ids_of(&self.state)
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

    /// 新建认证模式 LAP 状态（securityModel=authenticated）：成员簿必须先经发行者证书校验
    /// （issuer pin/account/nodeId/certId/有效期/revoked snapshot）。
    pub fn init_authenticated(
        state_dir: &Path,
        scope: AccountScope,
        node_id: &str,
        lap_id: Option<&str>,
        term: u64,
        config: ElectionConfig,
        replica: Option<AccountReplica>,
        members: LapMemberBook,
        now_ms: i64,
    ) -> Result<Self, WireError> {
        if !members.scope.same_as(&scope) {
            return Err(lap_error(
                "lap member book scope does not match --issuer-id/--account-id",
            ));
        }
        let revoked: BTreeSet<String> = replica
            .as_ref()
            .map(|replica| {
                replica
                    .confirmed_snapshot()
                    .revoked_devices
                    .keys()
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        members
            .validate(now_ms, &revoked)
            .map_err(|error| lap_error(format!("invalid lap member book: {error}")))?;
        let mut store = Self::init(state_dir, scope, node_id, lap_id, term, config, replica)?;
        store.state.security_model = LapSecurityModel::Authenticated;
        store.state.auth = Some(LapAuthState::new(members));
        store.state.saved_at_ms = now_ms;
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
        if state.security_model == LapSecurityModel::Authenticated {
            if state.election.is_some() {
                return Err(lap_error(
                    "insecure_state: authenticated lap state must not contain unsigned legacy election",
                ));
            }
            let revoked = revoked_node_ids_of(&state);
            let Some(auth) = state.auth.as_ref() else {
                return Err(lap_error(
                    "insecure_state: authenticated lap state is missing auth fields",
                ));
            };
            auth.validate(state.cache.scope(), &state.config, now_unix_ms(), &revoked)
                .map_err(|error| lap_error(format!("invalid authenticated lap state: {error}")))?;
        }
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

    /// kitx lap status 的 JSON（含 term / lease / owner / pendingCount / role / security）。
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
                "coordinator"
            } else {
                "participant"
            }
        } else {
            "candidate"
        };
        let auth = if state.security_model == LapSecurityModel::Authenticated {
            state.auth.as_ref()
        } else {
            None
        };
        let pending_ids: Vec<JsonValue> = replica
            .pending_operations()
            .iter()
            .map(|operation| wire::string(&operation.operation_id))
            .collect();
        let lease_json = match lease {
            Some(lease) => {
                let mut pairs: Vec<(&str, JsonValue)> = vec![
                    ("holder", wire::string(&lease.holder)),
                    ("term", wire::number(lease.term as i64)),
                    ("issuedAtMs", wire::number(lease.issued_at_ms)),
                    ("expiresAtMs", wire::number(lease.expires_at_ms)),
                    ("valid", wire::boolean(lease.is_valid(now_ms))),
                ];
                if let Some(auth) = auth {
                    if let Some(signed) = &auth.lease {
                        pairs.push(("leaseId", wire::string(&signed.lease_id)));
                        pairs.push(("electionId", wire::string(&signed.election_id)));
                        pairs.push((
                            "termCertificateDigest",
                            wire::string(&signed.term_certificate_digest),
                        ));
                        pairs.push(("fencingToken", wire::string(&signed.fencing_token)));
                    }
                }
                wire::object(pairs)
            }
            None => JsonValue::Null,
        };
        let election_json = if let Some(auth) = auth {
            match &auth.election {
                Some(election) => {
                    let tally = election.tally(&auth.members, &state.config);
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
                        ("electionId", wire::string(&election.election_id)),
                        ("term", wire::number(election.term as i64)),
                        (
                            "membershipRevision",
                            wire::number(election.membership_revision as i64),
                        ),
                        ("memberCount", wire::number(tally.member_count as i64)),
                        ("quorum", wire::number(tally.quorum as i64)),
                        (
                            "candidateCount",
                            wire::number(election.candidates.len() as i64),
                        ),
                        ("voteCount", wire::number(election.votes.len() as i64)),
                        (
                            "winner",
                            match &tally.winner {
                                Some(winner) => wire::string(winner),
                                None => JsonValue::Null,
                            },
                        ),
                        ("standings", JsonValue::Array(standings)),
                        ("certified", wire::boolean(auth.term_certificate.is_some())),
                    ])
                }
                None => JsonValue::Null,
            }
        } else {
            match &state.election {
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
            }
        };
        let mut fields: Vec<(&str, JsonValue)> = vec![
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
        ];
        if let Some(auth) = auth {
            fields.push((
                "securityModel",
                wire::string(LapSecurityModel::Authenticated.as_str()),
            ));
            fields.push(("consensus", wire::boolean(false)));
            fields.push(("fencing", wire::string("term+lease")));
            fields.push(("safeForAutomaticFailover", wire::boolean(false)));
            fields.push(("signedVotes", wire::boolean(true)));
            fields.push(("signedLeases", wire::boolean(true)));
            fields.push((
                "membershipRevision",
                wire::number(auth.members.membership_revision as i64),
            ));
            fields.push(("lastSeenTerm", wire::number(auth.last_seen_term as i64)));
            fields.push((
                "lastSeenElectionId",
                match &auth.last_seen_election_id {
                    Some(id) => wire::string(id),
                    None => JsonValue::Null,
                },
            ));
            fields.push((
                "lastSeenLeaseId",
                match &auth.last_seen_lease_id {
                    Some(id) => wire::string(id),
                    None => JsonValue::Null,
                },
            ));
            fields.push((
                "highWaterFencingToken",
                wire::number(auth.high_water_fencing_token as i64),
            ));
            fields.push((
                "termCertificateDigest",
                match &auth.term_certificate {
                    Some(cert) => wire::string(&cert.digest_hex()),
                    None => JsonValue::Null,
                },
            ));
            fields.push((
                "electionId",
                match &auth.election {
                    Some(election) => wire::string(&election.election_id),
                    None => JsonValue::Null,
                },
            ));
            fields.push((
                "fencingToken",
                match &auth.lease {
                    Some(lease) => wire::string(&lease.fencing_token),
                    None => JsonValue::Null,
                },
            ));
            fields.push((
                "leaseId",
                match &auth.lease {
                    Some(lease) => wire::string(&lease.lease_id),
                    None => JsonValue::Null,
                },
            ));
            fields.push((
                "fencingTokenTerm",
                match &auth.lease {
                    Some(lease) => wire::number(lease.term as i64),
                    None => JsonValue::Null,
                },
            ));
        } else {
            fields.push((
                "securityModel",
                wire::string(LapSecurityModel::CoordinationOnly.as_str()),
            ));
            fields.push(("consensus", wire::boolean(false)));
            fields.push(("fencing", wire::string("none")));
            fields.push(("safeForAutomaticFailover", wire::boolean(false)));
            fields.push(("signedVotes", wire::boolean(false)));
            fields.push(("signedLeases", wire::boolean(false)));
        }
        wire::object(fields)
    }

    /// 安装一轮选举结果（可选同时给胜者签发租约并装入 monitor）。
    pub fn install_election(
        &mut self,
        election: Election,
        now_ms: i64,
        grant_lease: bool,
    ) -> Result<Option<LapLease>, WireError> {
        if self.state.security_model == LapSecurityModel::Authenticated {
            return Err(lap_error(
                "insecure_state: authenticated mode rejects unsigned install_election; use signed votes/term certificate",
            ));
        }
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

    /// 认证模式：开始或续收一个 term 的签名投票 election。
    /// electionId 必须全局唯一、term 不得低于持久 lastSeenTerm；新 term 清空旧 monitor lease。
    pub fn authenticated_begin_or_resume_election(
        &mut self,
        election_id: &str,
        term: u64,
        now_ms: i64,
    ) -> Result<bool, WireError> {
        self.state.require_authenticated().map_err(lap_error)?;
        let revoked = self.revoked_node_ids();
        {
            let auth = self
                .state
                .auth
                .as_ref()
                .ok_or_else(|| lap_error("insecure_state: auth missing"))?;
            auth.members
                .validate(now_ms, &revoked)
                .map_err(|error| lap_error(format!("invalid lap member book: {error}")))?;
        }
        let created = {
            let auth = self
                .state
                .auth
                .as_mut()
                .ok_or_else(|| lap_error("insecure_state: auth missing"))?;
            auth.begin_or_resume_election(election_id, term, now_ms)
                .map_err(lap_error)?
        };
        if created {
            let scope = self.state.cache.scope().clone();
            self.state.cache.set_term(term);
            self.state.election = None;
            self.state.monitor = LeaseMonitor::new(
                scope,
                self.state.config.lease_ttl_ms,
                self.state.config.cooldown_ms,
            );
        }
        self.state.saved_at_ms = now_ms;
        Ok(created)
    }

    /// 认证模式：登记候选（必须是成员簿成员且 eligible）。
    pub fn authenticated_nominate(&mut self, profile: CandidateProfile) -> Result<(), WireError> {
        self.state.require_authenticated().map_err(lap_error)?;
        let auth = self
            .state
            .auth
            .as_mut()
            .ok_or_else(|| lap_error("insecure_state: auth missing"))?;
        auth.nominate(profile).map_err(lap_error)
    }

    /// 认证模式：接受一张签名投票（验签/成员/时间窗口/nonce/一人一票都在 LapAuthState::cast_vote）。
    pub fn authenticated_cast_vote(
        &mut self,
        signed: &SignedLapVote,
        now_ms: i64,
    ) -> Result<(), WireError> {
        self.state.require_authenticated().map_err(lap_error)?;
        let revoked = self.revoked_node_ids();
        {
            let auth = self
                .state
                .auth
                .as_mut()
                .ok_or_else(|| lap_error("insecure_state: auth missing"))?;
            auth.cast_vote(signed, now_ms, &revoked)
                .map_err(lap_error)?;
        }
        self.state.saved_at_ms = now_ms;
        Ok(())
    }

    /// 认证模式：quorum 达标后生成本地 TermCertificate（或校验已存在的），无租约副作用。
    pub fn authenticated_ensure_term_certificate(
        &mut self,
        now_ms: i64,
    ) -> Result<Option<LapTermCertificate>, WireError> {
        self.state.require_authenticated().map_err(lap_error)?;
        let config = self.state.config.clone();
        let cert = {
            let auth = self
                .state
                .auth
                .as_mut()
                .ok_or_else(|| lap_error("insecure_state: auth missing"))?;
            auth.ensure_term_certificate(&config, now_ms)
                .map_err(lap_error)?
        };
        self.state.saved_at_ms = now_ms;
        Ok(cert)
    }

    /// 认证模式：从当前 quorum TermCertificate 签发并安装 SignedLapLease（只有 winner 的 key 可签）。
    pub fn authenticated_issue_lease(
        &mut self,
        keys: &DeviceSecretKeys,
        now_ms: i64,
    ) -> Result<SignedLapLease, WireError> {
        self.state.require_authenticated().map_err(lap_error)?;
        let revoked = self.revoked_node_ids();
        let config = self.state.config.clone();
        let signed = {
            let auth = self
                .state
                .auth
                .as_mut()
                .ok_or_else(|| lap_error("insecure_state: auth missing"))?;
            auth.issue_lease(keys, &config, now_ms, &revoked)
                .map_err(lap_error)?
        };
        {
            let auth = self
                .state
                .auth
                .as_mut()
                .ok_or_else(|| lap_error("insecure_state: auth missing"))?;
            auth.install_lease(&signed, now_ms, &revoked)
                .map_err(lap_error)?;
        }
        self.state
            .monitor
            .install(signed.to_lap_lease())
            .map_err(|error| {
                lap_error(format!("cannot install signed lease into monitor: {error}"))
            })?;
        self.state.saved_at_ms = now_ms;
        Ok(signed)
    }

    /// 认证模式：安装外部交付的 SignedLapLease（验证 cert digest/holder 签名/term high-water/leaseId replay）。
    pub fn authenticated_install_signed_lease(
        &mut self,
        signed: &SignedLapLease,
        now_ms: i64,
    ) -> Result<(), WireError> {
        self.state.require_authenticated().map_err(lap_error)?;
        let revoked = self.revoked_node_ids();
        {
            let auth = self
                .state
                .auth
                .as_mut()
                .ok_or_else(|| lap_error("insecure_state: auth missing"))?;
            auth.install_lease(signed, now_ms, &revoked)
                .map_err(lap_error)?;
        }
        self.state
            .monitor
            .install(signed.to_lap_lease())
            .map_err(|error| {
                lap_error(format!("cannot install signed lease into monitor: {error}"))
            })?;
        self.state.saved_at_ms = now_ms;
        Ok(())
    }

    /// 认证模式心跳续租：必须给 --identity-file；用当前 holder key 重新签一个新 leaseId 的租约。
    pub fn authenticated_renew_lease(
        &mut self,
        keys: &DeviceSecretKeys,
        now_ms: i64,
    ) -> Result<SignedLapLease, WireError> {
        self.state.require_authenticated().map_err(lap_error)?;
        let revoked = self.revoked_node_ids();
        let config = self.state.config.clone();
        let signed = {
            let auth = self
                .state
                .auth
                .as_mut()
                .ok_or_else(|| lap_error("insecure_state: auth missing"))?;
            auth.renew_lease(keys, &config, now_ms, &revoked)
                .map_err(lap_error)?
        };
        self.state
            .monitor
            .install(signed.to_lap_lease())
            .map_err(|error| {
                lap_error(format!(
                    "cannot install renewed signed lease into monitor: {error}"
                ))
            })?;
        self.state.saved_at_ms = now_ms;
        Ok(signed)
    }

    /// 接替恢复（双模式入口）：coordination 走旧 replicas；authenticated 要求所有 --from 来源都是
    /// 认证 LapState 并逐个校验签名/证书，且新 term 必须 > 所有持久 lastSeenTerm（high-water），
    /// 合并 seen sets 后清空旧 election/cert/lease；pending 用同一 latest-snapshot 并集逻辑恢复。
    pub fn recover_from_lap_states(
        &mut self,
        sources: &[&LapState],
        term: u64,
        now_ms: i64,
    ) -> Result<(), WireError> {
        if self.state.security_model != LapSecurityModel::Authenticated {
            let replicas: Vec<AccountReplica> = sources
                .iter()
                .map(|state| state.cache.replica().clone())
                .collect();
            return self.recover_from_sources(&replicas, term, now_ms);
        }
        self.state.require_authenticated().map_err(lap_error)?;
        {
            let auth = self
                .state
                .auth
                .as_ref()
                .ok_or_else(|| lap_error("insecure_state: auth missing"))?;
            let revoked = self.revoked_node_ids();
            auth.validate(
                self.state.cache.scope(),
                &self.state.config,
                now_ms,
                &revoked,
            )
            .map_err(|error| lap_error(format!("invalid authenticated lap state: {error}")))?;
        }
        let mut source_auths: Vec<&LapAuthState> = Vec::new();
        let mut source_replicas: Vec<AccountReplica> = Vec::new();
        let mut max_seen = self
            .state
            .auth
            .as_ref()
            .map(|auth| auth.last_seen_term)
            .unwrap_or(0);
        for source in sources {
            if source.security_model != LapSecurityModel::Authenticated || source.auth.is_none() {
                return Err(lap_error(
                    "insecure_state: authenticated recover only accepts authenticated lap states (old unsigned state rejected)",
                ));
            }
            if !source.cache.scope().same_as(self.state.cache.scope()) {
                return Err(lap_error("authenticated recovery source scope mismatch"));
            }
            let auth = source.auth.as_ref().expect("checked auth above");
            let source_revoked = revoked_node_ids_of(source);
            auth.validate(
                source.cache.scope(),
                &source.config,
                now_ms,
                &source_revoked,
            )
            .map_err(|error| {
                lap_error(format!("invalid authenticated recovery source: {error}"))
            })?;
            max_seen = max_seen.max(auth.last_seen_term);
            source_auths.push(auth);
            source_replicas.push(source.cache.replica().clone());
        }
        if term <= max_seen {
            return Err(lap_error(format!(
                "authenticated recovery term {term} must be greater than lastSeenTerm {max_seen} (persistent high-water)"
            )));
        }
        if term < self.state.cache.term() {
            return Err(lap_error(format!(
                "recovery term {term} is older than current term {}",
                self.state.cache.term()
            )));
        }
        let scope = self.state.cache.scope().clone();
        let holder = self.state.cache.holder().to_string();
        let recovered = {
            let mut replicas: Vec<&AccountReplica> = Vec::with_capacity(source_replicas.len() + 1);
            replicas.push(self.state.cache.replica());
            for source in &source_replicas {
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
        if let Some(auth) = self.state.auth.as_mut() {
            auth.merge_recovery_highwater(&source_auths);
            auth.election = None;
            auth.term_certificate = None;
            auth.lease = None;
            auth.last_seen_term = auth.last_seen_term.max(term);
            auth.high_water_fencing_token = auth.high_water_fencing_token.max(term);
        }
        self.state.saved_at_ms = now_ms;
        Ok(())
    }

    /// `observe`：租约过期时清空租约并进入冷却期（会修改并应持久化）。
    pub fn observe_lease(&mut self, now_ms: i64) -> LeaseState {
        let lease_state = self.state.monitor.observe(now_ms);
        if matches!(&lease_state, LeaseState::Expired { .. }) {
            if let Some(auth) = self.state.auth.as_mut() {
                auth.lease = None;
            }
        }
        self.state.saved_at_ms = now_ms;
        lease_state
    }

    /// 旧 coordination-only `heartbeat`：只有当前 holder + term 且租约仍有效才续租。
    /// 认证模式必须用 `authenticated_renew_lease`（重新签名 leaseId），这里拒绝。
    pub fn heartbeat_lease(&mut self, now_ms: i64) -> Result<LapLease, WireError> {
        if self.state.security_model == LapSecurityModel::Authenticated {
            return Err(lap_error(
                "insecure_state: authenticated mode requires signed heartbeat via --identity-file",
            ));
        }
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
        if self.state.security_model == LapSecurityModel::Authenticated {
            return Err(lap_error(
                "insecure_state: authenticated mode requires recover_from_lap_states (authenticated sources)",
            ));
        }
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
            status.lookup("securityModel").and_then(JsonValue::as_str),
            Some("coordination-only")
        );
        assert_eq!(
            status.lookup("signedVotes").and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            status.lookup("fencing").and_then(JsonValue::as_str),
            Some("none")
        );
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
