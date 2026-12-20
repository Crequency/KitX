//! LAP 认证协调器（R18P1-02 方案 B）的密码学对象与会话状态。
//!
//! 这是 **认证协调器，不是共识/BFT**：
//! - 成员必须由 pinned issuer root + issuer-signed [DeviceCertificate] 认证；issuer/account/nodeId/
//!   certId/公钥派生、有效期与 CAP snapshot 的吊销墓碑都会检查；nonmember/expired/revoked/account mismatch 拒。
//! - 投票是 Ed25519 域分离签名（kitx.lap.vote.v1），绑定 scope + electionId + term + voter + certId +
//!   candidate + candidateRevision + membershipRevision + issuedAt + nonce；一人一 election/term 一票，
//!   重复、改票、nonce replay 拒绝。
//! - [LapTermCertificate] 只在 quorum 达标后由已验证签名投票派生（含 voter 集合 + 投票 digest）；
//!   [SignedLapLease] 由 kitx.lap.lease.v1 签名并引用 term certificate digest；fencingToken = “term:leaseId”。
//! - 持久 high-water / lastSeenTerm / seenElectionIds / seenLeaseIds / seenVoteNonces 拒绝低 term 与重放；
//!   high-water 仅是本机协调状态：**不约束 CAP 写入、Resource 或其它消费方**，不是端到端 fencing。
//! - 成员证书/成员簿由调用方从 CAP 设备证书/账户权威取得并显式提供（本模块不联网刷新 membership）。
//! - 不做 BFT：没有对分裂网络、被攻陷成员、成员集合变更投票的容错保证；持有签名 key 的成员可以为所欲为。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_identity::{
    verify_device_certificate, verify_signature, DeviceCertificate, DeviceSecretKeys,
    Ed25519PublicKey, Ed25519Signature, IssuerId, TrustedIssuer,
};
use kitx_standard::json::{parse_json, to_json_string, JsonValue, Number};
use kitx_standard::sha256::sha256_hex;

use crate::election::{
    rank_candidates, CandidateProfile, CandidateStanding, ElectionConfig, LapPreference,
    TallyResult,
};
use crate::ids::AccountScope;

/// 投票签名的域分离常量（Ed25519 签名由 kitx-identity 统一套 domain 前缀）。
pub const LAP_VOTE_DOMAIN: &str = "kitx.lap.vote.v1";
/// 租约签名的域分离常量。
pub const LAP_LEASE_DOMAIN: &str = "kitx.lap.lease.v1";
/// 成员证书簿文件 schema。
pub const LAP_MEMBER_BOOK_SCHEMA: &str = "kitx.lap.members/1";
/// 签名投票文件 schema。
pub const LAP_VOTE_SCHEMA: &str = "kitx.lap.vote/1";
/// 签名租约文件 schema。
pub const LAP_LEASE_SCHEMA: &str = "kitx.lap.lease/1";
/// 认证 LAP 状态的认证字段 schema。
pub const LAP_AUTH_STATE_SCHEMA: &str = "kitx.lap.auth-state/1";

/// 投票 issuedAt 允许的未来时钟偏移。
pub const LAP_VOTE_CLOCK_SKEW_MS: i64 = 5_000;
/// 投票 issuedAt 的最大年龄（相对收到 / 校验时的 now_ms）。
pub const LAP_VOTE_MAX_AGE_MS: i64 = 300_000;

/// 状态持久化 / status JSON 的 securityModel 字符串（coordination 是旧的无签名 legacy）。
pub const LAP_SECURITY_COORDINATION_ONLY: &str = "coordination-only";
/// 认证协调器（签名投票 / term certificate / signed lease / local high-water）的 securityModel。
pub const LAP_SECURITY_AUTHENTICATED: &str = "authenticated";

/// 旧无签名协调提案与认证协调器的模式标记。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LapSecurityModel {
    /// 旧的无签名协调提议；非安全、test-only，不可作为验收主证据。
    CoordinationOnly,
    /// 认证协调器（签名投票 / term certificate / signed lease / high-water）。
    Authenticated,
}

impl LapSecurityModel {
    pub fn as_str(self) -> &'static str {
        match self {
            LapSecurityModel::CoordinationOnly => LAP_SECURITY_COORDINATION_ONLY,
            LapSecurityModel::Authenticated => LAP_SECURITY_AUTHENTICATED,
        }
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        match text {
            LAP_SECURITY_COORDINATION_ONLY => Ok(LapSecurityModel::CoordinationOnly),
            LAP_SECURITY_AUTHENTICATED => Ok(LapSecurityModel::Authenticated),
            other => Err(format!("unknown lap security model '{other}'")),
        }
    }
}

// ---------------------------------------------------------------------------
// 小 JSON/编码工具
// ---------------------------------------------------------------------------

fn jstr(value: &str) -> JsonValue {
    JsonValue::string(value)
}

fn jnum(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn jint(value: i64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn jbool(value: bool) -> JsonValue {
    JsonValue::Bool(value)
}

fn jobj(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

fn opt_str_json(value: &Option<String>) -> JsonValue {
    match value {
        Some(text) => jstr(text),
        None => JsonValue::Null,
    }
}

fn req_str<'a>(value: &'a JsonValue, field: &str) -> Result<&'a str, String> {
    value
        .lookup(field)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("lap auth missing string field '{field}'"))
}

fn opt_str(value: &JsonValue, field: &str) -> Result<Option<String>, String> {
    match value.lookup(field) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(found) => found
            .as_str()
            .map(|text| Some(text.to_string()))
            .ok_or_else(|| format!("lap auth field '{field}' must be a string or null")),
    }
}

fn req_u64(value: &JsonValue, field: &str) -> Result<u64, String> {
    value
        .lookup(field)
        .and_then(JsonValue::as_integer)
        .and_then(|number| u64::try_from(number).ok())
        .ok_or_else(|| format!("lap auth missing unsigned integer field '{field}'"))
}

fn req_i64(value: &JsonValue, field: &str) -> Result<i64, String> {
    value
        .lookup(field)
        .and_then(JsonValue::as_integer)
        .and_then(|number| i64::try_from(number).ok())
        .ok_or_else(|| format!("lap auth missing integer field '{field}'"))
}

fn string_array(value: &JsonValue, field: &str) -> Result<Vec<String>, String> {
    let Some(items) = value.lookup(field).and_then(JsonValue::as_array) else {
        return Err(format!("lap auth missing array field '{field}'"));
    };
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("lap auth field '{field}' must contain strings"))
        })
        .collect()
}

fn scope_to_json(scope: &AccountScope) -> JsonValue {
    jobj(vec![
        ("issuerId", jstr(&scope.issuer_id)),
        ("accountId", jstr(&scope.account_id)),
    ])
}

fn scope_from_json(value: &JsonValue) -> Result<AccountScope, String> {
    Ok(AccountScope::new(
        req_str(value, "issuerId")?,
        req_str(value, "accountId")?,
    ))
}

fn push_lp(buffer: &mut Vec<u8>, value: &str) {
    buffer.extend_from_slice(&(value.len() as u32).to_be_bytes());
    buffer.extend_from_slice(value.as_bytes());
}

fn preference_to_str(preference: LapPreference) -> &'static str {
    match preference {
        LapPreference::Preferred => "preferred",
        LapPreference::Auto => "auto",
        LapPreference::Disabled => "disabled",
    }
}

