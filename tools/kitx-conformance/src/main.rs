//! kitx-conformance: KitX M1 一致性运行器。
//!
//! 用法：
//!   kitx-conformance run --standard <dir> --adapter <command> [--filter <glob>]
//!                        [--out <file>] [--timeout-ms <n>] [--index]
//!
//! 运行器不做任何 KitX 语义判定：它只喂输入、收集 adapter 的 NDJSON 结论、按
//! expect 逐项比对、生成报告。协议见 standard/conformance/runner-contract.md。

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_standard::json::{parse_json, to_json_string, write_json, write_json_string, JsonValue, Number};

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

struct Options {
    standard: PathBuf,
    adapter: String,
    filter: Option<String>,
    out: Option<PathBuf>,
    timeout_ms: u64,
    index: bool,
}

fn usage() -> String {
    "kitx-conformance run --standard <dir> --adapter <command> [--filter <glob>] [--out <file>] [--timeout-ms <n>] [--index]".to_string()
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    if args.is_empty() {
        return Err(usage());
    }
    if args[0] != "run" {
        return Err(format!("unknown subcommand '{}'; expected 'run'", args[0]));
    }
    let mut standard: Option<PathBuf> = None;
    let mut adapter: Option<String> = None;
    let mut filter: Option<String> = None;
    let mut out: Option<PathBuf> = None;
    let mut timeout_ms: u64 = 2000;
    let mut index = false;

    let mut i = 1usize;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--standard" => {
                i += 1;
                if i >= args.len() {
                    return Err("--standard requires a directory".to_string());
                }
                standard = Some(PathBuf::from(&args[i]));
            }
            "--adapter" => {
                i += 1;
                if i >= args.len() {
                    return Err("--adapter requires a command".to_string());
                }
                adapter = Some(args[i].clone());
            }
            "--filter" => {
                i += 1;
                if i >= args.len() {
                    return Err("--filter requires a glob".to_string());
                }
                filter = Some(args[i].clone());
            }
            "--out" => {
                i += 1;
                if i >= args.len() {
                    return Err("--out requires a file path".to_string());
                }
                out = Some(PathBuf::from(&args[i]));
            }
            "--timeout-ms" => {
                i += 1;
                if i >= args.len() {
                    return Err("--timeout-ms requires a number".to_string());
                }
                timeout_ms = args[i]
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --timeout-ms value: {}", args[i]))?;
                if timeout_ms == 0 {
                    return Err("--timeout-ms must be > 0".to_string());
                }
            }
            "--index" => {
                index = true;
            }
            other => return Err(format!("unknown option: {}", other)),
        }
        i += 1;
    }

    let standard = standard.ok_or_else(|| "--standard is required".to_string())?;
    let adapter = adapter.ok_or_else(|| "--adapter is required".to_string())?;
    Ok(Options {
        standard,
        adapter,
        filter,
        out,
        timeout_ms,
        index,
    })
}

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Case {
    id: String,
    kind: String,
    subject: String,
    input: JsonValue,
    expect: JsonValue,
    type_expr: Option<JsonValue>,
    platforms: Option<Vec<String>>,
    retired: bool,
    file_name: String,
    extra_capability: Option<JsonValue>,
    extra_major: Option<JsonValue>,
}

