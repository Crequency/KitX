//! FFI 内嵌 Node 的网络监听出口（M3 WP2）。
//!
//! 目标：让 FFI 进程内 Node 不是“只能被本地 C ABI 调用”，而是通过真实的
//! `kitx_node::NodeListener` → KSH-1 握手 → `kitx_remote::RemoteService` 接受
//! 另一进程/主机的 `RemoteClient` 调用。
//!
//! **本轮边界**：
//! - 身份来自 CAP 签发的 identity bundle（与 CLI `--identity-file` 同一 schema），
//!   或 test-only 的 ephemeral 身份（仅 `test-support` feature 且 create config
//!   `testSupport=true` 时可用；确定性 issuer seed 只用于自动化/LAN 模拟）。
//! - 授权使用 `kitx_governance::GrantStore` + `GovernanceAuthorizer`。生产路径必须显式
//!   `grants[]`；test-only 的 `allowAnyVerifiedPeer` 会为已认证 peer 动态生成单能力 Grant。
//! - `identityFile` 必须显式配置 CAP revocation（`revocationsUrl`；可选 `tlsCa`/
//!   `tlsWebpkiRoots`/`revocationsToken`/`revocationsIntervalMs`）；启动时立即拉取一次，
//!   失败即拒绝启动，后台按 interval 刷新；刷新失败/过期由 cap oracle 返回 Unknown，
//!   `IdentityAdapter` fail-closed。test-only `ephemeralLabel` 未配置 revocationsUrl 时才是
//!   local-fresh 测试模式，status 会明确标注 `revocations: local-fresh-test`。
//! - 资源字节：FFI `HandleInner` 持有与内嵌 test-only CameraProvider 共享的 `ResourceBytes`；
//!   provider `publish_bytes` 产出 ResourceRef，`RemoteService` 使用同一 Arc 提供 read/download
//!   （camera capture→ResourceRef→bytes→digest 与 system.info 均可用；真实 LAN/手机硬件另验）。

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kitx_governance::kernel_adapter::{
    principal_from_kernel, to_kernel_error, GovernanceAuthorizer,
};
use kitx_governance::{
    Authorizer as GovernanceEngine, Constraints, Grant, GrantStore,
    Principal as GovernancePrincipal, PrincipalKind as GovernancePrincipalKind, ResourcePattern,
};
use kitx_identity::{
    verify_device_certificate, AccountId, CertId, DeviceCertificate, DeviceKeyMaterial,
    DeviceSecretKeys, Ed25519PublicKey, IssuerId, IssuerSigningKey, TrustedIssuer,
};
use kitx_kernel::{
    AuthorizationLease, Authorizer as KernelAuthorizer, ContractEntry, InvocationRequest, Kernel,
    KernelError, ParentAuthorization, PrincipalKind as KernelPrincipalKind,
};
use kitx_network::crypto::software::SoftwareCrypto;
use kitx_network::{
    handshake, IdentityAdapter, IdentityAdapterConfig, IdentityProvider, LocalIdentity,
    PeerIdentity, PeerPolicy, SystemClock,
};
use kitx_node::{Node, NodeListener, NodeState};
use kitx_remote::{
    EnvelopeSigner, IdentityAdapterEnvelopeSigner, IdentityAdapterTrustCheck,
    IdentityEnvelopeVerifier, RemoteError, RemoteService, ResourceBytes, SessionTrustCheck,
    VerifiedPeer,
};
use kitx_standard::json::{parse_json, JsonValue, Number};

use crate::revocation::{
    HttpRevocationSource, RefreshableRevocationOracle, RevocationRefresher, RevocationSource,
};

/// FFI 网络出口的错误（code 只使用既有 ABI 非契约 namespace，方便 Dart 映射）。
#[derive(Clone, Debug)]
pub struct NetworkError {
    pub code: &'static str,
    pub message: String,
}

impl NetworkError {
    fn config(message: impl Into<String>) -> Self {
        Self {
            code: "lifecycle.invalid_config",
            message: message.into(),
        }
    }
    fn internal(message: impl Into<String>) -> Self {
        Self {
            code: "ffi.internal",
            message: message.into(),
        }
    }
    fn not_ready(message: impl Into<String>) -> Self {
        Self {
            code: "lifecycle.not_ready",
            message: message.into(),
        }
    }
    fn invalid_state(message: impl Into<String>) -> Self {
        Self {
            code: "lifecycle.invalid_state",
            message: message.into(),
        }
    }
}

impl std::fmt::Display for NetworkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for NetworkError {}

/// 网络身份的来源。`ephemeral` 只在 test-support + create testSupport 下允许。
#[derive(Clone, Debug)]
pub enum IdentitySource {
    File(PathBuf),
    Ephemeral { label: String },
}

/// 一条显式 Grant（生产/test 配置均可）。
#[derive(Clone, Debug)]
pub struct GrantSpec {
    pub grant_id: String,
    pub subject: GovernancePrincipal,
    pub capabilities: Vec<String>,
    pub resources: Vec<ResourcePattern>,
    pub constraints: Option<Constraints>,
}

/// `kitx_node_network_start` 的 JSON 配置（全部字段可选，除 bind + identity）。
#[derive(Clone, Debug)]
pub struct NetworkConfig {
    pub bind: SocketAddr,
    pub identity: IdentitySource,
    /// CAP `/v1/revocations` base URL；identityFile 时必填（不再 local-fresh）。
    pub revocations_url: Option<String>,
    pub revocations_token: Option<String>,
    /// `--tls-ca` 同义：CAP HTTPS 的 CA PEM。
    pub tls_ca: Option<PathBuf>,
    pub tls_webpki_roots: bool,
    pub revocations_interval_ms: u64,
    pub revocations_timeout_ms: u64,
    pub peer_policy: PeerPolicy,
    pub max_handshakes: usize,
    pub accept_poll_ms: u64,
    pub handshake_timeout_ms: i64,
    pub session_ttl_ms: i64,
    pub max_frame_len: usize,
    pub clock_skew_ms: i64,
    pub max_revocation_age_ms: i64,
    pub grants: Vec<GrantSpec>,
    /// test-only：为每个通过握手的 device peer 动态生成 Grant（仅受 testPeerCapabilities 限制）。
    pub allow_any_verified_peer: bool,
    pub test_peer_capabilities: Vec<String>,
    pub log: bool,
}

