//! kitx-pack · KitX M2 最小 KXP v2 安装 CLI（标准库手写参数解析）。
//!
//! 子命令：install / verify / list / remove。--json 输出与 `PackageStore` 的 to_json_value 同形，
//! 可直接被 CLI/Node 的 package.* 入口复用。

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use kitx_packages::jsonutil::{bool_value, object};
use kitx_packages::{PackageError, PackageStore, RevocationList, SignaturePolicy, TrustedKeySet};

fn usage() -> String {
    let lines = [
        "kitx-pack · KitX M2 KXP v2 安装 CLI",
        "",
        "用法:",
        "  kitx-pack install <archive.kxp> --store <dir> [--standard <dir>] [--trusted-keys <file>] [--revocation-list <file>] [--require-signature] [--json]",
        "  kitx-pack verify  <archive.kxp> [--standard <dir>] [--trusted-keys <file>] [--revocation-list <file>] [--json]",
        "  kitx-pack list    --store <dir> [--json]",
        "  kitx-pack remove  <packageId> <version> --store <dir> [--digest <sha256:...>] [--json]",
        "  kitx-pack --help",
        "",
        "说明:",
        "  --standard 缺省取环境变量 KITX_STANDARD，否则 ./standard（读取 VERSION.json 与 samples/contracts）。",
        "  --trusted-keys 显式信任密钥文件（schema kitx.trusted-keys/1，ed25519 publicKey 为无填充 base64url）；缺省不信任任何 key。",
        "  --require-signature 要求至少一条签名由 trusted key 验签通过；未通过则拒装（exit 8）。缺省 AllowUnsigned。",
        "  --revocation-list 显式 operator 本地吊销快照（kitx.revocation-list/1）；缺省 not-checked（不是 NotRevoked）。",
        "  --json 成功时 stdout 输出结果 JSON；失败时 stdout 输出 {ok:false,error:...}。",
        "",
        "退出码: 0 成功；2 用法或无效包；4 版本不支持；5 摘要不符/冲突；8 需要签名；9 未找到；70 I/O。",
    ];
    lines.join("\n")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(run(args));
}

fn run(args: Vec<String>) -> i32 {
    if args.is_empty() {
        println!("{}", usage());
        return 0;
    }
    let rest = &args[1..];
    match args[0].as_str() {
        "--help" | "-h" | "help" => {
            println!("{}", usage());
            0
        }
        "install" => run_install(rest),
        "verify" => run_verify(rest),
        "list" => run_list(rest),
        "remove" => run_remove(rest),
        other => usage_failure(&format!("unknown subcommand: {}", other)),
    }
}

fn usage_failure(message: &str) -> i32 {
    eprintln!("kitx-pack: {}", message);
    eprintln!("run `kitx-pack --help` for usage");
    2
}

fn exit_code(error: &PackageError) -> i32 {
    match error.code {
        "lifecycle.package_invalid" => 2,
        "lifecycle.package_unsupported_version" => 4,
        "lifecycle.package_digest_mismatch" => 5,
        "lifecycle.package_conflict" => 5,
        "lifecycle.package_signature_required" => 8,
        "lifecycle.package_not_found" => 9,
        "lifecycle.package_io_error" => 70,
        _ => 5,
    }
}

fn emit_error(as_json: bool, error: &PackageError) -> i32 {
    if as_json {
        let value = object(vec![
            ("ok", bool_value(false)),
            ("error", error.to_json_value()),
        ]);
        println!("{}", kitx_standard::json::to_json_string(&value));
    } else {
        eprintln!("error: {}", error);
    }
    exit_code(error)
}

