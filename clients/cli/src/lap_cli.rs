//! kitx lap ...：LAP 状态目录持久化 + 状态查询 + 旧 coordination-only 与认证协调器（方案 B）。
//!
//! 认证协调器（securityModel=authenticated）：Ed25519 签名投票（kitx.lap.vote.v1）、成员证书验证、
//! quorum TermCertificate、SignedLapLease（kitx.lap.lease.v1）、持久 high-water 与 replay 拒绝。
//! 不是共识/BFT；本地 high-water fencing 不约束 CAP/Resource 等消费方。旧 coordination-only 无签名，
//! 非安全/test-only，必须显式 --coordination-only 才可在旧 state 上运行。

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_account::{
    fresh_election_id, fresh_vote_nonce, lap_state_from_json, AccountScope, CandidateProfile,
    Election, ElectionConfig, HttpAccountAuthority, LapMemberBook, LapPreference, LapSecurityModel,
    LapState, LapVote, LeaseState, OperationEnvelope, QuorumRule, SignedLapVote, StdHttpTransport,
};
use kitx_node::wire;
use kitx_node::LapStore;
use kitx_standard::json::{parse_json, JsonValue};

use crate::cli::CliOutcome;

pub const LAP_USAGE: &str = concat!(
    "kitx lap init|status|elect|lease|recover|submit|sync [选项]\n",
    "  LAP coordination proposal / coordinator（协调器）：不是共识/安全故障切换。\n",
    "  securityModel=authenticated：Ed25519 签名投票/租约、成员证书验证、term certificate、本地 high-water。\n",
    "  securityModel=coordination-only：旧无签名协调提议（非安全/test-only），必须显式 --coordination-only。\n",
    "\n",
    "lap 公共选项:\n",
    "  --state-dir <dir>            LAP 状态目录（lap-state.json 在目录内）\n",
    "  --now-ms <n>                 覆盖当前 Unix 毫秒（验收/重放用；缺省系统时间）\n",
    "  --json                       输出单行 JSON（lap 命令默认即 JSON）\n",
    "\n",
    "lap init 选项:\n",
    "  --security-mode coordination-only|authenticated   缺省 coordination-only\n",
    "  --members-file <kitx.lap.members/1>                authenticated 必填：issuer pinned 成员证书簿\n",
    "  --issuer-id <id> --account-id <id> --node-id <nodeId>   scope / 设备 NodeId（必填）\n",
    "  --lap-id <id>                LAP 标签（缺省= nodeId）\n",
    "  --term <n>                   初始 term（缺省 0）\n",
    "  --from-account <file>        从 kitx account state JSON 导入 AccountReplica\n",
    "  --quorum majority|all        缺省 majority\n",
    "  --lease-ttl-ms <n> --heartbeat-ms <n> --cooldown-ms <n>   缺省 30000/10000/10000\n",
    "\n",
    "lap auth-vote 选项（仅 authenticated；生成签名投票 JSON）:\n",
    "  --state-dir <dir> --identity-file <identity.json> --election-id <id> --term <n>\n",
    "  --candidate <nodeId> [--candidate-revision <n>] [--now-ms <n>] [--out <vote.json>]\n",
    "\n",
    "lap elect 选项:\n",
    "  coordination-only 旧模式（test-only，非安全）:\n",
    "    --coordination-only（必填） --state-dir <dir> --members <a,b,c> --term <n>\n",
    "    --vote <voter=candidate>（可重复） [--preference ...] [--candidate-revision ...] --grant-lease\n",
    "  authenticated 模式（不接受 raw --members/--vote）:\n",
    "    --state-dir <dir> --identity-file <identity.json> --term <n>\n",
    "    [--election-id <id>] [--vote-for <nodeId>] [--signed-vote <vote.json>]...\n",
    "    [--preference <node=preferred|auto|disabled>]... [--candidate-revision <node=n>]...\n",
    "    --grant-lease 仅 winner：签发 SignedLapLease；stderr 打 WARN（不是端到端 fencing）\n",
    "\n",
    "lap lease 选项:\n",
    "  --observe                    过期→清空并进入冷却期（authenticated 同时清 auth.lease）\n",
    "  --heartbeat [--identity-file <identity.json>]  authenticated 必须带 identity，重新签 leaseId\n",
    "\n",
    "lap recover 选项:\n",
    "  旧 coordination-only 模式需显式 --coordination-only（非安全）\n",
    "  authenticated 模式只接受 authenticated 来源；新 term 必须 > 持久 lastSeenTerm\n",
    "  --state-dir <dir> --from <dir|lap-state.json>... --term <n>\n",
    "\n",
    "lap submit 选项:\n",
    "  --state-dir <dir> <envelope.json|->   接收未确认操作（只缓存 pending；不代替 CAP 确认）\n",
    "\n",
    "lap sync 选项:\n",
    "  --state-dir <dir> --url <base> --token <t> [--tls-ca <pem>] [--tls-webpki-roots]\n",
    "\n",
);

/// --grant-lease 的 stderr 警告（即使 --json 也必须保留；租约不是端到端 fencing）。
pub const GRANT_LEASE_WARNING: &str = "WARN [lap]: --grant-lease 安装的租约只是本地协调状态，不是端到端 fencing token，不能用于排他写入；认证模式也只是本地 high-water，不是共识。\n";

