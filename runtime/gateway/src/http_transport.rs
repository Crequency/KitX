//! 窄 HTTP transport：只给 OpenAI-compatible ModelBackend 用。
//!
//! - 生产默认 \`LoopbackHttpTransport\`：std TcpStream，只允许 \`http://\` + loopback；
//! - 测试可注入任意 \`HttpTransport\`（不打开 socket）；
//! - 远端不在这里直接走裸 HTTP：RemoteNode 应由 KitX Session 解析，Cloud 走 account/TLS。
//!
//! 本模块不解析 JSON，不碰模型语义；错误只含通用原因，不含 URL 凭据、Authorization 或响应正文。

use std::fmt;
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use crate::control::CancelToken;
use crate::error::{ErrorCode, GatewayError};

/// 默认 HTTP 超时（毫秒）。
pub const DEFAULT_HTTP_TIMEOUT_MS: u64 = 60_000;
/// 允许读取的最大响应字节数（含 header），防止无限缓冲。
pub const MAX_HTTP_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// 窄请求形状；body 不写进 Debug（可能是 prompt）。
#[derive(Clone)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub timeout_ms: u64,
    pub cancel: CancelToken,
}

impl HttpRequest {
    pub fn new(method: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            url: url.into(),
            headers: Vec::new(),
            body: Vec::new(),
            timeout_ms: DEFAULT_HTTP_TIMEOUT_MS,
            cancel: CancelToken::new(),
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn with_body(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms.max(1);
        self
    }

    pub fn with_cancel(mut self, cancel: CancelToken) -> Self {
        self.cancel = cancel;
        self
    }
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(name, value)| {
                if is_sensitive_header(name) {
                    (name.as_str(), "<redacted>")
                } else {
                    (name.as_str(), value.as_str())
                }
            })
            .collect();
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &headers)
            .field("body_len", &self.body.len())
            .field("timeout_ms", &self.timeout_ms)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// 传输边界：测试注入 mock，生产用 loopback std 实现。
pub trait HttpTransport: Send + Sync {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, GatewayError>;
}

/// 默认实现：只允许 http:// loopback，纯 std HTTP/1.1，无 TLS。
#[derive(Clone, Copy, Debug, Default)]
pub struct LoopbackHttpTransport;

impl LoopbackHttpTransport {
    pub fn new() -> Self {
        Self
    }
}

impl HttpTransport for LoopbackHttpTransport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, GatewayError> {
        if request.cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        let parsed = parse_loopback_url(&request.url)?;
        let header_block = build_request_head(request, &parsed)?;
        let mut stream = connect_loopback(&parsed, request.timeout_ms)?;
        if request.cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        stream
            .write_all(header_block.as_bytes())
            .map_err(write_error)?;
        stream.write_all(&request.body).map_err(write_error)?;
        stream.flush().map_err(write_error)?;

        let bytes = read_response_bytes(&mut stream, request)?;
        parse_http_response(&bytes)
    }
}

/// 校验并规范化 base URL：只允许 http://loopback[:port][/path]。
/// 返回不带末尾斜杠的规范化 URL（例如 http://127.0.0.1:11434/v1）。
pub fn validate_loopback_base_url(base_url: &str) -> Result<String, GatewayError> {
    let parsed = parse_loopback_url(base_url)?;
    let path = parsed.path.trim_end_matches('/');
    let mut out = format!("http://{}", parsed.authority);
    if !path.is_empty() {
        out.push_str(path);
    }
    Ok(out)
}

#[derive(Clone, Debug)]
struct LoopbackUrl {
    host: String,
    port: u16,
    authority: String,
    path: String,
}