fn parse_case(text: &str, file_name: &str) -> Result<Case, String> {
    let v = parse_json(text).map_err(|e| format!("{}: invalid JSON: {}", file_name, e.to_string()))?;
    let id = v
        .lookup("id")
        .and_then(|x| x.as_str())
        .ok_or_else(|| format!("{}: missing id", file_name))?
        .to_string();
    let kind = v
        .lookup("kind")
        .and_then(|x| x.as_str())
        .ok_or_else(|| format!("{}: missing kind", file_name))?
        .to_string();
    let subject = v
        .lookup("subject")
        .and_then(|x| x.as_str())
        .ok_or_else(|| format!("{}: missing subject", file_name))?
        .to_string();
    let input = v
        .lookup("input")
        .cloned()
        .ok_or_else(|| format!("{}: missing input", file_name))?;
    if input.as_object().is_none() {
        return Err(format!("{}: input must be an object", file_name));
    }
    let expect = v
        .lookup("expect")
        .cloned()
        .ok_or_else(|| format!("{}: missing expect", file_name))?;
    if expect.as_object().is_none() || expect.lookup("accepted").and_then(|x| x.as_bool()).is_none() {
        return Err(format!("{}: expect.accepted must be a boolean", file_name));
    }
    let platforms = match v.lookup("platforms") {
        Some(p) => {
            let arr = p
                .as_array()
                .ok_or_else(|| format!("{}: platforms must be an array", file_name))?;
            let mut out = Vec::new();
            for x in arr.iter() {
                if let Some(s) = x.as_str() {
                    out.push(s.to_string());
                }
            }
            Some(out)
        }
        None => None,
    };
    let retired = v.lookup("retired").and_then(|x| x.as_bool()).unwrap_or(false);

    let mut variant_kinds = 0usize;
    if v.lookup("input").and_then(|i| i.lookup("value")).is_some() {
        variant_kinds += 1;
    }
    if v.lookup("input").and_then(|i| i.lookup("text")).is_some() {
        variant_kinds += 1;
    }
    if v.lookup("input").and_then(|i| i.lookup("ref")).is_some() {
        variant_kinds += 1;
    }
    if variant_kinds != 1 {
        return Err(format!(
            "{}: input must contain exactly one of value/text/ref",
            file_name
        ));
    }

    Ok(Case {
        id,
        kind,
        subject,
        input,
        expect,
        type_expr: v.lookup("type").cloned(),
        platforms,
        retired,
        file_name: file_name.to_string(),
        extra_capability: v.lookup("capability").cloned(),
        extra_major: v.lookup("major").cloned(),
    })
}

fn load_cases(standard: &Path) -> Result<Vec<Case>, String> {
    let dir = standard.join("conformance").join("cases");
    let rd = fs::read_dir(&dir).map_err(|e| format!("cannot read {}: {}", dir.display(), e))?;
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|e| format!("cannot list cases: {}", e))?;
        let p = entry.path();
        if p.extension().and_then(|x| x.to_str()) == Some("json") {
            if let Some(name) = p.file_name().and_then(|x| x.to_str()) {
                files.push((name.to_string(), p));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut cases = Vec::new();
    for (name, path) in files {
        let text = fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
        cases.push(parse_case(&text, &name)?);
    }
    Ok(cases)
}

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

fn jstr(s: &str) -> JsonValue {
    JsonValue::String(s.to_string())
}

fn jnum(n: usize) -> JsonValue {
    JsonValue::Number(Number::new(n.to_string()))
}

fn jobj(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

/// glob：* 匹配任意序列（可跨 /），? 匹配任意单字符。
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut pi = 0usize;
    let mut ti = 0usize;
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn split_shell_words(s: &str) -> Result<Vec<String>, String> {
    let chars: Vec<char> = s.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' && q == '"' && i + 1 < chars.len() && (chars[i + 1] == '"' || chars[i + 1] == '\\') {
                    i += 1;
                    cur.push(chars[i]);
                } else {
                    cur.push(c);
                }
            }
            None => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                    in_word = true;
                } else if c == '\\' && i + 1 < chars.len() && (chars[i + 1].is_whitespace() || chars[i + 1] == '"' || chars[i + 1] == '\'') {
                    i += 1;
                    cur.push(chars[i]);
                    in_word = true;
                } else if c.is_whitespace() {
                    if in_word {
                        words.push(std::mem::take(&mut cur));
                        in_word = false;
                    }
                } else {
                    cur.push(c);
                    in_word = true;
                }
            }
        }
        i += 1;
    }
    if quote.is_some() {
        return Err("unterminated quote in --adapter".to_string());
    }
    if in_word {
        words.push(cur);
    }
    if words.is_empty() {
        return Err("empty --adapter command".to_string());
    }
    Ok(words)
}

fn rfc3339_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, m, d, hh, mm, ss)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

fn platform_string() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn pretty_json(v: &JsonValue) -> String {
    let mut out = String::new();
    write_pretty(v, 0, &mut out);
    out
}

