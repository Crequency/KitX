//! WP2 LAN 探测客户端：加载 identity bundle，经真实 TCP + KSH-1 调 `kitx.system.info@1`。
//!
//! 用法（PC/WSL）：
//!   cargo run -p kitx-node-ffi --example lan_probe -- \
//!     --identity-file /tmp/identity.json --addr 10.0.30.156:56895
//!
//! identity bundle 与 CLI `--identity-file` 同一 schema；客户端与 FFI 监听端必须 pin 同一 issuer，
//! 且监听端 `network.grants[]` 要包含本客户端 NodeId/account 的 system.info 授权。
//! 本 probe 使用 local-fresh 吊销（不拉 CAP）；仅用于 M3 LAN 验收，不冒充生产吊销。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kitx_identity::{
    DeviceCertificate, DeviceKeyMaterial, DeviceSecretKeys, Ed25519PublicKey, IssuerId,
    MemoryRevocationOracle, RevocationOracle, TrustedIssuer,
};
use kitx_network::{
    handshake_as_client, Clock, HandshakeConfig, IdentityAdapter, IdentityAdapterConfig,
    IdentityProvider, SystemClock, TcpFrameParts, DEFAULT_FRAME_LIMIT,
};
use kitx_remote::{
    CallRequest, IdentityAdapterEnvelopeSigner, IdentityEnvelopeVerifier, NetworkTransport,
    RemoteClient, RemoteTransport,
};
use kitx_standard::json::{parse_json, JsonValue};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn usage() -> ! {
    eprintln!("usage: lan_probe --identity-file <bundle.json> --addr <ip:port> [--capability kitx.system.info] [--major 1]");
    std::process::exit(2);
}

fn main() {
    let mut identity_file: Option<PathBuf> = None;
    let mut addr: Option<SocketAddr> = None;
    let mut capability = "kitx.system.info".to_string();
    let mut major = 1u32;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--identity-file" => {
                identity_file = Some(PathBuf::from(args.next().unwrap_or_else(|| usage())));
            }
            "--addr" => {
                let text = args.next().unwrap_or_else(|| usage());
                addr = Some(text.parse().unwrap_or_else(|_| {
                    eprintln!("invalid --addr: {text}");
                    std::process::exit(2);
                }));
            }
            "--capability" => capability = args.next().unwrap_or_else(|| usage()),
            "--major" => {
                major = args.next().unwrap_or_else(|| usage()).parse().unwrap_or(1);
            }
            "--help" | "-h" => usage(),
            other => {
                eprintln!("unknown argument: {other}");
                usage();
            }
        }
    }
    let identity_file = identity_file.unwrap_or_else(|| usage());
    let addr = addr.unwrap_or_else(|| usage());

    let adapter = load_identity(&identity_file).unwrap_or_else(|error| {
        eprintln!("identity bundle: {error}");
        std::process::exit(2);
    });
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), DEFAULT_FRAME_LIMIT)
        .unwrap_or_else(|error| {
            eprintln!("tcp connect {addr}: {error}");
            std::process::exit(3);
        });
    let outcome = handshake_as_client(
        parts.into_connection(),
        adapter.as_ref(),
        Arc::new(kitx_network::crypto::software::SoftwareCrypto::new()),
        Arc::clone(&clock),
        &HandshakeConfig::default(),
    )
    .unwrap_or_else(|error| {
        eprintln!("KSH-1 handshake: {error}");
        std::process::exit(4);
    });
    let peer = outcome.session.info().peer.node_id.to_text();
    let session_id = outcome.session.info().session_id.to_string();
    let transport = NetworkTransport::start(outcome.session, None, clock);
    let signer =
        Arc::new(IdentityAdapterEnvelopeSigner::new(Arc::clone(&adapter)).expect("signer"));
    let transport_dyn: Arc<dyn RemoteTransport> = transport.clone();
    let client = RemoteClient::new(transport_dyn, signer, Arc::new(IdentityEnvelopeVerifier));
    let request = CallRequest::new(peer, capability, major, JsonValue::Object(vec![]), 8_000);
    match client.call(&request, now_ms()) {
        Ok(result) => {
            let mut text = String::new();
            kitx_standard::json::write_json(&result.result, &mut text);
            println!("session={session_id} status=succeeded result={text}");
            transport.close();
            std::process::exit(0);
        }
        Err(error) => {
            println!("session={session_id} status=failed error={error}");
            transport.close();
            std::process::exit(5);
        }
    }
}

fn load_identity(path: &PathBuf) -> Result<Arc<IdentityAdapter>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    let value = parse_json(&text).map_err(|error| format!("JSON: {error:?}"))?;
    let issuer_id = value
        .lookup("issuerId")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "missing issuerId".to_string())?;
    let issuer = IssuerId::parse(issuer_id).map_err(|error| format!("issuerId: {error}"))?;
    let root = value
        .lookup("issuerRootPublicKey")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "missing issuerRootPublicKey".to_string())?;
    let trusted = TrustedIssuer::new(
        issuer,
        Ed25519PublicKey::from_base64url(root)
            .map_err(|error| format!("issuerRootPublicKey: {error}"))?,
    );
    let material = value
        .lookup("keyMaterial")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "missing keyMaterial".to_string())?;
    let material_bytes =
        kitx_network::b64::decode(material).map_err(|error| format!("keyMaterial: {error}"))?;
    let material = DeviceKeyMaterial::try_from_slice(&material_bytes)
        .map_err(|error| format!("keyMaterial: {error}"))?;
    let keys = DeviceSecretKeys::from_key_material(&material);
    let certificate = value
        .lookup("certificate")
        .ok_or_else(|| "missing certificate".to_string())?;
    let certificate_bytes = kitx_standard::json::to_json_string(certificate).into_bytes();
    let certificate = DeviceCertificate::from_json_slice(&certificate_bytes)
        .map_err(|error| format!("certificate: {error}"))?;
    let clock_skew_ms = value
        .lookup("clockSkewMs")
        .and_then(JsonValue::as_integer)
        .and_then(|number| i64::try_from(number).ok())
        .unwrap_or(5_000);
    let max_revocation_age_ms = value
        .lookup("maxRevocationAgeMs")
        .and_then(JsonValue::as_integer)
        .and_then(|number| i64::try_from(number).ok())
        .unwrap_or(300_000);
    let now = now_ms();
    let oracle: Arc<dyn RevocationOracle + Send + Sync> =
        Arc::new(MemoryRevocationOracle::new(now));
    let adapter = IdentityAdapter::new(
        keys,
        certificate,
        IdentityAdapterConfig {
            trusted_issuer: trusted,
            clock_skew_ms,
            max_revocation_age_ms,
        },
        oracle,
        now,
    )
    .map_err(|error| format!("adapter: {error}"))?;
    Ok(Arc::new(adapter))
}
