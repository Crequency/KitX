//! `AccountAuthority` 的 HTTP/JSON 适配层（对应 CAP 的 `POST /v1/sync` 与 `GET snapshot`）。
//!
//! - wire JSON 编解码在 `wire`（sync）与 `snapshot`（CAP snapshot → `AccountSnapshot`）；
//! - 传输通过 [`HttpTransport`] 注入：测试 / 会话层可以换成 m3-session 的加密通道；
//! - [`StdHttpTransport`] 是最小同步 HTTP/1.1 客户端：支持 `https://`（rustls 0.23 + ring provider，
//!   证书链与主机名验证；CA 用 [`TlsClientConfig`] 注入）与 `http://`。**明文 `http://` 只允许 loopback**
//!   （127.0.0.0/8、::1、localhost），非 loopback 默认拒绝（`insecure_transport`）；仅显式
//!   `.allow_plaintext_non_loopback(true)` 才放行（本机联调/受控测试，不要用于生产）。
//! - `https://` 未配置 TLS 时返回 `tls_not_configured`；用 `StdHttpTransport::with_tls(...)`、
//!   `with_tls_ca_pem_file(...)` 或 `with_webpki_roots()` 配置。
//! - 仍是无 chunked / keep-alive / 压缩 / 重定向的同步小客户端；TLS 仅客户端，无 mTLS / OCSP / CRL。
//! - 认证用 `Authorization: Bearer <access token>`（只放 header，不放 query）；token 由调用方
//!   通过 `with_access_token` / `set_access_token` 更新（登录 / refresh 由账户认证模块负责）；
//! - **不改写** SyncRequest / Operation 的任何字段，不解析或重写 cursor；
//! - 非 2xx 的 CAP 错误对象（`{code,layer,retryable,message,details,retryAfterMs?}`）映射到
//!   `AuthorityError { code, message, status, retryable, retry_after_ms, details_kind }`；
//!   HTTP 层没有业务拒绝——业务拒绝仍在 `SyncResponse.receipts`。

