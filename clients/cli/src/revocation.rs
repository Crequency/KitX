//! CLI 监听身份的可刷新吊销源（R3P1-01）。
//!
//! 设计：
//! - RefreshableRevocationOracle 实现 kitx_identity::RevocationOracle；状态由 refresh(now) 更新
//!   （checked_at_ms / entries / seq）。CAP HTTP 源为 HttpRevocationSource（GET /v1/revocations?since=）。
//! - local fresh 模式（source=None）：只给 loopback 临时测试身份用，每次 status 以当前时间刷新
//!   checked_at（不会在 5 分钟后 stale），不含任何实际吊销。
//! - 非 loopback 的 identity-file 必须显式给 --revocations-url；否则 CLI 直接拒绝启动。
//! - RevocationRefresher 在后台每 interval 刷新；RefreshableRevocationOracle::status_at 判断新鲜度，
//!   过期返回 Unknown（identity 层会 fail-closed）。
//! - 学会的 certId→nodeId 映射使 CAP 的 kind=device 吊销条目也能命中（kitx-identity 只给 (issuer,certId) 键）。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use kitx_identity::{
    verify_signature, Ed25519Signature, RevocationKey, RevocationOracle, RevocationStatus,
    TrustedIssuer,
};
use kitx_standard::json::JsonValue;

/// CAP 吊销列表签名域（KitX-Cloud crypto::DOMAIN_REVOCATION_LIST）。
pub const DOMAIN_REVOCATION_LIST: &str = "kitx.revocation-list.v1";

/// 一条吊销（CAP RevocationEntry；字段与 CAP 签名 payload 对齐）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevocationEntry {
    pub serial: u64,
    /// certificate | device | account
    pub kind: String,
    pub subject_id: String,
    pub account_id: String,
    pub revoked_at_ms: i64,
    pub reason: String,
    /// 不参与签名 payload，仅用于诊断。
    pub revoked_by: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct RevocationPage {
    pub issuer_id: Option<String>,
    pub seq: Option<u64>,
    pub updated_at_ms: i64,
    pub entries: Vec<RevocationEntry>,
}

/// 吊销列表来源（生产：HttpRevocationSource；测试：注入 fake）。
/// trust 只在验签来源（HttpRevocationSource）使用；fake 可忽略。
pub trait RevocationSource: Send + Sync {
    fn fetch(
        &self,
        since: Option<u64>,
        trust: Option<&TrustedIssuer>,
    ) -> Result<RevocationPage, String>;
}

/// CAP 吊销列表签名 payload（与 KitX-Cloud cert::revocation_list_payload 逐字节一致）：
/// version u16 BE (1) || seq u64 BE || updatedAtMs i64 BE || count u32 BE ||
/// per entry: serial u64 BE || lp(kind) || lp(subjectId) || lp(accountId) ||
///            revokedAtMs i64 BE || lp(reason); lp = len u32 BE + bytes。
pub fn revocation_list_payload(
    seq: u64,
    updated_at_ms: i64,
    entries: &[RevocationEntry],
) -> Vec<u8> {
    fn push_lp(out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(bytes);
    }
    let mut out = Vec::with_capacity(96 + entries.len() * 160);
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&updated_at_ms.to_be_bytes());
    out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for entry in entries {
        out.extend_from_slice(&entry.serial.to_be_bytes());
        push_lp(&mut out, entry.kind.as_bytes());
        push_lp(&mut out, entry.subject_id.as_bytes());
        push_lp(&mut out, entry.account_id.as_bytes());
        out.extend_from_slice(&entry.revoked_at_ms.to_be_bytes());
        push_lp(&mut out, entry.reason.as_bytes());
    }
    out
}

#[derive(Default)]
struct OracleState {
    checked_at_ms: i64,
    last_seq: Option<u64>,
    /// 上一次被接受的吊销列表 updatedAtMs（R5P1-01 重放保护）。
    last_updated_at_ms: Option<i64>,
    last_error: Option<String>,
    refreshes: u64,
    failures: u64,
    revoked_certs: HashMap<(String, String), (Option<i64>, Option<String>)>,
    revoked_nodes: HashSet<String>,
    revoked_accounts: HashSet<String>,
    cert_node: HashMap<(String, String), String>,
    cert_account: HashMap<(String, String), String>,
}

/// 可刷新的 RevocationOracle（没有外部源时为 loopback local-fresh 模式）。
pub struct RefreshableRevocationOracle {
    state: Mutex<OracleState>,
    source: Option<Arc<dyn RevocationSource>>,
    /// 验签吊销列表用的 pinned issuer（仅 with_source_and_trust 设置）。
    trust: Option<TrustedIssuer>,
    max_age_ms: i64,
}

