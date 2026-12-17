//! `AccountAuthority` 的 HTTP/JSON 适配层（对应 CAP 的 `POST /v1/sync` 与 `GET snapshot`）。
//!
//! - wire JSON 编解码在 `wire`（sync）与 `snapshot`（CAP snapshot → `AccountSnapshot`）；
//! - 传输通过 [`HttpTransport`] 注入：测试 / 会话层可以换成 m3-session 的加密通道；
//!   [`StdHttpTransport`] 是仅支持 `http://` 的最小 HTTP/1.1 客户端（本轮 CAP 的明文 HTTP：
//!   `Content-Length` + `Connection: close`，无 chunked）。生产由 m3-session 在前面终止 TLS 1.3；
//! - 认证用 `Authorization: Bearer <access token>`（只放 header，不放 query）；token 由调用方
//!   通过 `with_access_token` / `set_access_token` 更新（登录 / refresh 由账户认证模块负责）；
//! - **不改写** SyncRequest / Operation 的任何字段，不解析或重写 cursor；
//! - 非 2xx 的 CAP 错误对象（`{code,layer,retryable,message,details,retryAfterMs?}`）映射到
//!   `AuthorityError { code, message, status, retryable, retry_after_ms, details_kind }`；
//!   HTTP 层没有业务拒绝——业务拒绝仍在 `SyncResponse.receipts`。

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use kitx_standard::json::JsonValue;

use crate::error::AuthorityError;
use crate::ids::AccountScope;
use crate::snapshot;
use crate::sync::{AccountAuthority, SnapshotRequest, SnapshotResponse, SyncRequest, SyncResponse};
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

/// 仅支持 `http://` 的最小 HTTP/1.1 客户端：`Content-Length` 请求体 + `Connection: close` 响应。
/// 生产链路由 m3-session 前置 TLS 1.3（或注入自己的 [`HttpTransport`]）。
#[derive(Clone, Debug)]
pub struct StdHttpTransport {
    timeout_ms: u64,
}

impl StdHttpTransport {
    pub fn new(timeout_ms: u64) -> Self {
        Self {
            timeout_ms: timeout_ms.max(1),
        }
    }

    pub fn with_default_timeout() -> Self {
        Self::new(DEFAULT_HTTP_TIMEOUT_MS)
    }
}

impl Default for StdHttpTransport {
    fn default() -> Self {
        Self::with_default_timeout()
    }
}

impl HttpTransport for StdHttpTransport {
    fn send(&mut self, request: HttpRequest) -> Result<HttpResponse, AuthorityError> {
        let rest = request.url.strip_prefix("http://").ok_or_else(|| {
            AuthorityError::transport(
                "StdHttpTransport only supports http:// URLs; terminate TLS in m3-session or inject an HttpTransport",
            )
        })?;
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };
        if authority.is_empty() {
            return Err(AuthorityError::transport("HTTP URL has no host"));
        }
        let host_port = if authority
            .rsplit_once(':')
            .is_some_and(|(_, port)| port.parse::<u16>().is_ok())
        {
            authority.to_string()
        } else {
            format!("{authority}:80")
        };
        let timeout = Duration::from_millis(self.timeout_ms);
        let addresses: Vec<_> = host_port
            .to_socket_addrs()
            .map_err(|error| AuthorityError::transport(format!("cannot resolve host: {error}")))?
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
                "cannot connect to {authority}: {}",
                last_error.unwrap_or_else(|| "no address".to_string())
            ))
        })?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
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
        let mut head = format!(
            "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: {}\r\n",
            request.method,
            path,
            authority,
            request.body.len()
        );
        for (name, value) in &request.headers {
            head.push_str(name);
            head.push_str(": ");
            head.push_str(value);
            head.push_str("\r\n");
        }
        head.push_str("\r\n");
        stream
            .write_all(head.as_bytes())
            .map_err(|error| AuthorityError::transport(format!("HTTP write failed: {error}")))?;
        if !request.body.is_empty() {
            stream.write_all(&request.body).map_err(|error| {
                AuthorityError::transport(format!("HTTP body write failed: {error}"))
            })?;
        }
        stream
            .flush()
            .map_err(|error| AuthorityError::transport(format!("HTTP flush failed: {error}")))?;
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
                }
                Err(error) => {
                    return Err(AuthorityError::transport(format!(
                        "HTTP read failed: {error}"
                    )));
                }
            }
        }
        parse_http_response(&buffer)
    }
}