use std::io::{Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use kitx_standard::json::JsonValue;
use rustls::pki_types::ServerName;

use crate::error::AuthorityError;
use crate::ids::AccountScope;
use crate::snapshot;
use crate::sync::{AccountAuthority, SnapshotRequest, SnapshotResponse, SyncRequest, SyncResponse};
use crate::tls::TlsClientConfig;
use crate::wire;

/// 缺省超时（与 CAP HTTP 层 10s 读写的建议一致）。
pub const DEFAULT_HTTP_TIMEOUT_MS: u64 = 10_000;
/// 读取响应体的上限（防滥用；CAP 请求体上限 1 MiB，快照可更大）。
pub const MAX_HTTP_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// 传输无关的 HTTP 请求。`url` 是绝对 URL（`http://host[:port]/path?query`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpRequest {
    /// 大小写不敏感地取 header 值。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// 传输无关的 HTTP 响应。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// 大小写不敏感地取 header 值。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// HTTP 传输边界：真实 socket（[`StdHttpTransport`]）或测试 / 加密会话适配器。
pub trait HttpTransport {
    fn send(&mut self, request: HttpRequest) -> Result<HttpResponse, AuthorityError>;
}

/// URL 只接受 `http://` / `https://`（小写 scheme；不支持 userinfo、fragment 会被忽略为路径 `/`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HttpScheme {
    Http,
    Https,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedHttpUrl {
    scheme: HttpScheme,
    /// DNS 名或 IP 字面量（IPv6 不带方括号）。
    host: String,
    port: u16,
    /// 原样用作 Host header（`host[:port]` 或 `[v6]:port`）。
    authority: String,
    /// 请求目标：`/path?query`。
    path: String,
}

impl ParsedHttpUrl {
    fn is_loopback(&self) -> bool {
        is_loopback_host(&self.host)
    }
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>()
        .map(|address| address.is_loopback())
        .unwrap_or(false)
}

fn invalid_url(message: impl Into<String>) -> AuthorityError {
    AuthorityError::new("invalid_url", message)
}

fn parse_http_url(url: &str) -> Result<ParsedHttpUrl, AuthorityError> {
    let (scheme, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (HttpScheme::Https, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (HttpScheme::Http, rest)
    } else {
        return Err(invalid_url(
            "URL must start with http:// or https:// (lowercase scheme)",
        ));
    };
    if rest.is_empty() {
        return Err(invalid_url("URL has no host"));
    }
    if rest.bytes().any(|byte| byte <= 0x20 || byte == 0x7f) {
        return Err(AuthorityError::new(
            "invalid_request",
            "URL contains whitespace or control characters",
        ));
    }
    let authority_end = rest
        .find(|character| character == '/' || character == '?' || character == '#')
        .unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return Err(invalid_url("URL has no host"));
    }
    if authority.contains('@') {
        return Err(invalid_url("userinfo in URL is not supported"));
    }
    let (host, port) = parse_host_port(authority, scheme)?;
    let remainder = &rest[authority_end..];
    let path = if remainder.is_empty() {
        "/".to_string()
    } else if remainder.starts_with('?') {
        format!("/{remainder}")
    } else if remainder.starts_with('#') {
        "/".to_string()
    } else {
        remainder.to_string()
    };
    Ok(ParsedHttpUrl {
        scheme,
        host,
        port,
        authority: authority.to_string(),
        path,
    })
}

fn parse_host_port(authority: &str, scheme: HttpScheme) -> Result<(String, u16), AuthorityError> {
    let default_port = match scheme {
        HttpScheme::Http => 80,
        HttpScheme::Https => 443,
    };
    if let Some(rest) = authority.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return Err(invalid_url("invalid bracketed IPv6 host"));
        };
        let host = &rest[..end];
        let after = &rest[end + 1..];
        let port = if after.is_empty() {
            default_port
        } else if let Some(port_text) = after.strip_prefix(':') {
            parse_port(port_text)?
        } else {
            return Err(invalid_url("invalid bracketed IPv6 host suffix"));
        };
        if host.is_empty() {
            return Err(invalid_url("URL has no host"));
        }
        return Ok((host.to_string(), port));
    }
    if let Some((host, port_text)) = authority.rsplit_once(':') {
        if host.is_empty() || port_text.is_empty() {
            return Err(invalid_url("URL host or port is empty"));
        }
        let port = parse_port(port_text)?;
        return Ok((host.to_string(), port));
    }
    Ok((authority.to_string(), default_port))
}

fn parse_port(text: &str) -> Result<u16, AuthorityError> {
    let port: u16 = text
        .parse()
        .map_err(|_| invalid_url("URL port is not a valid u16"))?;
    if port == 0 {
        return Err(invalid_url("URL port must not be 0"));
    }
    Ok(port)
}

/// `AccountAuthority` → CAP HTTP wire 的适配器。
pub struct HttpAccountAuthority<T> {
    transport: T,
    base_url: String,
    scope: AccountScope,
    actor_node_id: String,
    access_token: String,
}

impl<T: HttpTransport> HttpAccountAuthority<T> {
    /// `base_url` 例如 `http://127.0.0.1:56895`（允许带路径前缀 / 结尾斜杠）。
    pub fn new(
        transport: T,
        base_url: impl Into<String>,
        scope: AccountScope,
        actor_node_id: impl Into<String>,
        access_token: impl Into<String>,
    ) -> Self {
        Self {
            transport,
            base_url: base_url.into(),
            scope,
            actor_node_id: actor_node_id.into(),
            access_token: access_token.into(),
        }
    }

    pub fn with_access_token(mut self, access_token: impl Into<String>) -> Self {
        self.access_token = access_token.into();
        self
    }