impl NetworkConfig {
    fn from_json(value: &JsonValue, allow_test_network: bool) -> Result<Self, NetworkError> {
        if value.as_object().is_none() {
            return Err(NetworkError::config(
                "network config root must be a JSON object",
            ));
        }
        let bind_text = required_string(value, "bind")?;
        let bind: SocketAddr = bind_text.parse().map_err(|_| {
            NetworkError::config(format!("network.bind is not a socket address: {bind_text}"))
        })?;

        let identity_file = optional_string(value, "identityFile")?;
        let ephemeral_label = optional_string(value, "ephemeralLabel")?;
        let identity = match (identity_file, ephemeral_label) {
            (Some(path), None) => IdentitySource::File(PathBuf::from(path)),
            (None, Some(label)) => {
                if !allow_test_network {
                    return Err(NetworkError::config(
                        "network.ephemeralLabel requires create config testSupport=true and a test-support feature build",
                    ));
                }
                if label.trim().is_empty() || label.len() > 128 {
                    return Err(NetworkError::config(
                        "network.ephemeralLabel must be 1..=128 bytes",
                    ));
                }
                IdentitySource::Ephemeral { label }
            }
            (Some(_), Some(_)) => {
                return Err(NetworkError::config(
                    "network.identityFile and network.ephemeralLabel are mutually exclusive",
                ))
            }
            (None, None) => {
                return Err(NetworkError::config(
                    "network config requires identityFile (CAP bundle) or test-only ephemeralLabel",
                ))
            }
        };

        let revocations_url = optional_string(value, "revocationsUrl")?;
        let revocations_token = optional_string(value, "revocationsToken")?;
        let tls_ca = optional_string(value, "tlsCa")?.map(PathBuf::from);
        let tls_webpki_roots = optional_bool(value, "tlsWebpkiRoots")?.unwrap_or(false);
        if tls_ca.is_some() && tls_webpki_roots {
            return Err(NetworkError::config(
                "network.tlsCa and network.tlsWebpkiRoots are mutually exclusive",
            ));
        }
        if matches!(&identity, IdentitySource::File(_)) && revocations_url.is_none() {
            return Err(NetworkError::config(
                "network.identityFile requires network.revocationsUrl (CAP /v1/revocations); local-fresh is not accepted for identity bundles",
            ));
        }
        if let Some(url) = &revocations_url {
            if url.trim().is_empty() || !(url.starts_with("http://") || url.starts_with("https://"))
            {
                return Err(NetworkError::config(
                    "network.revocationsUrl must be a non-empty http(s) URL",
                ));
            }
        } else if tls_ca.is_some() || revocations_token.is_some() || tls_webpki_roots {
            return Err(NetworkError::config(
                "network.tlsCa/revocationsToken/tlsWebpkiRoots require network.revocationsUrl",
            ));
        }

        let peer_policy = match optional_string(value, "peerPolicy")?.as_deref() {
            None | Some("sameAccountOnly") | Some("same_account_only") => {
                PeerPolicy::SameAccountOnly
            }
            Some("anyVerified") | Some("any_verified") => PeerPolicy::AnyVerified,
            Some(other) => {
                return Err(NetworkError::config(format!(
                    "network.peerPolicy is unknown: {other}"
                )));
            }
        };

        let allow_any_verified_peer =
            optional_bool(value, "allowAnyVerifiedPeer")?.unwrap_or(false);
        if allow_any_verified_peer && !allow_test_network {
            return Err(NetworkError::config(
                "network.allowAnyVerifiedPeer is test-only: requires create config testSupport=true and a test-support feature build",
            ));
        }
        let mut test_peer_capabilities = optional_string_array(value, "testPeerCapabilities")?
            .unwrap_or_else(|| vec!["kitx.system.info@1".to_string()]);
        if test_peer_capabilities.is_empty() {
            test_peer_capabilities.push("kitx.system.info@1".to_string());
        }

        let grants = match value.lookup("grants") {
            None => Vec::new(),
            Some(found) => {
                let array = found
                    .as_array()
                    .ok_or_else(|| NetworkError::config("network.grants must be an array"))?;
                let mut out = Vec::with_capacity(array.len());
                for (index, item) in array.iter().enumerate() {
                    out.push(parse_grant(item, index)?);
                }
                out
            }
        };

        let config = Self {
            bind,
            identity,
            revocations_url,
            revocations_token,
            tls_ca,
            tls_webpki_roots,
            revocations_interval_ms: optional_u64(value, "revocationsIntervalMs")?
                .unwrap_or(60_000)
                .max(200),
            revocations_timeout_ms: optional_u64(value, "revocationsTimeoutMs")?
                .unwrap_or(10_000)
                .max(1),
            peer_policy,
            max_handshakes: optional_usize(value, "maxHandshakes")?.unwrap_or(16).max(1),
            accept_poll_ms: optional_u64(value, "acceptPollMs")?.unwrap_or(10).max(1),
            handshake_timeout_ms: optional_i64(value, "handshakeTimeoutMs")?.unwrap_or(10_000),
            session_ttl_ms: optional_i64(value, "sessionTtlMs")?.unwrap_or(600_000),
            max_frame_len: optional_usize(value, "maxFrameLen")?
                .unwrap_or(kitx_network::DEFAULT_FRAME_LIMIT),
            clock_skew_ms: optional_i64(value, "clockSkewMs")?.unwrap_or(5_000),
            max_revocation_age_ms: optional_i64(value, "maxRevocationAgeMs")?.unwrap_or(300_000),
            grants,
            allow_any_verified_peer,
            test_peer_capabilities,
            log: optional_bool(value, "log")?.unwrap_or(true),
        };
        if config.handshake_timeout_ms <= 0 || config.session_ttl_ms <= 0 {
            return Err(NetworkError::config(
                "network handshakeTimeoutMs/sessionTtlMs must be positive",
            ));
        }
        if config.max_frame_len == 0 {
            return Err(NetworkError::config("network.maxFrameLen must be positive"));
        }
        if config.clock_skew_ms < 0 || config.max_revocation_age_ms < 0 {
            return Err(NetworkError::config(
                "network clockSkewMs/maxRevocationAgeMs must not be negative",
            ));
        }
        Ok(config)
    }
}

fn parse_grant(value: &JsonValue, index: usize) -> Result<GrantSpec, NetworkError> {
    if value.as_object().is_none() {
        return Err(NetworkError::config(format!(
            "network.grants[{index}] must be an object"
        )));
    }
    let subject_value = value.lookup("subject").ok_or_else(|| {
        NetworkError::config(format!("network.grants[{index}].subject is required"))
    })?;
    let subject = parse_governance_principal(subject_value, index)?;
    let capabilities = value
        .lookup("capabilities")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| {
            NetworkError::config(format!(
                "network.grants[{index}].capabilities must be an array"
            ))
        })?
        .iter()
        .enumerate()
        .map(|(capability_index, item)| parse_concrete_capability(item, index, capability_index))
        .collect::<Result<Vec<_>, _>>()?;
    if capabilities.is_empty() {
        return Err(NetworkError::config(format!(
            "network.grants[{index}].capabilities must not be empty"
        )));
    }
    let resources = match value.lookup("resources") {
        None => Vec::new(),
        Some(found) => found
            .as_array()
            .ok_or_else(|| {
                NetworkError::config(format!(
                    "network.grants[{index}].resources must be an array"
                ))
            })?
            .iter()
            .enumerate()
            .map(|(resource_index, item)| parse_concrete_resource(item, index, resource_index))
            .collect::<Result<Vec<_>, _>>()?,
    };
    let grant_id = optional_string(value, "grantId")?
        .unwrap_or_else(|| format!("grant-ffi-{}", sanitize_grant_suffix(&subject.id)));
    let constraints = match value.lookup("constraints") {
        None => {
            return Err(NetworkError::config(format!(
                "network.grants[{index}].constraints.maxCalls is required (operator-grant parity)"
            )))
        }
        Some(raw) => {
            let max_calls = optional_u64(raw, "maxCalls")?.ok_or_else(|| {
                NetworkError::config(format!(
                    "network.grants[{index}].constraints.maxCalls is required (>= 1)"
                ))
            })?;
            if max_calls == 0 {
                return Err(NetworkError::config(format!(
                    "network.grants[{index}].constraints.maxCalls must be >= 1"
                )));
            }
            let max_concurrency =
                optional_u64(raw, "maxConcurrency")?.map(|n| n.min(u32::MAX as u64) as u32);
            let expires_at = optional_i64(raw, "expiresAt")?;
            Some(Constraints {
                expires_at,
                max_calls: Some(max_calls),
                max_concurrency,
                ..Constraints::default()
            })
        }
    };
    Ok(GrantSpec {
        grant_id,
        subject,
        capabilities,
        resources,
        constraints,
    })
}