fn preference_from_str(value: &str) -> Result<LapPreference, String> {
    match value {
        "preferred" => Ok(LapPreference::Preferred),
        "auto" => Ok(LapPreference::Auto),
        "disabled" => Ok(LapPreference::Disabled),
        other => Err(format!("unknown lap preference '{other}'")),
    }
}

fn candidate_to_json(candidate: &CandidateProfile) -> JsonValue {
    jobj(vec![
        ("nodeId", jstr(&candidate.node_id)),
        ("preference", jstr(preference_to_str(candidate.preference))),
        ("persistentStorage", jbool(candidate.persistent_storage)),
        ("backgroundAllowed", jbool(candidate.background_allowed)),
        ("acPower", jbool(candidate.ac_power)),
        (
            "batteryPct",
            match candidate.battery_pct {
                Some(value) => jnum(u64::from(value)),
                None => JsonValue::Null,
            },
        ),
        ("loadPercent", jnum(u64::from(candidate.load_percent))),
        ("replicaRevision", jnum(candidate.replica_revision)),
    ])
}

fn candidate_from_json(value: &JsonValue) -> Result<CandidateProfile, String> {
    let mut candidate = CandidateProfile::new(req_str(value, "nodeId")?);
    candidate.preference = preference_from_str(req_str(value, "preference")?)?;
    candidate.persistent_storage = value
        .lookup("persistentStorage")
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| "lap auth candidate missing persistentStorage".to_string())?;
    candidate.background_allowed = value
        .lookup("backgroundAllowed")
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| "lap auth candidate missing backgroundAllowed".to_string())?;
    candidate.ac_power = value
        .lookup("acPower")
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| "lap auth candidate missing acPower".to_string())?;
    candidate.battery_pct = match value.lookup("batteryPct") {
        None | Some(JsonValue::Null) => None,
        Some(found) => Some(
            found
                .as_integer()
                .and_then(|number| u8::try_from(number).ok())
                .ok_or_else(|| "lap auth candidate batteryPct is invalid".to_string())?,
        ),
    };
    candidate.load_percent = u8::try_from(req_u64(value, "loadPercent")?)
        .map_err(|_| "lap auth candidate loadPercent is invalid".to_string())?;
    candidate.replica_revision = req_u64(value, "replicaRevision")?;
    Ok(candidate)
}

static FRESH_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_128_hex(tag: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = FRESH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let seed = format!("{tag}:{nanos}:{}:{counter}", std::process::id());
    sha256_hex(seed.as_bytes())[..32].to_string()
}

/// 生成一个 128-bit 随机性来源的 electionId（时间 + 进程 + 计数器经 SHA-256；不用于秘密）。
pub fn fresh_election_id() -> String {
    format!("el-{}", fresh_128_hex("election"))
}

/// 生成一个 leaseId（同 term 内唯一，用于旧 leaseId replay 拒绝）。
pub fn fresh_lease_id() -> String {
    format!("lease-{}", fresh_128_hex("lease"))
}

/// 生成一个投票 nonce（全局 seenVoteNonces 持久防重放）。
pub fn fresh_vote_nonce() -> String {
    format!("nonce-{}", fresh_128_hex("vote"))
}

// ---------------------------------------------------------------------------
// 成员认证：CAP/issuer 签发的 DeviceCertificate + pinned issuer root
// ---------------------------------------------------------------------------

/// 认证成员：一条 issuer 签发并验证过的设备证书。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LapMember {
    pub node_id: String,
    pub cert_id: String,
    pub certificate: DeviceCertificate,
}

/// 成员证书簿：pinned issuerRootPublicKey + scope + membershipRevision + 成员证书列表。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LapMemberBook {
    pub scope: AccountScope,
    pub issuer_root_public_key: Ed25519PublicKey,
    pub membership_revision: u64,
    pub members: BTreeMap<String, LapMember>,
}

impl LapMemberBook {
    /// 解析成员簿 JSON（schema kitx.lap.members/1）；这里**不验签**，必须随后调用 [Self::validate]
    /// 或由认证 LAP 操作通过 validate_member 验签。
    pub fn from_json(value: &JsonValue) -> Result<Self, String> {
        let schema = req_str(value, "schema")?;
        if schema != LAP_MEMBER_BOOK_SCHEMA {
            return Err(format!("unsupported lap member book schema '{schema}'"));
        }
        let scope = scope_from_json(
            value
                .lookup("scope")
                .ok_or_else(|| "lap member book missing scope".to_string())?,
        )?;
        let issuer_root_public_key =
            Ed25519PublicKey::from_base64url(req_str(value, "issuerRootPublicKey")?)
                .map_err(|error| format!("issuerRootPublicKey: {error}"))?;
        let membership_revision = req_u64(value, "membershipRevision")?;
        let items = value
            .lookup("members")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| "lap member book missing members array".to_string())?;
        let mut members: BTreeMap<String, LapMember> = BTreeMap::new();
        for item in items {
            let certificate_value = item.lookup("certificate").unwrap_or(item);
            let certificate_text = to_json_string(certificate_value);
            let certificate = DeviceCertificate::from_json_slice(certificate_text.as_bytes())
                .map_err(|error| format!("lap member certificate: {error}"))?;
            let node_id = certificate.node_id.as_str().to_string();
            let cert_id = certificate.cert_id.as_str().to_string();
            if members.contains_key(&node_id) {
                return Err(format!("duplicate lap member nodeId '{node_id}'"));
            }
            members.insert(
                node_id.clone(),
                LapMember {
                    node_id,
                    cert_id,
                    certificate,
                },
            );
        }
        Ok(Self {
            scope,
            issuer_root_public_key,
            membership_revision,
            members,
        })
    }

    pub fn to_json(&self) -> JsonValue {
        let members: Vec<JsonValue> = self
            .members
            .values()
            .map(|member| {
                let certificate_text = member.certificate.to_json().to_string();
                let certificate = parse_json(&certificate_text)
                    .expect("DeviceCertificate::to_json always emits valid JSON");
                jobj(vec![("certificate", certificate)])
            })
            .collect();
        jobj(vec![
            ("schema", jstr(LAP_MEMBER_BOOK_SCHEMA)),
            ("scope", scope_to_json(&self.scope)),
            (
                "issuerRootPublicKey",
                jstr(&self.issuer_root_public_key.to_base64url()),
            ),
            ("membershipRevision", jnum(self.membership_revision)),
            ("members", JsonValue::Array(members)),
        ])
    }

    pub fn trusted_issuer(&self) -> Result<TrustedIssuer, String> {
        let issuer_id = IssuerId::parse(&self.scope.issuer_id)
            .map_err(|error| format!("lap member book issuerId: {error}"))?;
        Ok(TrustedIssuer::new(issuer_id, self.issuer_root_public_key))
    }

    fn verify_member_with(
        &self,
        trusted: &TrustedIssuer,
        member: &LapMember,
        now_ms: i64,
        revoked: &BTreeSet<String>,
    ) -> Result<(), String> {
        let certificate = &member.certificate;
        // issuerId + accountId 绑定（scope 必须完全一致，不接受别的账户证书）。
        if certificate.issuer_id.as_str() != self.scope.issuer_id.as_str()
            || certificate.account_id.as_str() != self.scope.account_id.as_str()
        {
            return Err(format!(
                "lap member account mismatch: member {} is not in issuer/account scope",
                member.node_id
            ));
        }
        if certificate.node_id.as_str() != member.node_id.as_str() {
            return Err(format!(
                "lap member nodeId mismatch: map key {} vs cert {}",
                member.node_id,
                certificate.node_id.as_str()
            ));
        }
        if certificate.cert_id.as_str() != member.cert_id.as_str() {
            return Err(format!("lap member certId mismatch for {}", member.node_id));
        }
        if revoked.contains(certificate.node_id.as_str()) {
            return Err(format!(
                "lap member revoked: {}",
                certificate.node_id.as_str()
            ));
        }
        verify_device_certificate(certificate, trusted, now_ms, 0).map_err(|error| {
            format!(
                "lap member certificate invalid for {}: {error}",
                member.node_id
            )
        })?;
        Ok(())
    }

    /// 验证成员簿里每张证书：issuer pin / account / nodeId / certId / 有效期 / CAP 吊销墓碑。
    pub fn validate(&self, now_ms: i64, revoked: &BTreeSet<String>) -> Result<(), String> {
        let trusted = self.trusted_issuer()?;
        for member in self.members.values() {
            self.verify_member_with(&trusted, member, now_ms, revoked)?;
        }
        Ok(())
    }

    /// 只验证指定成员（投票 / lease 的 voter / holder 必须先在成员簿中并有有效证书）。
    pub fn validate_member(
        &self,
        node_id: &str,
        now_ms: i64,
        revoked: &BTreeSet<String>,
    ) -> Result<(), String> {
        let Some(member) = self.members.get(node_id) else {
            return Err(format!("lap nonmember: {node_id}"));
        };
        let trusted = self.trusted_issuer()?;
        self.verify_member_with(&trusted, member, now_ms, revoked)
    }
}