    /// 更新 Bearer token（登录 / refresh 之后）。
    pub fn set_access_token(&mut self, access_token: impl Into<String>) {
        self.access_token = access_token.into();
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn scope(&self) -> &AccountScope {
        &self.scope
    }

    pub fn actor_node_id(&self) -> &str {
        &self.actor_node_id
    }

    fn endpoint(&self, path: &str) -> String {
        let base = self.base_url.trim_end_matches('/');
        if path.starts_with('/') {
            format!("{base}{path}")
        } else {
            format!("{base}/{path}")
        }
    }

    fn auth_headers(&self) -> Vec<(String, String)> {
        vec![
            ("Accept".to_string(), "application/json".to_string()),
            (
                "Authorization".to_string(),
                format!("Bearer {}", self.access_token),
            ),
        ]
    }

    /// 发起 `POST /v1/sync`。会自动校验请求 scope / actor 与本适配器一致。
    pub fn request_sync(&mut self, request: SyncRequest) -> Result<SyncResponse, AuthorityError> {
        if !self.scope.matches(&request.issuer_id, &request.account_id) {
            return Err(AuthorityError::new(
                "scope_mismatch",
                "SyncRequest scope does not match HttpAccountAuthority scope",
            ));
        }
        if request.actor_node_id != self.actor_node_id {
            return Err(AuthorityError::new(
                "actor_mismatch",
                "SyncRequest.actorNodeId does not match HttpAccountAuthority.actor_node_id",
            ));
        }
        let body =
            kitx_standard::json::to_json_string(&wire::sync_request_to_json(&request)).into_bytes();
        let mut headers = self.auth_headers();
        headers.push(("Content-Type".to_string(), "application/json".to_string()));
        let response = self.transport.send(HttpRequest {
            method: "POST".to_string(),
            url: self.endpoint("/v1/sync"),
            headers,
            body,
        })?;
        check_success(&response)?;
        let value = decode_json_response(&response)?;
        wire::sync_response_from_json(&value).map_err(|error| {
            AuthorityError::new(
                "invalid_response",
                format!("invalid sync response: {error}"),
            )
        })
    }

    /// 发起 `GET /v1/accounts/{accountId}/snapshot[?revision=]` 并映射为 `SnapshotResponse`。
    pub fn request_snapshot(
        &mut self,
        request: &SnapshotRequest,
    ) -> Result<SnapshotResponse, AuthorityError> {
        if !self.scope.matches(&request.issuer_id, &request.account_id) {
            return Err(AuthorityError::new(
                "scope_mismatch",
                "SnapshotRequest scope does not match HttpAccountAuthority scope",
            ));
        }
        let mut path = format!(
            "/v1/accounts/{}/snapshot",
            percent_encode_path_segment(&self.scope.account_id)
        );
        if let Some(revision) = request.revision {
            path.push_str("?revision=");
            path.push_str(&revision.to_string());
        }
        let response = self.transport.send(HttpRequest {
            method: "GET".to_string(),
            url: self.endpoint(&path),
            headers: self.auth_headers(),
            body: Vec::new(),
        })?;
        check_success(&response)?;
        let value = decode_json_response(&response)?;
        snapshot::snapshot_response_from_cap_json(&value, &self.scope).map_err(|error| {
            AuthorityError::new("invalid_response", format!("invalid CAP snapshot: {error}"))
        })
    }
}

impl<T: HttpTransport> AccountAuthority for HttpAccountAuthority<T> {
    fn sync(&mut self, request: SyncRequest) -> Result<SyncResponse, AuthorityError> {
        self.request_sync(request)
    }