fn parse_loopback_url(url: &str) -> Result<LoopbackUrl, GatewayError> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| invalid_url("base URL must start with http:// (loopback only)"))?;
    if rest.is_empty() {
        return Err(invalid_url("base URL has no host"));
    }
    if rest
        .bytes()
        .any(|byte| byte <= 0x20 || byte == 0x7f || byte == b'\\')
    {
        return Err(invalid_url(
            "base URL contains whitespace/control characters",
        ));
    }
    if rest.contains('@') {
        return Err(invalid_url("userinfo in URL is not supported"));
    }
    if rest.contains('?') || rest.contains('#') {
        return Err(invalid_url("base URL must not contain query or fragment"));
    }
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return Err(invalid_url("base URL has no host"));
    }
    let (host, port) = parse_authority(authority)?;
    if !is_loopback_host(&host) {
        return Err(invalid_url(
            "base URL host must be loopback (127.0.0.1 / [::1] / localhost)",
        ));
    }
    let path = if authority_end == rest.len() {
        "/".to_string()
    } else {
        rest[authority_end..].to_string()
    };
    Ok(LoopbackUrl {
        host,
        port,
        authority: authority.to_string(),
        path,
    })
}

fn parse_authority(authority: &str) -> Result<(String, u16), GatewayError> {
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| invalid_url("malformed IPv6 host"))?;
        let host = &rest[..end];
        let after = &rest[end + 1..];
        let port = if after.is_empty() {
            80
        } else if let Some(value) = after.strip_prefix(':') {
            value
                .parse::<u16>()
                .map_err(|_| invalid_url("invalid port"))?
        } else {
            return Err(invalid_url("malformed authority"));
        };
        if host.is_empty() || port == 0 {
            return Err(invalid_url("invalid host or port"));
        }
        return Ok((host.to_string(), port));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, value)) if !host.contains(':') => (
            host,
            value
                .parse::<u16>()
                .map_err(|_| invalid_url("invalid port"))?,
        ),
        _ => (authority, 80),
    };
    if host.is_empty() || port == 0 {
        return Err(invalid_url("invalid host or port"));
    }
    Ok((host.to_string(), port))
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

fn connect_loopback(url: &LoopbackUrl, timeout_ms: u64) -> Result<TcpStream, GatewayError> {
    let timeout = Duration::from_millis(timeout_ms.max(1));
    let addresses: Vec<SocketAddr> = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(|_| transport_error(ErrorCode::TransportUnreachable, "connect_failed"))?
        .collect();
    let mut last_error = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, timeout) {
            Ok(stream) => {
                stream.set_read_timeout(Some(timeout)).map_err(read_error)?;
                stream
                    .set_write_timeout(Some(timeout))
                    .map_err(write_error)?;
                return Ok(stream);
            }
            Err(error) => last_error = Some(error),
        }
    }
    let _ = last_error;
    Err(transport_error(
        ErrorCode::TransportUnreachable,
        "connect_failed",
    ))
}

fn build_request_head(request: &HttpRequest, url: &LoopbackUrl) -> Result<String, GatewayError> {
    if request.method.trim().is_empty() || request.method.bytes().any(|b| b <= 0x20) {
        return Err(invalid_url("invalid HTTP method"));
    }
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("{} {} HTTP/1.1", request.method, url.path));
    lines.push(format!("Host: {}", url.authority));
    lines.push("Content-Type: application/json".to_string());
    lines.push("Accept: application/json".to_string());
    lines.push("Connection: close".to_string());
    lines.push(format!("Content-Length: {}", request.body.len()));
    for (name, value) in &request.headers {
        validate_header(name, value)?;
        if name.eq_ignore_ascii_case("host")
            || name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        lines.push(format!("{}: {}", name, value));
    }
    lines.push(String::new());
    lines.push(String::new());
    Ok(lines.join("\r\n"))
}

fn validate_header(name: &str, value: &str) -> Result<(), GatewayError> {
    if name.is_empty()
        || name
            .bytes()
            .any(|byte| byte <= 0x20 || byte == 0x7f || byte == b':')
    {
        return Err(invalid_url("invalid HTTP header name"));
    }
    if value
        .bytes()
        .any(|byte| byte == b'\r' || byte == b'\n' || byte == 0 || byte < 0x20)
    {
        return Err(invalid_url("invalid HTTP header value"));
    }
    Ok(())
}