/// FFI explicit grant 是生产限权路径：capability 必须具体 `name@major`，拒绝 `*`、段通配、
/// `@*` 与缺省 major；与 operator grant 的口径一致。通用 Governance 的 wildcard 语义不变。
fn parse_concrete_capability(
    value: &JsonValue,
    grant_index: usize,
    capability_index: usize,
) -> Result<String, NetworkError> {
    let text = value
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| {
            NetworkError::config(format!(
                "network.grants[{grant_index}].capabilities[{capability_index}] must be a non-empty string"
            ))
        })?;
    if text.contains('*') || text.contains('?') {
        return Err(NetworkError::config(format!(
            "network.grants[{grant_index}].capabilities[{capability_index}] must not contain wildcard '*' or '?' (concrete capabilities only): {text}"
        )));
    }
    let Some((name, major)) = text.split_once('@') else {
        return Err(NetworkError::config(format!(
            "network.grants[{grant_index}].capabilities[{capability_index}] must include a concrete @major (implicit @* is not allowed): {text}"
        )));
    };
    if name.is_empty() || major.is_empty() || major.contains('@') {
        return Err(NetworkError::config(format!(
            "network.grants[{grant_index}].capabilities[{capability_index}] must have the form name@major: {text}"
        )));
    }
    match major.parse::<u32>() {
        Ok(0) | Err(_) => Err(NetworkError::config(format!(
            "network.grants[{grant_index}].capabilities[{capability_index}] has an invalid @major: {text}"
        ))),
        Ok(_) => Ok(text.to_string()),
    }
}

/// FFI explicit grant 的 resource 必须是具体值；字符串或解析后的 pattern 含 `*`/`?` 都拒绝。
fn parse_concrete_resource(
    value: &JsonValue,
    grant_index: usize,
    resource_index: usize,
) -> Result<ResourcePattern, NetworkError> {
    let spec = value.as_str().ok_or_else(|| {
        NetworkError::config(format!(
            "network.grants[{grant_index}].resources[{resource_index}] must be a string"
        ))
    })?;
    if spec.contains('*') || spec.contains('?') {
        return Err(NetworkError::config(format!(
            "network.grants[{grant_index}].resources[{resource_index}] must not contain wildcard '*' or '?' (concrete resources only): {spec}"
        )));
    }
    let pattern = ResourcePattern::parse(spec).map_err(|error| {
        NetworkError::config(format!(
            "network.grants[{grant_index}].resources[{resource_index}]: {}",
            error.message()
        ))
    })?;
    if pattern.pattern.contains('*') || pattern.pattern.contains('?') {
        return Err(NetworkError::config(format!(
            "network.grants[{grant_index}].resources[{resource_index}] must be concrete: {spec}"
        )));
    }
    Ok(pattern)
}

fn parse_governance_principal(
    value: &JsonValue,
    index: usize,
) -> Result<GovernancePrincipal, NetworkError> {
    if value.as_object().is_none() {
        return Err(NetworkError::config(format!(
            "network.grants[{index}].subject must be an object"
        )));
    }
    let kind_text = optional_string(value, "kind")?.unwrap_or_else(|| "device".to_string());
    let kind = GovernancePrincipalKind::from_str(&kind_text).ok_or_else(|| {
        NetworkError::config(format!(
            "network.grants[{index}].subject.kind is unknown: {kind_text}"
        ))
    })?;
    let id = required_string(value, "id")?;
    let mut principal = GovernancePrincipal::new(kind, id);
    if let Some(account) = optional_string(value, "accountId")? {
        principal = principal.with_account_id(account);
    }
    if let Some(device) = optional_string(value, "deviceId")? {
        principal = principal.with_device_id(device);
    }
    Ok(principal)
}

/// 把 IdentityAdapter 的 peer 证书验证包一层：仅在签发者验签/有效期/NodeId 绑定全部通过后
/// 学习 (issuer,certId)→(nodeId,accountId) 映射，让 CAP 的 kind=device/account 吊销条目
/// 也能命中 `RevocationKey(issuer, certId)`。未认证证书绝不写入映射（fail-closed）。
struct LearningIdentityProvider {
    adapter: Arc<IdentityAdapter>,
    oracle: Arc<RefreshableRevocationOracle>,
}

impl IdentityProvider for LearningIdentityProvider {
    fn local_identity(&self) -> kitx_network::Result<LocalIdentity> {
        self.adapter.local_identity()
    }

    fn sign(&self, domain: &str, payload: &[u8]) -> kitx_network::Result<Vec<u8>> {
        self.adapter.sign(domain, payload)
    }