impl RefreshableRevocationOracle {
    /// 无外部源，只做 loopback 临时身份的本地新鲜度（不含真实吊销）。
    pub fn local_fresh(now_ms: i64) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(OracleState {
                checked_at_ms: now_ms,
                ..OracleState::default()
            }),
            source: None,
            trust: None,
            max_age_ms: 300_000,
        })
    }

    /// 带外部吊销源（无 signer trust：只给 fake source 单测用；HttpRevocationSource 会拒绝）。
    pub fn with_source(
        source: Arc<dyn RevocationSource>,
        max_age_ms: i64,
        now_ms: i64,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(OracleState {
                checked_at_ms: now_ms,
                ..OracleState::default()
            }),
            source: Some(source),
            trust: None,
            max_age_ms: max_age_ms.max(1),
        })
    }

    /// 带外部吊销源 + pinned TrustedIssuer（生产用，HttpRevocationSource 用它验签/校 issuerId）。
    pub fn with_source_and_trust(
        source: Arc<dyn RevocationSource>,
        max_age_ms: i64,
        now_ms: i64,
        trust: TrustedIssuer,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(OracleState {
                checked_at_ms: now_ms,
                ..OracleState::default()
            }),
            source: Some(source),
            trust: Some(trust),
            max_age_ms: max_age_ms.max(1),
        })
    }

    pub fn has_source(&self) -> bool {
        self.source.is_some()
    }

    pub fn max_age_ms(&self) -> i64 {
        self.max_age_ms
    }

    pub fn last_error(&self) -> Option<String> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.last_error.clone())
    }

    pub fn last_seq(&self) -> Option<u64> {
        self.state.lock().ok().and_then(|state| state.last_seq)
    }

    /// 拉取 since=last_seq 的增量并按 kind 应用；成功时 checked_at=now、last_error=None。
    pub fn refresh(&self, now_ms: i64) -> Result<u64, String> {
        let Some(source) = &self.source else {
            return Ok(self.touch(now_ms));
        };
        let since = self.last_seq();
        match source.fetch(since, self.trust.as_ref()) {
            Ok(page) => {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                // seq 单调：回退视为拒绝（验签把 seq 与列表绑定，但不能接受旧列表重放）。
                if let (Some(previous), Some(seq)) = (state.last_seq, page.seq) {
                    if seq < previous {
                        let error =
                            format!("CAP revocation list seq rolled back: {seq} < {previous}");
                        state.failures += 1;
                        state.last_error = Some(error.clone());
                        return Err(error);
                    }
                }
                // R5P1-01：seq 不降是不够的——明文 HTTP 的 MITM 可以反复回放同一份
                // "签名有效、seq=当前" 的旧页面。要求 updatedAtMs：
                //  - 必须在 max_age 的新鲜窗内（不能是旧时间戳）；
                //  - 不能比上次接受的值更旧（回退拒绝）；
                //  - 只有严格大于上次的 updatedAtMs 才把 checked_at 推进到 now（同一 page
                //    反复重放不会无限续 fresh，旧页最终 stale → Unknown）。
                let age = now_ms.saturating_sub(page.updated_at_ms);
                if age > self.max_age_ms {
                    let error = format!(
                        "CAP revocation list is stale: updatedAtMs is {age} ms old (max {} ms)",
                        self.max_age_ms
                    );
                    state.failures += 1;
                    state.last_error = Some(error.clone());
                    return Err(error);
                }
                if page.updated_at_ms > now_ms.saturating_add(60_000) {
                    let error = format!(
                        "CAP revocation list updatedAtMs is too far in the future: {} > {now_ms}+60000",
                        page.updated_at_ms
                    );
                    state.failures += 1;
                    state.last_error = Some(error.clone());
                    return Err(error);
                }
                if let Some(previous_updated) = state.last_updated_at_ms {
                    if page.updated_at_ms < previous_updated {
                        let error = format!(
                            "CAP revocation list updatedAtMs rolled back: {} < {previous_updated}",
                            page.updated_at_ms
                        );
                        state.failures += 1;
                        state.last_error = Some(error.clone());
                        return Err(error);
                    }
                }
                let advances_freshness = state
                    .last_updated_at_ms
                    .map(|previous_updated| page.updated_at_ms > previous_updated)
                    .unwrap_or(true);
                let issuer = page
                    .issuer_id
                    .clone()
                    .or_else(|| {
                        self.trust
                            .as_ref()
                            .map(|trust| trust.issuer_id.as_str().to_string())
                    })
                    .unwrap_or_default();
                for entry in &page.entries {
                    match entry.kind.as_str() {
                        "certificate" => {
                            state.revoked_certs.insert(
                                (issuer.clone(), entry.subject_id.clone()),
                                (Some(entry.revoked_at_ms), Some(entry.reason.clone())),
                            );
                        }
                        "device" => {
                            state.revoked_nodes.insert(entry.subject_id.clone());
                        }
                        "account" => {
                            state.revoked_accounts.insert(entry.subject_id.clone());
                        }
                        _ => {}
                    }
                }
                if let Some(seq) = page.seq {
                    state.last_seq = Some(seq);
                }
                if advances_freshness {
                    state.checked_at_ms = now_ms;
                }
                state.last_updated_at_ms = Some(page.updated_at_ms);
                state.last_error = None;
                state.refreshes += 1;
                Ok(state.last_seq.unwrap_or(0))
            }
            Err(error) => {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.failures += 1;
                state.last_error = Some(error.clone());
                Err(error)
            }
        }
    }

    /// 仅在 local-fresh（无源）模式使用：把 checked_at 推进到 now。
    pub fn touch(&self, now_ms: i64) -> u64 {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.checked_at_ms = now_ms;
        state.last_seq.unwrap_or(0)
    }

    /// 记住 (issuer, certId) → (nodeId, accountId) 映射（让 CAP 的 kind=device / account
    /// 吊销条目也能命中 RevocationKey(issuer, certId)）。
    ///
    /// **安全前提（P0 回归）**：调用方必须先完成签发者签名/有效期/NodeId 绑定验证
    /// （kitx_identity::verify_device_certificate 成功），严禁把未认证的证书字段写进来。
    /// LearningIdentityProvider 只在 verify_device_certificate 成功后调用本方法。
    pub fn learn_certificate(
        &self,
        issuer_id: &str,
        cert_id: &str,
        node_id: &str,
        account_id: &str,
    ) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = (issuer_id.to_string(), cert_id.to_string());
        state.cert_node.insert(key.clone(), node_id.to_string());
        state.cert_account.insert(key, account_id.to_string());
    }

    pub fn status_at(&self, key: &RevocationKey, now_ms: i64) -> RevocationStatus {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let issuer = key.issuer_id.as_str().to_string();
        let cert = key.cert_id.as_str().to_string();
        if let Some((revoked_at, reason)) = state.revoked_certs.get(&(issuer.clone(), cert.clone()))
        {
            return RevocationStatus::Revoked {
                revoked_at_ms: *revoked_at,
                reason: reason.clone(),
            };
        }
        if let Some(node_id) = state.cert_node.get(&(issuer.clone(), cert.clone())) {
            if state.revoked_nodes.contains(node_id) {
                return RevocationStatus::Revoked {
                    revoked_at_ms: None,
                    reason: Some("device revoked".to_string()),
                };
            }
        }
        if let Some(account_id) = state.cert_account.get(&(issuer, cert)) {
            if state.revoked_accounts.contains(account_id) {
                return RevocationStatus::Revoked {
                    revoked_at_ms: None,
                    reason: Some("account revoked".to_string()),
                };
            }
        }
        if self.source.is_none() {
            // loopback 临时身份：本地新鲜度随查询时间推进，不引入 stale。
            state.checked_at_ms = now_ms;
            return RevocationStatus::NotRevoked {
                checked_at_ms: now_ms,
            };
        }
        if state.refreshes == 0 {
            return RevocationStatus::Unknown {
                reason: Some("revocation oracle has not been refreshed yet".to_string()),
            };
        }
        if now_ms.saturating_sub(state.checked_at_ms) <= self.max_age_ms {
            RevocationStatus::NotRevoked {
                checked_at_ms: state.checked_at_ms,
            }
        } else {
            RevocationStatus::Unknown {
                reason: Some(
                    "revocation oracle is stale; refresh from the CAP is required".to_string(),
                ),
            }
        }
    }
}

