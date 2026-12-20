//! `kitx lap ...`：LAP 产品化 CLI（状态目录持久化 + 状态查询 + 选举/租约/recover/pending/sync）。
//!
//! 这是 `runtime/node/src/lap.rs` 的命令行外壳；**不是共识安全**：选票/租约无签名，
//! `--members` 必须来自已验证会话/发现。详见 `runtime/node/src/lap.rs` 与 README。

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_account::{
    lap_state_from_json, AccountReplica, AccountScope, CandidateProfile, Election, ElectionConfig,
    HttpAccountAuthority, LapPreference, LapState, LeaseState, OperationEnvelope, QuorumRule,
    StdHttpTransport,
};
use kitx_node::wire;
use kitx_node::LapStore;
use kitx_standard::json::{parse_json, JsonValue};

use crate::cli::CliOutcome;

pub const LAP_USAGE: &str = "kitx lap init|status|elect|lease|recover|submit|sync [选项]\n\
  LAP 协调状态（state dir 的 lap-state.json，kitx.lap-state/1）；不是共识安全：选票/租约无签名。\n\
\n\
lap 公共选项:\n\
  --state-dir <dir>            LAP 状态目录（lap-state.json 在目录内）\n\
  --now-ms <n>                 覆盖当前 Unix 毫秒（验收/重放用；缺省系统时间）\n\
  --json                       输出单行 JSON（lap 命令默认即 JSON）\n\
\n\
lap init 选项:\n\
  --issuer-id <id> --account-id <id> --node-id <nodeId>   scope / 设备 NodeId（必填）\n\
  --lap-id <id>                LAP 标签（缺省= nodeId；holder 始终是 nodeId）\n\
  --term <n>                   初始 term（缺省 0）\n\
  --from-account <file>        从 kitx account state JSON 导入 AccountReplica\n\
  --quorum majority|all        缺省 majority\n\
  --lease-ttl-ms <n> --heartbeat-ms <n> --cooldown-ms <n>   缺省 30000/10000/10000\n\
\n\
lap elect 选项:\n\
  --state-dir <dir> --members <a,b,c>  --term <n>   （term 缺省=当前+1）\n\
  --vote <voter=candidate>（可重复）\n\
  --preference <node=preferred|auto|disabled>（可重复）\n\
  --candidate-revision <node=n>（可重复；本机缺省=当前 replica revision，其它=0）\n\
  --quorum <majority|all> --lease-ttl-ms <n> --heartbeat-ms <n> --cooldown-ms <n>\n\
  --grant-lease                把胜者的 LapLease 装入 monitor（胜者持有者）\n\
\n\
lap lease 选项:\n\
  --observe                    租约过期→清空并进入冷却期（持久化）\n\
  --heartbeat                  当前 holder+term 续租（有效租约才可续）\n\
\n\
lap recover 选项:\n\
  --from <dir|lap-state.json>（可重复）  其它 LAP 的持久状态；合并 confirmed 快照 + 全部 pending\n\
  --term <n>                   新 term（缺省=当前+1）\n\
\n\
lap submit 选项:\n\
  --state-dir <dir> <envelope.json|->   接收未确认操作（只缓存 pending；不代替 CAP 确认）\n\
\n\
lap sync 选项:\n\
  --state-dir <dir> --url <base> --token <t> [--tls-ca <pem>] [--tls-webpki-roots]\n\
";

