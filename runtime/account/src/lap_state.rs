//! LAP 状态持久化（Node/CLI 的 `lap-state.json` 形状；不是 CAP wire）。
//!
//! 把 `LapCache`（含 `AccountReplica` 的 confirmed snapshot / position / pending / 计数器）、
//! `Election`（成员、候选、选票）与 `LeaseMonitor`（当前租约、冷却期）一起序列化成 JSON。
//! 读取时重建同一组对象；**不恢复** change_log / notices / 已确认 operation records（`AccountReplica`
//! 的公共 API 只保留 pending；pending 与本地 sequence 计数必须不丢，见 `replica.rs`）。
//!
//! 两种安全模型并存（schema 同为 kitx.lap-state/1）：
//! - `securityModel: "coordination-only"`（缺省；旧状态无字段时按此读）：旧的无签名协调提议，
//!   选票/租约无签名、无 MAC、无证书绑定、不是安全选举；仅 legacy/test，不得作为验收主证据。
//! - `securityModel: "authenticated"`：认证协调器（签名投票 / TermCertificate / SignedLapLease /
//!   high-water / replay 防护见 lap_auth.rs）；缺少 `auth` 字段的旧 unsigned state 在认证模式下必须
//!   被拒（insecure_state），不能静默升级为认证态。
//! - 两种模式都不是共识/BFT；租约不是端到端 fencing（本地 high-water 不约束 CAP/资源消费方）。

use kitx_standard::json::{JsonValue, Number};

use crate::election::{
    CandidateProfile, Election, ElectionConfig, ElectionVote, LapLease, LapPreference,
    LeaseMonitor, QuorumRule,
};
use crate::ids::AccountScope;
use crate::lap::LapCache;
use crate::lap_auth::{LapAuthState, LapSecurityModel};
use crate::operation::OperationEnvelope;
use crate::replica::AccountReplica;
use crate::snapshot::{account_snapshot_from_json, account_snapshot_to_json};
use crate::sync::SyncPosition;

/// LAP 状态文件 schema 标识。
pub const LAP_STATE_SCHEMA: &str = "kitx.lap-state/1";

/// 一份完整的 LAP 持久状态（term / lease / election / pending）。
#[derive(Clone, Debug)]
pub struct LapState {
    /// 设备 NodeId（= replica.node_id()）。
    pub node_id: String,
    /// LAP 标签（缺省与 node_id 相同；`LapCache::holder()` 始终是 holder 身份）。
    pub lap_id: String,
    pub cache: LapCache,
    pub election: Option<Election>,
    pub monitor: LeaseMonitor,
    /// 选举 / 租约参数（lease_ttl_ms、cooldown_ms 等；monitor 用同一份）。
    pub config: ElectionConfig,
    pub saved_at_ms: i64,
    /// 安全模型：旧 coordination-only 或 authenticated 认证协调器。
    pub security_model: LapSecurityModel,
    /// 仅 authenticated 模式为 Some；旧 coordination-only 状态为 None。
    pub auth: Option<LapAuthState>,
}

impl LapState {
    /// 由 LapCache + 选举配置新建状态（coordination-only；无 election、无租约）。
    pub fn new(cache: LapCache, config: ElectionConfig, saved_at_ms: i64) -> Self {
        let node_id = cache.replica().node_id().to_string();
        let lap_id = cache.holder().to_string();
        let scope = cache.scope().clone();
        let monitor = LeaseMonitor::new(scope, config.lease_ttl_ms, config.cooldown_ms);
        Self {
            node_id,
            lap_id,
            cache,
            election: None,
            monitor,
            config,
            saved_at_ms,
            security_model: LapSecurityModel::CoordinationOnly,
            auth: None,
        }
    }

    /// 认证模式必须要有 `securityModel=authenticated` + `auth`；旧 unsigned state 明确拒绝（insecure_state）。
    pub fn require_authenticated(&self) -> Result<&LapAuthState, String> {
        if self.security_model != LapSecurityModel::Authenticated || self.auth.is_none() {
            return Err("insecure_state: authenticated mode requires signed lap state (old unsigned kitx.lap-state/1 rejected; create a new authenticated state with --members-file)".to_string());
        }
        Ok(self.auth.as_ref().expect("checked auth above"))
    }
}

fn jstr(value: &str) -> JsonValue {
    JsonValue::string(value)
}

fn jnum(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn jint(value: i64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn jobj(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

fn scope_json(scope: &AccountScope) -> JsonValue {
    jobj(vec![
        ("issuerId", jstr(&scope.issuer_id)),
        ("accountId", jstr(&scope.account_id)),
    ])
}

fn req_str<'a>(value: &'a JsonValue, field: &str) -> Result<&'a str, String> {
    value
        .lookup(field)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("lap state missing string field `{field}`"))
}

