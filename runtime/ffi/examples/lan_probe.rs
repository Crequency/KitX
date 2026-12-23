//! WP2 LAN 探测客户端：加载 identity bundle，经真实 TCP + KSH-1 调 `kitx.system.info@1`。
//!
//! 用法（PC/WSL）：
//!   cargo run -p kitx-node-ffi --example lan_probe -- \
//!     --identity-file /tmp/identity.json --addr 10.0.30.156:56895 \
//!     --revocations-url https://cap.example --tls-ca /tmp/cap-ca.pem
//!
//! identity bundle 与 CLI `--identity-file` 同一 schema；客户端与 FFI 监听端必须 pin 同一 issuer，
//! 且监听端 `network.grants[]` 要包含本客户端 NodeId/account 的 system.info 授权。
//! 本 probe 与 FFI listener 一样要求 CAP revocation：必须提供 `--revocations-url`，启动时
//! 立即拉取 `/v1/revocations` 并由后台线程刷新；缺配置/拉取失败直接退出，不使用 local-fresh。
//! 客户端也用 LearningIdentityProvider 包装 IdentityAdapter：握手时先验签对端证书，再学习
//! (issuer,certId)→(nodeId,accountId)，使 CAP 的 device/account 吊销能命中服务端证书；
//! 不这样做时只查 certId 吊销，服务端仅被 device/account 撤销会漏检。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kitx_identity::{
    verify_device_certificate, DeviceCertificate, DeviceKeyMaterial, DeviceSecretKeys,
    Ed25519PublicKey, IssuerId, TrustedIssuer,
};
use kitx_network::{
    handshake_as_client, Clock, HandshakeConfig, IdentityAdapter, IdentityAdapterConfig,
    IdentityProvider, SystemClock, TcpFrameParts, DEFAULT_FRAME_LIMIT,
};
use kitx_node_ffi::revocation::{
    HttpRevocationSource, RefreshableRevocationOracle, RevocationRefresher, RevocationSource,
};
use kitx_remote::{
    CallRequest, IdentityAdapterEnvelopeSigner, IdentityEnvelopeVerifier, NetworkTransport,
    RemoteClient, RemoteTransport,
};
use kitx_standard::json::{parse_json, JsonValue};

/// 客户端侧 Learning provider：与 `runtime/ffi/src/network.rs` 的 server 实现同法。
/// 只在证书验签/有效期/NodeId 绑定通过后学习映射；之后仍交给 IdentityAdapter
/// 做真正的吊销/信任判定。
struct LearningClientIdentity {
    adapter: Arc<IdentityAdapter>,
    oracle: Arc<RefreshableRevocationOracle>,
}

impl IdentityProvider for LearningClientIdentity {
    fn local_identity(&self) -> kitx_network::Result<kitx_network::LocalIdentity> {
        self.adapter.local_identity()
    }

    fn sign(&self, domain: &str, payload: &[u8]) -> kitx_network::Result<Vec<u8>> {
        self.adapter.sign(domain, payload)
    }