pub fn run(args: &[String]) -> CliOutcome {
    let Some(command) = args.first() else {
        return invalid(
            "用法：kitx lap init|auth-vote|status|elect|lease|recover|submit|sync [选项]",
        );
    };
    let rest = &args[1..];
    let result = match command.as_str() {
        "--help" | "-h" | "help" => {
            return CliOutcome {
                exit_code: 0,
                stdout: format!("{LAP_USAGE}\n"),
                stderr: String::new(),
            };
        }
        "init" => cmd_init(rest),
        "auth-vote" => cmd_auth_vote(rest),
        "status" => cmd_status(rest),
        "elect" => cmd_elect(rest),
        "lease" => cmd_lease(rest),
        "recover" => cmd_recover(rest),
        "submit" => cmd_submit(rest),
        "sync" => cmd_sync(rest),
        other => Err(format!("未知 lap 子命令：{other}")),
    };
    match result {
        Ok(value) => {
            let mut stderr = String::new();
            if args.iter().any(|arg| arg == "--grant-lease") {
                stderr.push_str(GRANT_LEASE_WARNING);
            }
            CliOutcome {
                exit_code: 0,
                stdout: format!("{}\n", wire::to_line(&value)),
                stderr,
            }
        }
        Err(message) => invalid(message),
    }
}

fn invalid(message: impl Into<String>) -> CliOutcome {
    CliOutcome {
        exit_code: 2,
        stdout: String::new(),
        stderr: format!("error [invalid_argument]: {}\n", message.into()),
    }
}

fn now_or(now: Option<i64>) -> i64 {
    now.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as i64)
            .unwrap_or(0)
    })
}

fn next_value(args: &[String], index: &mut usize, flag: &str) -> Result<String, String> {
    let Some(value) = args.get(*index + 1) else {
        return Err(format!("{flag} 缺少取值"));
    };
    *index += 2;
    Ok(value.clone())
}

fn parse_u64(text: &str, flag: &str) -> Result<u64, String> {
    text.parse::<u64>()
        .map_err(|_| format!("{flag} 必须是非负整数"))
}

fn parse_i64(text: &str, flag: &str) -> Result<i64, String> {
    text.parse::<i64>()
        .map_err(|_| format!("{flag} 必须是整数"))
}

fn parse_quorum(text: &str) -> Result<QuorumRule, String> {
    match text {
        "majority" => Ok(QuorumRule::Majority),
        "all" => Ok(QuorumRule::All),
        other => Err(format!("--quorum 只能是 majority|all，得到 {other}")),
    }
}

fn parse_preference(text: &str) -> Result<LapPreference, String> {
    match text {
        "preferred" => Ok(LapPreference::Preferred),
        "auto" => Ok(LapPreference::Auto),
        "disabled" => Ok(LapPreference::Disabled),
        other => Err(format!(
            "--preference 只能是 preferred|auto|disabled，得到 {other}"
        )),
    }
}

fn wire_message(error: wire::WireError) -> String {
    format!("{}: {}", error.code, error.message)
}

fn authority_message(error: kitx_account::AuthorityError) -> String {
    format!("{}: {}", error.code, error.message)
}

fn with_field(value: JsonValue, key: &str, field: JsonValue) -> JsonValue {
    match value {
        JsonValue::Object(mut pairs) => {
            pairs.push((key.to_string(), field));
            JsonValue::Object(pairs)
        }
        other => wire::object(vec![("value", other), (key, field)]),
    }
}

fn lease_state_text(state: &LeaseState) -> &'static str {
    match state {
        LeaseState::Valid { .. } => "valid",
        LeaseState::Expired { .. } => "expired",
        LeaseState::None => "none",
    }
}

fn load_lap_state_path(path: &Path) -> Result<LapState, String> {
    if path.is_dir() {
        return LapStore::load(path)
            .map(|store| store.state)
            .map_err(wire_message);
    }
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read lap state {}: {error}", path.display()))?;
    let value =
        parse_json(&text).map_err(|error| format!("lap state is not valid JSON: {error}"))?;
    lap_state_from_json(&value).map_err(|error| format!("invalid lap state: {error}"))
}

// ---------------------------------------------------------------- init

