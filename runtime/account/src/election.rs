//! LAP 选举的**提议**实现：候选资格、确定性排序、成员投票、多数阈值与角色租约。
//!
//! ⚠️ 这是 07 §3.2 的候选 / 投票提议模型，**不是**安全选举或分布式共识：
//! - 不验签：`voter` / `candidate` 必须已由发现 + 认证流程确认是同一 (issuerId, accountId) 的成员；
//! - 没有防女巫 / 防拜占庭 / 防重放签名；一名被攻陷的成员可以按本模型任意投票；
//! - **允许同时多个有效 LAP**（网络分区、家庭与办公网长期并存）——租约只是协调者选择的软状态，
//!   不是 fencing token，不保证唯一 Leader；正确性应由操作验证与合并规则（副本层）保证；
//! - 租约只影响协调者选择，**不延长证书、Grant 或数据访问期限**；
//! - 时间由调用方传入（显式 now_ms），不使用墙钟排序候选。

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::ids::AccountScope;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LapPreference {
    Preferred,
    Auto,
    /// 不参加竞选（仍持有副本）。
    Disabled,
}

impl LapPreference {
    fn rank(self) -> u8 {
        match self {
            LapPreference::Preferred => 0,
            LapPreference::Auto => 1,
            LapPreference::Disabled => 2,
        }
    }
}

/// 候选设备画像。资格检查先于偏好：Disabled / 无持久存储 / 不能后台运行 → 不合格。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateProfile {
    pub node_id: String,
    pub preference: LapPreference,
    pub persistent_storage: bool,
    pub background_allowed: bool,
    /// 是否外接电源（供电稳定性；电池设备也可竞选，但排序靠后）。
    pub ac_power: bool,
    /// 0..=100；非 AC 时数值越大越好。
    pub battery_pct: Option<u8>,
    /// 0..=100；越低越好。
    pub load_percent: u8,
    /// 副本新鲜度：已确认修订越大越好（条件相同才看这个）。
    pub replica_revision: u64,
}

impl CandidateProfile {
    /// 默认：Auto、有持久存储、可后台、接电源、负载 0、修订 0。
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            preference: LapPreference::Auto,
            persistent_storage: true,
            background_allowed: true,
            ac_power: true,
            battery_pct: None,
            load_percent: 0,
            replica_revision: 0,
        }
    }

    pub fn with_preference(mut self, preference: LapPreference) -> Self {
        self.preference = preference;
        self
    }

    pub fn with_persistent_storage(mut self, value: bool) -> Self {
        self.persistent_storage = value;
        self
    }

    pub fn with_background(mut self, value: bool) -> Self {
        self.background_allowed = value;
        self
    }

    pub fn with_ac_power(mut self, value: bool) -> Self {
        self.ac_power = value;
        self
    }

    pub fn with_battery_pct(mut self, value: u8) -> Self {
        self.battery_pct = Some(value);
        self
    }

    pub fn with_load_percent(mut self, value: u8) -> Self {
        self.load_percent = value;
        self
    }

    pub fn with_replica_revision(mut self, value: u64) -> Self {
        self.replica_revision = value;
        self
    }

    /// 资格检查：先于偏好排序（`Preferred` 也不能越过资格检查）。
    pub fn is_eligible(&self) -> bool {
        self.preference != LapPreference::Disabled
            && self.persistent_storage
            && self.background_allowed
    }

    /// 确定性排序键（越小越优先）：偏好 → 供电 → 负载 → 副本新鲜度 → NodeId 升序。
    fn order_key(&self) -> (u8, u8, u8, u8, Reverse<u64>, String) {
        (
            self.preference.rank(),
            if self.ac_power { 0 } else { 1 },
            if self.ac_power {
                0
            } else {
                100u8.saturating_sub(self.battery_pct.unwrap_or(0).min(100))
            },
            self.load_percent.min(100),
            Reverse(self.replica_revision),
            self.node_id.clone(),
        )
    }
}