impl RevocationOracle for RefreshableRevocationOracle {
    fn status(&self, key: &RevocationKey) -> RevocationStatus {
        let now = now_unix_ms();
        if self.source.is_none() {
            // local_fresh 没有真实观察时刻：返回“过去 maxAge/2”的合成观察。
            // 握手侧捕获的 now 比本次调用早几毫秒，若 checked_at=now 会被判为 future；
            // 合成值同时保证 maxAge 内的新鲜度。
            self.status_at(key, now.saturating_sub(self.max_age_ms / 2))
        } else {
            self.status_at(key, now)
        }
    }
}

/// CAP GET /v1/revocations?since=<seq>（公开端点）→ RevocationPage。
pub struct HttpRevocationSource {
    base_url: String,
    token: Option<String>,
    timeout_ms: u64,
    /// TLS 客户端配置（https:// CAP 需要，如 --tls-ca 注入的 TlsClientConfig）。
    tls: Option<kitx_account::TlsClientConfig>,
}

impl HttpRevocationSource {
    pub fn new(base_url: impl Into<String>, token: Option<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token,
            timeout_ms: 10_000,
            tls: None,
        }
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms.max(1);
        self
    }

    /// 注入 TLS 客户端配置（rustls，验证链与主机名；无关闭验证的开关）。
    pub fn with_tls(mut self, tls: kitx_account::TlsClientConfig) -> Self {
        self.tls = Some(tls);
        self
    }

    /// 以 CA PEM 文件作为信任锚并启用 https://（--tls-ca <pem>）。
    pub fn with_tls_ca_pem_file(
        self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<Self, kitx_account::AuthorityError> {
        Ok(self.with_tls(kitx_account::TlsClientConfig::from_ca_pem_file(path)?))
    }

    fn endpoint(&self, since: Option<u64>) -> String {
        match since {
            Some(seq) => format!("{}/v1/revocations?since={seq}", self.base_url),
            None => format!("{}/v1/revocations", self.base_url),
        }
    }
}