pub fn run(args: &[String]) -> CliOutcome {
    let Some(command) = args.first() else {
        return invalid("用法：kitx lap init|status|elect|lease|recover|submit|sync [选项]");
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
        "status" => cmd_status(rest),
        "elect" => cmd_elect(rest),
        "lease" => cmd_lease(rest),
        "recover" => cmd_recover(rest),
        "submit" => cmd_submit(rest),
        "sync" => cmd_sync(rest),
        other => Err(format!("未知 lap 子命令：{other}")),
    };
    match result {
        Ok(value) => CliOutcome {
            exit_code: 0,
            stdout: format!("{}\n", wire::to_line(&value)),
            stderr: String::new(),
        },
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
    let store = LapStore::init(
        &state_dir,
        scope,
        &node_id,
        lap_id.as_deref(),
        term,
        config,
        replica,
    )
    .map_err(wire_message)?;
    Ok(store.status_json(now_or(now)))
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

// ---------------------------------------------------------------- elect

fn cmd_elect(args: &[String]) -> Result<JsonValue, String> {
    let mut state_dir: Option<PathBuf> = None;
    let mut term: Option<u64> = None;
    let mut members: Vec<String> = Vec::new();
    let mut preferences: BTreeMap<String, LapPreference> = BTreeMap::new();
    let mut revisions: BTreeMap<String, u64> = BTreeMap::new();
    let mut votes: Vec<(String, String)> = Vec::new();
    let mut quorum: Option<QuorumRule> = None;
    let mut lease_ttl: Option<i64> = None;
    let mut heartbeat: Option<i64> = None;
    let mut cooldown: Option<i64> = None;
    let mut grant_lease = false;
    let mut now: Option<i64> = None;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => index += 1,
            "--grant-lease" => {
                grant_lease = true;
                index += 1;
            }
            "--state-dir" => {
                state_dir = Some(PathBuf::from(next_value(args, &mut index, "--state-dir")?));
            }
            "--term" => {
                term = Some(parse_u64(
                    &next_value(args, &mut index, "--term")?,
                    "--term",
                )?);
            }
            "--members" => {
                let text = next_value(args, &mut index, "--members")?;
                for member in text.split(',') {
                    let member = member.trim();
                    if !member.is_empty() {
                        members.push(member.to_string());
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
                votes.push((voter.to_string(), candidate.to_string()));
            }
            "--preference" => {
                let text = next_value(args, &mut index, "--preference")?;
                let Some((node, preference)) = text.split_once('=') else {
                    return Err("--preference 形式为 <node=preferred|auto|disabled>".to_string());
                };
                preferences.insert(node.to_string(), parse_preference(preference)?);
            }
            "--candidate-revision" => {
                let text = next_value(args, &mut index, "--candidate-revision")?;
                let Some((node, revision)) = text.split_once('=') else {
                    return Err("--candidate-revision 形式为 <node=n>".to_string());
                };
                revisions.insert(
                    node.to_string(),
                    parse_u64(revision, "--candidate-revision")?,
                );
            }
            "--quorum" => {
                quorum = Some(parse_quorum(&next_value(args, &mut index, "--quorum")?)?);
            }
            "--lease-ttl-ms" => {
                lease_ttl = Some(parse_i64(
                    &next_value(args, &mut index, "--lease-ttl-ms")?,
                    "--lease-ttl-ms",
                )?);
            }
            "--heartbeat-ms" => {
                heartbeat = Some(parse_i64(
                    &next_value(args, &mut index, "--heartbeat-ms")?,
                    "--heartbeat-ms",
                )?);
            }
            "--cooldown-ms" => {
                cooldown = Some(parse_i64(
                    &next_value(args, &mut index, "--cooldown-ms")?,
                    "--cooldown-ms",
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
    if members.is_empty() {
        return Err("缺少 --members <a,b,c>（必须来自已验证成员）".to_string());
    }
    let now = now_or(now);
    let mut store = LapStore::load(&state_dir).map_err(wire_message)?;
    let mut config = store.state.config.clone();
    if let Some(value) = quorum {
        config.quorum_rule = value;
    }
    if let Some(value) = lease_ttl {
        config.lease_ttl_ms = value;
    }
    if let Some(value) = heartbeat {
        config.heartbeat_interval_ms = value;
    }
    if let Some(value) = cooldown {
        config.cooldown_ms = value;
    }
    let term = term.unwrap_or(store.state.cache.term() + 1);
    let scope = store.state.cache.scope().clone();
    let mut election = Election::new(scope, term, config.clone(), members.clone());
    for member in &members {
        let mut profile = CandidateProfile::new(member.clone());
        if let Some(preference) = preferences.get(member) {
            profile.preference = *preference;
        }
        profile.replica_revision =
            revisions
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
    for (voter, candidate) in &votes {
        election
            .cast_vote(voter, candidate, now)
            .map_err(|error| format!("vote {voter}->{candidate}: {error}"))?;
    }
    let granted = store
        .install_election(election, now, grant_lease)
        .map_err(wire_message)?;
    store.save().map_err(wire_message)?;
    let mut status = store.status_json(now);
    status = with_field(status, "leaseGranted", JsonValue::Bool(granted.is_some()));
    if let Some(lease) = granted {
        status = with_field(status, "grantedLeaseHolder", wire::string(&lease.holder));
    }
    Ok(status)
}

// ---------------------------------------------------------------- lease

fn cmd_lease(args: &[String]) -> Result<JsonValue, String> {
    let mut state_dir: Option<PathBuf> = None;
    let mut observe = false;
    let mut heartbeat = false;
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
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => index += 1,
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
    let mut sources: Vec<AccountReplica> = Vec::new();
    for path_text in &from_paths {
        let path = PathBuf::from(path_text);
        let source = load_lap_state_path(&path)?;
        sources.push(source.cache.replica().clone());
    }
    let term = term.unwrap_or(store.state.cache.term() + 1);
    store
        .recover_from_sources(&sources, term, now)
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