fn write_pretty(v: &JsonValue, indent: usize, out: &mut String) {
    match v {
        JsonValue::Object(pairs) => {
            if pairs.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (i, (k, val)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                for _ in 0..indent + 2 {
                    out.push(' ');
                }
                write_json_string(k, out);
                out.push_str(": ");
                write_pretty(val, indent + 2, out);
            }
            out.push('\n');
            for _ in 0..indent {
                out.push(' ');
            }
            out.push('}');
        }
        JsonValue::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                for _ in 0..indent + 2 {
                    out.push(' ');
                }
                write_pretty(item, indent + 2, out);
            }
            out.push('\n');
            for _ in 0..indent {
                out.push(' ');
            }
            out.push(']');
        }
        other => write_json(other, out),
    }
}

// ---------------------------------------------------------------------------
// adapter 请求
// ---------------------------------------------------------------------------

fn build_input_json(case: &Case, standard: &Path) -> Result<JsonValue, String> {
    let input = &case.input;
    if let Some(v) = input.lookup("value") {
        return Ok(jobj(vec![
            ("kind", jstr("value")),
            ("value", v.clone()),
        ]));
    }
    if let Some(t) = input.lookup("text").and_then(|x| x.as_str()) {
        return Ok(jobj(vec![
            ("kind", jstr("text")),
            ("text", JsonValue::String(t.to_string())),
        ]));
    }
    if let Some(r) = input.lookup("ref").and_then(|x| x.as_str()) {
        let p = standard.join(r);
        let text = fs::read_to_string(&p).map_err(|e| {
            format!(
                "case {}: cannot read input.ref {}: {}",
                case.id,
                p.display(),
                e
            )
        })?;
        return Ok(jobj(vec![
            ("kind", jstr("text")),
            ("text", JsonValue::String(text)),
        ]));
    }
    Err(format!("case {}: input must contain value/text/ref", case.id))
}

fn build_request_line(case: &Case, standard: &Path) -> Result<String, String> {
    let input_json = build_input_json(case, standard)?;
    let mut pairs: Vec<(String, JsonValue)> = vec![
        ("caseId".to_string(), JsonValue::String(case.id.clone())),
        ("subject".to_string(), JsonValue::String(case.subject.clone())),
        ("input".to_string(), input_json),
    ];
    if let Some(t) = &case.type_expr {
        pairs.push(("type".to_string(), t.clone()));
    }
    if let Some(c) = &case.extra_capability {
        pairs.push(("capability".to_string(), c.clone()));
    }
    if let Some(m) = &case.extra_major {
        pairs.push(("major".to_string(), m.clone()));
    }
    let msg = JsonValue::Object(pairs);
    Ok(to_json_string(&msg))
}

// ---------------------------------------------------------------------------
// 运行
// ---------------------------------------------------------------------------

struct Observed {
    raw: JsonValue,
    accepted: Option<bool>,
    code: Option<String>,
    reason: Option<String>,
    canonical: Option<String>,
    digest: Option<String>,
}

impl Observed {
    fn from_json(v: &JsonValue) -> Observed {
        Observed {
            raw: v.clone(),
            accepted: v.lookup("accepted").and_then(|x| x.as_bool()),
            code: v.lookup("code").and_then(|x| x.as_str()).map(|s| s.to_string()),
            reason: v.lookup("reason").and_then(|x| x.as_str()).map(|s| s.to_string()),
            canonical: v
                .lookup("canonical")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string()),
            digest: v.lookup("digest").and_then(|x| x.as_str()).map(|s| s.to_string()),
        }
    }
}

struct CaseRun {
    case: Case,
    request_line: Option<String>,
    skip_reason: Option<&'static str>,
    observed: Option<Observed>,
    transport_failure: Option<&'static str>,
}

fn observed_report(run: &CaseRun) -> JsonValue {
    if let Some(obs) = &run.observed {
        if let Some(pairs) = obs.raw.as_object() {
            let filtered: Vec<(String, JsonValue)> = pairs
                .iter()
                .filter(|(k, _)| k.as_str() != "caseId")
                .cloned()
                .collect();
            return JsonValue::Object(filtered);
        }
        return obs.raw.clone();
    }
    let label = run.transport_failure.unwrap_or("no_response");
    jobj(vec![("error", jstr(label))])
}