fn opt_str(value: &JsonValue, field: &str) -> Result<Option<String>, String> {
    match value.lookup(field) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(found) => found
            .as_str()
            .map(|text| Some(text.to_string()))
            .ok_or_else(|| format!("lap state field `{field}` must be a string or null")),
    }
}

fn req_u64(value: &JsonValue, field: &str) -> Result<u64, String> {
    value
        .lookup(field)
        .and_then(JsonValue::as_integer)
        .and_then(|number| u64::try_from(number).ok())
        .ok_or_else(|| format!("lap state missing unsigned integer field `{field}`"))
}

fn req_i64(value: &JsonValue, field: &str) -> Result<i64, String> {
    value
        .lookup(field)
        .and_then(JsonValue::as_integer)
        .and_then(|number| i64::try_from(number).ok())
        .ok_or_else(|| format!("lap state missing integer field `{field}`"))
}

fn req_bool(value: &JsonValue, field: &str) -> Result<bool, String> {
    value
        .lookup(field)
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| format!("lap state missing boolean field `{field}`"))
}

fn string_array(value: &JsonValue, field: &str) -> Result<Vec<String>, String> {
    let Some(items) = value.lookup(field).and_then(JsonValue::as_array) else {
        return Err(format!("lap state missing array field `{field}`"));
    };
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("lap state field `{field}` must contain strings"))
        })
        .collect()
}

fn quorum_json(rule: QuorumRule) -> &'static str {
    match rule {
        QuorumRule::Majority => "majority",
        QuorumRule::All => "all",
    }
}

fn quorum_from_str(text: &str) -> Result<QuorumRule, String> {
    match text {
        "majority" => Ok(QuorumRule::Majority),
        "all" => Ok(QuorumRule::All),
        other => Err(format!("unknown quorum rule `{other}`")),
    }
}

fn preference_json(preference: LapPreference) -> &'static str {
    match preference {
        LapPreference::Preferred => "preferred",
        LapPreference::Auto => "auto",
        LapPreference::Disabled => "disabled",
    }
}

fn preference_from_str(text: &str) -> Result<LapPreference, String> {
    match text {
        "preferred" => Ok(LapPreference::Preferred),
        "auto" => Ok(LapPreference::Auto),
        "disabled" => Ok(LapPreference::Disabled),
        other => Err(format!("unknown lap preference `{other}`")),
    }
}

fn config_json(config: &ElectionConfig) -> JsonValue {
    jobj(vec![
        ("quorumRule", jstr(quorum_json(config.quorum_rule))),
        ("leaseTtlMs", jint(config.lease_ttl_ms)),
        ("heartbeatIntervalMs", jint(config.heartbeat_interval_ms)),
        ("cooldownMs", jint(config.cooldown_ms)),
    ])
}

fn config_from_json(value: &JsonValue) -> Result<ElectionConfig, String> {
    Ok(ElectionConfig {
        quorum_rule: quorum_from_str(req_str(value, "quorumRule")?)?,
        lease_ttl_ms: req_i64(value, "leaseTtlMs")?,
        heartbeat_interval_ms: req_i64(value, "heartbeatIntervalMs")?,
        cooldown_ms: req_i64(value, "cooldownMs")?,
    })
}

fn candidate_json(candidate: &CandidateProfile) -> JsonValue {
    jobj(vec![
        ("nodeId", jstr(&candidate.node_id)),
        ("preference", jstr(preference_json(candidate.preference))),
        (
            "persistentStorage",
            JsonValue::Bool(candidate.persistent_storage),
        ),
        (
            "backgroundAllowed",
            JsonValue::Bool(candidate.background_allowed),
        ),
        ("acPower", JsonValue::Bool(candidate.ac_power)),
        (
            "batteryPct",
            match candidate.battery_pct {
                Some(value) => jnum(value as u64),
                None => JsonValue::Null,
            },
        ),
        ("loadPercent", jnum(candidate.load_percent as u64)),
        ("replicaRevision", jnum(candidate.replica_revision)),
    ])
}

fn candidate_from_json(value: &JsonValue) -> Result<CandidateProfile, String> {
    let mut candidate = CandidateProfile::new(req_str(value, "nodeId")?);
    candidate.preference = preference_from_str(req_str(value, "preference")?)?;
    candidate.persistent_storage = req_bool(value, "persistentStorage")?;
    candidate.background_allowed = req_bool(value, "backgroundAllowed")?;
    candidate.ac_power = req_bool(value, "acPower")?;
    candidate.battery_pct = match value.lookup("batteryPct") {
        None | Some(JsonValue::Null) => None,
        Some(found) => Some(
            found
                .as_integer()
                .and_then(|number| u8::try_from(number).ok())
                .ok_or_else(|| "lap state candidate batteryPct is invalid".to_string())?,
        ),
    };
    candidate.load_percent = u8::try_from(req_u64(value, "loadPercent")?)
        .map_err(|_| "lap state candidate loadPercent is invalid".to_string())?;
    candidate.replica_revision = req_u64(value, "replicaRevision")?;
    Ok(candidate)
}