impl RevocationSource for HttpRevocationSource {
    fn fetch(
        &self,
        since: Option<u64>,
        trust: Option<&TrustedIssuer>,
    ) -> Result<RevocationPage, String> {
        // P1：没有 pinned issuer 就不接受吊销列表（不能退回"HTTP200 即 fresh"）。
        let Some(trust) = trust else {
            return Err(
                "CAP revocation list verification requires the pinned TrustedIssuer".to_string(),
            );
        };
        use kitx_account::{HttpRequest, HttpTransport, StdHttpTransport};
        let mut transport = StdHttpTransport::new(self.timeout_ms);
        if let Some(tls) = &self.tls {
            transport = transport.with_tls(tls.clone());
        }
        let mut headers: Vec<(String, String)> =
            vec![("Accept".to_string(), "application/json".to_string())];
        if let Some(token) = &self.token {
            if !token.is_empty() {
                headers.push(("Authorization".to_string(), format!("Bearer {token}")));
            }
        }
        let request = HttpRequest {
            method: "GET".to_string(),
            url: self.endpoint(since),
            headers,
            body: Vec::new(),
        };
        let response = transport.send(request).map_err(|error| error.message)?;
        if response.status != 200 {
            return Err(format!(
                "CAP /v1/revocations returned HTTP {}",
                response.status
            ));
        }
        let text = std::str::from_utf8(&response.body)
            .map_err(|_| "CAP revocations response is not UTF-8".to_string())?;
        let value = kitx_standard::json::parse_json(text)
            .map_err(|error| format!("CAP revocations response is not JSON: {error}"))?;

        parse_signed_revocation_list(&value, trust, since)
    }
}

fn parse_signed_revocation_list(
    value: &JsonValue,
    trust: &TrustedIssuer,
    since: Option<u64>,
) -> Result<RevocationPage, String> {
    // 1) issuer pin：响应 must 自报 pinned issuerId。
    let issuer_id = value
        .lookup("issuerId")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "CAP revocation list missing issuerId".to_string())?;
    if issuer_id != trust.issuer_id.as_str() {
        return Err(format!(
            "CAP revocation list issuerId mismatch: got {issuer_id}, pinned {}",
            trust.issuer_id.as_str()
        ));
    }
    // 2) seq 单调（相对上一次可信的 since）。
    let seq = value
        .lookup("seq")
        .and_then(json_u64)
        .ok_or_else(|| "CAP revocation list missing seq".to_string())?;
    if let Some(previous) = since {
        if seq < previous {
            return Err(format!(
                "CAP revocation list seq rolled back: {seq} < {previous}"
            ));
        }
    }
    let updated_at_ms = value
        .lookup("updatedAtMs")
        .and_then(json_i64)
        .ok_or_else(|| "CAP revocation list missing updatedAtMs".to_string())?;
    let signature_text = value
        .lookup("signature")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "CAP revocation list missing signature".to_string())?;
    let signature = Ed25519Signature::from_base64url(signature_text)
        .map_err(|error| format!("CAP revocation list signature is not base64url: {error}"))?;

    // 3) 严格解析签名 payload 需要的全部字段（缺一不可；缺失/类型错直接拒绝）。
    let entries_value = value
        .lookup("entries")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "CAP revocations response has no entries array".to_string())?;
    let mut entries = Vec::with_capacity(entries_value.len());
    for (index, item) in entries_value.iter().enumerate() {
        let serial = item
            .lookup("serial")
            .and_then(json_u64)
            .ok_or_else(|| format!("CAP revocation entry {index}: missing/invalid serial"))?;
        let kind = item
            .lookup("kind")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("CAP revocation entry {index}: missing kind"))?
            .to_string();
        let subject_id = item
            .lookup("subjectId")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("CAP revocation entry {index}: missing subjectId"))?
            .to_string();
        let account_id = item
            .lookup("accountId")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("CAP revocation entry {index}: missing accountId"))?
            .to_string();
        let revoked_at_ms = item
            .lookup("revokedAtMs")
            .and_then(json_i64)
            .ok_or_else(|| format!("CAP revocation entry {index}: missing/invalid revokedAtMs"))?;
        let reason = item
            .lookup("reason")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("CAP revocation entry {index}: missing reason"))?
            .to_string();
        entries.push(RevocationEntry {
            serial,
            kind,
            subject_id,
            account_id,
            revoked_at_ms,
            reason,
            revoked_by: item
                .lookup("revokedBy")
                .and_then(JsonValue::as_str)
                .map(str::to_string),
        });
    }

    // 4) issuer 根公钥验签（kitx-signature-v1 域分离：kitx.revocation-list.v1）。
    let payload = revocation_list_payload(seq, updated_at_ms, &entries);
    verify_signature(
        &trust.root_public_key,
        DOMAIN_REVOCATION_LIST,
        &payload,
        &signature,
    )
    .map_err(|error| format!("CAP revocation list signature verification failed: {error}"))?;

    Ok(RevocationPage {
        issuer_id: Some(issuer_id.to_string()),
        seq: Some(seq),
        updated_at_ms,
        entries,
    })
}