    fn verify_peer_certificate(
        &self,
        certificate: &[u8],
        now_unix_ms: i64,
    ) -> kitx_network::Result<PeerIdentity> {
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

/// 一条已加载的本机网络身份。
struct LoadedIdentity {
    adapter: Arc<IdentityAdapter>,
    oracle: Arc<RefreshableRevocationOracle>,
    provider: Arc<dyn IdentityProvider>,
    signer: Arc<dyn EnvelopeSigner>,
    node_id: String,
    account: String,
    max_revocation_age_ms: i64,
    mode: &'static str,
    revocation_mode: &'static str,
    revocation_refresher: Option<RevocationRefresher>,
}

impl Drop for LoadedIdentity {
    fn drop(&mut self) {
        if let Some(refresher) = self.revocation_refresher.take() {
            refresher.stop_detached();
        }
    }
}

fn load_identity(config: &NetworkConfig) -> Result<LoadedIdentity, NetworkError> {
    match &config.identity {
        IdentitySource::File(path) => load_identity_file(path, config),
        IdentitySource::Ephemeral { label } => load_ephemeral_identity(label, config),
    }
}

fn load_identity_file(path: &Path, config: &NetworkConfig) -> Result<LoadedIdentity, NetworkError> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        NetworkError::config(format!(
            "network.identityFile cannot be read ({}): {error}",
            path.display()
        ))
    })?;
    let value = parse_json(&text).map_err(|error| {
        NetworkError::config(format!("network.identityFile is not valid JSON: {error:?}"))
    })?;
    let issuer_id_text = required_string(&value, "issuerId")?;
    let issuer_id = IssuerId::parse(&issuer_id_text)
        .map_err(|error| NetworkError::config(format!("identityFile.issuerId: {error}")))?;
    let root_text = required_string(&value, "issuerRootPublicKey")?;
    let root_key = Ed25519PublicKey::from_base64url(&root_text).map_err(|error| {
        NetworkError::config(format!("identityFile.issuerRootPublicKey: {error}"))
    })?;
    let trusted = TrustedIssuer::new(issuer_id, root_key);

    let material_text = required_string(&value, "keyMaterial")?;
    let material_bytes = kitx_network::b64::decode(&material_text).map_err(|error| {
        NetworkError::config(format!(
            "identityFile.keyMaterial is not base64url: {error}"
        ))
    })?;
    let material = DeviceKeyMaterial::try_from_slice(&material_bytes)
        .map_err(|error| NetworkError::config(format!("identityFile.keyMaterial: {error}")))?;
    let keys = DeviceSecretKeys::from_key_material(&material);

    let certificate_value = value
        .lookup("certificate")
        .ok_or_else(|| NetworkError::config("identityFile.certificate is required"))?;
    if certificate_value.as_object().is_none() {
        return Err(NetworkError::config(
            "identityFile.certificate must be an object",
        ));
    }
    let certificate_bytes = kitx_standard::json::to_json_string(certificate_value).into_bytes();
    let certificate = DeviceCertificate::from_json_slice(&certificate_bytes)
        .map_err(|error| NetworkError::config(format!("identityFile.certificate: {error}")))?;

    let clock_skew_ms = value
        .lookup("clockSkewMs")
        .and_then(JsonValue::as_integer)
        .and_then(|number| i64::try_from(number).ok())
        .unwrap_or(config.clock_skew_ms);
    let max_revocation_age_ms = value
        .lookup("maxRevocationAgeMs")
        .and_then(JsonValue::as_integer)
        .and_then(|number| i64::try_from(number).ok())
        .unwrap_or(config.max_revocation_age_ms);
    let now = now_unix_ms();
    if config.revocations_url.is_none() {
        return Err(NetworkError::config(
            "network.identityFile requires network.revocationsUrl (CAP /v1/revocations); local-fresh is not accepted",
        ));
    }
    let (oracle, refresher) = build_cap_revocation(config, &trusted, max_revocation_age_ms, now)?;
    finish_identity(
        trusted,
        keys,
        certificate,
        clock_skew_ms,
        max_revocation_age_ms,
        "bundle",
        oracle,
        Some(refresher),
        "cap",
    )
}

#[cfg(feature = "test-support")]
fn load_ephemeral_identity(
    label: &str,
    config: &NetworkConfig,
) -> Result<LoadedIdentity, NetworkError> {
    let seed = ephemeral_seed(label);
    let issuer = IssuerSigningKey::from_seed(
        IssuerId::parse("kitx.local.test")
            .map_err(|error| NetworkError::config(format!("ephemeral issuer: {error}")))?,
        &seed,
    );
    let trusted = issuer.trusted_issuer();
    let keys = DeviceSecretKeys::generate()
        .map_err(|error| NetworkError::config(format!("ephemeral device keys: {error}")))?;
    let now = now_unix_ms();
    let cert_id = CertId::parse(&format!("cert-ffi-net-{}", std::process::id()))
        .map_err(|error| NetworkError::config(format!("ephemeral cert id: {error}")))?;
    let account = AccountId::parse("acct-local-test")
        .map_err(|error| NetworkError::config(format!("ephemeral account: {error}")))?;
    let certificate = kitx_identity::issue_device_certificate(
        &issuer,
        cert_id,
        account,
        &keys.public_keys(),
        now - 60_000,
        now + 3_600_000,
    )
    .map_err(|error| NetworkError::config(format!("ephemeral certificate: {error}")))?;
    let (oracle, refresher, revocation_mode) = if config.revocations_url.is_some() {
        let (oracle, refresher) =
            build_cap_revocation(config, &trusted, config.max_revocation_age_ms, now)?;
        (oracle, Some(refresher), "cap")
    } else {
        (
            RefreshableRevocationOracle::local_fresh(now),
            None,
            "local-fresh-test",
        )
    };
    finish_identity(
        trusted,
        keys,
        certificate,
        config.clock_skew_ms,
        config.max_revocation_age_ms,
        "ephemeral-test",
        oracle,
        refresher,
        revocation_mode,
    )
}

#[cfg(not(feature = "test-support"))]
fn load_ephemeral_identity(
    _label: &str,
    _config: &NetworkConfig,
) -> Result<LoadedIdentity, NetworkError> {
    Err(NetworkError::config(
        "network.ephemeralLabel requires a test-support feature build",
    ))
}

fn build_cap_revocation(
    config: &NetworkConfig,
    trusted: &TrustedIssuer,
    max_revocation_age_ms: i64,
    now: i64,
) -> Result<(Arc<RefreshableRevocationOracle>, RevocationRefresher), NetworkError> {
    let url = config.revocations_url.as_deref().ok_or_else(|| {
        NetworkError::config(
            "network.revocationsUrl is required for CAP revocation (no local-fresh fallback)",
        )
    })?;
    let mut source = HttpRevocationSource::new(url, config.revocations_token.clone())
        .with_timeout_ms(config.revocations_timeout_ms);
    if let Some(path) = &config.tls_ca {
        source = source
            .with_tls_ca_pem_file(path.as_path())
            .map_err(|error| {
                NetworkError::config(format!("network.tlsCa cannot be loaded: {error}"))
            })?;
    }
    if config.tls_webpki_roots {
        let tls = kitx_account::TlsClientConfig::with_webpki_roots()
            .map_err(|error| NetworkError::config(format!("network.tlsWebpkiRoots: {error}")))?;
        source = source.with_tls(tls);
    }
    let source: Arc<dyn RevocationSource> = Arc::new(source);
    let oracle = RefreshableRevocationOracle::with_source_and_trust(
        source,
        max_revocation_age_ms,
        now,
        trusted.clone(),
    );
    oracle.refresh(now).map_err(|error| {
        NetworkError::config(format!("CAP revocation initial refresh failed: {error}"))
    })?;
    let refresher = RevocationRefresher::start(Arc::clone(&oracle), config.revocations_interval_ms);
    Ok((oracle, refresher))
}

fn finish_identity(
    trusted: TrustedIssuer,
    keys: DeviceSecretKeys,
    certificate: DeviceCertificate,
    clock_skew_ms: i64,
    max_revocation_age_ms: i64,
    mode: &'static str,
    oracle: Arc<RefreshableRevocationOracle>,
    revocation_refresher: Option<RevocationRefresher>,
    revocation_mode: &'static str,
) -> Result<LoadedIdentity, NetworkError> {
    if clock_skew_ms < 0 || max_revocation_age_ms < 0 {
        return Err(NetworkError::config(
            "identity clockSkewMs/maxRevocationAgeMs must not be negative",
        ));
    }
    let now = now_unix_ms();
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
    .map_err(|error| NetworkError::config(format!("identity adapter: {error}")))?;
    let adapter = Arc::new(adapter);
    let local = adapter
        .local_identity()
        .map_err(|error| NetworkError::config(format!("identity local view: {error}")))?;
    let node_id = local.view.node_id.to_text();
    let account = adapter.local_account().to_string();
    let signer = IdentityAdapterEnvelopeSigner::new(Arc::clone(&adapter))
        .map_err(|error| NetworkError::config(format!("identity envelope signer: {error}")))?;
    let provider: Arc<dyn IdentityProvider> = Arc::new(LearningIdentityProvider {
        adapter: Arc::clone(&adapter),
        oracle: Arc::clone(&oracle),
    });
    Ok(LoadedIdentity {
        adapter,
        oracle,
        provider,
        signer: Arc::new(signer),
        node_id,
        account,
        max_revocation_age_ms,
        mode,
        revocation_mode,
        revocation_refresher,
    })
}
/// test-only 确定性 issuer seed（与 clients/cli 的 ephemeral_seed 同算法；测试客户端可复算）。
#[cfg(feature = "test-support")]
fn ephemeral_seed(label: &str) -> [u8; 32] {
    let mut seed = [0x5Au8; 32];
    for (index, byte) in label.bytes().enumerate() {
        seed[index % 32] = seed[index % 32].wrapping_mul(31).wrapping_add(byte);
    }
    seed
}