fn default_standard() -> PathBuf {
    match std::env::var("KITX_STANDARD") {
        Ok(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from("standard"),
    }
}

fn run_install(rest: &[String]) -> i32 {
    let mut positional: Vec<String> = Vec::new();
    let mut store_dir: Option<PathBuf> = None;
    let mut standard_dir: Option<PathBuf> = None;
    let mut trusted_keys_path: Option<PathBuf> = None;
    let mut revocation_list_path: Option<PathBuf> = None;
    let mut as_json = false;
    let mut require_signature = false;
    let mut index = 0usize;
    while index < rest.len() {
        match rest[index].as_str() {
            "--help" | "-h" => {
                println!("{}", usage());
                return 0;
            }
            "--json" => {
                as_json = true;
                index += 1;
            }
            "--require-signature" => {
                require_signature = true;
                index += 1;
            }
            "--store" => {
                if index + 1 >= rest.len() {
                    return usage_failure("--store requires a value");
                }
                store_dir = Some(PathBuf::from(&rest[index + 1]));
                index += 2;
            }
            "--standard" => {
                if index + 1 >= rest.len() {
                    return usage_failure("--standard requires a value");
                }
                standard_dir = Some(PathBuf::from(&rest[index + 1]));
                index += 2;
            }
            "--trusted-keys" => {
                if index + 1 >= rest.len() {
                    return usage_failure("--trusted-keys requires a value");
                }
                trusted_keys_path = Some(PathBuf::from(&rest[index + 1]));
                index += 2;
            }
            "--revocation-list" => {
                if index + 1 >= rest.len() {
                    return usage_failure("--revocation-list requires a value");
                }
                revocation_list_path = Some(PathBuf::from(&rest[index + 1]));
                index += 2;
            }
            other if other.starts_with("--") => {
                return usage_failure(&format!("unknown option: {}", other));
            }
            other => {
                positional.push(other.to_string());
                index += 1;
            }
        }
    }
    if positional.len() != 1 {
        return usage_failure("install requires exactly one <archive.kxp> argument");
    }
    let store_dir = match store_dir {
        Some(value) => value,
        None => return usage_failure("install requires --store <dir>"),
    };
    let standard_dir = standard_dir.unwrap_or_else(default_standard);
    let mut store = match PackageStore::open(store_dir.as_path(), standard_dir.as_path()) {
        Ok(value) => value,
        Err(error) => return emit_error(as_json, &error),
    };
    if require_signature {
        store = store.with_signature_policy(SignaturePolicy::RequireSignature);
    }
    if let Some(path) = &trusted_keys_path {
        match TrustedKeySet::from_file(path) {
            Ok(keys) => store = store.with_trusted_keys(keys),
            Err(error) => return emit_error(as_json, &error),
        }
    }
    if let Some(path) = &revocation_list_path {
        match RevocationList::from_file(path) {
            Ok(list) => store = store.with_revocation_list(list),
            Err(error) => return emit_error(as_json, &error),
        }
    }
    match store.install_path(Path::new(&positional[0])) {
        Ok(result) => {
            if as_json {
                println!("{}", result.to_json_string());
            } else {
                let state = if result.already_installed {
                    "already installed"
                } else {
                    "new"
                };
                println!(
                    "installed {} {} ({})",
                    result.package_id, result.version, state
                );
                println!("  manifestDigest: {}", result.manifest_digest);
                println!("  packageDigest:  {}", result.package_digest);
                println!("  installDir:     {}", result.install_dir.display());
                for provider in &result.providers {
                    let capabilities: Vec<String> = provider
                        .capabilities
                        .iter()
                        .map(|capability| capability.id())
                        .collect();
                    println!(
                        "  provider:       {} {} [{}]",
                        provider.id,
                        provider.version,
                        capabilities.join(", ")
                    );
                }
                println!(
                    "  signature:      {} (verified={})",
                    result.signature.status, result.signature.verified
                );
                if let Some(key_id) = &result.signature.key_id {
                    println!("  signatureKeyId: {}", key_id);
                }
                println!("  revocation:     {}", result.revocation.status);
                if let Some(source) = &result.revocation.source {
                    println!("  revocationSource: {}", source);
                }
                if let Some(detail) = &result.revocation.detail {
                    println!("  revocationDetail: {}", detail);
                }
                for warning in &result.warnings {
                    println!("  warning:        {}", warning);
                }
            }
            0
        }
        Err(error) => emit_error(as_json, &error),
    }
}

fn run_verify(rest: &[String]) -> i32 {
    let mut positional: Vec<String> = Vec::new();
    let mut standard_dir: Option<PathBuf> = None;
    let mut trusted_keys_path: Option<PathBuf> = None;
    let mut revocation_list_path: Option<PathBuf> = None;
    let mut as_json = false;
    let mut index = 0usize;
    while index < rest.len() {
        match rest[index].as_str() {
            "--help" | "-h" => {
                println!("{}", usage());
                return 0;
            }
            "--json" => {
                as_json = true;
                index += 1;
            }
            "--standard" => {
                if index + 1 >= rest.len() {
                    return usage_failure("--standard requires a value");
                }
                standard_dir = Some(PathBuf::from(&rest[index + 1]));
                index += 2;
            }
            "--trusted-keys" => {
                if index + 1 >= rest.len() {
                    return usage_failure("--trusted-keys requires a value");
                }
                trusted_keys_path = Some(PathBuf::from(&rest[index + 1]));
                index += 2;
            }
            "--revocation-list" => {
                if index + 1 >= rest.len() {
                    return usage_failure("--revocation-list requires a value");
                }
                revocation_list_path = Some(PathBuf::from(&rest[index + 1]));
                index += 2;
            }
            other if other.starts_with("--") => {
                return usage_failure(&format!("unknown option: {}", other));
            }
            other => {
                positional.push(other.to_string());
                index += 1;
            }
        }
    }
    if positional.len() != 1 {
        return usage_failure("verify requires exactly one <archive.kxp> argument");
    }
    let standard_dir = standard_dir.unwrap_or_else(default_standard);
    let mut store = match PackageStore::open_store(".").with_standard(standard_dir.as_path()) {
        Ok(value) => value,
        Err(error) => return emit_error(as_json, &error),
    };
    if let Some(path) = &trusted_keys_path {
        match TrustedKeySet::from_file(path) {
            Ok(keys) => store = store.with_trusted_keys(keys),
            Err(error) => return emit_error(as_json, &error),
        }
    }
    if let Some(path) = &revocation_list_path {
        match RevocationList::from_file(path) {
            Ok(list) => store = store.with_revocation_list(list),
            Err(error) => return emit_error(as_json, &error),
        }
    }
    let archive_bytes = match read_archive(Path::new(&positional[0])) {
        Ok(bytes) => bytes,
        Err(error) => return emit_error(as_json, &error),
    };
    match store.verify_bytes(&archive_bytes) {
        Ok(verified) => {
            if as_json {
                println!(
                    "{}",
                    kitx_standard::json::to_json_string(&verified.to_json_value())
                );
            } else {
                println!("verified {} {}", verified.package_id, verified.version);
                println!("  manifestDigest: {}", verified.manifest_digest);
                println!("  packageDigest:  {}", verified.package_digest);
                for provider in &verified.providers {
                    println!("  provider:       {} {}", provider.id, provider.version);
                }
                println!(
                    "  signature:      {} (verified={})",
                    verified.signature.status, verified.signature.verified
                );
                if let Some(key_id) = &verified.signature.key_id {
                    println!("  signatureKeyId: {}", key_id);
                }
                println!("  revocation:     {}", verified.revocation.status);
                if let Some(source) = &verified.revocation.source {
                    println!("  revocationSource: {}", source);
                }
                if let Some(detail) = &verified.revocation.detail {
                    println!("  revocationDetail: {}", detail);
                }
                for warning in &verified.warnings {
                    println!("  warning:        {}", warning);
                }
            }
            0
        }
        Err(error) => emit_error(as_json, &error),
    }
}

fn read_archive(path: &Path) -> Result<Vec<u8>, PackageError> {
    let metadata = std::fs::metadata(path)?;
    if metadata.len() > 32 * 1024 * 1024 {
        return Err(PackageError::invalid(
            "limit_exceeded",
            "archive exceeds the size limit",
        ));
    }
    std::fs::read(path).map_err(PackageError::io)
}

fn run_list(rest: &[String]) -> i32 {
    let mut store_dir: Option<PathBuf> = None;
    let mut as_json = false;
    let mut index = 0usize;
    while index < rest.len() {
        match rest[index].as_str() {
            "--help" | "-h" => {
                println!("{}", usage());
                return 0;
            }
            "--json" => {
                as_json = true;
                index += 1;
            }
            "--store" => {
                if index + 1 >= rest.len() {
                    return usage_failure("--store requires a value");
                }
                store_dir = Some(PathBuf::from(&rest[index + 1]));
                index += 2;
            }
            other => return usage_failure(&format!("unknown option: {}", other)),
        }
    }
    let store_dir = match store_dir {
        Some(value) => value,
        None => return usage_failure("list requires --store <dir>"),
    };
    let store = PackageStore::open_store(store_dir.as_path());
    match store.list() {
        Ok(packages) => {
            if as_json {
                let items: Vec<kitx_standard::json::JsonValue> = packages
                    .iter()
                    .map(|package| package.to_json_value())
                    .collect();
                let payload = object(vec![(
                    "packages",
                    kitx_standard::json::JsonValue::Array(items),
                )]);
                println!("{}", kitx_standard::json::to_json_string(&payload));
            } else if packages.is_empty() {
                println!("no packages installed");
            } else {
                for package in &packages {
                    let providers: Vec<String> = package
                        .providers
                        .iter()
                        .map(|provider| format!("{} {}", provider.id, provider.version))
                        .collect();
                    println!(
                        "{} {} {} [{}]",
                        package.package_id,
                        package.version,
                        package.manifest_digest,
                        providers.join(", ")
                    );
                }
            }
            0
        }
        Err(error) => emit_error(as_json, &error),
    }
}

fn run_remove(rest: &[String]) -> i32 {
    let mut positional: Vec<String> = Vec::new();
    let mut store_dir: Option<PathBuf> = None;
    let mut digest: Option<String> = None;
    let mut as_json = false;
    let mut index = 0usize;
    while index < rest.len() {
        match rest[index].as_str() {
            "--help" | "-h" => {
                println!("{}", usage());
                return 0;
            }
            "--json" => {
                as_json = true;
                index += 1;
            }
            "--store" => {
                if index + 1 >= rest.len() {
                    return usage_failure("--store requires a value");
                }
                store_dir = Some(PathBuf::from(&rest[index + 1]));
                index += 2;
            }
            "--digest" => {
                if index + 1 >= rest.len() {
                    return usage_failure("--digest requires a value");
                }
                digest = Some(rest[index + 1].clone());
                index += 2;
            }
            other if other.starts_with("--") => {
                return usage_failure(&format!("unknown option: {}", other));
            }
            other => {
                positional.push(other.to_string());
                index += 1;
            }
        }
    }
    if positional.len() != 2 {
        return usage_failure("remove requires <packageId> <version>");
    }
    let store_dir = match store_dir {
        Some(value) => value,
        None => return usage_failure("remove requires --store <dir>"),
    };
    let store = PackageStore::open_store(store_dir.as_path());
    match store.remove(&positional[0], &positional[1], digest.as_deref()) {
        Ok(result) => {
            if as_json {
                println!(
                    "{}",
                    kitx_standard::json::to_json_string(&result.to_json_value())
                );
            } else {
                println!(
                    "removed {} {} ({})",
                    result.package_id, result.version, result.manifest_digest
                );
            }
            0
        }
        Err(error) => emit_error(as_json, &error),
    }
}