fn read_response_bytes(
    stream: &mut TcpStream,
    request: &HttpRequest,
) -> Result<Vec<u8>, GatewayError> {
    let mut bytes: Vec<u8> = Vec::new();
    let mut header_end: Option<usize> = None;
    let mut content_length: Option<usize> = None;
    loop {
        if request.cancel.is_cancelled() {
            let _ = stream.shutdown(Shutdown::Both);
            return Err(cancelled_error());
        }
        let mut chunk = [0u8; 8192];
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                bytes.extend_from_slice(&chunk[..read]);
                if bytes.len() > MAX_HTTP_RESPONSE_BYTES {
                    return Err(GatewayError::new(
                        ErrorCode::ProtocolError,
                        "HTTP response exceeds size limit",
                    )
                    .with_reason("http_response_too_large"));
                }
                if header_end.is_none() {
                    if let Some(position) = find_header_end(&bytes) {
                        let head = parse_head(&bytes[..position])?;
                        header_end = Some(position + 4);
                        content_length = head.content_length;
                    }
                }
                if let Some(end) = header_end {
                    if let Some(length) = content_length {
                        if bytes.len() >= end.saturating_add(length) {
                            break;
                        }
                    }
                }
            }
            Err(error) if is_timeout(&error) => {
                let _ = stream.shutdown(Shutdown::Both);
                return Err(transport_error(ErrorCode::TransportTimeout, "read_timeout"));
            }
            Err(_) => {
                let _ = stream.shutdown(Shutdown::Both);
                return Err(transport_error(ErrorCode::TransportClosed, "read_failed"));
            }
        }
    }
    if header_end.is_none() {
        return Err(GatewayError::new(
            ErrorCode::ProtocolError,
            "HTTP response has no complete header block",
        )
        .with_reason("http_response_invalid"));
    }
    Ok(bytes)
}

struct ParsedHead {
    content_length: Option<usize>,
}

fn parse_head(bytes: &[u8]) -> Result<ParsedHead, GatewayError> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        GatewayError::new(
            ErrorCode::ProtocolError,
            "HTTP response header is not UTF-8",
        )
        .with_reason("http_response_invalid")
    })?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or_else(|| {
        GatewayError::new(ErrorCode::ProtocolError, "HTTP response has no status line")
            .with_reason("http_response_invalid")
    })?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err(GatewayError::new(
            ErrorCode::ProtocolError,
            "HTTP response has an invalid status line",
        )
        .with_reason("http_response_invalid"));
    }
    let _status = parts
        .next()
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| {
            GatewayError::new(
                ErrorCode::ProtocolError,
                "HTTP response has an invalid status code",
            )
            .with_reason("http_response_invalid")
        })?;
    let mut content_length = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.trim().parse::<usize>().ok();
        }
    }
    Ok(ParsedHead { content_length })
}