// ---------------------------------------------------------------------------
// 签名投票：kitx.lap.vote.v1
// ---------------------------------------------------------------------------

/// 被 Ed25519 签名的投票正文。字段顺序与 [Self::signing_payload] 固定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LapVote {
    pub scope: AccountScope,
    pub election_id: String,
    pub term: u64,
    pub voter_node_id: String,
    pub voter_cert_id: String,
    pub candidate_node_id: String,
    pub candidate_revision: u64,
    pub membership_revision: u64,
    pub issued_at_ms: i64,
    pub nonce: String,
}

impl LapVote {
    /// 规范签名载荷：
    /// u16be(1) || lp(issuerId) || lp(accountId) || lp(electionId) || u64be(term) ||
    /// lp(voterNodeId) || lp(voterCertId) || lp(candidateNodeId) || u64be(candidateRevision) ||
    /// u64be(membershipRevision) || i64be(issuedAtMs) || lp(nonce)。
    pub fn signing_payload(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&1u16.to_be_bytes());
        push_lp(&mut out, &self.scope.issuer_id);
        push_lp(&mut out, &self.scope.account_id);
        push_lp(&mut out, &self.election_id);
        out.extend_from_slice(&self.term.to_be_bytes());
        push_lp(&mut out, &self.voter_node_id);
        push_lp(&mut out, &self.voter_cert_id);
        push_lp(&mut out, &self.candidate_node_id);
        out.extend_from_slice(&self.candidate_revision.to_be_bytes());
        out.extend_from_slice(&self.membership_revision.to_be_bytes());
        out.extend_from_slice(&self.issued_at_ms.to_be_bytes());
        push_lp(&mut out, &self.nonce);
        out
    }

    /// 用设备私钥签 kitx.lap.vote.v1；要求 key 的 NodeId 与 voter 一致。
    pub fn sign(self, keys: &DeviceSecretKeys) -> Result<SignedLapVote, String> {
        if keys.node_id().as_str() != self.voter_node_id.as_str() {
            return Err("lap vote voterNodeId does not match signing key nodeId".to_string());
        }
        let signature = keys
            .sign(LAP_VOTE_DOMAIN, &self.signing_payload())
            .map_err(|error| format!("sign lap vote: {error}"))?;
        Ok(SignedLapVote {
            vote: self,
            signature,
        })
    }

    pub fn to_json(&self) -> JsonValue {
        jobj(vec![
            ("scope", scope_to_json(&self.scope)),
            ("electionId", jstr(&self.election_id)),
            ("term", jnum(self.term)),
            ("voterNodeId", jstr(&self.voter_node_id)),
            ("voterCertId", jstr(&self.voter_cert_id)),
            ("candidateNodeId", jstr(&self.candidate_node_id)),
            ("candidateRevision", jnum(self.candidate_revision)),
            ("membershipRevision", jnum(self.membership_revision)),
            ("issuedAtMs", jint(self.issued_at_ms)),
            ("nonce", jstr(&self.nonce)),
        ])
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, String> {
        Ok(Self {
            scope: scope_from_json(
                value
                    .lookup("scope")
                    .ok_or_else(|| "lap vote missing scope".to_string())?,
            )?,
            election_id: req_str(value, "electionId")?.to_string(),
            term: req_u64(value, "term")?,
            voter_node_id: req_str(value, "voterNodeId")?.to_string(),
            voter_cert_id: req_str(value, "voterCertId")?.to_string(),
            candidate_node_id: req_str(value, "candidateNodeId")?.to_string(),
            candidate_revision: req_u64(value, "candidateRevision")?,
            membership_revision: req_u64(value, "membershipRevision")?,
            issued_at_ms: req_i64(value, "issuedAtMs")?,
            nonce: req_str(value, "nonce")?.to_string(),
        })
    }
}

/// 带 Ed25519 签名的投票（kitx.lap.vote/1）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedLapVote {
    pub vote: LapVote,
    pub signature: Ed25519Signature,
}

impl SignedLapVote {
    /// 只验证 scope / member / certId / membershipRevision / 签名，不检查时间窗口。
    pub fn verify_cryptographic(&self, members: &LapMemberBook) -> Result<(), String> {
        let vote = &self.vote;
        if vote.election_id.is_empty() || vote.nonce.is_empty() {
            return Err("lap vote has empty electionId or nonce".to_string());
        }
        if !vote.scope.same_as(&members.scope) {
            return Err("lap vote scope does not match member book scope".to_string());
        }
        let Some(member) = members.members.get(&vote.voter_node_id) else {
            return Err(format!("lap vote from nonmember: {}", vote.voter_node_id));
        };
        if vote.voter_cert_id != member.cert_id {
            return Err(format!(
                "lap vote voterCertId does not match member {} certId",
                vote.voter_node_id
            ));
        }
        if vote.membership_revision != members.membership_revision {
            return Err(format!(
                "lap vote membershipRevision {} does not match member book {}",
                vote.membership_revision, members.membership_revision
            ));
        }
        verify_signature(
            &member.certificate.signing_public_key,
            LAP_VOTE_DOMAIN,
            &vote.signing_payload(),
            &self.signature,
        )
        .map_err(|error| format!("lap vote signature invalid: {error}"))
    }

    /// 验签 + issuedAt 时钟窗口（未来过远 / 太旧拒绝）。
    pub fn verify_fresh(&self, members: &LapMemberBook, now_ms: i64) -> Result<(), String> {
        self.verify_cryptographic(members)?;
        if self.vote.issued_at_ms > now_ms.saturating_add(LAP_VOTE_CLOCK_SKEW_MS) {
            return Err("lap vote issuedAt is too far in the future".to_string());
        }
        if self.vote.issued_at_ms < now_ms.saturating_sub(LAP_VOTE_MAX_AGE_MS) {
            return Err("lap vote issuedAt is too old (expired)".to_string());
        }
        Ok(())
    }