    fn verify_peer_certificate(
        &self,
        certificate: &[u8],
        now_unix_ms: i64,
    ) -> kitx_network::Result<kitx_network::PeerIdentity> {
        if let Ok(parsed) = DeviceCertificate::from_json_slice(certificate) {
            if verify_device_certificate(
                &parsed,
                self.adapter.trusted_issuer(),
                now_unix_ms,
                self.adapter.clock_skew_ms(),
            )
            .is_ok()
            {
                self.oracle.learn_certificate(
                    parsed.issuer_id.as_str(),
                    parsed.cert_id.as_str(),
                    parsed.node_id.as_str(),
                    parsed.account_id.as_str(),
                );
            }
        }
        self.adapter
            .verify_peer_certificate(certificate, now_unix_ms)
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn usage() -> ! {
    eprintln!(
        "usage: lan_probe --identity-file <bundle.json> --addr <ip:port> --revocations-url <CAP base URL> "
    );
    eprintln!("       [--revocations-token <token>] [--tls-ca <pem>] [--tls-webpki-roots] ");
    eprintln!("       [--revocations-interval-ms 60000] [--revocations-timeout-ms 10000] ");
    eprintln!("       [--capability kitx.system.info] [--major 1]");
    std::process::exit(2);
}

fn main() {
    let mut identity_file: Option<PathBuf> = None;
    let mut addr: Option<SocketAddr> = None;
    let mut revocations_url: Option<String> = None;
    let mut revocations_token: Option<String> = None;
    let mut tls_ca: Option<PathBuf> = None;
    let mut tls_webpki_roots = false;
    let mut revocations_interval_ms = 60_000u64;
    let mut revocations_timeout_ms = 10_000u64;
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
            "--revocations-url" => {
                revocations_url = Some(args.next().unwrap_or_else(|| usage()));
            }
            "--revocations-token" => {
                revocations_token = Some(args.next().unwrap_or_else(|| usage()));
            }
            "--tls-ca" => tls_ca = Some(PathBuf::from(args.next().unwrap_or_else(|| usage()))),
            "--tls-webpki-roots" => tls_webpki_roots = true,
            "--revocations-interval-ms" => {
                revocations_interval_ms = args
                    .next()
                    .unwrap_or_else(|| usage())
                    .parse()
                    .unwrap_or(60_000);
            }
            "--revocations-timeout-ms" => {
                revocations_timeout_ms = args
                    .next()
                    .unwrap_or_else(|| usage())
                    .parse()
                    .unwrap_or(10_000);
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
    let revocations_url = revocations_url.unwrap_or_else(|| {
        eprintln!("identityFile requires --revocations-url (CAP /v1/revocations); local-fresh is not accepted");
        std::process::exit(2);
    });
    if tls_ca.is_some() && tls_webpki_roots {
        eprintln!("--tls-ca and --tls-webpki-roots are mutually exclusive");
        std::process::exit(2);
    }

    let (adapter, oracle, _revocation_refresher) = load_identity(
        &identity_file,
        &revocations_url,
        revocations_token,
        tls_ca,
        tls_webpki_roots,
        revocations_interval_ms,
        revocations_timeout_ms,
    )
    .unwrap_or_else(|error| {
        eprintln!("identity/revocation: {error}");
        std::process::exit(2);
    });
    let provider = LearningClientIdentity {
        adapter: Arc::clone(&adapter),
        oracle,
    };
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), DEFAULT_FRAME_LIMIT)
        .unwrap_or_else(|error| {
            eprintln!("tcp connect {addr}: {error}");
            std::process::exit(3);
        });
    let outcome = handshake_as_client(
        parts.into_connection(),
        &provider,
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

fn load_identity(
    path: &PathBuf,
    revocations_url: &str,
    revocations_token: Option<String>,
    tls_ca: Option<PathBuf>,
    tls_webpki_roots: bool,
    revocations_interval_ms: u64,
    revocations_timeout_ms: u64,
) -> Result<
    (
        Arc<IdentityAdapter>,
        Arc<RefreshableRevocationOracle>,
        RevocationRefresher,
    ),
    String,
> {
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

    let mut source = HttpRevocationSource::new(revocations_url, revocations_token)
        .with_timeout_ms(revocations_timeout_ms);
    if let Some(path) = tls_ca {
        source = source
            .with_tls_ca_pem_file(path.as_path())
            .map_err(|error| format!("tlsCa: {error}"))?;
    }
    if tls_webpki_roots {
        let tls = kitx_account::TlsClientConfig::with_webpki_roots()
            .map_err(|error| format!("tlsWebpkiRoots: {error}"))?;
        source = source.with_tls(tls);
    }
    let source: Arc<dyn RevocationSource> = Arc::new(source);
    let oracle = RefreshableRevocationOracle::with_source_and_trust(
        source,
        max_revocation_age_ms,
        now,
        trusted.clone(),
    );
    oracle
        .refresh(now)
        .map_err(|error| format!("CAP revocation initial refresh: {error}"))?;
    let refresher = RevocationRefresher::start(Arc::clone(&oracle), revocations_interval_ms);
    let adapter = IdentityAdapter::new(
        keys,
        certificate,
        IdentityAdapterConfig {
            trusted_issuer: trusted,
            clock_skew_ms,
            max_revocation_age_ms,
        },
        Arc::clone(&oracle) as Arc<dyn kitx_identity::RevocationOracle + Send + Sync>,
        now,
    )
    .map_err(|error| format!("adapter: {error}"))?;
    Ok((Arc::new(adapter), oracle, refresher))
}