/// 在合格候选之间做确定性排序（越靠前越优先）；不合格候选不会出现在结果里。
pub fn rank_candidates<'a>(candidates: &[&'a CandidateProfile]) -> Vec<&'a CandidateProfile> {
    let mut ranked: Vec<&'a CandidateProfile> = candidates
        .iter()
        .copied()
        .filter(|candidate| candidate.is_eligible())
        .collect();
    ranked.sort_by(|left, right| left.order_key().cmp(&right.order_key()));
    ranked
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuorumRule {
    /// 已验证并可达成员数的严格多数：`floor(n/2)+1`。
    Majority,
    /// 全部成员（小规模家庭账户可选；成员离线时更容易无结果）。
    All,
}

impl QuorumRule {
    pub fn required(self, member_count: usize) -> usize {
        match self {
            QuorumRule::Majority => member_count / 2 + 1,
            QuorumRule::All => member_count,
        }
    }
}

/// 选举参数（提议缺省值，不是协议冻结值）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElectionConfig {
    pub quorum_rule: QuorumRule,
    /// 角色租约时长（毫秒）。
    pub lease_ttl_ms: i64,
    /// 心跳建议间隔（毫秒）。
    pub heartbeat_interval_ms: i64,
    /// 租约过期后到允许重新选举的冷却期（毫秒）。
    pub cooldown_ms: i64,
}