    pub fn to_json(&self) -> JsonValue {
        jobj(vec![
            ("schema", jstr(LAP_VOTE_SCHEMA)),
            ("vote", self.vote.to_json()),
            ("signature", jstr(&self.signature.to_base64url())),
        ])
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, String> {
        let schema = req_str(value, "schema")?;
        if schema != LAP_VOTE_SCHEMA {
            return Err(format!("unsupported lap vote schema '{schema}'"));
        }
        let vote_value = value
            .lookup("vote")
            .ok_or_else(|| "lap vote missing vote object".to_string())?;
        let vote = LapVote::from_json(vote_value)?;
        let signature = Ed25519Signature::from_base64url(req_str(value, "signature")?)
            .map_err(|error| format!("lap vote signature field: {error}"))?;
        Ok(Self { vote, signature })
    }
}

// ---------------------------------------------------------------------------
// Quorum TermCertificate
// ---------------------------------------------------------------------------

/// 由已验证签名投票派生的 term 证书（quorum 达标才存在）。
/// 它本身不额外签名：其证据是 voters 成员的有效 SignedLapVote 集合 + votesDigest；
/// 验证方必须从同一 AuthElection 的已验签投票重算比较（LapAuthState::validate）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LapTermCertificate {
    pub scope: AccountScope,
    pub election_id: String,
    pub term: u64,
    pub membership_revision: u64,
    pub winner: String,
    pub quorum: usize,
    pub member_count: usize,
    /// 该 election 里所有被接受并计入 digest 的投票人（按 nodeId 排序）。
    pub voters: Vec<String>,
    /// 全部 signed vote JSON 的 SHA-256（绑定每一张票的签名与字段）。
    pub votes_digest: String,
    pub issued_at_ms: i64,
}

impl LapTermCertificate {
    pub fn to_json(&self) -> JsonValue {
        jobj(vec![
            ("scope", scope_to_json(&self.scope)),
            ("electionId", jstr(&self.election_id)),
            ("term", jnum(self.term)),
            ("membershipRevision", jnum(self.membership_revision)),
            ("winner", jstr(&self.winner)),
            ("quorum", jnum(self.quorum as u64)),
            ("memberCount", jnum(self.member_count as u64)),
            (
                "voters",
                JsonValue::Array(self.voters.iter().map(|voter| jstr(voter)).collect()),
            ),
            ("votesDigest", jstr(&self.votes_digest)),
            ("issuedAtMs", jint(self.issued_at_ms)),
        ])
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, String> {
        Ok(Self {
            scope: scope_from_json(
                value
                    .lookup("scope")
                    .ok_or_else(|| "lap term certificate missing scope".to_string())?,
            )?,
            election_id: req_str(value, "electionId")?.to_string(),
            term: req_u64(value, "term")?,
            membership_revision: req_u64(value, "membershipRevision")?,
            winner: req_str(value, "winner")?.to_string(),
            quorum: usize::try_from(req_u64(value, "quorum")?)
                .map_err(|_| "lap term certificate quorum invalid".to_string())?,
            member_count: usize::try_from(req_u64(value, "memberCount")?)
                .map_err(|_| "lap term certificate memberCount invalid".to_string())?,
            voters: string_array(value, "voters")?,
            votes_digest: req_str(value, "votesDigest")?.to_string(),
            issued_at_ms: req_i64(value, "issuedAtMs")?,
        })
    }

    /// sha256_hex(to_json_string(self))（固定字段序）——SignedLapLease 引用这个 digest。
    pub fn digest_hex(&self) -> String {
        sha256_hex(to_json_string(&self.to_json()).as_bytes())
    }
}

/// 认证 election 的持久状态：候选 + 已验签的 SignedLapVote（按 voter 索引）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthElection {
    pub election_id: String,
    pub term: u64,
    pub membership_revision: u64,
    pub opened_at_ms: i64,
    pub candidates: BTreeMap<String, CandidateProfile>,
    pub votes: BTreeMap<String, SignedLapVote>,
}

impl AuthElection {
    pub fn new(
        election_id: impl Into<String>,
        term: u64,
        membership_revision: u64,
        opened_at_ms: i64,
    ) -> Self {
        Self {
            election_id: election_id.into(),
            term,
            membership_revision,
            opened_at_ms,
            candidates: BTreeMap::new(),
            votes: BTreeMap::new(),
        }
    }

    /// 登记候选：必须是成员簿成员且资格检查通过（Disabled / 无存储 / 不能后台不合格）。
    pub fn nominate(
        &mut self,
        profile: CandidateProfile,
        members: &LapMemberBook,
    ) -> Result<(), String> {
        if !members.members.contains_key(&profile.node_id) {
            return Err(format!("candidate {} is not a lap member", profile.node_id));
        }
        if !profile.is_eligible() {
            return Err(format!("candidate {} is not eligible", profile.node_id));
        }
        self.candidates.insert(profile.node_id.clone(), profile);
        Ok(())
    }

    /// 全部已接受 signed votes 的 JSON（BTreeMap 顺序 = voter nodeId 升序）的 SHA-256。
    pub fn votes_digest(&self) -> String {
        let votes: Vec<JsonValue> = self.votes.values().map(SignedLapVote::to_json).collect();
        sha256_hex(to_json_string(&JsonValue::Array(votes)).as_bytes())
    }

    pub fn tally(&self, members: &LapMemberBook, config: &ElectionConfig) -> TallyResult {
        let member_count = members.members.len();
        let quorum = config.quorum_rule.required(member_count);
        let mut vote_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for vote in self.votes.values() {
            if members.members.contains_key(&vote.vote.voter_node_id)
                && self.candidates.contains_key(&vote.vote.candidate_node_id)
            {
                *vote_counts
                    .entry(vote.vote.candidate_node_id.as_str())
                    .or_insert(0) += 1;
            }
        }
        let profiles: Vec<&CandidateProfile> = self.candidates.values().collect();
        let ranked = rank_candidates(&profiles);
        let mut standings = Vec::new();
        let mut winner: Option<String> = None;
        for (index, profile) in ranked.iter().enumerate() {
            let votes = vote_counts
                .get(profile.node_id.as_str())
                .copied()
                .unwrap_or(0);
            if winner.is_none() && votes >= quorum && quorum > 0 {
                winner = Some(profile.node_id.clone());
            }
            standings.push(CandidateStanding {
                node_id: profile.node_id.clone(),
                votes,
                rank: index + 1,
            });
        }
        TallyResult {
            term: self.term,
            member_count,
            quorum,
            winner,
            standings,
        }
    }

    /// quorum 达标才返回 TermCertificate；未达标 None（无租约可签）。
    pub fn compute_certificate(
        &self,
        members: &LapMemberBook,
        config: &ElectionConfig,
        issued_at_ms: i64,
    ) -> Option<LapTermCertificate> {
        let tally = self.tally(members, config);
        let winner = tally.winner.clone()?;
        let voters: Vec<String> = self.votes.keys().cloned().collect();
        Some(LapTermCertificate {
            scope: members.scope.clone(),
            election_id: self.election_id.clone(),
            term: self.term,
            membership_revision: self.membership_revision,
            winner,
            quorum: tally.quorum,
            member_count: tally.member_count,
            voters,
            votes_digest: self.votes_digest(),
            issued_at_ms,
        })
    }