fn json_u64(value: &JsonValue) -> Option<u64> {
    if let Some(text) = value.as_str() {
        text.parse::<u64>().ok()
    } else {
        value
            .as_integer()
            .and_then(|number| u64::try_from(number).ok())
    }
}

fn json_i64(value: &JsonValue) -> Option<i64> {
    if let Some(text) = value.as_str() {
        text.parse::<i64>().ok()
    } else {
        value
            .as_integer()
            .and_then(|number| i64::try_from(number).ok())
    }
}

fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// 后台刷新线程：每 interval_ms 调 oracle.refresh(now)；Drop/stop 置位并 join。
pub struct RevocationRefresher {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl RevocationRefresher {
    pub fn start(oracle: Arc<RefreshableRevocationOracle>, interval_ms: u64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let interval = Duration::from_millis(interval_ms.max(200));
        let handle = thread::Builder::new()
            .name("kitx-revocation-refresh".to_string())
            .spawn(move || {
                let mut waited = Duration::ZERO;
                while !thread_stop.load(Ordering::Relaxed) {
                    let slice = Duration::from_millis(100);
                    thread::sleep(slice);
                    waited += slice;
                    if waited < interval {
                        continue;
                    }
                    waited = Duration::ZERO;
                    if thread_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let _ = oracle.refresh(now_unix_ms());
                }
            })
            .ok();
        Self { stop, handle }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RevocationRefresher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_identity::{CertId, IssuerId};

    struct FakeSource {
        entries: Mutex<Vec<RevocationEntry>>,
        seq: Mutex<Option<u64>>,
        updated_at_ms: Mutex<i64>,
        issuer: String,
        fail: AtomicBool,
    }

    impl RevocationSource for FakeSource {
        fn fetch(
            &self,
            _since: Option<u64>,
            _trust: Option<&TrustedIssuer>,
        ) -> Result<RevocationPage, String> {
            if self.fail.load(Ordering::SeqCst) {
                return Err("simulated refresh failure".to_string());
            }
            let entries = self.entries.lock().unwrap().clone();
            Ok(RevocationPage {
                issuer_id: Some(self.issuer.clone()),
                seq: *self.seq.lock().unwrap(),
                updated_at_ms: *self.updated_at_ms.lock().unwrap(),
                entries,
            })
        }
    }

    fn entry(serial: u64, kind: &str, subject: &str, revoked_at_ms: i64) -> RevocationEntry {
        RevocationEntry {
            serial,
            kind: kind.to_string(),
            subject_id: subject.to_string(),
            account_id: "acct-test".to_string(),
            revoked_at_ms,
            reason: "test".to_string(),
            revoked_by: None,
        }
    }

    fn key(issuer: &str, cert: &str) -> RevocationKey {
        RevocationKey {
            issuer_id: IssuerId::parse(issuer).unwrap(),
            cert_id: CertId::parse(cert).unwrap(),
        }
    }

    fn source(issuer: &str) -> Arc<FakeSource> {
        Arc::new(FakeSource {
            entries: Mutex::new(Vec::new()),
            seq: Mutex::new(Some(1)),
            updated_at_ms: Mutex::new(1_000),
            issuer: issuer.to_string(),
            fail: AtomicBool::new(false),
        })
    }

    #[test]
    fn source_oracle_goes_stale_without_refresh_and_recovers_after_refresh() {
        let src = source("issuer.kitx.test");
        let oracle = RefreshableRevocationOracle::with_source(src.clone(), 100, 1_000);
        assert_eq!(oracle.refresh(1_000).unwrap(), 1);
        let k = key("issuer.kitx.test", "cert-1");
        match oracle.status_at(&k, 1_050) {
            RevocationStatus::NotRevoked { checked_at_ms } => assert_eq!(checked_at_ms, 1_000),
            other => panic!("expected NotRevoked, got {other:?}"),
        }
        assert!(matches!(
            oracle.status_at(&k, 1_200),
            RevocationStatus::Unknown { .. }
        ));
        *src.updated_at_ms.lock().unwrap() = 1_200;
        assert_eq!(oracle.refresh(1_200).unwrap(), 1);
        assert!(matches!(
            oracle.status_at(&k, 1_250),
            RevocationStatus::NotRevoked { .. }
        ));
    }

    #[test]
    fn certificate_revocation_from_source_is_observed_after_refresh() {
        let src = source("issuer.kitx.test");
        let oracle = RefreshableRevocationOracle::with_source(src.clone(), 100, 1_000);
        oracle.refresh(1_000).unwrap();
        let k = key("issuer.kitx.test", "cert-2");
        assert!(matches!(
            oracle.status_at(&k, 1_010),
            RevocationStatus::NotRevoked { .. }
        ));
        src.entries
            .lock()
            .unwrap()
            .push(entry(1, "certificate", "cert-2", 1_020));
        *src.updated_at_ms.lock().unwrap() = 1_030;
        oracle.refresh(1_030).unwrap();
        assert!(matches!(
            oracle.status_at(&k, 1_035),
            RevocationStatus::Revoked { .. }
        ));
    }

    #[test]
    fn device_revocation_matches_after_learning_certificate_mapping() {
        let src = source("issuer.kitx.test");
        let oracle = RefreshableRevocationOracle::with_source(src.clone(), 100, 1_000);
        oracle.refresh(1_000).unwrap();
        oracle.learn_certificate("issuer.kitx.test", "cert-3", "node-3", "acct-test");
        src.entries
            .lock()
            .unwrap()
            .push(entry(1, "device", "node-3", 1_010));
        *src.updated_at_ms.lock().unwrap() = 1_020;
        oracle.refresh(1_020).unwrap();
        let k = key("issuer.kitx.test", "cert-3");
        assert!(matches!(
            oracle.status_at(&k, 1_030),
            RevocationStatus::Revoked { .. }
        ));
        let other = key("issuer.kitx.test", "cert-4");
        assert!(matches!(
            oracle.status_at(&other, 1_030),
            RevocationStatus::NotRevoked { .. }
        ));
    }

    #[test]
    fn local_fresh_oracle_never_goes_stale() {
        let oracle = RefreshableRevocationOracle::local_fresh(1_000);
        let k = key("issuer.kitx.test", "cert-1");
        let far_future = 1_000 + 10_000_000;
        match oracle.status_at(&k, far_future) {
            RevocationStatus::NotRevoked { checked_at_ms } => assert_eq!(checked_at_ms, far_future),
            other => panic!("expected NotRevoked, got {other:?}"),
        }
    }

    #[test]
    fn failed_refresh_sets_error_and_does_not_advance_checked_at() {
        let src = source("issuer.kitx.test");
        let oracle = RefreshableRevocationOracle::with_source(src.clone(), 10_000, 1_000);
        oracle.refresh(1_000).unwrap();
        src.fail.store(true, Ordering::SeqCst);
        assert!(oracle.refresh(2_000).is_err());
        assert_eq!(
            oracle.last_error().as_deref(),
            Some("simulated refresh failure")
        );
        match oracle.status_at(&key("issuer.kitx.test", "cert-1"), 2_000) {
            RevocationStatus::NotRevoked { checked_at_ms } => assert_eq!(checked_at_ms, 1_000),
            other => panic!("expected NotRevoked with old checked_at, got {other:?}"),
        }
    }

    #[test]
    fn seq_rollback_from_source_is_rejected() {
        let src = source("issuer.kitx.test");
        let oracle = RefreshableRevocationOracle::with_source(src.clone(), 10_000, 1_000);
        oracle.refresh(1_000).unwrap();
        assert_eq!(oracle.last_seq(), Some(1));
        *src.seq.lock().unwrap() = Some(0);
        assert!(oracle.refresh(1_100).is_err());
        assert_eq!(oracle.last_seq(), Some(1));
        assert!(oracle
            .last_error()
            .as_deref()
            .unwrap_or("")
            .contains("rolled back"));
    }

    #[test]
    fn account_revocation_matches_after_learning_certificate_mapping() {
        let src = source("issuer.kitx.test");
        let oracle = RefreshableRevocationOracle::with_source(src.clone(), 100, 1_000);
        oracle.refresh(1_000).unwrap();
        oracle.learn_certificate("issuer.kitx.test", "cert-5", "node-5", "acct-5");
        src.entries
            .lock()
            .unwrap()
            .push(entry(1, "account", "acct-5", 1_010));
        *src.updated_at_ms.lock().unwrap() = 1_020;
        oracle.refresh(1_020).unwrap();
        assert!(matches!(
            oracle.status_at(&key("issuer.kitx.test", "cert-5"), 1_030),
            RevocationStatus::Revoked { .. }
        ));
        assert!(matches!(
            oracle.status_at(&key("issuer.kitx.test", "cert-6"), 1_030),
            RevocationStatus::NotRevoked { .. }
        ));
    }

    fn json_u(n: u64) -> JsonValue {
        JsonValue::Number(kitx_standard::json::Number::new(n.to_string()))
    }

    fn signed_page_json(
        issuer: &kitx_identity::IssuerSigningKey,
        seq: u64,
        updated_at_ms: i64,
        entries: &[RevocationEntry],
    ) -> JsonValue {
        let payload = revocation_list_payload(seq, updated_at_ms, entries);
        let signature = issuer
            .sign(DOMAIN_REVOCATION_LIST, &payload)
            .expect("issuer sign");
        let entry_values: Vec<JsonValue> = entries
            .iter()
            .map(|entry| {
                JsonValue::Object(vec![
                    ("serial".to_string(), json_u(entry.serial)),
                    ("kind".to_string(), JsonValue::String(entry.kind.clone())),
                    (
                        "subjectId".to_string(),
                        JsonValue::String(entry.subject_id.clone()),
                    ),
                    (
                        "accountId".to_string(),
                        JsonValue::String(entry.account_id.clone()),
                    ),
                    (
                        "revokedAtMs".to_string(),
                        json_u(entry.revoked_at_ms.max(0) as u64),
                    ),
                    (
                        "reason".to_string(),
                        JsonValue::String(entry.reason.clone()),
                    ),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (
                "issuerId".to_string(),
                JsonValue::String(issuer.issuer_id().as_str().to_string()),
            ),
            ("seq".to_string(), json_u(seq)),
            (
                "updatedAtMs".to_string(),
                json_u(updated_at_ms.max(0) as u64),
            ),
            ("entries".to_string(), JsonValue::Array(entry_values)),
            (
                "signature".to_string(),
                JsonValue::String(signature.to_base64url()),
            ),
        ])
    }

    #[test]
    fn signed_revocation_list_verifies_and_tamper_is_rejected() {
        let issuer = kitx_identity::IssuerSigningKey::from_seed(
            IssuerId::parse("issuer.kitx.test").unwrap(),
            &[0x77u8; 32],
        );
        let trust = issuer.trusted_issuer();
        let entries = vec![entry(1, "certificate", "cert-unique-XYZ-9", 2_000)];
        let page = signed_page_json(&issuer, 5, 2_100, &entries);
        let parsed = parse_signed_revocation_list(&page, &trust, None).expect("valid signature");
        assert_eq!(parsed.seq, Some(5));
        assert_eq!(parsed.entries.len(), 1);

        // 篡改条目内容 → 签名验证失败。
        let text = kitx_standard::json::to_json_string(&page);
        let tampered_text = text.replace("cert-unique-XYZ-9", "cert-unique-XYZ-8");
        let tampered = kitx_standard::json::parse_json(&tampered_text).unwrap();
        assert!(parse_signed_revocation_list(&tampered, &trust, None).is_err());
    }

    #[test]
    fn revocation_list_with_wrong_issuer_or_wrong_signer_is_rejected() {
        let issuer = kitx_identity::IssuerSigningKey::from_seed(
            IssuerId::parse("issuer.kitx.test").unwrap(),
            &[0x77u8; 32],
        );
        let other = kitx_identity::IssuerSigningKey::from_seed(
            IssuerId::parse("issuer.kitx.test").unwrap(),
            &[0x88u8; 32],
        );
        let trust = issuer.trusted_issuer();
        let entries = vec![entry(1, "device", "node-x", 2_000)];

        // 其它 issuerId：issuer pin 失败。
        let other_issuer = kitx_identity::IssuerSigningKey::from_seed(
            IssuerId::parse("issuer.other.test").unwrap(),
            &[0x77u8; 32],
        );
        let page = signed_page_json(&other_issuer, 1, 2_100, &entries);
        let error = parse_signed_revocation_list(&page, &trust, None).unwrap_err();
        assert!(error.contains("issuerId"), "{error}");

        // 正确 issuerId 但签名来自另一把根钥：冒名签发失败。
        let wrong = signed_page_json(&other, 1, 2_100, &entries);
        let wrong_text = kitx_standard::json::to_json_string(&wrong)
            .replace(other.issuer_id().as_str(), issuer.issuer_id().as_str());
        let wrong = kitx_standard::json::parse_json(&wrong_text).unwrap();
        let error = parse_signed_revocation_list(&wrong, &trust, None).unwrap_err();
        assert!(error.contains("signature"), "{error}");
    }

    #[test]
    fn replayed_same_page_cannot_keep_oracle_fresh_forever() {
        let src = source("issuer.kitx.test");
        let oracle = RefreshableRevocationOracle::with_source(src.clone(), 100, 1_000);
        oracle.refresh(1_000).unwrap();
        let k = key("issuer.kitx.test", "cert-1");
        // MITM 循环回放同一份签名有效的 page（seq 不变、updatedAtMs 不变）。
        for replay_at in [1_020i64, 1_040, 1_060, 1_080] {
            assert_eq!(oracle.refresh(replay_at).unwrap(), 1);
            match oracle.status_at(&k, replay_at) {
                RevocationStatus::NotRevoked { checked_at_ms } => assert_eq!(checked_at_ms, 1_000),
                other => panic!("expected still-fresh at {replay_at}, got {other:?}"),
            }
        }
        // 重放不能续期：原 checked_at=1000，超过 max_age=100 即 Unknown。
        assert!(matches!(
            oracle.status_at(&k, 1_101),
            RevocationStatus::Unknown { .. }
        ));
        // updatedAtMs 已经太旧：再 refresh 同一页直接拒绝（不会变 fresh）。
        assert!(oracle.refresh(1_101).is_err());
    }

    #[test]
    fn new_updated_at_ms_advances_checked_at_again() {
        let src = source("issuer.kitx.test");
        let oracle = RefreshableRevocationOracle::with_source(src.clone(), 100, 1_000);
        oracle.refresh(1_000).unwrap();
        let k = key("issuer.kitx.test", "cert-1");
        assert!(matches!(
            oracle.status_at(&k, 1_150),
            RevocationStatus::Unknown { .. }
        ));
        *src.updated_at_ms.lock().unwrap() = 1_150;
        oracle.refresh(1_150).unwrap();
        match oracle.status_at(&k, 1_160) {
            RevocationStatus::NotRevoked { checked_at_ms } => assert_eq!(checked_at_ms, 1_150),
            other => panic!("expected refreshed NotRevoked, got {other:?}"),
        }
    }

    #[test]
    fn older_updated_at_ms_is_rejected_even_with_equal_or_higher_seq() {
        let src = source("issuer.kitx.test");
        let oracle = RefreshableRevocationOracle::with_source(src.clone(), 10_000, 2_000);
        *src.seq.lock().unwrap() = Some(2);
        *src.updated_at_ms.lock().unwrap() = 2_000;
        oracle.refresh(2_000).unwrap();

        // seq 相同，但 replayed updatedAtMs 更旧 → Err。
        *src.updated_at_ms.lock().unwrap() = 1_900;
        let error = oracle.refresh(2_100).unwrap_err();
        assert!(error.contains("updatedAtMs"), "{error}");

        // 甚至 seq 更高但 updatedAtMs 倒退 → 仍拒。
        *src.seq.lock().unwrap() = Some(3);
        let error = oracle.refresh(2_100).unwrap_err();
        assert!(error.contains("updatedAtMs"), "{error}");
        assert_eq!(oracle.last_seq(), Some(2));
    }

    #[test]
    fn updated_at_ms_outside_freshness_window_is_rejected() {
        let src = source("issuer.kitx.test");
        let oracle = RefreshableRevocationOracle::with_source(src.clone(), 100, 1_000);
        // 首刷 now=1000 / updated=1000；到 1500 时旧页面仍 seq=1、updated=1000 → stale 拒绝。
        let error = oracle.refresh(1_500).unwrap_err();
        assert!(error.contains("stale"), "{error}");
        assert_eq!(
            oracle.last_error().as_deref().map(|e| e.contains("stale")),
            Some(true)
        );
        // 有明确新 updatedAtMs 才恢复。
        *src.updated_at_ms.lock().unwrap() = 1_500;
        *src.seq.lock().unwrap() = Some(2);
        oracle.refresh(1_500).unwrap();
        assert!(matches!(
            oracle.status_at(&key("issuer.kitx.test", "cert-1"), 1_500),
            RevocationStatus::NotRevoked { .. }
        ));
    }
}