fn vote_json(vote: &ElectionVote) -> JsonValue {
    jobj(vec![
        ("voterNodeId", jstr(&vote.voter_node_id)),
        ("candidateNodeId", jstr(&vote.candidate_node_id)),
        ("term", jnum(vote.term)),
        ("castAtMs", jint(vote.cast_at_ms)),
    ])
}

fn election_json(election: &Election) -> JsonValue {
    jobj(vec![
        ("term", jnum(election.term())),
        (
            "members",
            JsonValue::Array(election.members().map(|m| jstr(m)).collect()),
        ),
        (
            "candidates",
            JsonValue::Array(election.candidates().map(candidate_json).collect()),
        ),
        (
            "votes",
            JsonValue::Array(election.votes().map(vote_json).collect()),
        ),
    ])
}

fn election_from_json(
    value: &JsonValue,
    scope: &AccountScope,
    config: &ElectionConfig,
) -> Result<Election, String> {
    let term = req_u64(value, "term")?;
    let members = string_array(value, "members")?;
    let mut election = Election::new(scope.clone(), term, config.clone(), members);
    if let Some(candidates) = value.lookup("candidates").and_then(JsonValue::as_array) {
        for candidate in candidates {
            let profile = candidate_from_json(candidate)?;
            election
                .nominate(profile)
                .map_err(|error| format!("lap state candidate rejected: {error}"))?;
        }
    }
    if let Some(votes) = value.lookup("votes").and_then(JsonValue::as_array) {
        for vote in votes {
            let voter = req_str(vote, "voterNodeId")?;
            let candidate = req_str(vote, "candidateNodeId")?;
            let cast_at_ms = req_i64(vote, "castAtMs")?;
            election
                .cast_vote(voter, candidate, cast_at_ms)
                .map_err(|error| format!("lap state vote rejected: {error}"))?;
        }
    }
    Ok(election)
}

fn lease_json(lease: &LapLease) -> JsonValue {
    jobj(vec![
        ("scope", scope_json(&lease.scope)),
        ("holder", jstr(&lease.holder)),
        ("term", jnum(lease.term)),
        ("issuedAtMs", jint(lease.issued_at_ms)),
        ("expiresAtMs", jint(lease.expires_at_ms)),
    ])
}

fn lease_from_json(value: &JsonValue) -> Result<LapLease, String> {
    let scope = value
        .lookup("scope")
        .ok_or_else(|| "lap state lease missing scope".to_string())?;
    Ok(LapLease {
        scope: AccountScope::new(req_str(scope, "issuerId")?, req_str(scope, "accountId")?),
        holder: req_str(value, "holder")?.to_string(),
        term: req_u64(value, "term")?,
        issued_at_ms: req_i64(value, "issuedAtMs")?,
        expires_at_ms: req_i64(value, "expiresAtMs")?,
    })
}

/// `LapState` → JSON（`kitx.lap-state/1`）。
pub fn lap_state_to_json(state: &LapState) -> JsonValue {
    let replica = state.cache.replica();
    let position = replica.position();
    let pending: Vec<JsonValue> = replica
        .pending_operations()
        .iter()
        .map(OperationEnvelope::to_json_value)
        .collect();
    let election = match &state.election {
        Some(election) => election_json(election),
        None => JsonValue::Null,
    };
    let lease = match state.monitor.current() {
        Some(lease) => lease_json(lease),
        None => JsonValue::Null,
    };
    let auth = match &state.auth {
        Some(auth) => auth.to_json(),
        None => JsonValue::Null,
    };
    jobj(vec![
        ("schema", jstr(LAP_STATE_SCHEMA)),
        ("securityModel", jstr(state.security_model.as_str())),
        ("auth", auth),
        ("savedAtMs", jint(state.saved_at_ms)),
        ("nodeId", jstr(&state.node_id)),
        ("lapId", jstr(&state.lap_id)),
        ("scope", scope_json(state.cache.scope())),
        ("term", jnum(state.cache.term())),
        ("holder", jstr(state.cache.holder())),
        ("config", config_json(&state.config)),
        (
            "replica",
            jobj(vec![
                ("nodeId", jstr(replica.node_id())),
                ("revision", jnum(position.revision)),
                (
                    "cursor",
                    match &position.cursor {
                        Some(cursor) => jstr(cursor),
                        None => JsonValue::Null,
                    },
                ),
                (
                    "snapshot",
                    account_snapshot_to_json(replica.confirmed_snapshot()),
                ),
                ("pending", JsonValue::Array(pending)),
                ("localSequence", jnum(replica.local_sequence())),
                ("nextLogSeq", jnum(replica.next_log_seq())),
            ]),
        ),
        ("election", election),
        ("lease", lease),
        ("cooldownUntilMs", jint(state.monitor.cooldown_until_ms())),
    ])
}