    pub fn to_json(&self) -> JsonValue {
        let candidates: Vec<JsonValue> = self.candidates.values().map(candidate_to_json).collect();
        let votes: Vec<JsonValue> = self.votes.values().map(SignedLapVote::to_json).collect();
        jobj(vec![
            ("electionId", jstr(&self.election_id)),
            ("term", jnum(self.term)),
            ("membershipRevision", jnum(self.membership_revision)),
            ("openedAtMs", jint(self.opened_at_ms)),
            ("candidates", JsonValue::Array(candidates)),
            ("votes", JsonValue::Array(votes)),
        ])
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, String> {
        let election_id = req_str(value, "electionId")?.to_string();
        let term = req_u64(value, "term")?;
        let membership_revision = req_u64(value, "membershipRevision")?;
        let opened_at_ms = req_i64(value, "openedAtMs")?;
        let mut candidates = BTreeMap::new();
        if let Some(items) = value.lookup("candidates").and_then(JsonValue::as_array) {
            for item in items {
                let candidate = candidate_from_json(item)?;
                let node_id = candidate.node_id.clone();
                if candidates.insert(node_id.clone(), candidate).is_some() {
                    return Err(format!("duplicate lap election candidate '{node_id}'"));
                }
            }
        }
        let mut votes: BTreeMap<String, SignedLapVote> = BTreeMap::new();
        if let Some(items) = value.lookup("votes").and_then(JsonValue::as_array) {
            for item in items {
                let signed = SignedLapVote::from_json(item)?;
                let voter = signed.vote.voter_node_id.clone();
                if votes.insert(voter.clone(), signed).is_some() {
                    return Err(format!("duplicate lap vote for voter '{voter}'"));
                }
            }
        }
        Ok(Self {
            election_id,
            term,
            membership_revision,
            opened_at_ms,
            candidates,
            votes,
        })
    }
}

// ---------------------------------------------------------------------------
// SignedLapLease：kitx.lap.lease.v1
// ---------------------------------------------------------------------------

/// 签名租约：由 term certificate 的 winner（holder）用设备 Ed25519 key 签，
/// 引用 termCertificateDigest；fencingToken = "<term>:<leaseId>"（term 是可比较的 high-water 分量，
/// leaseId 用于同 term 的旧租约重放拒绝）。不是端到端 fencing，不约束 CAP/Resource 写入。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedLapLease {
    pub scope: AccountScope,
    pub lease_id: String,
    pub election_id: String,
    pub term: u64,
    pub term_certificate_digest: String,
    pub holder: String,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
    pub fencing_token: String,
    pub signature: Ed25519Signature,
}

fn lap_lease_payload(
    scope: &AccountScope,
    lease_id: &str,
    election_id: &str,
    term: u64,
    term_certificate_digest: &str,
    holder: &str,
    issued_at_ms: i64,
    expires_at_ms: i64,
    fencing_token: &str,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&1u16.to_be_bytes());
    push_lp(&mut out, &scope.issuer_id);
    push_lp(&mut out, &scope.account_id);
    push_lp(&mut out, lease_id);
    push_lp(&mut out, election_id);
    out.extend_from_slice(&term.to_be_bytes());
    push_lp(&mut out, term_certificate_digest);
    push_lp(&mut out, holder);
    out.extend_from_slice(&issued_at_ms.to_be_bytes());
    out.extend_from_slice(&expires_at_ms.to_be_bytes());
    push_lp(&mut out, fencing_token);
    out
}

fn lease_fencing_token(term: u64, lease_id: &str) -> String {
    format!("{term}:{lease_id}")
}

impl SignedLapLease {
    /// 由 term certificate 的 winner 设备 key 签一份新租约（leaseId 由调用方给出）。
    pub fn issue(
        scope: &AccountScope,
        cert: &LapTermCertificate,
        lease_id: &str,
        keys: &DeviceSecretKeys,
        issued_at_ms: i64,
        expires_at_ms: i64,
    ) -> Result<Self, String> {
        if !scope.same_as(&cert.scope) {
            return Err("lap lease scope does not match term certificate scope".to_string());
        }
        if keys.node_id().as_str() != cert.winner.as_str() {
            return Err("lap lease signer is not the term certificate winner".to_string());
        }
        if lease_id.is_empty() || issued_at_ms >= expires_at_ms {
            return Err(
                "lap lease requires non-empty leaseId and issuedAt < expiresAt".to_string(),
            );
        }
        let fencing_token = lease_fencing_token(cert.term, lease_id);
        let payload = lap_lease_payload(
            scope,
            lease_id,
            &cert.election_id,
            cert.term,
            &cert.digest_hex(),
            &cert.winner,
            issued_at_ms,
            expires_at_ms,
            &fencing_token,
        );
        let signature = keys
            .sign(LAP_LEASE_DOMAIN, &payload)
            .map_err(|error| format!("sign lap lease: {error}"))?;
        Ok(Self {
            scope: scope.clone(),
            lease_id: lease_id.to_string(),
            election_id: cert.election_id.clone(),
            term: cert.term,
            term_certificate_digest: cert.digest_hex(),
            holder: cert.winner.clone(),
            issued_at_ms,
            expires_at_ms,
            fencing_token,
            signature,
        })
    }

    pub fn signing_payload(&self) -> Vec<u8> {
        lap_lease_payload(
            &self.scope,
            &self.lease_id,
            &self.election_id,
            self.term,
            &self.term_certificate_digest,
            &self.holder,
            self.issued_at_ms,
            self.expires_at_ms,
            &self.fencing_token,
        )
    }

    pub fn is_valid(&self, now_ms: i64) -> bool {
        now_ms < self.expires_at_ms
    }

    /// 解析 fencingToken 的 term 分量（失败 None）。
    pub fn fencing_token_term(&self) -> Option<u64> {
        let (term, rest) = self.fencing_token.split_once(':')?;
        if rest.is_empty() {
            return None;
        }
        term.parse::<u64>().ok()
    }

    /// 验证 holder 是成员簿里的有效节点且有签名（证书的有效期/吊销由 LapAuthState 的成员校验负责）。
    pub fn verify_signature(&self, members: &LapMemberBook) -> Result<(), String> {
        let Some(member) = members.members.get(&self.holder) else {
            return Err(format!("lap lease holder is not a member: {}", self.holder));
        };
        verify_signature(
            &member.certificate.signing_public_key,
            LAP_LEASE_DOMAIN,
            &self.signing_payload(),
            &self.signature,
        )
        .map_err(|error| format!("lap lease signature invalid: {error}"))
    }

    /// 完整绑定校验：scope / term certificate digest / election / term / holder / fencingToken / 签名 / 有效期顺序。
    /// 这里不检查 expiry 相对 now（过期由调用方 / status.leaseState 判断）；只要求 issuedAt < expiresAt。
    pub fn verify_against(
        &self,
        cert: &LapTermCertificate,
        scope: &AccountScope,
        members: &LapMemberBook,
    ) -> Result<(), String> {
        if !self.scope.same_as(scope) || !cert.scope.same_as(scope) {
            return Err("lap lease scope mismatch".to_string());
        }
        if !members.scope.same_as(scope) {
            return Err("lap lease member book scope mismatch".to_string());
        }
        if cert.membership_revision != members.membership_revision {
            return Err("lap lease membershipRevision mismatch".to_string());
        }
        if cert.term != self.term || cert.election_id != self.election_id {
            return Err("lap lease election/term does not match term certificate".to_string());
        }
        if cert.winner != self.holder {
            return Err("lap lease holder is not the term certificate winner".to_string());
        }
        if cert.digest_hex() != self.term_certificate_digest {
            return Err("lap lease termCertificateDigest mismatch".to_string());
        }
        if self.fencing_token != lease_fencing_token(self.term, &self.lease_id) {
            return Err("lap lease fencingToken is not term:leaseId".to_string());
        }
        if self.fencing_token_term() != Some(self.term) {
            return Err("lap lease fencingToken term component mismatch".to_string());
        }
        if self.issued_at_ms >= self.expires_at_ms {
            return Err("lap lease has invalid issuedAt/expiresAt".to_string());
        }
        self.verify_signature(members)
    }