fn cmd_init(args: &[String]) -> Result<JsonValue, String> {
    let mut state_dir: Option<PathBuf> = None;
    let mut issuer_id: Option<String> = None;
    let mut account_id: Option<String> = None;
    let mut node_id: Option<String> = None;
    let mut lap_id: Option<String> = None;
    let mut term: u64 = 0;
    let mut from_account: Option<String> = None;
    let mut config = ElectionConfig::default();
    let mut security_mode: Option<String> = None;
    let mut members_file: Option<String> = None;
    let mut now: Option<i64> = None;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => index += 1,
            "--state-dir" => {
                state_dir = Some(PathBuf::from(next_value(args, &mut index, "--state-dir")?));
            }
            "--issuer-id" => {
                issuer_id = Some(next_value(args, &mut index, "--issuer-id")?);
            }
            "--security-mode" => {
                security_mode = Some(next_value(args, &mut index, "--security-mode")?);
            }
            "--members-file" => {
                members_file = Some(next_value(args, &mut index, "--members-file")?);
            }
            "--account-id" => {
                account_id = Some(next_value(args, &mut index, "--account-id")?);
            }
            "--node-id" => node_id = Some(next_value(args, &mut index, "--node-id")?),
            "--lap-id" => lap_id = Some(next_value(args, &mut index, "--lap-id")?),
            "--term" => {
                term = parse_u64(&next_value(args, &mut index, "--term")?, "--term")?;
            }
            "--from-account" => {
                from_account = Some(next_value(args, &mut index, "--from-account")?);
            }
            "--quorum" => {
                config.quorum_rule = parse_quorum(&next_value(args, &mut index, "--quorum")?)?;
            }
            "--lease-ttl-ms" => {
                config.lease_ttl_ms = parse_i64(
                    &next_value(args, &mut index, "--lease-ttl-ms")?,
                    "--lease-ttl-ms",
                )?;
            }
            "--heartbeat-ms" => {
                config.heartbeat_interval_ms = parse_i64(
                    &next_value(args, &mut index, "--heartbeat-ms")?,
                    "--heartbeat-ms",
                )?;
            }
            "--cooldown-ms" => {
                config.cooldown_ms = parse_i64(
                    &next_value(args, &mut index, "--cooldown-ms")?,
                    "--cooldown-ms",
                )?;
            }
            "--now-ms" => {
                now = Some(parse_i64(
                    &next_value(args, &mut index, "--now-ms")?,
                    "--now-ms",
                )?);
            }
            other => return Err(format!("未知选项：{other}")),
        }
    }
    let state_dir = state_dir.ok_or_else(|| "缺少 --state-dir".to_string())?;
    let issuer_id = issuer_id.ok_or_else(|| "缺少 --issuer-id".to_string())?;
    let account_id = account_id.ok_or_else(|| "缺少 --account-id".to_string())?;
    let node_id = node_id.ok_or_else(|| "缺少 --node-id".to_string())?;
    let scope = AccountScope::new(issuer_id, account_id);
    let replica = match from_account {
        Some(path) => Some(
            kitx_node::ReplicaAccountResolver::load_replica(Path::new(&path))
                .map_err(wire_message)?,
        ),
        None => None,
    };
    let now = now_or(now);
    let security_mode = security_mode.as_deref().unwrap_or("coordination-only");
    let store = match security_mode {
        "authenticated" => {
            let Some(path) = members_file else {
                return Err(
                    "--security-mode authenticated 需要 --members-file <kitx.lap.members/1>"
                        .to_string(),
                );
            };
            let text = std::fs::read_to_string(&path)
                .map_err(|error| format!("cannot read members file {path}: {error}"))?;
            let value = parse_json(&text)
                .map_err(|error| format!("members file is not valid JSON: {error}"))?;
            let members = LapMemberBook::from_json(&value)
                .map_err(|error| format!("invalid lap member book: {error}"))?;
            LapStore::init_authenticated(
                &state_dir,
                scope,
                &node_id,
                lap_id.as_deref(),
                term,
                config,
                replica,
                members,
                now,
            )
            .map_err(wire_message)?
        }
        "coordination-only" => {
            if members_file.is_some() {
                return Err("--members-file 只用于 --security-mode authenticated".to_string());
            }
            LapStore::init(
                &state_dir,
                scope,
                &node_id,
                lap_id.as_deref(),
                term,
                config,
                replica,
            )
            .map_err(wire_message)?
        }
        other => {
            return Err(format!(
                "未知 --security-mode：{other}（只能是 coordination-only|authenticated）"
            ))
        }
    };
    Ok(store.status_json(now))
}

// ---------------------------------------------------------------- status

fn cmd_status(args: &[String]) -> Result<JsonValue, String> {
    let mut state_dir: Option<PathBuf> = None;
    let mut now: Option<i64> = None;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => index += 1,
            "--state-dir" => {
                state_dir = Some(PathBuf::from(next_value(args, &mut index, "--state-dir")?));
            }
            "--now-ms" => {
                now = Some(parse_i64(
                    &next_value(args, &mut index, "--now-ms")?,
                    "--now-ms",
                )?);
            }
            other => return Err(format!("未知选项：{other}")),
        }
    }
    let state_dir = state_dir.ok_or_else(|| "缺少 --state-dir".to_string())?;
    let store = LapStore::load(&state_dir).map_err(wire_message)?;
    Ok(store.status_json(now_or(now)))
}

// ---------------------------------------------------------------- auth-vote