/// 运行中的网络 listener。Drop 时 NodeListener 自身会尽力停止。
pub struct NetworkRuntime {
    /// `Option` 是为了在 `stop`/`Drop` 中取出并 shutdown 一次；避免 Drop 类型无法 move 字段。
    listener: Option<NodeListener>,
    shared: Arc<NetworkShared>,
    kernel: Arc<Kernel>,
    local_authorizer: Arc<dyn KernelAuthorizer>,
    /// CAP 刷新线程在 runtime drop 时停止（字段 drop）；仅由 Drop 语义使用。
    _revocation_refresher: Option<RevocationRefresher>,
}

impl NetworkRuntime {
    pub fn start(
        node: &Node,
        local_authorizer: Arc<dyn KernelAuthorizer>,
        config_json: &[u8],
        allow_test_network: bool,
    ) -> Result<Self, NetworkError> {
        Self::start_with_resources(
            node,
            local_authorizer,
            config_json,
            allow_test_network,
            Arc::new(ResourceBytes::new()),
        )
    }

    /// WP3：与内嵌 provider 共享同一个 `ResourceBytes`（相机 `publish_bytes` → RemoteService 下载）。
    /// 其它语义与 `start` 完全相同；`start` 保留为不共享存储的兼容入口。
    pub fn start_with_resources(
        node: &Node,
        local_authorizer: Arc<dyn KernelAuthorizer>,
        config_json: &[u8],
        allow_test_network: bool,
        resources: Arc<ResourceBytes>,
    ) -> Result<Self, NetworkError> {
        if node.state() != NodeState::Ready {
            return Err(NetworkError::not_ready(format!(
                "node is {}; start it before network",
                node.state().as_str()
            )));
        }
        let text = std::str::from_utf8(config_json)
            .map_err(|_| NetworkError::config("network config must be valid UTF-8"))?;
        let value = parse_json(text).map_err(|error| {
            NetworkError::config(format!("network config is not valid JSON: {error:?}"))
        })?;
        let config = NetworkConfig::from_json(&value, allow_test_network)?;
        let mut identity = load_identity(&config)?;

        let store = Arc::new(GrantStore::new());
        let issuer = GovernancePrincipal::account(identity.account.clone());
        for spec in &config.grants {
            let mut grant = Grant::new(
                spec.grant_id.clone(),
                issuer.clone(),
                spec.subject.clone(),
                spec.capabilities.clone(),
                spec.resources.clone(),
            );
            if let Some(constraints) = &spec.constraints {
                grant = grant.with_constraints(constraints.clone());
            }
            store.insert(grant).map_err(|error| {
                NetworkError::config(format!(
                    "network.grants {}: {}",
                    spec.grant_id,
                    error.message()
                ))
            })?;
        }
        let engine = Arc::new(GovernanceEngine::new(Arc::clone(&store)));
        let governor = Arc::new(GovernanceAuthorizer::new(Arc::clone(&engine)));

        let shared = Arc::new(NetworkShared::new(
            identity.node_id.clone(),
            identity.mode,
            identity.revocation_mode,
            config.bind,
            config.log,
        ));
        let network_authorizer: Arc<dyn KernelAuthorizer> = Arc::new(FfiNetworkAuthorizer {
            local: Arc::clone(&local_authorizer),
            network: governor,
            store: Arc::clone(&store),
            allow_any: config.allow_any_verified_peer,
            test_caps: config.test_peer_capabilities.clone(),
            shared: Arc::clone(&shared),
            peer_grants: Mutex::new(HashSet::new()),
            local_account: identity.account.clone(),
        });
        node.kernel().set_authorizer(network_authorizer);
        // 从这里到成功返回之间任何 Err/panic 都恢复本地 authorizer（Listener 启动失败/构造失败）。
        let mut authorizer_guard = AuthorizerGuard {
            kernel: Arc::clone(node.kernel()),
            local: Arc::clone(&local_authorizer),
            armed: true,
        };

        let signer = Arc::clone(&identity.signer);
        let verifier = Arc::new(IdentityEnvelopeVerifier);
        let revocation_oracle: Arc<dyn kitx_identity::RevocationOracle + Send + Sync> =
            identity.oracle.clone();
        let trust_check = Arc::new(ObservedTrustCheck {
            inner: IdentityAdapterTrustCheck::new(
                Arc::clone(&identity.adapter),
                revocation_oracle,
                identity.max_revocation_age_ms,
            ),
            shared: Arc::clone(&shared),
        });
        let service = Arc::new(RemoteService::new(
            identity.node_id.clone(),
            Arc::clone(node.kernel()),
            engine,
            signer,
            verifier,
            resources,
            trust_check,
        ));

        let mut handshake_config = handshake::HandshakeConfig::default();
        handshake_config.peer_policy = config.peer_policy;
        handshake_config.handshake_timeout_ms = config.handshake_timeout_ms;
        handshake_config.session_ttl_ms = config.session_ttl_ms;
        handshake_config.max_frame_len = config.max_frame_len;
        let mut listener_config = kitx_node::ListenerConfig::new(config.bind)
            .with_handshake(handshake_config)
            .with_max_handshakes(config.max_handshakes);
        listener_config.accept_poll_ms = config.accept_poll_ms;
        let identity_provider: Arc<dyn IdentityProvider> = Arc::clone(&identity.provider);
        let crypto: Arc<dyn kitx_network::CryptoSuite> = Arc::new(SoftwareCrypto::new());
        let clock: Arc<dyn kitx_network::Clock> = Arc::new(SystemClock);
        let listener =
            match NodeListener::start(listener_config, service, identity_provider, crypto, clock) {
                Ok(listener) => listener,
                Err(error) => {
                    return Err(NetworkError::internal(format!(
                        "network listener start failed: {error}"
                    )));
                }
            };
        shared.set_bound(listener.local_addr());
        shared.running.store(true, Ordering::SeqCst);
        if config.log {
            eprintln!(
                "[kitx-ffi-net] listener addr={} nodeId={} identity={} revocations={}",
                listener.local_addr(),
                identity.node_id,
                identity.mode,
                identity.revocation_mode
            );
        }
        let runtime = Self {
            listener: Some(listener),
            shared,
            kernel: Arc::clone(node.kernel()),
            local_authorizer,
            _revocation_refresher: identity.revocation_refresher.take(),
        };
        authorizer_guard.armed = false;
        Ok(runtime)
    }