    pub fn to_lap_lease(&self) -> crate::election::LapLease {
        crate::election::LapLease {
            scope: self.scope.clone(),
            holder: self.holder.clone(),
            term: self.term,
            issued_at_ms: self.issued_at_ms,
            expires_at_ms: self.expires_at_ms,
        }
    }

    pub fn to_json(&self) -> JsonValue {
        jobj(vec![
            ("schema", jstr(LAP_LEASE_SCHEMA)),
            ("scope", scope_to_json(&self.scope)),
            ("leaseId", jstr(&self.lease_id)),
            ("electionId", jstr(&self.election_id)),
            ("term", jnum(self.term)),
            ("termCertificateDigest", jstr(&self.term_certificate_digest)),
            ("holder", jstr(&self.holder)),
            ("issuedAtMs", jint(self.issued_at_ms)),
            ("expiresAtMs", jint(self.expires_at_ms)),
            ("fencingToken", jstr(&self.fencing_token)),
            ("signature", jstr(&self.signature.to_base64url())),
        ])
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, String> {
        let schema = req_str(value, "schema")?;
        if schema != LAP_LEASE_SCHEMA {
            return Err(format!("unsupported lap lease schema '{schema}'"));
        }
        Ok(Self {
            scope: scope_from_json(
                value
                    .lookup("scope")
                    .ok_or_else(|| "lap lease missing scope".to_string())?,
            )?,
            lease_id: req_str(value, "leaseId")?.to_string(),
            election_id: req_str(value, "electionId")?.to_string(),
            term: req_u64(value, "term")?,
            term_certificate_digest: req_str(value, "termCertificateDigest")?.to_string(),
            holder: req_str(value, "holder")?.to_string(),
            issued_at_ms: req_i64(value, "issuedAtMs")?,
            expires_at_ms: req_i64(value, "expiresAtMs")?,
            fencing_token: req_str(value, "fencingToken")?.to_string(),
            signature: Ed25519Signature::from_base64url(req_str(value, "signature")?)
                .map_err(|error| format!("lap lease signature field: {error}"))?,
        })
    }
}

// ---------------------------------------------------------------------------
// LapAuthState：持久 high-water / lastSeen / seen sets + election/certificate/lease
// ---------------------------------------------------------------------------

/// 认证 LAP 的持久状态（随 LapState 一起存于 lap-state.json 的 securityModel=authenticated + auth 字段）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LapAuthState {
    pub members: LapMemberBook,
    pub election: Option<AuthElection>,
    pub term_certificate: Option<LapTermCertificate>,
    pub lease: Option<SignedLapLease>,
    /// 已见过的最高选举 term（持久 high-water 的一个分量；旧 term 票/证/租约拒绝）。
    pub last_seen_term: u64,
    pub last_seen_election_id: Option<String>,
    pub last_seen_lease_id: Option<String>,
    /// 所有已见 electionId（不只是最后一个），防旧 electionId 再次使用。
    pub seen_election_ids: BTreeSet<String>,
    /// 所有已接受 leaseId，防同 term 旧 lease 重放。
    pub seen_lease_ids: BTreeSet<String>,
    /// 所有已接受 vote nonce，重启后仍拒绝重复 nonce。
    pub seen_vote_nonces: BTreeSet<String>,
    /// 本地 high-water fencing token（当前=term；仅本机协调器检查，非端到端 fencing）。
    pub high_water_fencing_token: u64,
}

impl LapAuthState {
    pub fn new(members: LapMemberBook) -> Self {
        Self {
            members,
            election: None,
            term_certificate: None,
            lease: None,
            last_seen_term: 0,
            last_seen_election_id: None,
            last_seen_lease_id: None,
            seen_election_ids: BTreeSet::new(),
            seen_lease_ids: BTreeSet::new(),
            seen_vote_nonces: BTreeSet::new(),
            high_water_fencing_token: 0,
        }
    }

    /// 启动或恢复一个 term 的认证 election。返回 true 表示新建（调用方应清理旧 monitor lease），
    /// false 表示同一 electionId/term 的幂等续收投票。
    /// 低 term、同 term 冲突 electionId、已用过的 electionId 一律拒绝（持久 replay 防护）。
    pub fn begin_or_resume_election(
        &mut self,
        election_id: &str,
        term: u64,
        now_ms: i64,
    ) -> Result<bool, String> {
        if election_id.is_empty() {
            return Err("lap electionId must not be empty".to_string());
        }
        if term < self.last_seen_term {
            return Err(format!(
                "lap stale term {term}; lastSeenTerm is {}",
                self.last_seen_term
            ));
        }
        if let Some(existing) = &self.election {
            if existing.term == term {
                if existing.election_id.as_str() == election_id {
                    if existing.membership_revision != self.members.membership_revision {
                        return Err(
                            "lap membershipRevision changed; cannot resume this election"
                                .to_string(),
                        );
                    }
                    return Ok(false);
                }
                return Err(format!(
                    "lap conflicting electionId for term {term}: have {}, got {election_id}",
                    existing.election_id
                ));
            }
            if term < existing.term {
                return Err(format!(
                    "lap stale term {term}; current authenticated election term is {}",
                    existing.term
                ));
            }
        }
        if self.seen_election_ids.contains(election_id) {
            return Err(format!("lap electionId replay: {election_id}"));
        }
        let election =
            AuthElection::new(election_id, term, self.members.membership_revision, now_ms);
        self.seen_election_ids.insert(election_id.to_string());
        self.last_seen_term = self.last_seen_term.max(term);
        self.last_seen_election_id = Some(election_id.to_string());
        self.high_water_fencing_token = self.high_water_fencing_token.max(term);
        self.election = Some(election);
        self.term_certificate = None;
        self.lease = None;
        Ok(true)
    }

    /// 在当前 election 中登记候选（必须在成员簿里且 eligible）。
    pub fn nominate(&mut self, profile: CandidateProfile) -> Result<(), String> {
        let members = &self.members;
        let Some(election) = self.election.as_mut() else {
            return Err("lap auth has no active authenticated election".to_string());
        };
        election.nominate(profile, members)
    }