/// 认证模式：用本机 identity-file 的 Ed25519 key 生成一张签名投票 JSON（kitx.lap.vote/1）。
/// 不修改 state；投票由 elect --signed-vote 引入（或由 elect 为本机自动签）。
fn cmd_auth_vote(args: &[String]) -> Result<JsonValue, String> {
    let mut state_dir: Option<PathBuf> = None;
    let mut identity_file: Option<String> = None;
    let mut election_id: Option<String> = None;
    let mut term: Option<u64> = None;
    let mut candidate: Option<String> = None;
    let mut candidate_revision: u64 = 0;
    let mut now: Option<i64> = None;
    let mut out: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => index += 1,
            "--state-dir" => {
                state_dir = Some(PathBuf::from(next_value(args, &mut index, "--state-dir")?));
            }
            "--identity-file" => {
                identity_file = Some(next_value(args, &mut index, "--identity-file")?);
            }
            "--election-id" => {
                election_id = Some(next_value(args, &mut index, "--election-id")?);
            }
            "--term" => {
                term = Some(parse_u64(
                    &next_value(args, &mut index, "--term")?,
                    "--term",
                )?);
            }
            "--candidate" => {
                candidate = Some(next_value(args, &mut index, "--candidate")?);
            }
            "--candidate-revision" => {
                candidate_revision = parse_u64(
                    &next_value(args, &mut index, "--candidate-revision")?,
                    "--candidate-revision",
                )?;
            }
            "--now-ms" => {
                now = Some(parse_i64(
                    &next_value(args, &mut index, "--now-ms")?,
                    "--now-ms",
                )?);
            }
            "--out" => {
                out = Some(next_value(args, &mut index, "--out")?);
            }
            other => return Err(format!("未知选项：{other}")),
        }
    }
    let state_dir = state_dir.ok_or_else(|| "缺少 --state-dir".to_string())?;
    let identity_file = identity_file.ok_or_else(|| "缺少 --identity-file".to_string())?;
    let election_id = election_id.ok_or_else(|| "缺少 --election-id".to_string())?;
    let term = term.ok_or_else(|| "缺少 --term".to_string())?;
    let candidate = candidate.ok_or_else(|| "缺少 --candidate <nodeId>".to_string())?;
    let now = now_or(now);
    let store = LapStore::load(&state_dir).map_err(wire_message)?;
    let scope = store.state.cache.scope().clone();
    let signer = crate::identity::load_account_operation_signer(Path::new(&identity_file))
        .map_err(|error| format!("identity-file: {error}"))?;
    if signer.issuer_id != scope.issuer_id
        || signer.account_id != scope.account_id
        || signer.node_id != store.state.node_id
    {
        return Err(
            "identity-file issuer/account/nodeId 与本 lap state 不匹配（auth-vote 必须用本节点成员 key）"
                .to_string(),
        );
    }
    let auth = store.state.require_authenticated()?;
    if term < auth.last_seen_term {
        return Err(format!(
            "auth-vote term {term} is below lastSeenTerm {}",
            auth.last_seen_term
        ));
    }
    // auth-vote 只是签名工具：不要求当前 state 已启动/匹配该 election（同一 state 可为下一 term 预签票）。
    // 是否合法由 elect --signed-vote 时的 cast_vote 校验（签名/成员/term/election/nonce/一人一票）。
    if !auth.members.members.contains_key(&candidate) {
        return Err(format!("candidate {candidate} is not a lap member"));
    }
    let revoked = store.revoked_node_ids();
    auth.members
        .validate_member(&signer.node_id, now, &revoked)
        .map_err(|error| format!("local identity is not a valid lap member: {error}"))?;
    let member = auth
        .members
        .members
        .get(&signer.node_id)
        .ok_or_else(|| format!("local identity is not a lap member: {}", signer.node_id))?;
    let vote = LapVote {
        scope,
        election_id,
        term,
        voter_node_id: signer.node_id.clone(),
        voter_cert_id: member.cert_id.clone(),
        candidate_node_id: candidate,
        candidate_revision,
        membership_revision: auth.members.membership_revision,
        issued_at_ms: now,
        nonce: fresh_vote_nonce(),
    };
    let signed = vote
        .sign(&signer.keys)
        .map_err(|error| format!("sign auth vote: {error}"))?;
    let value = signed.to_json();
    if let Some(path) = out {
        std::fs::write(&path, format!("{}\n", wire::to_line(&value)))
            .map_err(|error| format!("cannot write signed vote {path}: {error}"))?;
    }
    Ok(value)
}

// ---------------------------------------------------------------- elect

#[derive(Default)]
struct ElectArgs {
    state_dir: Option<PathBuf>,
    term: Option<u64>,
    members: Vec<String>,
    preferences: BTreeMap<String, LapPreference>,
    revisions: BTreeMap<String, u64>,
    votes: Vec<(String, String)>,
    quorum: Option<QuorumRule>,
    lease_ttl: Option<i64>,
    heartbeat: Option<i64>,
    cooldown: Option<i64>,
    grant_lease: bool,
    now: Option<i64>,
    coordination_only: bool,
    identity_file: Option<String>,
    election_id: Option<String>,
    vote_for: Option<String>,
    signed_votes: Vec<String>,
}