    fn fetch_snapshot(
        &mut self,
        request: SnapshotRequest,
    ) -> Result<SnapshotResponse, AuthorityError> {
        self.request_snapshot(&request)
    }
}

fn check_success(response: &HttpResponse) -> Result<(), AuthorityError> {
    if (200..300).contains(&response.status) {
        Ok(())
    } else {
        Err(parse_api_error(response.status, &response.body))
    }
}

fn decode_json_response(response: &HttpResponse) -> Result<JsonValue, AuthorityError> {
    let text = std::str::from_utf8(&response.body)
        .map_err(|_| AuthorityError::new("invalid_response", "HTTP response body is not UTF-8"))?;
    kitx_standard::json::parse_json(text).map_err(|error| {
        AuthorityError::new(
            "invalid_response",
            format!("HTTP response body is not JSON: {error}"),
        )
    })
}

/// 把 CAP 的错误对象（`{code,layer,retryable,message,details,retryAfterMs?}`）映射为 `AuthorityError`。
/// body 不是合法 JSON 时退回 `http_<status>`。
pub fn parse_api_error(status: u16, body: &[u8]) -> AuthorityError {
    let fallback = || {
        AuthorityError::new(
            format!("http_{status}"),
            format!("CAP returned HTTP {status}"),
        )
        .with_status(status)
    };
    let Ok(text) = std::str::from_utf8(body) else {
        return fallback();
    };
    let Ok(value) = kitx_standard::json::parse_json(text) else {
        return fallback();
    };
    let code = value
        .lookup("code")
        .and_then(JsonValue::as_str)
        .unwrap_or("http_error")
        .to_string();
    let message = value
        .lookup("message")
        .and_then(JsonValue::as_str)
        .unwrap_or("CAP request failed")
        .to_string();
    let mut error = AuthorityError::new(code, message).with_status(status);
    if let Some(retryable) = value.lookup("retryable").and_then(JsonValue::as_bool) {
        error = error.with_retryable(retryable);
    }
    if let Some(milliseconds) = value.lookup("retryAfterMs").and_then(JsonValue::as_integer) {
        if milliseconds >= 0 {
            error = error.with_retry_after(milliseconds as u64);
        }
    }
    if let Some(kind) = value
        .lookup("details")
        .and_then(|details| details.lookup("kind"))
        .and_then(JsonValue::as_str)
    {
        error = error.with_details_kind(kind);
    }
    error
}

/// 路径段 percent-encoding（保留 RFC 3986 unreserved：A-Z a-z 0-9 - . _ ~）。
pub fn percent_encode_path_segment(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// 解析 HTTP/1.1 原始响应字节（状态行 + 头 + Content-Length 定长 / 到 EOF 的 body）。
pub fn parse_http_response(bytes: &[u8]) -> Result<HttpResponse, AuthorityError> {
    let Some(header_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") else {
        return Err(AuthorityError::transport(
            "HTTP response has no header terminator",
        ));
    };
    let head = std::str::from_utf8(&bytes[..header_end])
        .map_err(|_| AuthorityError::transport("HTTP response head is not UTF-8"))?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    let _version = parts.next();
    let status: u16 = parts
        .next()
        .and_then(|token| token.parse::<u16>().ok())
        .ok_or_else(|| AuthorityError::transport("invalid HTTP status line"))?;
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    if headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
    }) {
        return Err(AuthorityError::transport(
            "chunked transfer-encoding is not supported by the minimal HTTP transport",
        ));
    }
    let mut body = bytes[header_end + 4..].to_vec();
    if let Some(length) = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
    {
        if body.len() > length {
            body.truncate(length);
        } else if body.len() < length {
            return Err(AuthorityError::transport(
                "HTTP response body is shorter than Content-Length",
            ));
        }
    }
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

/// 最小同步 HTTP/1.1 客户端：`https://`（rustls，默认验证证书链与主机名）或 loopback 的 `http://`。
///
/// - 明文 `http://` 默认只允许 loopback（127.0.0.0/8、::1、localhost）；非 loopback 返回
///   `insecure_transport`，除非显式 [`StdHttpTransport::allow_plaintext_non_loopback`]。
/// - `https://` 需要先用 [`TlsClientConfig`] 配置（`with_tls` / `with_tls_ca_pem_file` / `with_webpki_roots`），
///   否则返回 `tls_not_configured`。
/// - 无 keep-alive、无 chunked、无压缩、无重定向；`Connection: close` + `Content-Length`。
#[derive(Clone, Debug)]
pub struct StdHttpTransport {
    timeout_ms: u64,
    tls: Option<TlsClientConfig>,
    allow_plaintext_non_loopback: bool,
}

impl StdHttpTransport {
    pub fn new(timeout_ms: u64) -> Self {
        Self {
            timeout_ms: timeout_ms.max(1),
            tls: None,
            allow_plaintext_non_loopback: false,
        }
    }

    pub fn with_default_timeout() -> Self {
        Self::new(DEFAULT_HTTP_TIMEOUT_MS)
    }

    /// 安装 TLS 客户端配置后 `https://` URL 可用（主机名验证由 rustls 的 `ServerName` 完成）。
    pub fn with_tls(mut self, tls: TlsClientConfig) -> Self {
        self.tls = Some(tls);
        self
    }

    /// 便捷：以 CA PEM 作为信任锚并安装 TLS（`--tls-ca <pem>` 的库侧对应）。
    pub fn with_tls_ca_pem(mut self, pem: &[u8]) -> Result<Self, AuthorityError> {
        self.tls = Some(TlsClientConfig::from_ca_pem(pem)?);
        Ok(self)
    }