impl Default for ElectionConfig {
    fn default() -> Self {
        Self {
            quorum_rule: QuorumRule::Majority,
            lease_ttl_ms: 30_000,
            heartbeat_interval_ms: 10_000,
            cooldown_ms: 10_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElectionVote {
    pub voter_node_id: String,
    pub candidate_node_id: String,
    pub term: u64,
    pub cast_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateStanding {
    pub node_id: String,
    pub votes: usize,
    /// 排序名次（1 最好）。
    pub rank: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TallyResult {
    pub term: u64,
    pub member_count: usize,
    pub quorum: usize,
    /// 得票达到阈值且排序最高的合格候选；没有则 None（保持现状 / 各设备按副本能力降级）。
    pub winner: Option<String>,
    /// 按确定性排序名次列出的候选与得票。
    pub standings: Vec<CandidateStanding>,
}

/// LAP 角色租约（协调者选择的软状态；不是证书 / Grant / 数据访问期限的延长）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LapLease {
    pub scope: AccountScope,
    pub holder: String,
    pub term: u64,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
}

impl LapLease {
    pub fn is_valid(&self, now_ms: i64) -> bool {
        now_ms < self.expires_at_ms
    }

    /// 当前持有者在租约仍有效时续租（心跳）。已过期 → None。
    pub fn renewed(&self, now_ms: i64, ttl_ms: i64) -> Option<LapLease> {
        if !self.is_valid(now_ms) {
            return None;
        }
        let mut next = self.clone();
        next.expires_at_ms = now_ms.saturating_add(ttl_ms);
        Some(next)
    }
}

/// 观察到的租约状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaseState {
    Valid {
        holder: String,
        term: u64,
        expires_at_ms: i64,
    },
    Expired {
        holder: String,
        term: u64,
    },
    None,
}

/// 副本侧监测 LAP 心跳 / 租约：租约到期 → 进入冷却期并允许重选。
#[derive(Clone, Debug)]
pub struct LeaseMonitor {
    scope: AccountScope,
    ttl_ms: i64,
    cooldown_ms: i64,
    lease: Option<LapLease>,
    cooldown_until_ms: i64,
}

impl LeaseMonitor {
    pub fn new(scope: AccountScope, ttl_ms: i64, cooldown_ms: i64) -> Self {
        Self {
            scope,
            ttl_ms,
            cooldown_ms,
            lease: None,
            cooldown_until_ms: i64::MIN,
        }
    }

    /// 持久化恢复：把保存的租约与冷却状态装回 monitor（ttl/cooldown 来自同一份配置）。
    pub fn from_parts(
        scope: AccountScope,
        ttl_ms: i64,
        cooldown_ms: i64,
        lease: Option<LapLease>,
        cooldown_until_ms: i64,
    ) -> Self {
        Self {
            scope,
            ttl_ms,
            cooldown_ms,
            lease,
            cooldown_until_ms,
        }
    }

    pub fn scope(&self) -> &AccountScope {
        &self.scope
    }

    pub fn current(&self) -> Option<&LapLease> {
        self.lease.as_ref()
    }

    pub fn cooldown_until_ms(&self) -> i64 {
        self.cooldown_until_ms
    }

    /// 安装一条观察到的租约：scope 必须一致，term 不能回退，holder 不能为空。
    pub fn install(&mut self, lease: LapLease) -> Result<(), ElectionError> {
        if !lease.scope.same_as(&self.scope) {
            return Err(ElectionError::ScopeMismatch);
        }
        if lease.holder.is_empty() {
            return Err(ElectionError::InvalidLease {
                detail: "holder must not be empty".into(),
            });
        }
        if let Some(current) = &self.lease {
            if lease.term < current.term {
                return Err(ElectionError::StaleTerm {
                    current: current.term,
                    got: lease.term,
                });
            }
        }
        self.lease = Some(lease);
        Ok(())
    }

    /// 持有者心跳：只有当前 holder + 当前 term + 租约仍有效才续租。
    pub fn heartbeat(
        &mut self,
        holder: &str,
        term: u64,
        now_ms: i64,
    ) -> Result<LapLease, ElectionError> {
        let Some(current) = self.lease.clone() else {
            return Err(ElectionError::NoLease);
        };
        if current.holder != holder {
            return Err(ElectionError::NotLeaseHolder {
                expected: current.holder.clone(),
                got: holder.to_string(),
            });
        }
        if current.term != term {
            return Err(ElectionError::StaleTerm {
                current: current.term,
                got: term,
            });
        }
        let Some(renewed) = current.renewed(now_ms, self.ttl_ms) else {
            return Err(ElectionError::InvalidLease {
                detail: "lease has already expired".into(),
            });
        };
        self.lease = Some(renewed.clone());
        Ok(renewed)
    }

    /// 检查当前状态；租约过期时清除并设置冷却期（返回 Expired）。
    pub fn observe(&mut self, now_ms: i64) -> LeaseState {
        let Some(lease) = self.lease.clone() else {
            return LeaseState::None;
        };
        if lease.is_valid(now_ms) {
            return LeaseState::Valid {
                holder: lease.holder.clone(),
                term: lease.term,
                expires_at_ms: lease.expires_at_ms,
            };
        }
        self.lease = None;
        self.cooldown_until_ms = now_ms.saturating_add(self.cooldown_ms);
        LeaseState::Expired {
            holder: lease.holder,
            term: lease.term,
        }
    }

    /// 当前是否允许发起新一轮选举：没有有效租约，且冷却期已过。
    pub fn may_start_election(&self, now_ms: i64) -> bool {
        match &self.lease {
            Some(lease) if lease.is_valid(now_ms) => false,
            _ => now_ms >= self.cooldown_until_ms,
        }
    }
}

/// 一轮选举（提议）：成员来自已验证的发现 / 认证流程；每成员每个 term 一票。
#[derive(Clone, Debug)]
pub struct Election {
    scope: AccountScope,
    term: u64,
    config: ElectionConfig,
    members: BTreeSet<String>,
    candidates: BTreeMap<String, CandidateProfile>,
    votes: BTreeMap<String, ElectionVote>,
}

impl Election {
    pub fn new(
        scope: AccountScope,
        term: u64,
        config: ElectionConfig,
        members: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            scope,
            term,
            config,
            members: members.into_iter().collect(),
            candidates: BTreeMap::new(),
            votes: BTreeMap::new(),
        }
    }

    pub fn scope(&self) -> &AccountScope {
        &self.scope
    }

    pub fn term(&self) -> u64 {
        self.term
    }

    pub fn config(&self) -> &ElectionConfig {
        &self.config
    }

    pub fn members(&self) -> impl Iterator<Item = &String> {
        self.members.iter()
    }

    pub fn candidates(&self) -> impl Iterator<Item = &CandidateProfile> {
        self.candidates.values()
    }

    pub fn votes(&self) -> impl Iterator<Item = &ElectionVote> {
        self.votes.values()
    }

    /// 登记候选：必须是通过认证的成员，且资格检查通过（Disabled / 无存储 / 不能后台 → 不合格）。
    pub fn nominate(&mut self, profile: CandidateProfile) -> Result<(), ElectionError> {
        if !self.members.contains(&profile.node_id) {
            return Err(ElectionError::NotVerifiedMember {
                node_id: profile.node_id,
            });
        }
        if !profile.is_eligible() {
            return Err(ElectionError::IneligibleCandidate {
                node_id: profile.node_id,
            });
        }
        self.candidates.insert(profile.node_id.clone(), profile);
        Ok(())
    }

    /// 投票。未验证成员 / 未登记候选被拒绝；同 term 同 voter 只能投一个候选（重复投同一候选幂等）。
    pub fn cast_vote(
        &mut self,
        voter_node_id: &str,
        candidate_node_id: &str,
        now_ms: i64,
    ) -> Result<ElectionVote, ElectionError> {
        if !self.members.contains(voter_node_id) {
            return Err(ElectionError::NotVerifiedMember {
                node_id: voter_node_id.to_string(),
            });
        }
        if !self.candidates.contains_key(candidate_node_id) {
            return Err(ElectionError::UnknownCandidate {
                node_id: candidate_node_id.to_string(),
            });
        }
        if let Some(existing) = self.votes.get(voter_node_id) {
            if existing.candidate_node_id == candidate_node_id {
                return Ok(existing.clone());
            }
            return Err(ElectionError::VoteAlreadyCast {
                voter: voter_node_id.to_string(),
                current: existing.candidate_node_id.clone(),
            });
        }
        let vote = ElectionVote {
            voter_node_id: voter_node_id.to_string(),
            candidate_node_id: candidate_node_id.to_string(),
            term: self.term,
            cast_at_ms: now_ms,
        };
        self.votes.insert(voter_node_id.to_string(), vote.clone());
        Ok(vote)
    }

    /// 计票：票数达到阈值且确定性排序最高的候选当选；否则 winner=None。
    pub fn tally(&self) -> TallyResult {
        let member_count = self.members.len();
        let quorum = self.config.quorum_rule.required(member_count);
        let mut vote_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for vote in self.votes.values() {
            if self.members.contains(&vote.voter_node_id)
                && self.candidates.contains_key(&vote.candidate_node_id)
            {
                *vote_counts
                    .entry(vote.candidate_node_id.as_str())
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

    /// 计票并给当选者签发角色租约（`now_ms + lease_ttl_ms` 到期）；无人当选 → None。
    pub fn grant_lease(&self, now_ms: i64) -> Option<LapLease> {
        let winner = self.tally().winner?;
        Some(LapLease {
            scope: self.scope.clone(),
            holder: winner,
            term: self.term,
            issued_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(self.config.lease_ttl_ms),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ElectionError {
    ScopeMismatch,
    NotVerifiedMember { node_id: String },
    UnknownCandidate { node_id: String },
    IneligibleCandidate { node_id: String },
    VoteAlreadyCast { voter: String, current: String },
    NoLease,
    NotLeaseHolder { expected: String, got: String },
    StaleTerm { current: u64, got: u64 },
    InvalidLease { detail: String },
}

impl fmt::Display for ElectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ElectionError::ScopeMismatch => write!(f, "election scope mismatch"),
            ElectionError::NotVerifiedMember { node_id } => {
                write!(f, "node is not a verified member: {node_id}")
            }
            ElectionError::UnknownCandidate { node_id } => {
                write!(f, "candidate is not registered: {node_id}")
            }
            ElectionError::IneligibleCandidate { node_id } => {
                write!(f, "candidate is not eligible: {node_id}")
            }
            ElectionError::VoteAlreadyCast { voter, current } => {
                write!(f, "voter {voter} already voted for {current} in this term")
            }
            ElectionError::NoLease => write!(f, "no LAP lease is installed"),
            ElectionError::NotLeaseHolder { expected, got } => {
                write!(f, "lease holder is {expected}, not {got}")
            }
            ElectionError::StaleTerm { current, got } => {
                write!(f, "stale term {got}; current term is {current}")
            }
            ElectionError::InvalidLease { detail } => write!(f, "invalid lease: {detail}"),
        }
    }
}

impl std::error::Error for ElectionError {}