fn cmd_elect(args: &[String]) -> Result<JsonValue, String> {
    let mut elect = ElectArgs::default();
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => index += 1,
            "--grant-lease" => {
                elect.grant_lease = true;
                index += 1;
            }
            "--coordination-only" => {
                elect.coordination_only = true;
                index += 1;
            }
            "--state-dir" => {
                elect.state_dir = Some(PathBuf::from(next_value(args, &mut index, "--state-dir")?));
            }
            "--term" => {
                elect.term = Some(parse_u64(
                    &next_value(args, &mut index, "--term")?,
                    "--term",
                )?);
            }
            "--members" => {
                let text = next_value(args, &mut index, "--members")?;
                for member in text.split(',') {
                    let member = member.trim();
                    if !member.is_empty() {
                        elect.members.push(member.to_string());
                    }
                }
            }
            "--vote" => {
                let text = next_value(args, &mut index, "--vote")?;
                let Some((voter, candidate)) = text.split_once('=') else {
                    return Err("--vote 形式为 <voter=candidate>".to_string());
                };
                if voter.is_empty() || candidate.is_empty() {
                    return Err("--vote 形式为 <voter=candidate>".to_string());
                }
                elect.votes.push((voter.to_string(), candidate.to_string()));
            }
            "--preference" => {
                let text = next_value(args, &mut index, "--preference")?;
                let Some((node, preference)) = text.split_once('=') else {
                    return Err("--preference 形式为 <node=preferred|auto|disabled>".to_string());
                };
                elect
                    .preferences
                    .insert(node.to_string(), parse_preference(preference)?);
            }
            "--candidate-revision" => {
                let text = next_value(args, &mut index, "--candidate-revision")?;
                let Some((node, revision)) = text.split_once('=') else {
                    return Err("--candidate-revision 形式为 <node=n>".to_string());
                };
                elect.revisions.insert(
                    node.to_string(),
                    parse_u64(revision, "--candidate-revision")?,
                );
            }
            "--quorum" => {
                elect.quorum = Some(parse_quorum(&next_value(args, &mut index, "--quorum")?)?);
            }
            "--lease-ttl-ms" => {
                elect.lease_ttl = Some(parse_i64(
                    &next_value(args, &mut index, "--lease-ttl-ms")?,
                    "--lease-ttl-ms",
                )?);
            }
            "--heartbeat-ms" => {
                elect.heartbeat = Some(parse_i64(
                    &next_value(args, &mut index, "--heartbeat-ms")?,
                    "--heartbeat-ms",
                )?);
            }
            "--cooldown-ms" => {
                elect.cooldown = Some(parse_i64(
                    &next_value(args, &mut index, "--cooldown-ms")?,
                    "--cooldown-ms",
                )?);
            }
            "--now-ms" => {
                elect.now = Some(parse_i64(
                    &next_value(args, &mut index, "--now-ms")?,
                    "--now-ms",
                )?);
            }
            "--identity-file" => {
                elect.identity_file = Some(next_value(args, &mut index, "--identity-file")?);
            }
            "--election-id" => {
                elect.election_id = Some(next_value(args, &mut index, "--election-id")?);
            }
            "--vote-for" => {
                elect.vote_for = Some(next_value(args, &mut index, "--vote-for")?);
            }
            "--signed-vote" => {
                elect
                    .signed_votes
                    .push(next_value(args, &mut index, "--signed-vote")?);
            }
            other => return Err(format!("未知选项：{other}")),
        }
    }
    let state_dir = elect
        .state_dir
        .clone()
        .ok_or_else(|| "缺少 --state-dir".to_string())?;
    let now = now_or(elect.now);
    let mut store = LapStore::load(&state_dir).map_err(wire_message)?;
    match store.state.security_model {
        LapSecurityModel::Authenticated => {
            if elect.coordination_only {
                return Err(
                    "authenticated lap state 不接受 --coordination-only（它只是旧无签名 legacy 模式）"
                        .to_string(),
                );
            }
            if !elect.members.is_empty() || !elect.votes.is_empty() {
                return Err(
                    "authenticated mode rejects raw --members/--vote; use member certificates (init --members-file) and signed --signed-vote/--identity-file"
                        .to_string(),
                );
            }
            elect_authenticated(&mut store, &elect, now)
        }
        LapSecurityModel::CoordinationOnly => {
            if !elect.coordination_only {
                return Err(
                    "insecure_state: coordination-only state requires explicit --coordination-only: this is the unsigned legacy proposer, NOT a secure election; authenticated mode needs --security-mode authenticated --members-file (new state)"
                        .to_string(),
                );
            }
            if elect.identity_file.is_some()
                || elect.election_id.is_some()
                || elect.vote_for.is_some()
                || !elect.signed_votes.is_empty()
            {
                return Err(
                    "insecure_state: old unsigned coordination-only state cannot be used with authenticated elect options; re-init with --security-mode authenticated --members-file ..."
                        .to_string(),
                );
            }
            elect_coordination(&mut store, &elect, now)
        }
    }
}

fn elect_config(store: &LapStore, elect: &ElectArgs) -> ElectionConfig {
    let mut config = store.state.config.clone();
    if let Some(value) = elect.quorum {
        config.quorum_rule = value;
    }
    if let Some(value) = elect.lease_ttl {
        config.lease_ttl_ms = value;
    }
    if let Some(value) = elect.heartbeat {
        config.heartbeat_interval_ms = value;
    }
    if let Some(value) = elect.cooldown {
        config.cooldown_ms = value;
    }
    config
}

fn elect_coordination(
    store: &mut LapStore,
    elect: &ElectArgs,
    now: i64,
) -> Result<JsonValue, String> {
    if elect.members.is_empty() {
        return Err(
            "缺少 --members <a,b,c>（coordination-only 旧模式；认证模式用 init --members-file）"
                .to_string(),
        );
    }
    let config = elect_config(store, elect);
    let term = elect.term.unwrap_or(store.state.cache.term() + 1);
    let scope = store.state.cache.scope().clone();
    let mut election = Election::new(scope, term, config.clone(), elect.members.clone());
    for member in &elect.members {
        let mut profile = CandidateProfile::new(member.clone());
        if let Some(preference) = elect.preferences.get(member) {
            profile.preference = *preference;
        }
        profile.replica_revision =
            elect
                .revisions
                .get(member)
                .copied()
                .unwrap_or(if member == &store.state.node_id {
                    store.state.cache.replica().position().revision
                } else {
                    0
                });
        if !profile.is_eligible() {
            continue;
        }
        election
            .nominate(profile)
            .map_err(|error| format!("nominate {member}: {error}"))?;
    }
    for (voter, candidate) in &elect.votes {
        election
            .cast_vote(voter, candidate, now)
            .map_err(|error| format!("vote {voter}->{candidate}: {error}"))?;
    }
    let granted = store
        .install_election(election, now, elect.grant_lease)
        .map_err(wire_message)?;
    store.save().map_err(wire_message)?;
    let mut status = store.status_json(now);
    status = with_field(status, "leaseGranted", JsonValue::Bool(granted.is_some()));
    if let Some(lease) = granted {
        status = with_field(status, "grantedLeaseHolder", wire::string(&lease.holder));
    }
    Ok(status)
}