    /// 接受一张签名投票：必须来自成员簿有效成员、签名正确、electionId/term/candidate 匹配、
    /// 未过期/未来过远、nonce 未用、同 voter 未投过（重复/改票拒）；绝不覆盖已计票。
    pub fn cast_vote(
        &mut self,
        signed: &SignedLapVote,
        now_ms: i64,
        revoked: &BTreeSet<String>,
    ) -> Result<(), String> {
        if self.term_certificate.is_some() {
            return Err(
                "lap election already certified (termCertificate exists); cannot cast more votes"
                    .to_string(),
            );
        }
        let vote = &signed.vote;
        if vote.term < self.last_seen_term {
            return Err(format!(
                "lap vote from stale term {}; lastSeenTerm is {}",
                vote.term, self.last_seen_term
            ));
        }
        {
            let Some(election) = self.election.as_ref() else {
                return Err("lap auth has no active authenticated election".to_string());
            };
            if vote.term != election.term {
                return Err(format!(
                    "lap vote term {} does not match election term {}",
                    vote.term, election.term
                ));
            }
            if vote.election_id != election.election_id {
                return Err(format!(
                    "lap vote electionId {} does not match active election {}",
                    vote.election_id, election.election_id
                ));
            }
            if vote.issued_at_ms < election.opened_at_ms {
                return Err(format!(
                    "lap vote issuedAtMs {} is before election openedAtMs {}",
                    vote.issued_at_ms, election.opened_at_ms
                ));
            }
            if election.votes.contains_key(&vote.voter_node_id) {
                return Err(format!(
                    "lap voter {} already voted in election {} (duplicate/change vote rejected)",
                    vote.voter_node_id, election.election_id
                ));
            }
            if self.seen_vote_nonces.contains(&vote.nonce) {
                return Err(format!("lap vote nonce replay: {}", vote.nonce));
            }
            let Some(profile) = election.candidates.get(&vote.candidate_node_id) else {
                return Err(format!(
                    "lap vote candidate {} is not nominated in this election",
                    vote.candidate_node_id
                ));
            };
            if profile.replica_revision != vote.candidate_revision {
                return Err(format!(
                    "lap vote candidateRevision {} does not match candidate profile {}",
                    vote.candidate_revision, profile.replica_revision
                ));
            }
        }
        self.members
            .validate_member(&vote.voter_node_id, now_ms, revoked)?;
        signed.verify_fresh(&self.members, now_ms)?;
        let Some(election) = self.election.as_mut() else {
            return Err("lap auth has no active authenticated election".to_string());
        };
        election
            .votes
            .insert(vote.voter_node_id.clone(), signed.clone());
        self.seen_vote_nonces.insert(vote.nonce.clone());
        Ok(())
    }

    pub fn tally(&self, config: &ElectionConfig) -> Option<TallyResult> {
        self.election
            .as_ref()
            .map(|election| election.tally(&self.members, config))
    }

    /// 如果 quorum 已达标，生成/校验当前 term 的 TermCertificate（幂等；已存在时重算校验）。
    pub fn ensure_term_certificate(
        &mut self,
        config: &ElectionConfig,
        now_ms: i64,
    ) -> Result<Option<LapTermCertificate>, String> {
        let existing = self.term_certificate.clone();
        if let Some(existing) = existing {
            let expected = {
                let Some(election) = self.election.as_ref() else {
                    return Err("lap termCertificate exists without an election".to_string());
                };
                election
                    .compute_certificate(&self.members, config, existing.issued_at_ms)
                    .ok_or_else(|| "lap termCertificate has no quorum winner".to_string())?
            };
            if expected != existing {
                return Err("lap termCertificate does not match verified votes".to_string());
            }
            return Ok(Some(existing));
        }
        let computed = {
            let Some(election) = self.election.as_ref() else {
                return Err("lap auth has no active authenticated election".to_string());
            };
            election.compute_certificate(&self.members, config, now_ms)
        };
        if let Some(cert) = &computed {
            self.term_certificate = Some(cert.clone());
        }
        Ok(computed)
    }

    /// 用当前 term certificate 的 winner key 签新租约（不安装；安装另调 install_lease）。
    pub fn issue_lease(
        &mut self,
        keys: &DeviceSecretKeys,
        config: &ElectionConfig,
        now_ms: i64,
        revoked: &BTreeSet<String>,
    ) -> Result<SignedLapLease, String> {
        let Some(cert) = self.ensure_term_certificate(config, now_ms)? else {
            return Err("lap has no quorum termCertificate; cannot issue lease".to_string());
        };
        if cert.winner.as_str() != keys.node_id().as_str() {
            return Err(format!(
                "lap lease signer {} is not termCertificate winner {}",
                keys.node_id().as_str(),
                cert.winner
            ));
        }
        if config.lease_ttl_ms <= 0 {
            return Err("lap leaseTtlMs must be positive".to_string());
        }
        self.members
            .validate_member(&cert.winner, now_ms, revoked)?;
        let lease_id = fresh_lease_id();
        let expires_at_ms = now_ms.saturating_add(config.lease_ttl_ms);
        SignedLapLease::issue(
            &self.members.scope,
            &cert,
            &lease_id,
            keys,
            now_ms,
            expires_at_ms,
        )
    }

    /// 安装 / 接受一份签名租约：必须引用当前 TermCertificate、由 holder 成员 key 签、未过期、
    /// term >= high-water、leaseId 未见过（旧 leaseId replay 拒）；成功后持久 seen set 与 high-water。
    pub fn install_lease(
        &mut self,
        signed: &SignedLapLease,
        now_ms: i64,
        revoked: &BTreeSet<String>,
    ) -> Result<(), String> {
        let Some(cert) = self.term_certificate.clone() else {
            return Err("lap has no termCertificate; cannot install lease".to_string());
        };
        signed.verify_against(&cert, &self.members.scope, &self.members)?;
        if signed.term < self.last_seen_term || signed.term < self.high_water_fencing_token {
            return Err(format!(
                "lap lease stale term {}; high-water is {} (lastSeenTerm {})",
                signed.term, self.high_water_fencing_token, self.last_seen_term
            ));
        }
        if self.seen_lease_ids.contains(&signed.lease_id) {
            return Err(format!(
                "lap lease replay: leaseId {} already seen",
                signed.lease_id
            ));
        }
        if now_ms >= signed.expires_at_ms {
            return Err("lap lease is already expired".to_string());
        }
        if signed.issued_at_ms > now_ms.saturating_add(LAP_VOTE_CLOCK_SKEW_MS) {
            return Err("lap lease issuedAt is too far in the future".to_string());
        }
        self.members
            .validate_member(&signed.holder, now_ms, revoked)?;
        self.lease = Some(signed.clone());
        self.last_seen_lease_id = Some(signed.lease_id.clone());
        self.seen_lease_ids.insert(signed.lease_id.clone());
        self.last_seen_term = self.last_seen_term.max(signed.term);
        self.high_water_fencing_token = self.high_water_fencing_token.max(signed.term);
        Ok(())
    }

    /// 心跳续租：只有当前 signed lease holder 且未过期才可签发新 leaseId 的签名租约并安装。
    pub fn renew_lease(
        &mut self,
        keys: &DeviceSecretKeys,
        config: &ElectionConfig,
        now_ms: i64,
        revoked: &BTreeSet<String>,
    ) -> Result<SignedLapLease, String> {
        let current = self
            .lease
            .clone()
            .ok_or_else(|| "lap has no signed lease to renew".to_string())?;
        if current.holder.as_str() != keys.node_id().as_str() {
            return Err(format!(
                "lap heartbeat signer {} is not lease holder {}",
                keys.node_id().as_str(),
                current.holder
            ));
        }
        if now_ms >= current.expires_at_ms {
            return Err("lap lease expired; cannot renew (elect next term)".to_string());
        }
        let signed = self.issue_lease(keys, config, now_ms, revoked)?;
        self.install_lease(&signed, now_ms, revoked)?;
        Ok(signed)
    }