/// Ok(observed) => pass；Err(detail) => fail。
fn judge(run: &CaseRun) -> Result<JsonValue, String> {
    let obs = match &run.observed {
        Some(o) => o,
        None => return Err(run.transport_failure.unwrap_or("no_response").to_string()),
    };
    let accepted = match obs.accepted {
        Some(b) => b,
        None => return Err("malformed_response: accepted must be a boolean".to_string()),
    };
    let expect = &run.case.expect;
    let expected_accepted = expect
        .lookup("accepted")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    if accepted != expected_accepted {
        return Err(format!(
            "accepted mismatch: expected {}, got {}",
            expected_accepted, accepted
        ));
    }
    if !accepted {
        let expected_code = expect
            .lookup("code")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        match &obs.code {
            Some(c) if c == expected_code => {}
            Some(c) => return Err(format!("code mismatch: expected {}, got {}", expected_code, c)),
            None => return Err("accepted=false but code is missing".to_string()),
        }
    }
    if let Some(er) = expect.lookup("reason").and_then(|x| x.as_str()) {
        if obs.reason.as_deref() != Some(er) {
            return Err(format!(
                "reason mismatch: expected {}, got {:?}",
                er, obs.reason
            ));
        }
    }
    if let Some(ec) = expect.lookup("canonical").and_then(|x| x.as_str()) {
        match &obs.canonical {
            Some(c) if c == ec => {}
            Some(_) => return Err("canonical mismatch".to_string()),
            None => return Err("missing canonical".to_string()),
        }
    }
    if let Some(ed) = expect.lookup("digest").and_then(|x| x.as_str()) {
        match &obs.digest {
            Some(d) if d == ed => {}
            Some(_) => return Err("digest mismatch".to_string()),
            None => return Err("missing digest".to_string()),
        }
    }
    // 适配器必填输出义务（runner-contract §3）：accepted 后 encoding/digest 必须有 canonical；
    // digest 主题还必须有 digest。
    if accepted {
        if (run.case.subject == "encoding" || run.case.subject == "digest") && obs.canonical.is_none() {
            return Err("accepted but required canonical is missing".to_string());
        }
        if run.case.subject == "digest" && obs.digest.is_none() {
            return Err("accepted but required digest is missing".to_string());
        }
    }
    Ok(observed_report(run))
}