fn elect_authenticated(
    store: &mut LapStore,
    elect: &ElectArgs,
    now: i64,
) -> Result<JsonValue, String> {
    let Some(identity_path) = &elect.identity_file else {
        return Err("authenticated elect requires --identity-file <identity.json>".to_string());
    };
    let signer = crate::identity::load_account_operation_signer(Path::new(identity_path))
        .map_err(|error| format!("identity-file: {error}"))?;
    let scope = store.state.cache.scope().clone();
    if signer.issuer_id != scope.issuer_id
        || signer.account_id != scope.account_id
        || signer.node_id != store.state.node_id
    {
        return Err(
            "identity-file issuer/account/nodeId 与本 lap state 不匹配（authenticated voter 必须持有成员证书对应 key）"
                .to_string(),
        );
    }
    let config = elect_config(store, elect);
    store.state.config = config;
    let term = elect.term.unwrap_or(store.state.cache.term() + 1);
    let existing_election = {
        let auth = store.state.require_authenticated()?;
        auth.election
            .as_ref()
            .map(|election| (election.election_id.clone(), election.term))
    };
    let election_id = if let Some(id) = &elect.election_id {
        id.clone()
    } else if let Some((id, existing_term)) = existing_election {
        if existing_term == term {
            id
        } else {
            fresh_election_id()
        }
    } else {
        fresh_election_id()
    };
    {
        let revoked = store.revoked_node_ids();
        let auth = store.state.require_authenticated()?;
        auth.members
            .validate_member(&signer.node_id, now, &revoked)
            .map_err(|error| format!("local identity is not a valid lap member: {error}"))?;
    }
    let _created = store
        .authenticated_begin_or_resume_election(&election_id, term, now)
        .map_err(wire_message)?;
    let member_ids: Vec<String> = {
        let auth = store.state.require_authenticated()?;
        auth.members.members.keys().cloned().collect()
    };
    for member in &member_ids {
        let mut profile = CandidateProfile::new(member.clone());
        if let Some(preference) = elect.preferences.get(member) {
            profile.preference = *preference;
        }
        profile.replica_revision = elect.revisions.get(member).copied().unwrap_or(0);
        if !profile.is_eligible() {
            continue;
        }
        store
            .authenticated_nominate(profile)
            .map_err(wire_message)?;
    }
    let mut provided: Vec<SignedLapVote> = Vec::new();
    for path in &elect.signed_votes {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read signed vote {path}: {error}"))?;
        let value = parse_json(&text)
            .map_err(|error| format!("signed vote {path} is not valid JSON: {error}"))?;
        provided.push(
            SignedLapVote::from_json(&value)
                .map_err(|error| format!("invalid signed vote {path}: {error}"))?,
        );
    }
    let local_already = provided
        .iter()
        .any(|signed| signed.vote.voter_node_id == signer.node_id);
    for signed in &provided {
        store
            .authenticated_cast_vote(signed, now)
            .map_err(wire_message)?;
    }
    if !local_already {
        let candidate = elect
            .vote_for
            .clone()
            .unwrap_or_else(|| signer.node_id.clone());
        let candidate_revision = elect.revisions.get(&candidate).copied().unwrap_or(0);
        let (voter_cert_id, membership_revision) = {
            let auth = store.state.require_authenticated()?;
            let member =
                auth.members.members.get(&signer.node_id).ok_or_else(|| {
                    format!("local identity is not a lap member: {}", signer.node_id)
                })?;
            (member.cert_id.clone(), auth.members.membership_revision)
        };
        let vote = LapVote {
            scope: scope.clone(),
            election_id: election_id.clone(),
            term,
            voter_node_id: signer.node_id.clone(),
            voter_cert_id,
            candidate_node_id: candidate.clone(),
            candidate_revision,
            membership_revision,
            issued_at_ms: now,
            nonce: fresh_vote_nonce(),
        };
        let signed = vote
            .sign(&signer.keys)
            .map_err(|error| format!("sign local vote: {error}"))?;
        store
            .authenticated_cast_vote(&signed, now)
            .map_err(wire_message)?;
    }
    // quorum 达标后固化（或校验）TermCertificate，让非 winner 节点也有 termCertificateDigest 状态。
    let _ = store
        .authenticated_ensure_term_certificate(now)
        .map_err(wire_message)?;
    let mut granted = false;
    let mut granted_holder: Option<String> = None;
    if elect.grant_lease {
        let signed = store
            .authenticated_issue_lease(&signer.keys, now)
            .map_err(wire_message)?;
        granted = true;
        granted_holder = Some(signed.holder.clone());
    }
    store.save().map_err(wire_message)?;
    let mut status = store.status_json(now);
    status = with_field(status, "leaseGranted", JsonValue::Bool(granted));
    if let Some(holder) = granted_holder {
        status = with_field(status, "grantedLeaseHolder", wire::string(&holder));
    }
    Ok(status)
}