    /// 从其它认证 LapAuthState 合并持久 high-water / seen sets（recover 时防回滚）。
    pub fn merge_recovery_highwater(&mut self, sources: &[&LapAuthState]) {
        for source in sources {
            self.last_seen_term = self.last_seen_term.max(source.last_seen_term);
            self.high_water_fencing_token = self
                .high_water_fencing_token
                .max(source.high_water_fencing_token);
            self.seen_election_ids
                .extend(source.seen_election_ids.iter().cloned());
            self.seen_lease_ids
                .extend(source.seen_lease_ids.iter().cloned());
            self.seen_vote_nonces
                .extend(source.seen_vote_nonces.iter().cloned());
        }
    }

    /// 认证状态完整性校验（加载 / recover 来源检查）：
    /// 成员证书有效（含 revoked）；所有 votes 验签并绑定同一 election/term；cert 可由 votes 重算；
    /// lease 引用当前 cert 且签名有效；seen sets/high-water 自洽。时间窗口只做证书有效期，不做 vote 年龄
    /// （后者在 cast_vote 时按接收时间检查）。
    pub fn validate(
        &self,
        scope: &AccountScope,
        config: &ElectionConfig,
        now_ms: i64,
        revoked: &BTreeSet<String>,
    ) -> Result<(), String> {
        if !self.members.scope.same_as(scope) {
            return Err("lap authenticated member book scope mismatch".to_string());
        }
        self.members.validate(now_ms, revoked)?;
        if let Some(election) = &self.election {
            if election.term > self.last_seen_term {
                return Err("lap election term exceeds lastSeenTerm".to_string());
            }
            if election.membership_revision != self.members.membership_revision {
                return Err("lap election membershipRevision mismatch".to_string());
            }
            if !self.seen_election_ids.contains(&election.election_id) {
                return Err("lap electionId is not in seenElectionIds".to_string());
            }
            for (voter, signed) in &election.votes {
                let vote = &signed.vote;
                if vote.voter_node_id.as_str() != voter.as_str() {
                    return Err("lap election vote map key mismatch".to_string());
                }
                if vote.election_id != election.election_id || vote.term != election.term {
                    return Err("lap election vote electionId/term mismatch".to_string());
                }
                if vote.issued_at_ms < election.opened_at_ms {
                    return Err(
                        "lap election vote issuedAtMs is before election openedAtMs".to_string()
                    );
                }
                signed.verify_cryptographic(&self.members)?;
                if !self.seen_vote_nonces.contains(&vote.nonce) {
                    return Err("lap election vote nonce missing from seenVoteNonces".to_string());
                }
                let Some(profile) = election.candidates.get(&vote.candidate_node_id) else {
                    return Err("lap election vote candidate missing from candidates".to_string());
                };
                if profile.replica_revision != vote.candidate_revision {
                    return Err("lap election vote candidateRevision mismatch".to_string());
                }
            }
        }
        if let Some(cert) = &self.term_certificate {
            let Some(election) = self.election.as_ref() else {
                return Err("lap termCertificate exists without election".to_string());
            };
            let expected = election
                .compute_certificate(&self.members, config, cert.issued_at_ms)
                .ok_or_else(|| "lap termCertificate has no quorum winner".to_string())?;
            if expected != *cert {
                return Err("lap termCertificate does not match verified votes".to_string());
            }
        }
        if let Some(lease) = &self.lease {
            let Some(cert) = self.term_certificate.as_ref() else {
                return Err("lap signed lease exists without termCertificate".to_string());
            };
            if !self.seen_lease_ids.contains(&lease.lease_id) {
                return Err("lap signed lease leaseId missing from seenLeaseIds".to_string());
            }
            lease.verify_against(cert, scope, &self.members)?;
            if lease.term < self.last_seen_term {
                return Err("lap signed lease term is below lastSeenTerm".to_string());
            }
        }
        if let Some(id) = &self.last_seen_election_id {
            if !self.seen_election_ids.contains(id) {
                return Err("lap lastSeenElectionId missing from seenElectionIds".to_string());
            }
        }
        if let Some(id) = &self.last_seen_lease_id {
            if !self.seen_lease_ids.contains(id) {
                return Err("lap lastSeenLeaseId missing from seenLeaseIds".to_string());
            }
        }
        if self.high_water_fencing_token < self.last_seen_term {
            return Err("lap highWaterFencingToken is below lastSeenTerm".to_string());
        }
        Ok(())
    }

    pub fn to_json(&self) -> JsonValue {
        let election = match &self.election {
            Some(value) => value.to_json(),
            None => JsonValue::Null,
        };
        let term_certificate = match &self.term_certificate {
            Some(value) => value.to_json(),
            None => JsonValue::Null,
        };
        let lease = match &self.lease {
            Some(value) => value.to_json(),
            None => JsonValue::Null,
        };
        jobj(vec![
            ("schema", jstr(LAP_AUTH_STATE_SCHEMA)),
            ("members", self.members.to_json()),
            ("election", election),
            ("termCertificate", term_certificate),
            ("lease", lease),
            ("lastSeenTerm", jnum(self.last_seen_term)),
            (
                "lastSeenElectionId",
                opt_str_json(&self.last_seen_election_id),
            ),
            ("lastSeenLeaseId", opt_str_json(&self.last_seen_lease_id)),
            (
                "seenElectionIds",
                JsonValue::Array(self.seen_election_ids.iter().map(|id| jstr(id)).collect()),
            ),
            (
                "seenLeaseIds",
                JsonValue::Array(self.seen_lease_ids.iter().map(|id| jstr(id)).collect()),
            ),
            (
                "seenVoteNonces",
                JsonValue::Array(
                    self.seen_vote_nonces
                        .iter()
                        .map(|nonce| jstr(nonce))
                        .collect(),
                ),
            ),
            ("highWaterFencingToken", jnum(self.high_water_fencing_token)),
        ])
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, String> {
        let schema = req_str(value, "schema")?;
        if schema != LAP_AUTH_STATE_SCHEMA {
            return Err(format!("unsupported lap auth state schema '{schema}'"));
        }
        let members = LapMemberBook::from_json(
            value
                .lookup("members")
                .ok_or_else(|| "lap auth state missing members".to_string())?,
        )?;
        let election = match value.lookup("election") {
            None | Some(JsonValue::Null) => None,
            Some(found) => Some(AuthElection::from_json(found)?),
        };
        let term_certificate = match value.lookup("termCertificate") {
            None | Some(JsonValue::Null) => None,
            Some(found) => Some(LapTermCertificate::from_json(found)?),
        };
        let lease = match value.lookup("lease") {
            None | Some(JsonValue::Null) => None,
            Some(found) => Some(SignedLapLease::from_json(found)?),
        };
        Ok(Self {
            members,
            election,
            term_certificate,
            lease,
            last_seen_term: req_u64(value, "lastSeenTerm")?,
            last_seen_election_id: opt_str(value, "lastSeenElectionId")?,
            last_seen_lease_id: opt_str(value, "lastSeenLeaseId")?,
            seen_election_ids: string_array(value, "seenElectionIds")?
                .into_iter()
                .collect(),
            seen_lease_ids: string_array(value, "seenLeaseIds")?.into_iter().collect(),
            seen_vote_nonces: string_array(value, "seenVoteNonces")?.into_iter().collect(),
            high_water_fencing_token: req_u64(value, "highWaterFencingToken")?,
        })
    }
}