fn read_standard_version(standard: &Path) -> Result<String, String> {
    let vp = standard.join("VERSION.json");
    let text = fs::read_to_string(&vp).map_err(|e| format!("cannot read {}: {}", vp.display(), e))?;
    let v = parse_json(&text).map_err(|e| format!("{}: invalid JSON: {}", vp.display(), e.to_string()))?;
    v.lookup("standard")
        .and_then(|s| s.lookup("version"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| format!("{}: missing standard.version", vp.display()))
}

fn wait_child_with_timeout(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(_) => return false,
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

fn run(opts: Options) -> i32 {
    // 1. 标准版本
    let standard_version = match read_standard_version(&opts.standard) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("kitx-conformance: {}", e);
            return 2;
        }
    };
    // 2. 用例
    let all_cases = match load_cases(&opts.standard) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("kitx-conformance: {}", e);
            return 2;
        }
    };
    let current_os = std::env::consts::OS;

    let started_at = rfc3339_now();
    let mut runs: Vec<CaseRun> = Vec::new();
    for case in all_cases.iter() {
        if case.retired {
            continue;
        }
        if let Some(f) = &opts.filter {
            if !glob_match(f, &case.id) {
                continue;
            }
        }
        let skip_platform = match &case.platforms {
            Some(plist) => !plist.iter().any(|x| x == current_os),
            None => false,
        };
        if skip_platform {
            runs.push(CaseRun {
                case: case.clone(),
                request_line: None,
                skip_reason: Some("platform"),
                observed: None,
                transport_failure: None,
            });
            continue;
        }
        let line = match build_request_line(case, &opts.standard) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("kitx-conformance: {}", e);
                return 2;
            }
        };
        runs.push(CaseRun {
            case: case.clone(),
            request_line: Some(line),
            skip_reason: None,
            observed: None,
            transport_failure: None,
        });
    }

    let request_lines: Vec<String> = runs
        .iter()
        .filter_map(|r| r.request_line.clone())
        .collect();
    let n_requests = request_lines.len();

    // 3. 启动 adapter（一次，全部用例共用）
    if n_requests > 0 {
        let words = match split_shell_words(&opts.adapter) {
            Ok(w) => w,
            Err(e) => {
                eprintln!("kitx-conformance: {}", e);
                return 2;
            }
        };
        let program = &words[0];
        let args = &words[1..];
        let is_batch = {
            let lower = program.to_ascii_lowercase();
            lower.ends_with(".bat") || lower.ends_with(".cmd")
        };

        let mut cmd = if is_batch {
            #[cfg(windows)]
            {
                let mut c = Command::new("cmd");
                c.arg("/C").arg(program).args(args);
                c
            }
            #[cfg(not(windows))]
            {
                Command::new(program)
            }
        } else {
            Command::new(program)
        };
        if !is_batch {
            cmd.args(args);
        }

        let abs_standard = fs::canonicalize(&opts.standard).unwrap_or_else(|_| opts.standard.clone());
        cmd.env("KITX_STANDARD", &abs_standard);
        cmd.env("KITX_STANDARD_DIR", &abs_standard);
        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::inherit());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                eprintln!(
                    "kitx-conformance: cannot start adapter '{}': {}",
                    opts.adapter, e
                );
                return 2;
            }
        };

        let stdin = match child.stdin.take() {
            Some(s) => s,
            None => {
                eprintln!("kitx-conformance: adapter stdin unavailable");
                let _ = child.kill();
                return 2;
            }
        };
        let stdout = match child.stdout.take() {
            Some(s) => s,
            None => {
                eprintln!("kitx-conformance: adapter stdout unavailable");
                let _ = child.kill();
                return 2;
            }
        };

        let (tx, rx) = mpsc::channel::<String>();
        let reader_handle = thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(l) => {
                        if tx.send(l).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        let mut index_map: HashMap<String, usize> = HashMap::new();
        for (i, r) in runs.iter().enumerate() {
            if r.request_line.is_some() {
                index_map.insert(r.case.id.clone(), i);
            }
        }

        let writer_handle = thread::spawn(move || {
            let mut stdin = stdin;
            for l in request_lines.iter() {
                if writeln!(stdin, "{}", l).is_err() {
                    break;
                }
            }
            let _ = stdin.flush();
            // stdin 在此 drop -> adapter 看到 EOF
        });

        let deadline = Instant::now() + Duration::from_millis(opts.timeout_ms);
        let mut pending = n_requests;
        let mut fatal: Option<String> = None;
        let mut disconnected = false;

        while pending > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.duration_since(now);
            match rx.recv_timeout(remaining) {
                Ok(line) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let v = match parse_json(trimmed) {
                        Ok(v) => v,
                        Err(e) => {
                            fatal = Some(format!(
                                "adapter emitted invalid JSON on stdout: {}",
                                e.to_string()
                            ));
                            break;
                        }
                    };
                    let cid = match v.lookup("caseId").and_then(|x| x.as_str()) {
                        Some(s) => s.to_string(),
                        None => {
                            fatal = Some("adapter response is missing caseId".to_string());
                            break;
                        }
                    };
                    let idx = match index_map.get(&cid) {
                        Some(i) => *i,
                        None => {
                            fatal = Some(format!("adapter response for unknown caseId: {}", cid));
                            break;
                        }
                    };
                    if runs[idx].observed.is_some() {
                        fatal = Some(format!("adapter answered caseId twice: {}", cid));
                        break;
                    }
                    runs[idx].observed = Some(Observed::from_json(&v));
                    pending -= 1;
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }

        drop(rx);
        let _ = writer_handle.join();
        let exited = wait_child_with_timeout(&mut child, Duration::from_millis(1000));
        if !exited {
            eprintln!("kitx-conformance: adapter did not exit after stdin EOF; killed it");
        }
        let _ = reader_handle.join();

        if let Some(msg) = fatal {
            eprintln!("kitx-conformance: {}", msg);
            return 2;
        }

        // 未回复的用例：超时或 adapter 先退出
        for r in runs.iter_mut() {
            if r.request_line.is_some() && r.observed.is_none() {
                r.transport_failure = Some(if disconnected { "adapter_exited" } else { "timeout" });
            }
        }
    }

    // 4. 判定 + 报告
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut skipped = 0usize;
    let mut report_cases: Vec<JsonValue> = Vec::new();

    for r in runs.iter() {
        let mut pairs: Vec<(String, JsonValue)> = Vec::new();
        pairs.push(("id".to_string(), JsonValue::String(r.case.id.clone())));
        pairs.push(("kind".to_string(), JsonValue::String(r.case.kind.clone())));
        pairs.push(("subject".to_string(), JsonValue::String(r.case.subject.clone())));

        if let Some(reason) = r.skip_reason {
            skipped += 1;
            pairs.push(("result".to_string(), jstr("skip")));
            pairs.push(("reason".to_string(), jstr(reason)));
            report_cases.push(JsonValue::Object(pairs));
            continue;
        }
        match judge(r) {
            Ok(observed) => {
                passed += 1;
                pairs.push(("result".to_string(), jstr("pass")));
                pairs.push(("observed".to_string(), observed));
            }
            Err(why) => {
                failed += 1;
                pairs.push(("result".to_string(), jstr("fail")));
                pairs.push(("observed".to_string(), observed_report(r)));
                pairs.push(("expected".to_string(), r.case.expect.clone()));
                pairs.push(("detail".to_string(), jstr(&why)));
            }
        }
        report_cases.push(JsonValue::Object(pairs));
    }

    let total = runs.len();
    let summary = jobj(vec![
        ("total", jnum(total)),
        ("passed", jnum(passed)),
        ("failed", jnum(failed)),
        ("skipped", jnum(skipped)),
    ]);
    let report = jobj(vec![
        ("schema", jstr("kitx.conformance-report/1")),
        ("standardVersion", JsonValue::String(standard_version.clone())),
        ("adapter", JsonValue::String(opts.adapter.clone())),
        ("platform", JsonValue::String(platform_string())),
        ("startedAt", JsonValue::String(started_at)),
        ("summary", summary),
        ("cases", JsonValue::Array(report_cases)),
    ]);
    let text = pretty_json(&report);

    println!("{}", text);
    if let Some(out) = &opts.out {
        let body = format!("{}\n", text);
        if let Err(e) = fs::write(out, body) {
            eprintln!("kitx-conformance: cannot write {}: {}", out.display(), e);
            return 2;
        }
    }
    eprintln!(
        "kitx-conformance: total={} passed={} failed={} skipped={}",
        total, passed, failed, skipped
    );

    // 5. --index：写 <standard>/conformance/index.json（仅显式请求时）
    if opts.index {
        if let Err(e) = write_index(&opts.standard, &standard_version) {
            eprintln!("kitx-conformance: --index failed: {}", e);
            return 2;
        }
    }

    if failed == 0 {
        0
    } else {
        1
    }
}