    /// 便捷：从 CA PEM 文件加载信任锚并安装 TLS。
    pub fn with_tls_ca_pem_file(
        self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<Self, AuthorityError> {
        Ok(self.with_tls(TlsClientConfig::from_ca_pem_file(path)?))
    }

    /// 便捷：用 webpki-roots（Mozilla CA bundle）作为信任锚并安装 TLS。
    pub fn with_webpki_roots(self) -> Result<Self, AuthorityError> {
        Ok(self.with_tls(TlsClientConfig::with_webpki_roots()?))
    }

    /// ⚠ 显式放行非 loopback 的明文 HTTP（仅受控联调/测试；生产必须 https）。
    pub fn allow_plaintext_non_loopback(mut self, allow: bool) -> Self {
        self.allow_plaintext_non_loopback = allow;
        self
    }

    pub fn tls(&self) -> Option<&TlsClientConfig> {
        self.tls.as_ref()
    }
}

impl Default for StdHttpTransport {
    fn default() -> Self {
        Self::with_default_timeout()
    }
}

impl HttpTransport for StdHttpTransport {
    fn send(&mut self, request: HttpRequest) -> Result<HttpResponse, AuthorityError> {
        let parsed = parse_http_url(&request.url)?;
        if parsed.scheme == HttpScheme::Http
            && !parsed.is_loopback()
            && !self.allow_plaintext_non_loopback
        {
            return Err(AuthorityError::new(
                "insecure_transport",
                format!(
                    "plaintext http:// to non-loopback host `{}` is refused; use https:// (or explicitly opt in with allow_plaintext_non_loopback, not for production)",
                    parsed.host
                ),
            ));
        }
        if parsed.scheme == HttpScheme::Https && self.tls.is_none() {
            return Err(AuthorityError::new(
                "tls_not_configured",
                "https:// needs a TlsClientConfig: StdHttpTransport::default().with_tls(...) / with_tls_ca_pem_file(...) / with_webpki_roots()",
            ));
        }
        for (name, value) in &request.headers {
            if name.contains('\r')
                || name.contains('\n')
                || value.contains('\r')
                || value.contains('\n')
            {
                return Err(AuthorityError::new(
                    "invalid_request",
                    "HTTP header contains CR or LF",
                ));
            }
        }

        let timeout = Duration::from_millis(self.timeout_ms);
        let addresses: Vec<_> = (parsed.host.as_str(), parsed.port)
            .to_socket_addrs()
            .map_err(|error| {
                AuthorityError::transport(format!("cannot resolve host {}: {error}", parsed.host))
            })?
            .collect();
        let mut connected: Option<TcpStream> = None;
        let mut last_error: Option<String> = None;
        for address in addresses {
            match TcpStream::connect_timeout(&address, timeout) {
                Ok(stream) => {
                    connected = Some(stream);
                    break;
                }
                Err(error) => last_error = Some(error.to_string()),
            }
        }
        let mut stream = connected.ok_or_else(|| {
            AuthorityError::transport(format!(
                "cannot connect to {}: {}",
                parsed.authority,
                last_error.unwrap_or_else(|| "no address".to_string())
            ))
        })?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));

        let mut head = format!(
            "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: {}\r\n",
            request.method,
            parsed.path,
            parsed.authority,
            request.body.len()
        );
        for (name, value) in &request.headers {
            head.push_str(name);
            head.push_str(": ");
            head.push_str(value);
            head.push_str("\r\n");
        }
        head.push_str("\r\n");

        if parsed.scheme == HttpScheme::Https {
            let tls = self.tls.as_ref().ok_or_else(|| {
                AuthorityError::new("tls_not_configured", "https:// needs a TlsClientConfig")
            })?;
            let server_name = ServerName::try_from(parsed.host.clone()).map_err(|_| {
                AuthorityError::new(
                    "invalid_tls_hostname",
                    "URL host is not a valid TLS server name",
                )
            })?;
            let connection = rustls::ClientConnection::new(tls.config().clone(), server_name)
                .map_err(|error| {
                    AuthorityError::new("tls_error", format!("cannot start TLS client: {error}"))
                })?;
            let mut tls_stream = rustls::StreamOwned::new(connection, stream);
            send_http_request(&mut tls_stream, head.as_bytes(), &request.body)
        } else {
            send_http_request(&mut stream, head.as_bytes(), &request.body)
        }
    }
}