    pub fn status_json(&self) -> JsonValue {
        self.shared
            .status_json(self.listener.as_ref().map(|listener| listener.snapshot()))
    }

    pub fn stop(mut self, timeout: Duration) -> JsonValue {
        // 先发停止信号并 detach 刷新线程，避免 network_stop 被 CAP HTTP timeout 拖住；
        // 线程只持有 Arc oracle，安全。
        if let Some(refresher) = self._revocation_refresher.take() {
            refresher.stop_detached();
        }
        // 即使 listener.shutdown 内部 panic，也在 unwinding 时恢复本地 authorizer。
        let _authorizer_guard = AuthorizerGuard {
            kernel: Arc::clone(&self.kernel),
            local: Arc::clone(&self.local_authorizer),
            armed: true,
        };
        let report = self
            .listener
            .take()
            .map(|mut listener| listener.shutdown_with_timeout(timeout));
        self.shared.running.store(false, Ordering::SeqCst);
        if let Some(report) = &report {
            self.shared.record_stop(report);
            if self.shared.log {
                eprintln!(
                    "[kitx-ffi-net] stopped accepted={} handshake_failures={} rejected={} closed={}",
                    report.accepted_sessions,
                    report.handshake_failures,
                    report.rejected_over_limit,
                    report.closed_sessions
                );
            }
        }
        // guard 在函数末尾恢复本地 authorizer；NetworkRuntime::drop 看到 listener=None。
        self.shared.status_json(None)
    }
}

/// 失败/panic 时恢复本地 authorizer 的 guard；成功后 armed=false 交给 NetworkRuntime 管理。
struct AuthorizerGuard {
    kernel: Arc<Kernel>,
    local: Arc<dyn KernelAuthorizer>,
    armed: bool,
}

impl Drop for AuthorizerGuard {
    fn drop(&mut self) {
        if self.armed {
            self.kernel.set_authorizer(Arc::clone(&self.local));
        }
    }
}

impl Drop for NetworkRuntime {
    fn drop(&mut self) {
        if let Some(refresher) = self._revocation_refresher.take() {
            refresher.stop_detached();
        }
        // 兜底：如果调用方直接 drop 而未 stop，至少停止 listener 并恢复本地 authorizer。
        if let Some(mut listener) = self.listener.take() {
            let _ = listener.shutdown_with_timeout(Duration::from_millis(0));
            self.kernel
                .set_authorizer(Arc::clone(&self.local_authorizer));
            self.shared.running.store(false, Ordering::SeqCst);
        }
    }
}

/// 网络出口的观测/状态（authorizer 与 trust-check 共享）。
struct NetworkShared {
    node_id: String,
    identity_mode: &'static str,
    revocation_mode: &'static str,
    bind: SocketAddr,
    log: bool,
    running: AtomicBool,
    authorized_calls: AtomicU64,
    denied_calls: AtomicU64,
    local_addr: Mutex<Option<String>>,
    last_session: Mutex<Option<String>>,
    last_peer: Mutex<Option<String>>,
    last_invocation: Mutex<Option<String>>,
    last_capability: Mutex<Option<String>>,
    seen_sessions: Mutex<HashSet<String>>,
    stop: Mutex<Option<StopInfo>>,
}

#[derive(Clone, Debug, Default)]
struct StopInfo {
    accepted_sessions: usize,
    handshake_failures: usize,
    rejected_over_limit: usize,
    closed_sessions: usize,
    pending_handshakes: usize,
    accept_thread_joined: bool,
}

impl NetworkShared {
    fn new(
        node_id: String,
        identity_mode: &'static str,
        revocation_mode: &'static str,
        bind: SocketAddr,
        log: bool,
    ) -> Self {
        Self {
            node_id,
            identity_mode,
            revocation_mode,
            bind,
            log,
            running: AtomicBool::new(false),
            authorized_calls: AtomicU64::new(0),
            denied_calls: AtomicU64::new(0),
            local_addr: Mutex::new(None),
            last_session: Mutex::new(None),
            last_peer: Mutex::new(None),
            last_invocation: Mutex::new(None),
            last_capability: Mutex::new(None),
            seen_sessions: Mutex::new(HashSet::new()),
            stop: Mutex::new(None),
        }
    }

    fn set_bound(&self, addr: SocketAddr) {
        *lock(&self.local_addr) = Some(addr.to_string());
    }

    fn record_session(&self, peer: &VerifiedPeer) {
        *lock(&self.last_session) = Some(peer.session_id.clone());
        *lock(&self.last_peer) = Some(peer.node_id.clone());
        let first = lock(&self.seen_sessions).insert(peer.session_id.clone());
        if first && self.log {
            eprintln!(
                "[kitx-ffi-net] session={} peer={} account={}/{}",
                peer.session_id, peer.node_id, peer.issuer_id, peer.account_id
            );
        }
    }

    fn record_authorized(&self, request: &InvocationRequest, contract: &ContractEntry) {
        self.authorized_calls.fetch_add(1, Ordering::Relaxed);
        *lock(&self.last_invocation) = request.invocation_id.clone();
        *lock(&self.last_capability) = Some(format!("{}@{}", contract.capability, contract.major));
        if self.log {
            let session = lock(&self.last_session)
                .clone()
                .unwrap_or_else(|| "-".to_string());
            eprintln!(
                "[kitx-ffi-net] invocation={} capability={}@{} principal={}:{} session={}",
                request.invocation_id.as_deref().unwrap_or("-"),
                contract.capability,
                contract.major,
                request.principal.kind.as_str(),
                request.principal.id.as_str(),
                session
            );
        }
    }

    fn record_denied(&self) {
        self.denied_calls.fetch_add(1, Ordering::Relaxed);
    }

    fn record_stop(&self, report: &kitx_node::ListenerReport) {
        *lock(&self.stop) = Some(StopInfo {
            accepted_sessions: report.accepted_sessions,
            handshake_failures: report.handshake_failures,
            rejected_over_limit: report.rejected_over_limit,
            closed_sessions: report.closed_sessions,
            pending_handshakes: report.pending_handshakes,
            accept_thread_joined: report.accept_thread_joined,
        });
    }