fn cmd_lease(args: &[String]) -> Result<JsonValue, String> {
    let mut state_dir: Option<PathBuf> = None;
    let mut observe = false;
    let mut heartbeat = false;
    let mut identity_file: Option<String> = None;
    let mut now: Option<i64> = None;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => index += 1,
            "--observe" => {
                observe = true;
                index += 1;
            }
            "--heartbeat" => {
                heartbeat = true;
                index += 1;
            }
            "--state-dir" => {
                state_dir = Some(PathBuf::from(next_value(args, &mut index, "--state-dir")?));
            }
            "--identity-file" => {
                identity_file = Some(next_value(args, &mut index, "--identity-file")?);
            }
            "--now-ms" => {
                now = Some(parse_i64(
                    &next_value(args, &mut index, "--now-ms")?,
                    "--now-ms",
                )?);
            }
            other => return Err(format!("未知选项：{other}")),
        }
    }
    let state_dir = state_dir.ok_or_else(|| "缺少 --state-dir".to_string())?;
    if observe && heartbeat {
        return Err("--observe 与 --heartbeat 不能同时使用".to_string());
    }
    if identity_file.is_some() && !heartbeat {
        return Err(
            "--identity-file 只用于 --heartbeat（authenticated 重新签 leaseId）".to_string(),
        );
    }
    let now = now_or(now);
    let mut store = LapStore::load(&state_dir).map_err(wire_message)?;
    if observe {
        let observed = store.observe_lease(now);
        store.save().map_err(wire_message)?;
        let mut status = store.status_json(now);
        status = with_field(
            status,
            "observedLeaseState",
            wire::string(lease_state_text(&observed)),
        );
        return Ok(status);
    }
    if heartbeat {
        if store.state.security_model == LapSecurityModel::Authenticated {
            let Some(path) = &identity_file else {
                return Err(
                    "authenticated heartbeat requires --identity-file <identity.json> (re-sign new leaseId)"
                        .to_string(),
                );
            };
            let signer = crate::identity::load_account_operation_signer(Path::new(path))
                .map_err(|error| format!("identity-file: {error}"))?;
            let scope = store.state.cache.scope().clone();
            if signer.issuer_id != scope.issuer_id
                || signer.account_id != scope.account_id
                || signer.node_id != store.state.node_id
            {
                return Err(
                    "identity-file issuer/account/nodeId 与本 lap state 不匹配（heartbeat 必须是 lease holder 的本机身份）"
                        .to_string(),
                );
            }
            let signed = store
                .authenticated_renew_lease(&signer.keys, now)
                .map_err(wire_message)?;
            store.save().map_err(wire_message)?;
            let mut status = store.status_json(now);
            status = with_field(
                status,
                "renewedExpiresAtMs",
                wire::number(signed.expires_at_ms),
            );
            status = with_field(status, "renewedLeaseId", wire::string(&signed.lease_id));
            return Ok(status);
        }
        if identity_file.is_some() {
            return Err(
                "--identity-file/authenticated heartbeat 不适用于旧 coordination-only state"
                    .to_string(),
            );
        }
        let renewed = store.heartbeat_lease(now).map_err(wire_message)?;
        store.save().map_err(wire_message)?;
        let mut status = store.status_json(now);
        status = with_field(
            status,
            "renewedExpiresAtMs",
            wire::number(renewed.expires_at_ms),
        );
        return Ok(status);
    }
    Ok(store.status_json(now))
}

// ---------------------------------------------------------------- recover

fn cmd_recover(args: &[String]) -> Result<JsonValue, String> {
    let mut state_dir: Option<PathBuf> = None;
    let mut from_paths: Vec<String> = Vec::new();
    let mut term: Option<u64> = None;
    let mut now: Option<i64> = None;
    let mut coordination_only = false;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => index += 1,
            "--coordination-only" => {
                coordination_only = true;
                index += 1;
            }
            "--state-dir" => {
                state_dir = Some(PathBuf::from(next_value(args, &mut index, "--state-dir")?));
            }
            "--from" => {
                from_paths.push(next_value(args, &mut index, "--from")?);
            }
            "--term" => {
                term = Some(parse_u64(
                    &next_value(args, &mut index, "--term")?,
                    "--term",
                )?);
            }
            "--now-ms" => {
                now = Some(parse_i64(
                    &next_value(args, &mut index, "--now-ms")?,
                    "--now-ms",
                )?);
            }
            other => return Err(format!("未知选项：{other}")),
        }
    }
    let state_dir = state_dir.ok_or_else(|| "缺少 --state-dir".to_string())?;
    if from_paths.is_empty() {
        return Err("recover 需要至少一个 --from <lap-state.json 或 state-dir>".to_string());
    }
    let now = now_or(now);
    let mut store = LapStore::load(&state_dir).map_err(wire_message)?;
    let authenticated = store.state.security_model == LapSecurityModel::Authenticated;
    if authenticated && coordination_only {
        return Err(
            "authenticated lap state 不接受 --coordination-only（它只是旧无签名 legacy 模式）"
                .to_string(),
        );
    }
    if !authenticated && !coordination_only {
        return Err(
            "insecure_state: coordination-only state requires explicit --coordination-only for recover: this is the unsigned legacy proposer, NOT a secure election; authenticated state needs --security-mode authenticated --members-file"
                .to_string(),
        );
    }
    let mut sources: Vec<LapState> = Vec::new();
    for path_text in &from_paths {
        let path = PathBuf::from(path_text);
        sources.push(load_lap_state_path(&path)?);
    }
    let source_refs: Vec<&LapState> = sources.iter().collect();
    let term = term.unwrap_or(store.state.cache.term() + 1);
    store
        .recover_from_lap_states(&source_refs, term, now)
        .map_err(wire_message)?;
    store.save().map_err(wire_message)?;
    let mut status = store.status_json(now);
    status = with_field(status, "recoveredFrom", wire::number(sources.len() as i64));
    Ok(status)
}