fn send_http_request<S: Read + Write>(
    stream: &mut S,
    head: &[u8],
    body: &[u8],
) -> Result<HttpResponse, AuthorityError> {
    stream
        .write_all(head)
        .map_err(|error| AuthorityError::transport(format!("HTTP write failed: {error}")))?;
    if !body.is_empty() {
        stream.write_all(body).map_err(|error| {
            AuthorityError::transport(format!("HTTP body write failed: {error}"))
        })?;
    }
    stream
        .flush()
        .map_err(|error| AuthorityError::transport(format!("HTTP flush failed: {error}")))?;
    read_http_response(stream)
}

fn read_http_response<S: Read>(stream: &mut S) -> Result<HttpResponse, AuthorityError> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                buffer.extend_from_slice(&chunk[..count]);
                if buffer.len() > MAX_HTTP_RESPONSE_BYTES {
                    return Err(AuthorityError::transport(
                        "HTTP response exceeds size limit",
                    ));
                }
                if response_is_complete(&buffer) {
                    break;
                }
            }
            Err(error) => {
                // TLS 对端可能未发 close_notify 就关连接：若按 Content-Length 已完整，则视作结束。
                if response_is_complete(&buffer) {
                    break;
                }
                return Err(AuthorityError::transport(format!(
                    "HTTP read failed: {error}"
                )));
            }
        }
    }
    parse_http_response(&buffer)
}

/// 响应是否已按 `Content-Length` 收全（无 Content-Length → 只能等到 EOF）。
fn response_is_complete(bytes: &[u8]) -> bool {
    let Some(header_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") else {
        return false;
    };
    let Ok(head) = std::str::from_utf8(&bytes[..header_end]) else {
        return false;
    };
    for line in head.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                return value
                    .trim()
                    .parse::<usize>()
                    .map(|length| bytes.len() >= header_end + 4 + length)
                    .unwrap_or(false);
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_url_parser_handles_schemes_host_ports_and_ipv6() {
        let parsed = parse_http_url("https://example.test:8443/v1/sync?x=1").unwrap();
        assert_eq!(parsed.scheme, HttpScheme::Https);
        assert_eq!(parsed.host, "example.test");
        assert_eq!(parsed.port, 8443);
        assert_eq!(parsed.authority, "example.test:8443");
        assert_eq!(parsed.path, "/v1/sync?x=1");
        let parsed = parse_http_url("https://example.test").unwrap();
        assert_eq!(parsed.port, 443);
        assert_eq!(parsed.path, "/");
        let parsed = parse_http_url("http://127.0.0.1:56896/v1/health").unwrap();
        assert_eq!(parsed.scheme, HttpScheme::Http);
        assert_eq!(parsed.port, 56896);
        assert!(parsed.is_loopback());
        let parsed = parse_http_url("https://[::1]:56897/x").unwrap();
        assert_eq!(parsed.host, "::1");
        assert_eq!(parsed.port, 56897);
        assert!(parsed.is_loopback());
        assert_eq!(
            parse_http_url("https://example.test?x=1").unwrap().path,
            "/?x=1"
        );
        assert!(parse_http_url("ftp://example.test/").is_err());
        assert!(parse_http_url("https://user@example.test/").is_err());
        assert!(parse_http_url("https://example.test:0/").is_err());
    }

    #[test]
    fn loopback_host_check_is_not_suffix_based() {
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("127.8.9.10"));
        assert!(is_loopback_host("::1"));
        assert!(!is_loopback_host("127.0.0.1.example.com"));
        assert!(!is_loopback_host("localhost.evil.test"));
        assert!(!is_loopback_host("example.com"));
    }

    #[test]
    fn response_is_complete_waits_for_content_length() {
        assert!(!response_is_complete(
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n{}"
        ));
        assert!(!response_is_complete(b"HTTP/1.1 200 OK\r\n"));
        assert!(response_is_complete(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}"
        ));
        assert!(response_is_complete(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}extra"
        ));
    }
}