fn parse_http_response(bytes: &[u8]) -> Result<HttpResponse, GatewayError> {
    let header_end = find_header_end(bytes).ok_or_else(|| {
        GatewayError::new(
            ErrorCode::ProtocolError,
            "HTTP response has no complete header block",
        )
        .with_reason("http_response_invalid")
    })?;
    let head_text = std::str::from_utf8(&bytes[..header_end]).map_err(|_| {
        GatewayError::new(
            ErrorCode::ProtocolError,
            "HTTP response header is not UTF-8",
        )
        .with_reason("http_response_invalid")
    })?;
    let mut lines = head_text.split("\r\n");
    let status_line = lines.next().ok_or_else(|| {
        GatewayError::new(ErrorCode::ProtocolError, "HTTP response has no status line")
            .with_reason("http_response_invalid")
    })?;
    let mut status_parts = status_line.split_whitespace();
    let version = status_parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err(GatewayError::new(
            ErrorCode::ProtocolError,
            "HTTP response has an invalid status line",
        )
        .with_reason("http_response_invalid"));
    }
    let status = status_parts
        .next()
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| {
            GatewayError::new(
                ErrorCode::ProtocolError,
                "HTTP response has an invalid status code",
            )
            .with_reason("http_response_invalid")
        })?;
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut chunked = false;
    let mut content_length = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().to_string();
        if name.eq_ignore_ascii_case("transfer-encoding") && value.eq_ignore_ascii_case("chunked") {
            chunked = true;
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = value.parse::<usize>().ok();
        }
        headers.push((name.trim().to_string(), value));
    }
    let mut body = bytes[header_end + 4..].to_vec();
    if chunked {
        body = decode_chunked(&body)?;
    } else if let Some(length) = content_length {
        if body.len() < length {
            return Err(transport_error(
                ErrorCode::TransportClosed,
                "http_body_truncated",
            ));
        }
        body.truncate(length);
    }
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn decode_chunked(body: &[u8]) -> Result<Vec<u8>, GatewayError> {
    let mut offset = 0usize;
    let mut out = Vec::new();
    loop {
        let line_end = find_crlf(body, offset).ok_or_else(|| {
            GatewayError::new(ErrorCode::ProtocolError, "chunked body is truncated")
                .with_reason("http_response_invalid")
        })?;
        let size_text = std::str::from_utf8(&body[offset..line_end]).map_err(|_| {
            GatewayError::new(ErrorCode::ProtocolError, "chunked size is not UTF-8")
                .with_reason("http_response_invalid")
        })?;
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| {
            GatewayError::new(ErrorCode::ProtocolError, "chunked size is invalid")
                .with_reason("http_response_invalid")
        })?;
        offset = line_end + 2;
        if size == 0 {
            return Ok(out);
        }
        let end = offset.checked_add(size).ok_or_else(|| {
            GatewayError::new(ErrorCode::ProtocolError, "chunked size overflow")
                .with_reason("http_response_invalid")
        })?;
        if end > body.len() {
            return Err(
                GatewayError::new(ErrorCode::ProtocolError, "chunked body is truncated")
                    .with_reason("http_response_invalid"),
            );
        }
        out.extend_from_slice(&body[offset..end]);
        offset = end;
        if body.get(offset..offset + 2) != Some(&b"\r\n"[..]) {
            return Err(
                GatewayError::new(ErrorCode::ProtocolError, "chunked body lacks CRLF")
                    .with_reason("http_response_invalid"),
            );
        }
        offset += 2;
    }
}

fn find_header_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

fn find_crlf(bytes: &[u8], from: usize) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(2)
        .position(|window| window == b"\r\n")
        .map(|position| from + position)
}

fn is_timeout(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

fn is_sensitive_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "authorization"
        || lower == "proxy-authorization"
        || lower == "cookie"
        || lower.contains("token")
        || lower.contains("api-key")
        || lower.contains("secret")
}

fn invalid_url(message: impl Into<String>) -> GatewayError {
    GatewayError::invalid_argument(message).with_reason("invalid_base_url")
}

fn transport_error(code: ErrorCode, reason: &'static str) -> GatewayError {
    GatewayError::new(code, "loopback HTTP request failed").with_reason(reason)
}

fn cancelled_error() -> GatewayError {
    GatewayError::new(ErrorCode::Cancelled, "model call was cancelled")
        .with_reason("call_cancelled")
}

fn read_error(error: std::io::Error) -> GatewayError {
    if is_timeout(&error) {
        transport_error(ErrorCode::TransportTimeout, "read_timeout")
    } else {
        transport_error(ErrorCode::TransportClosed, "read_failed")
    }
}

fn write_error(error: std::io::Error) -> GatewayError {
    if is_timeout(&error) {
        transport_error(ErrorCode::TransportTimeout, "write_timeout")
    } else {
        transport_error(ErrorCode::TransportClosed, "write_failed")
    }
}

/// 保留给未来注入型 transport 的类型别名。
pub type SharedHttpTransport = Arc<dyn HttpTransport>;