    fn status_json(&self, snapshot: Option<kitx_node::ListenerSnapshot>) -> JsonValue {
        let stop = lock(&self.stop).clone().unwrap_or_default();
        let (running, bound, accepted, failures, rejected, held, active) = match snapshot {
            Some(snapshot) => (
                snapshot.running,
                snapshot.bound_addr.map(|addr| addr.to_string()),
                snapshot.accepted_sessions,
                snapshot.handshake_failures,
                snapshot.rejected_over_limit,
                snapshot.held_sessions,
                snapshot.active_handshakes,
            ),
            None => (
                self.running.load(Ordering::SeqCst),
                lock(&self.local_addr).clone(),
                stop.accepted_sessions,
                stop.handshake_failures,
                stop.rejected_over_limit,
                0,
                0,
            ),
        };
        let local_addr = bound.unwrap_or_else(|| self.bind.to_string());
        let object = vec![
            ("running".to_string(), JsonValue::Bool(running)),
            ("bind".to_string(), JsonValue::String(self.bind.to_string())),
            ("localAddr".to_string(), JsonValue::String(local_addr)),
            (
                "nodeId".to_string(),
                JsonValue::String(self.node_id.clone()),
            ),
            (
                "identity".to_string(),
                JsonValue::String(self.identity_mode.to_string()),
            ),
            (
                "revocations".to_string(),
                JsonValue::String(self.revocation_mode.to_string()),
            ),
            ("acceptedSessions".to_string(), number(accepted as u64)),
            ("handshakeFailures".to_string(), number(failures as u64)),
            ("rejectedOverLimit".to_string(), number(rejected as u64)),
            ("heldSessions".to_string(), number(held as u64)),
            ("activeHandshakes".to_string(), number(active as u64)),
            (
                "authorizedCalls".to_string(),
                number(self.authorized_calls.load(Ordering::Relaxed)),
            ),
            (
                "deniedCalls".to_string(),
                number(self.denied_calls.load(Ordering::Relaxed)),
            ),
            (
                "lastSession".to_string(),
                optional_string_json(&self.last_session),
            ),
            (
                "lastPeerNode".to_string(),
                optional_string_json(&self.last_peer),
            ),
            (
                "lastInvocationId".to_string(),
                optional_string_json(&self.last_invocation),
            ),
            (
                "lastCapability".to_string(),
                optional_string_json(&self.last_capability),
            ),
        ];
        let mut fields = object;
        if !running && (stop.accepted_sessions > 0 || stop.closed_sessions > 0) {
            fields.push((
                "lastStop".to_string(),
                JsonValue::Object(vec![
                    (
                        "closedSessions".to_string(),
                        number(stop.closed_sessions as u64),
                    ),
                    (
                        "pendingHandshakes".to_string(),
                        number(stop.pending_handshakes as u64),
                    ),
                    (
                        "acceptThreadJoined".to_string(),
                        JsonValue::Bool(stop.accept_thread_joined),
                    ),
                ]),
            ));
        }
        JsonValue::Object(fields)
    }
}

fn optional_string_json(slot: &Mutex<Option<String>>) -> JsonValue {
    match lock(slot).clone() {
        Some(text) => JsonValue::String(text),
        None => JsonValue::Null,
    }
}