fn write_index(standard: &Path, version: &str) -> Result<(), String> {
    let all = load_cases(standard)?;
    let mut items: Vec<JsonValue> = Vec::new();
    for c in all.iter() {
        let mut pairs: Vec<(String, JsonValue)> = vec![
            ("id".to_string(), JsonValue::String(c.id.clone())),
            ("kind".to_string(), JsonValue::String(c.kind.clone())),
            ("subject".to_string(), JsonValue::String(c.subject.clone())),
            ("file".to_string(), JsonValue::String(format!("cases/{}", c.file_name))),
        ];
        if let Some(p) = &c.platforms {
            pairs.push((
                "platforms".to_string(),
                JsonValue::Array(p.iter().map(|s| JsonValue::String(s.clone())).collect()),
            ));
        }
        if c.retired {
            pairs.push(("retired".to_string(), JsonValue::Bool(true)));
        }
        items.push(JsonValue::Object(pairs));
    }
    let index = jobj(vec![
        ("schema", jstr("kitx.conformance-index/1")),
        ("standardVersion", JsonValue::String(version.to_string())),
        ("generatedAt", JsonValue::String(rfc3339_now())),
        ("total", jnum(items.len())),
        ("cases", JsonValue::Array(items)),
    ]);
    let path = standard.join("conformance").join("index.json");
    let body = format!("{}\n", pretty_json(&index));
    fs::write(&path, body).map_err(|e| format!("cannot write {}: {}", path.display(), e))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        println!("{}", usage());
        std::process::exit(if args.is_empty() { 2 } else { 0 });
    }
    if args[0] == "--version" {
        println!("kitx-conformance {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let opts = match parse_args(&args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("kitx-conformance: {}", e);
            eprintln!("{}", usage());
            std::process::exit(2);
        }
    };
    let code = run(opts);
    std::process::exit(code);
}