/// JSON → `LapState`。恢复 pending（`ingest_pending`）与本地 sequence 计数。
pub fn lap_state_from_json(value: &JsonValue) -> Result<LapState, String> {
    if req_str(value, "schema")? != LAP_STATE_SCHEMA {
        return Err(format!(
            "unsupported lap state schema `{}`",
            req_str(value, "schema")?
        ));
    }
    let node_id = req_str(value, "nodeId")?.to_string();
    let lap_id = req_str(value, "lapId")?.to_string();
    let scope_json = value
        .lookup("scope")
        .ok_or_else(|| "lap state missing scope".to_string())?;
    let scope = AccountScope::new(
        req_str(scope_json, "issuerId")?,
        req_str(scope_json, "accountId")?,
    );
    let config = config_from_json(
        value
            .lookup("config")
            .ok_or_else(|| "lap state missing config".to_string())?,
    )?;
    let term = req_u64(value, "term")?;
    let holder = req_str(value, "holder")?.to_string();
    let replica_value = value
        .lookup("replica")
        .ok_or_else(|| "lap state missing replica".to_string())?;
    let snapshot_value = replica_value
        .lookup("snapshot")
        .ok_or_else(|| "lap state replica missing snapshot".to_string())?;
    let snapshot = account_snapshot_from_json(snapshot_value).map_err(|error| error.to_string())?;
    let revision = req_u64(replica_value, "revision")?;
    let cursor = opt_str(replica_value, "cursor")?;
    let mut replica = AccountReplica::from_snapshot(
        scope.clone(),
        node_id.clone(),
        snapshot,
        SyncPosition { revision, cursor },
    );
    if let Some(pending) = replica_value
        .lookup("pending")
        .and_then(JsonValue::as_array)
    {
        for item in pending {
            let envelope =
                OperationEnvelope::from_json_value(item).map_err(|error| error.to_string())?;
            replica
                .ingest_pending(&envelope, 0)
                .map_err(|error| format!("lap state pending rejected: {error}"))?;
        }
    }
    let local_sequence = replica_value
        .lookup("localSequence")
        .and_then(JsonValue::as_integer)
        .and_then(|number| u64::try_from(number).ok())
        .unwrap_or(0);
    let next_log_seq = replica_value
        .lookup("nextLogSeq")
        .and_then(JsonValue::as_integer)
        .and_then(|number| u64::try_from(number).ok())
        .unwrap_or(0);
    replica.restore_counters(local_sequence, next_log_seq);
    replica.reconcile_local_sequence();
    let cache = LapCache::from_replica(scope.clone(), holder, term, replica)
        .map_err(|error| error.to_string())?;

    let election = match value.lookup("election") {
        None | Some(JsonValue::Null) => None,
        Some(election_value) => Some(election_from_json(election_value, &scope, &config)?),
    };
    let lease = match value.lookup("lease") {
        None | Some(JsonValue::Null) => None,
        Some(lease_value) => Some(lease_from_json(lease_value)?),
    };
    let cooldown_until_ms = match value.lookup("cooldownUntilMs") {
        None | Some(JsonValue::Null) => i64::MIN,
        Some(_) => req_i64(value, "cooldownUntilMs")?,
    };
    let monitor = LeaseMonitor::from_parts(
        scope,
        config.lease_ttl_ms,
        config.cooldown_ms,
        lease,
        cooldown_until_ms,
    );
    let saved_at_ms = value
        .lookup("savedAtMs")
        .and_then(JsonValue::as_integer)
        .and_then(|number| i64::try_from(number).ok())
        .unwrap_or(0);
    let security_model = match value.lookup("securityModel") {
        None | Some(JsonValue::Null) => LapSecurityModel::CoordinationOnly,
        Some(found) => LapSecurityModel::parse(
            found
                .as_str()
                .ok_or_else(|| "lap state securityModel must be a string".to_string())?,
        )?,
    };
    let auth = match value.lookup("auth") {
        None | Some(JsonValue::Null) => None,
        Some(auth_value) => Some(LapAuthState::from_json(auth_value)?),
    };
    if security_model == LapSecurityModel::Authenticated && auth.is_none() {
        return Err(
            "insecure_state: authenticated lap state is missing auth fields; unsigned state rejected"
                .to_string(),
        );
    }
    if security_model == LapSecurityModel::CoordinationOnly && auth.is_some() {
        return Err(
            "invalid lap state: coordination-only securityModel with auth fields".to_string(),
        );
    }
    Ok(LapState {
        node_id,
        lap_id,
        cache,
        election,
        monitor,
        config,
        saved_at_ms,
        security_model,
        auth,
    })
}