fn number(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

struct ObservedTrustCheck {
    inner: IdentityAdapterTrustCheck,
    shared: Arc<NetworkShared>,
}

impl SessionTrustCheck for ObservedTrustCheck {
    fn check_session_peer(&self, peer: &VerifiedPeer, now_ms: i64) -> Result<(), RemoteError> {
        self.shared.record_session(peer);
        self.inner.check_session_peer(peer, now_ms)
    }
}

struct FfiNetworkAuthorizer {
    local: Arc<dyn KernelAuthorizer>,
    network: Arc<GovernanceAuthorizer>,
    store: Arc<GrantStore>,
    allow_any: bool,
    test_caps: Vec<String>,
    shared: Arc<NetworkShared>,
    peer_grants: Mutex<HashSet<String>>,
    local_account: String,
}

impl FfiNetworkAuthorizer {
    fn ensure_peer_grant(&self, request: &InvocationRequest) -> Result<(), KernelError> {
        let subject = principal_from_kernel(&request.principal);
        if subject.kind != GovernancePrincipalKind::Device {
            return Ok(());
        }
        let key = format!(
            "{}|{}|{}",
            subject.id,
            subject.account_id.as_deref().unwrap_or(""),
            subject.device_id.as_deref().unwrap_or("")
        );
        let mut seen = lock(&self.peer_grants);
        if seen.contains(&key) {
            return Ok(());
        }
        let grant_id = format!("grant-ffi-peer-{}", sanitize_grant_suffix(&subject.id));
        if self.store.get(&grant_id).is_some() {
            seen.insert(key);
            return Ok(());
        }
        let mut capabilities = self.test_caps.clone();
        if capabilities.is_empty() {
            capabilities.push("*".to_string());
        }
        let grant = Grant::new(
            grant_id.clone(),
            GovernancePrincipal::account(self.local_account.clone()),
            subject,
            capabilities,
            Vec::new(),
        );
        self.store
            .insert(grant)
            .map_err(|error| to_kernel_error(&error))?;
        // 只有在 Grant 确实写入后才标记 seen；并发调用在同一个 mutex 上等待。
        seen.insert(key);
        Ok(())
    }
}

impl KernelAuthorizer for FfiNetworkAuthorizer {
    fn authorize_replay(
        &self,
        request: &InvocationRequest,
        contract: &ContractEntry,
        parent: Option<&ParentAuthorization>,
    ) -> Result<(), KernelError> {
        if request.principal.kind == KernelPrincipalKind::LocalUser {
            return self.local.authorize_replay(request, contract, parent);
        }
        if self.allow_any {
            self.ensure_peer_grant(request)?;
        }
        self.network.authorize_replay(request, contract, parent)
    }

    fn authorize(
        &self,
        request: &InvocationRequest,
        contract: &ContractEntry,
        parent: Option<&ParentAuthorization>,
        bytes: u64,
        cost_units: u64,
    ) -> Result<AuthorizationLease, KernelError> {
        if request.principal.kind == KernelPrincipalKind::LocalUser {
            return self
                .local
                .authorize(request, contract, parent, bytes, cost_units);
        }
        if self.allow_any {
            self.ensure_peer_grant(request)?;
        }
        match self
            .network
            .authorize(request, contract, parent, bytes, cost_units)
        {
            Ok(lease) => {
                self.shared.record_authorized(request, contract);
                Ok(lease)
            }
            Err(error) => {
                self.shared.record_denied();
                if self.shared.log {
                    eprintln!(
                        "[kitx-ffi-net] denied invocation={} capability={}@{} code={}",
                        request.invocation_id.as_deref().unwrap_or("-"),
                        contract.capability,
                        contract.major,
                        error.code().as_str()
                    );
                }
                Err(error)
            }
        }
    }
}

fn sanitize_grant_suffix(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// 未启动时的状态 JSON（`kitx_node_network_status` 在从未 start 时返回）。
pub fn not_started_status() -> JsonValue {
    JsonValue::Object(vec![
        ("running".to_string(), JsonValue::Bool(false)),
        ("localAddr".to_string(), JsonValue::Null),
        ("nodeId".to_string(), JsonValue::Null),
    ])
}

fn required_string(value: &JsonValue, key: &str) -> Result<String, NetworkError> {
    value
        .lookup(key)
        .and_then(JsonValue::as_str)
        .map(str::to_string)
        .ok_or_else(|| NetworkError::config(format!("network.{key} must be a string")))
}

fn optional_string(value: &JsonValue, key: &str) -> Result<Option<String>, NetworkError> {
    match value.lookup(key) {
        None => Ok(None),
        Some(found) => found
            .as_str()
            .map(|text| Some(text.to_string()))
            .ok_or_else(|| NetworkError::config(format!("network.{key} must be a string"))),
    }
}

fn optional_bool(value: &JsonValue, key: &str) -> Result<Option<bool>, NetworkError> {
    match value.lookup(key) {
        None => Ok(None),
        Some(found) => found
            .as_bool()
            .map(Some)
            .ok_or_else(|| NetworkError::config(format!("network.{key} must be a boolean"))),
    }
}

fn optional_u64(value: &JsonValue, key: &str) -> Result<Option<u64>, NetworkError> {
    match value.lookup(key) {
        None => Ok(None),
        Some(found) => found
            .as_integer()
            .and_then(|number| u64::try_from(number).ok())
            .map(Some)
            .ok_or_else(|| {
                NetworkError::config(format!("network.{key} must be an unsigned integer"))
            }),
    }
}

fn optional_i64(value: &JsonValue, key: &str) -> Result<Option<i64>, NetworkError> {
    match value.lookup(key) {
        None => Ok(None),
        Some(found) => {
            let number = found
                .as_integer()
                .ok_or_else(|| NetworkError::config(format!("network.{key} must be an integer")))?;
            i64::try_from(number)
                .map(Some)
                .map_err(|_| NetworkError::config(format!("network.{key} is out of range for i64")))
        }
    }
}

fn optional_usize(value: &JsonValue, key: &str) -> Result<Option<usize>, NetworkError> {
    match optional_u64(value, key)? {
        None => Ok(None),
        Some(number) => usize::try_from(number)
            .map(Some)
            .map_err(|_| NetworkError::config(format!("network.{key} is out of range for usize"))),
    }
}

fn optional_string_array(
    value: &JsonValue,
    key: &str,
) -> Result<Option<Vec<String>>, NetworkError> {
    match value.lookup(key) {
        None => Ok(None),
        Some(found) => {
            let array = found
                .as_array()
                .ok_or_else(|| NetworkError::config(format!("network.{key} must be an array")))?;
            let mut out = Vec::with_capacity(array.len());
            for item in array {
                out.push(item.as_str().map(str::to_string).ok_or_else(|| {
                    NetworkError::config(format!("network.{key}[] must be strings"))
                })?);
            }
            Ok(Some(out))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> Result<NetworkConfig, NetworkError> {
        let value = parse_json(text).expect("valid test json");
        NetworkConfig::from_json(&value, true)
    }

    #[test]
    fn parses_identity_file_and_explicit_grants() {
        let parsed = config(
            r#"{"bind":"0.0.0.0:56895","identityFile":"/tmp/id.json","revocationsUrl":"https://cap.test","tlsCa":"/tmp/cap-ca.pem","peerPolicy":"sameAccountOnly","grants":[{"grantId":"grant-lan-1","subject":{"kind":"device","id":"peer-node","accountId":"issuer.test/acct-1","deviceId":"peer-node"},"capabilities":["kitx.system.info@1"],"resources":[],"constraints":{"maxCalls":2}}]}"#,
        )
        .expect("config");
        assert_eq!(parsed.grants.len(), 1);
        assert_eq!(parsed.grants[0].grant_id, "grant-lan-1");
        assert!(matches!(parsed.identity, IdentitySource::File(_)));
        assert_eq!(parsed.revocations_url.as_deref(), Some("https://cap.test"));
        assert_eq!(
            parsed.tls_ca.as_deref(),
            Some(std::path::Path::new("/tmp/cap-ca.pem"))
        );
    }

    fn grant_config(capability: &str, resource: &str) -> String {
        format!(
            r#"{{"bind":"127.0.0.1:0","ephemeralLabel":"lan","grants":[{{"grantId":"grant-x","subject":{{"kind":"device","id":"peer"}},"capabilities":["{}"],"resources":["{}"],"constraints":{{"maxCalls":1}}}}]}}"#,
            capability, resource
        )
    }

    #[test]
    fn explicit_grants_reject_wildcard_capability_and_resource() {
        for capability in [
            "*@1",
            "*",
            "kitx.*@1",
            "kitx.system.info@*",
            "kitx.system.info",
        ] {
            let error = config(&grant_config(capability, "device:camera"))
                .expect_err("wildcard/implicit capability must be rejected");
            assert_eq!(error.code, "lifecycle.invalid_config");
            assert!(
                error.message.contains("wildcard")
                    || error.message.contains("@major")
                    || error.message.contains("capabilities"),
                "unexpected error for {capability}: {}",
                error.message
            );
        }
        for resource in ["*", "resource:*", "resource:?", "path:/tmp/*"] {
            let error = config(&grant_config("kitx.system.info@1", resource))
                .expect_err("wildcard resource must be rejected");
            assert_eq!(error.code, "lifecycle.invalid_config");
            assert!(
                error.message.contains("wildcard") || error.message.contains("concrete"),
                "unexpected error for {resource}: {}",
                error.message
            );
        }
    }

    #[test]
    fn explicit_grants_accept_concrete_capability_and_resource() {
        let parsed = config(&grant_config("kitx.system.info@1", "device:camera"))
            .expect("concrete grant must be accepted");
        assert_eq!(parsed.grants.len(), 1);
        assert_eq!(parsed.grants[0].capabilities[0], "kitx.system.info@1");
        assert_eq!(parsed.grants[0].resources[0].as_spec(), "device:camera");
    }

    #[test]
    fn grants_require_positive_max_calls() {
        let missing = config(
            r#"{"bind":"127.0.0.1:0","ephemeralLabel":"lan","grants":[{"grantId":"grant-x","subject":{"kind":"device","id":"peer"},"capabilities":["kitx.system.info@1"],"resources":[]}]}"#,
        )
        .expect_err("missing constraints.maxCalls must be rejected");
        assert!(missing.message.contains("maxCalls"));
        let zero = config(
            r#"{"bind":"127.0.0.1:0","ephemeralLabel":"lan","grants":[{"grantId":"grant-x","subject":{"kind":"device","id":"peer"},"capabilities":["kitx.system.info@1"],"resources":[],"constraints":{"maxCalls":0}}]}"#,
        )
        .expect_err("zero maxCalls must be rejected");
        assert!(zero.message.contains("maxCalls"));
    }

    #[test]
    fn ephemeral_without_revocations_url_is_explicit_test_mode() {
        let parsed = config(r#"{"bind":"127.0.0.1:0","ephemeralLabel":"lan"}"#)
            .expect("ephemeral test config");
        assert!(parsed.revocations_url.is_none());
        assert!(matches!(parsed.identity, IdentitySource::Ephemeral { .. }));
    }

    #[test]
    fn identity_file_requires_cap_revocations_url() {
        let value = parse_json(r#"{"bind":"127.0.0.1:0","identityFile":"/tmp/id.json"}"#).unwrap();
        let error = NetworkConfig::from_json(&value, true).expect_err("must reject local-fresh");
        assert_eq!(error.code, "lifecycle.invalid_config");
        assert!(error.message.contains("revocationsUrl"));
    }

    #[test]
    fn test_only_fields_require_allow_test_network() {
        let value = parse_json(r#"{"bind":"127.0.0.1:0","ephemeralLabel":"lan"}"#).unwrap();
        let error = NetworkConfig::from_json(&value, false).expect_err("must reject ephemeral");
        assert_eq!(error.code, "lifecycle.invalid_config");
    }

    #[test]
    fn rejects_missing_identity() {
        let value = parse_json(r#"{"bind":"127.0.0.1:0"}"#).unwrap();
        assert!(NetworkConfig::from_json(&value, true).is_err());
    }
}