// ---------------------------------------------------------------- submit

fn cmd_submit(args: &[String]) -> Result<JsonValue, String> {
    let mut state_dir: Option<PathBuf> = None;
    let mut now: Option<i64> = None;
    let mut input: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => index += 1,
            "--state-dir" => {
                state_dir = Some(PathBuf::from(next_value(args, &mut index, "--state-dir")?));
            }
            "--now-ms" => {
                now = Some(parse_i64(
                    &next_value(args, &mut index, "--now-ms")?,
                    "--now-ms",
                )?);
            }
            other if other.starts_with("--") => return Err(format!("未知选项：{other}")),
            other => {
                if input.is_some() {
                    return Err("submit 只接受一个 <envelope.json|->".to_string());
                }
                input = Some(other.to_string());
                index += 1;
            }
        }
    }
    let state_dir = state_dir.ok_or_else(|| "缺少 --state-dir".to_string())?;
    let input = input.ok_or_else(|| "缺少 <envelope.json|->".to_string())?;
    let text = if input == "-" {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|error| format!("cannot read stdin: {error}"))?;
        text
    } else {
        std::fs::read_to_string(&input)
            .map_err(|error| format!("cannot read envelope file {input}: {error}"))?
    };
    let value =
        parse_json(&text).map_err(|error| format!("envelope is not valid JSON: {error}"))?;
    let envelope = OperationEnvelope::from_json_value(&value).map_err(|error| error.to_string())?;
    let now = now_or(now);
    let mut store = LapStore::load(&state_dir).map_err(wire_message)?;
    let receipt = store
        .receive_operation(&envelope, now)
        .map_err(wire_message)?;
    store.save().map_err(wire_message)?;
    Ok(wire::object(vec![
        ("operationId", wire::string(&receipt.operation_id)),
        ("cached", wire::boolean(receipt.cached)),
        ("duplicate", wire::boolean(receipt.duplicate)),
        (
            "pendingCount",
            wire::number(store.state.cache.replica().pending_count() as i64),
        ),
        ("term", wire::number(store.state.cache.term() as i64)),
        ("holder", wire::string(store.state.cache.holder())),
    ]))
}

// ---------------------------------------------------------------- sync

fn cmd_sync(args: &[String]) -> Result<JsonValue, String> {
    let mut state_dir: Option<PathBuf> = None;
    let mut url: Option<String> = None;
    let mut token = String::new();
    let mut tls_ca: Option<PathBuf> = None;
    let mut tls_webpki_roots = false;
    let mut now: Option<i64> = None;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => index += 1,
            "--tls-webpki-roots" => {
                tls_webpki_roots = true;
                index += 1;
            }
            "--state-dir" => {
                state_dir = Some(PathBuf::from(next_value(args, &mut index, "--state-dir")?));
            }
            "--url" => url = Some(next_value(args, &mut index, "--url")?),
            "--token" => token = next_value(args, &mut index, "--token")?,
            "--tls-ca" => {
                tls_ca = Some(PathBuf::from(next_value(args, &mut index, "--tls-ca")?));
            }
            "--now-ms" => {
                now = Some(parse_i64(
                    &next_value(args, &mut index, "--now-ms")?,
                    "--now-ms",
                )?);
            }
            other => return Err(format!("未知选项：{other}")),
        }
    }
    let state_dir = state_dir.ok_or_else(|| "缺少 --state-dir".to_string())?;
    let url = url.ok_or_else(|| "缺少 --url".to_string())?;
    let now = now_or(now);
    let mut store = LapStore::load(&state_dir).map_err(wire_message)?;
    let mut transport = StdHttpTransport::default();
    if let Some(path) = &tls_ca {
        transport = transport
            .with_tls_ca_pem_file(path)
            .map_err(authority_message)?;
    }
    if tls_webpki_roots {
        transport = transport.with_webpki_roots().map_err(authority_message)?;
    }
    let scope = store.state.cache.scope().clone();
    let actor = store.state.cache.replica().node_id().to_string();
    let mut authority = HttpAccountAuthority::new(transport, url, scope, actor, token);
    let report = store
        .sync_with(&mut authority, now)
        .map_err(authority_message)?;
    store.save().map_err(wire_message)?;
    let mut value = kitx_node::account::sync_report_to_json(&report);
    value = with_field(value, "term", wire::number(store.state.cache.term() as i64));
    value = with_field(value, "holder", wire::string(store.state.cache.holder()));
    value = with_field(
        value,
        "pendingCount",
        wire::number(store.state.cache.replica().pending_count() as i64),
    );
    Ok(value)
}
