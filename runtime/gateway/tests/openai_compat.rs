//! AI-G1：OpenAI-compatible backend 的确定性测试（未运行；不联网）。
//!
//! 两类夹具：
//! - \`MockTransport\`：纯内存注入，断言请求 + 返回脚本化 HttpResponse；
//! - \`spawn_server\`：真实 127.0.0.1 loopback mock HTTP server，验证 std transport 的
//!   请求行/header/body 与响应解析；不访问外网。

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use kitx_model_gateway::*;
use kitx_standard::json::{parse_json, to_json_string, JsonValue, Number};

struct MockState {
    requests: Vec<HttpRequest>,
    responses: VecDeque<Result<HttpResponse, GatewayError>>,
}

#[derive(Clone)]
struct MockTransport {
    state: Arc<Mutex<MockState>>,
}

impl MockTransport {
    fn new(responses: Vec<Result<HttpResponse, GatewayError>>) -> Self {
        Self {
            state: Arc::new(Mutex::new(MockState {
                requests: Vec::new(),
                responses: responses.into(),
            })),
        }
    }

    fn requests(&self) -> Vec<HttpRequest> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .requests
            .clone()
    }
}

impl HttpTransport for MockTransport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, GatewayError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.requests.push(request.clone());
        state.responses.pop_front().unwrap_or_else(|| {
            Err(
                GatewayError::execution_failed("mock transport has no queued response")
                    .with_reason("mock_transport_exhausted"),
            )
        })
    }
}

fn string(value: &str) -> JsonValue {
    JsonValue::String(value.to_string())
}

fn number(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn object(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

fn tool_call_json(id: &str, name: &str, arguments: &str) -> JsonValue {
    object(vec![
        ("id", string(id)),
        ("type", string("function")),
        (
            "function",
            object(vec![
                ("name", string(name)),
                ("arguments", string(arguments)),
            ]),
        ),
    ])
}

fn chat_response(
    content: Option<&str>,
    tool_calls: Vec<JsonValue>,
    finish: &str,
    prompt_tokens: u64,
    completion_tokens: u64,
) -> HttpResponse {
    let mut message = vec![
        ("role", string("assistant")),
        (
            "content",
            content
                .map(|value| string(value))
                .unwrap_or(JsonValue::Null),
        ),
    ];
    if !tool_calls.is_empty() {
        message.push(("tool_calls", JsonValue::Array(tool_calls)));
    }
    let body = object(vec![
        (
            "choices",
            JsonValue::Array(vec![object(vec![
                ("message", object(message)),
                ("finish_reason", string(finish)),
            ])]),
        ),
        (
            "usage",
            object(vec![
                ("prompt_tokens", number(prompt_tokens)),
                ("completion_tokens", number(completion_tokens)),
            ]),
        ),
    ]);
    HttpResponse {
        status: 200,
        headers: Vec::new(),
        body: to_json_string(&body).into_bytes(),
    }
}

fn http_error(status: u16, headers: Vec<(String, String)>) -> HttpResponse {
    HttpResponse {
        status,
        headers,
        body: b"{\"error\":\"scripted\"}".to_vec(),
    }
}

fn chat_response_two_choices() -> HttpResponse {
    let body = object(vec![
        (
            "choices",
            JsonValue::Array(vec![
                object(vec![
                    (
                        "message",
                        object(vec![
                            ("role", string("assistant")),
                            ("content", string("a")),
                        ]),
                    ),
                    ("finish_reason", string("stop")),
                ]),
                object(vec![
                    (
                        "message",
                        object(vec![
                            ("role", string("assistant")),
                            ("content", string("b")),
                        ]),
                    ),
                    ("finish_reason", string("stop")),
                ]),
            ]),
        ),
        (
            "usage",
            object(vec![
                ("prompt_tokens", number(1)),
                ("completion_tokens", number(2)),
            ]),
        ),
    ]);
    HttpResponse {
        status: 200,
        headers: Vec::new(),
        body: to_json_string(&body).into_bytes(),
    }
}

fn sse_response(chunks: &[&str], done: bool) -> HttpResponse {
    let mut body = String::new();
    for chunk in chunks {
        body.push_str("data: ");
        body.push_str(chunk);
        body.push_str("\n\n");
    }
    if done {
        body.push_str("data: [DONE]\n\n");
    }
    HttpResponse {
        status: 200,
        headers: Vec::new(),
        body: body.into_bytes(),
    }
}

fn sse_content_chunk(text: &str) -> JsonValue {
    object(vec![(
        "choices",
        JsonValue::Array(vec![object(vec![
            ("index", number(0)),
            ("delta", object(vec![("content", string(text))])),
        ])]),
    )])
}

fn sse_two_choices_chunk() -> JsonValue {
    object(vec![(
        "choices",
        JsonValue::Array(vec![
            object(vec![
                ("index", number(0)),
                ("delta", object(vec![("content", string("a"))])),
            ]),
            object(vec![
                ("index", number(1)),
                ("delta", object(vec![("content", string("b"))])),
            ]),
        ]),
    )])
}

fn sse_tool_chunk(
    index: u32,
    id: Option<&str>,
    name: Option<&str>,
    arguments: &str,
    finish: Option<&str>,
    usage: Option<(u64, u64)>,
) -> JsonValue {
    let mut function = Vec::new();
    if let Some(name) = name {
        function.push(("name", string(name)));
    }
    if !arguments.is_empty() {
        function.push(("arguments", string(arguments)));
    }
    let mut call = vec![("index", number(index as u64))];
    if let Some(id) = id {
        call.push(("id", string(id)));
    }
    call.push(("function", object(function)));
    let mut choice = vec![
        ("index", number(0)),
        (
            "delta",
            object(vec![("tool_calls", JsonValue::Array(vec![object(call)]))]),
        ),
    ];
    if let Some(finish) = finish {
        choice.push(("finish_reason", string(finish)));
    }
    let mut top = vec![("choices", JsonValue::Array(vec![object(choice)]))];
    if let Some((prompt, completion)) = usage {
        top.push((
            "usage",
            object(vec![
                ("prompt_tokens", number(prompt)),
                ("completion_tokens", number(completion)),
            ]),
        ));
    }
    object(top)
}

fn descriptor() -> ModelDescriptor {
    ModelDescriptor::new(
        "qwen-test",
        "p-local",
        ModelLocality::Local,
        Some("pc-test"),
        "qwen-test",
    )
    .with_context_window(8192)
    .with_tools(true)
}

fn streaming_binding(model_id: &str, locality: ModelLocality) -> ModelBinding {
    let mut binding = binding(model_id, locality);
    binding.descriptor.supports_streaming = true;
    binding
}

fn binding(model_id: &str, locality: ModelLocality) -> ModelBinding {
    let device = if matches!(locality, ModelLocality::Cloud) {
        None
    } else {
        Some("pc-test")
    };
    let mut model = ModelDescriptor::new(model_id, "p-local", locality, device, "qwen-test")
        .with_context_window(8192)
        .with_tools(true);
    if locality == ModelLocality::Cloud {
        model = model.with_gateway_id("gw-test");
    }
    ModelBinding::new(model, BindingSource::ExplicitRef)
}

fn request() -> ModelRequest {
    ModelRequest::new(ModelRef::new("qwen-test"))
        .with_system("system instructions")
        .with_message(Message::user("hello"))
}

fn backend_with(
    transport: Arc<MockTransport>,
    secret: &str,
    response_format: bool,
) -> OpenAiCompatBackend {
    OpenAiCompatBackend::new(
        "p-local",
        OpenAiCompatConfig::new("http://127.0.0.1:11434/v1/", "qwen-test")
            .with_api_key(secret)
            .with_timeout_ms(5_000)
            .with_response_format_json(response_format),
    )
    .unwrap()
    .with_transport(transport)
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

#[test]
fn request_shape_auth_tools_response_format_and_response_are_mapped() {
    let secret = "sk-test-secret-123";
    let transport = Arc::new(MockTransport::new(vec![Ok(chat_response(
        Some("pong"),
        Vec::new(),
        "stop",
        7,
        3,
    ))]));
    let backend = backend_with(transport.clone(), secret, true);
    let request = request()
        .with_tools(vec![ToolDefinition::new(
            "kitx_system_info_v1",
            "system info",
            r#"{"type":"object","properties":{"x":{"type":"string"}},"additionalProperties":false}"#,
        )])
        .with_tool_choice(ToolChoice::Auto)
        .with_max_output_tokens(64);

    let output = backend
        .invoke(
            &request,
            &binding("qwen-test", ModelLocality::Local),
            &CallControl::new(),
        )
        .unwrap();
    assert_eq!(output.text_content(), "pong");
    assert_eq!(output.usage, Usage::new(7, 3, 0));
    assert_eq!(output.finish_reason, FinishReason::Stop);

    let captured = transport.requests();
    assert_eq!(captured.len(), 1);
    let request = &captured[0];
    assert_eq!(request.method.as_str(), "POST");
    assert_eq!(
        request.url.as_str(),
        "http://127.0.0.1:11434/v1/chat/completions"
    );
    assert_eq!(
        header(request, "authorization"),
        Some("Bearer sk-test-secret-123")
    );
    assert_eq!(
        request.headers.len(),
        1,
        "backend must only add Authorization"
    );

    let body_text = std::str::from_utf8(&request.body).unwrap();
    let body = parse_json(body_text).unwrap();
    assert_eq!(
        body.lookup("model").and_then(JsonValue::as_str),
        Some("qwen-test")
    );
    assert_eq!(
        body.lookup("stream").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        body.lookup("max_tokens").and_then(JsonValue::as_integer),
        Some(64)
    );
    let messages = body
        .lookup("messages")
        .and_then(JsonValue::as_array)
        .unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(
        messages[0].lookup("role").and_then(JsonValue::as_str),
        Some("system")
    );
    assert_eq!(
        messages[1].lookup("content").and_then(JsonValue::as_str),
        Some("hello")
    );
    let tools = body.lookup("tools").and_then(JsonValue::as_array).unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(
        tools[0]
            .lookup("function")
            .and_then(|value| value.lookup("name"))
            .and_then(JsonValue::as_str),
        Some("kitx_system_info_v1")
    );
    assert!(tools[0]
        .lookup("function")
        .and_then(|value| value.lookup("parameters"))
        .map(JsonValue::is_object)
        .unwrap_or(false));
    assert_eq!(
        body.lookup("tool_choice").and_then(JsonValue::as_str),
        Some("auto")
    );
    assert_eq!(
        body.lookup("response_format")
            .and_then(|value| value.lookup("type"))
            .and_then(JsonValue::as_str),
        Some("json_object")
    );

    let config_debug = format!("{:?}", backend);
    assert!(!config_debug.contains(secret));
    assert!(config_debug.contains("<redacted>"));
    let request_debug = format!("{:?}", request);
    assert!(!request_debug.contains(secret));
    assert!(request_debug.contains("<redacted>"));
}

#[test]
fn response_tool_calls_and_usage_are_parsed() {
    let transport = Arc::new(MockTransport::new(vec![Ok(chat_response(
        None,
        vec![tool_call_json(
            "call-1",
            "kitx_system_info_v1",
            r#"{"x":"y"}"#,
        )],
        "tool_calls",
        12,
        4,
    ))]));
    let backend = backend_with(transport, "secret", false);
    let output = backend
        .invoke(
            &request(),
            &binding("qwen-test", ModelLocality::Local),
            &CallControl::new(),
        )
        .unwrap();
    assert!(output.content.is_empty());
    assert_eq!(output.finish_reason, FinishReason::ToolCalls);
    assert_eq!(output.tool_calls.len(), 1);
    assert_eq!(output.tool_calls[0].id, "call-1");
    assert_eq!(output.tool_calls[0].name, "kitx_system_info_v1");
    assert_eq!(output.tool_calls[0].arguments_json, r#"{"x":"y"}"#);
    assert_eq!(output.usage, Usage::new(12, 4, 0));
}

#[test]
fn image_content_is_rejected_before_transport() {
    let transport = Arc::new(MockTransport::new(Vec::new()));
    let backend = backend_with(transport.clone(), "secret", false);
    let request = request().with_message(Message::new(
        Role::User,
        vec![ContentPart::image("kitx-fs://phone/latest.png")],
    ));
    let error = backend
        .invoke(
            &request,
            &binding("qwen-test", ModelLocality::Local),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert_eq!(error.details().reason, Some("image_unsupported"));
    assert!(transport.requests().is_empty());
}

#[test]
fn locality_and_model_id_mismatch_are_rejected_before_transport() {
    let transport = Arc::new(MockTransport::new(Vec::new()));
    let backend = backend_with(transport.clone(), "secret", false);

    let remote = backend
        .invoke(
            &request(),
            &binding("qwen-test", ModelLocality::RemoteNode),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(remote.code(), ErrorCode::CapabilityUnavailable);
    assert_eq!(remote.details().reason, Some("locality_unsupported"));

    let cloud = backend
        .invoke(
            &request(),
            &binding("qwen-test", ModelLocality::Cloud),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(cloud.details().reason, Some("locality_unsupported"));

    let mismatch = backend
        .invoke(
            &request(),
            &binding("other-model", ModelLocality::Local),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(mismatch.code(), ErrorCode::InvalidArgument);
    assert_eq!(mismatch.details().reason, Some("backend_model_mismatch"));

    assert!(transport.requests().is_empty());
}

#[test]
fn http_statuses_and_invalid_response_are_standardized() {
    let transport = Arc::new(MockTransport::new(vec![
        Ok(http_error(401, Vec::new())),
        Ok(http_error(403, Vec::new())),
        Ok(http_error(
            429,
            vec![("Retry-After".to_string(), "3".to_string())],
        )),
        Ok(http_error(500, Vec::new())),
        Ok(HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: b"not-json".to_vec(),
        }),
    ]));
    let secret = "sk-error-secret";
    let backend = backend_with(transport, secret, false);
    let model = binding("qwen-test", ModelLocality::Local);

    let unauthorized = backend
        .invoke(&request(), &model, &CallControl::new())
        .unwrap_err();
    assert_eq!(unauthorized.code(), ErrorCode::CapabilityUnavailable);
    assert_eq!(unauthorized.details().reason, Some("provider_auth_failed"));
    assert!(!unauthorized.to_json_string().contains(secret));

    let forbidden = backend
        .invoke(&request(), &model, &CallControl::new())
        .unwrap_err();
    assert_eq!(forbidden.details().reason, Some("provider_auth_failed"));

    let rate_limited = backend
        .invoke(&request(), &model, &CallControl::new())
        .unwrap_err();
    assert_eq!(rate_limited.code(), ErrorCode::ExecutionFailed);
    assert_eq!(rate_limited.details().reason, Some("provider_rate_limited"));
    assert_eq!(rate_limited.retry_after_ms(), Some(3_000));

    let server_error = backend
        .invoke(&request(), &model, &CallControl::new())
        .unwrap_err();
    assert_eq!(server_error.details().reason, Some("provider_server_error"));

    let invalid = backend
        .invoke(&request(), &model, &CallControl::new())
        .unwrap_err();
    assert_eq!(invalid.code(), ErrorCode::ProtocolError);
    assert_eq!(invalid.details().reason, Some("provider_response_invalid"));
}

#[test]
fn cancelled_call_does_not_reach_transport() {
    let transport = Arc::new(MockTransport::new(Vec::new()));
    let backend = backend_with(transport.clone(), "secret", false);
    let cancel = CancelToken::new();
    cancel.cancel();
    let error = backend
        .invoke(
            &request(),
            &binding("qwen-test", ModelLocality::Local),
            &CallControl::new().with_cancel(cancel),
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::Cancelled);
    assert_eq!(error.details().reason, Some("call_cancelled"));
    assert!(transport.requests().is_empty());
}

#[test]
fn non_loopback_and_https_base_urls_are_rejected() {
    let non_loopback = OpenAiCompatBackend::new(
        "p-local",
        OpenAiCompatConfig::new("http://10.0.0.5:8080/v1", "qwen-test"),
    )
    .unwrap_err();
    assert_eq!(non_loopback.code(), ErrorCode::InvalidArgument);
    assert_eq!(non_loopback.details().reason, Some("invalid_base_url"));

    let https = OpenAiCompatBackend::new(
        "p-local",
        OpenAiCompatConfig::new("https://127.0.0.1:8443/v1", "qwen-test"),
    )
    .unwrap_err();
    assert_eq!(https.details().reason, Some("invalid_base_url"));

    assert_eq!(
        validate_loopback_base_url("http://localhost:11434/v1/")
            .unwrap()
            .as_str(),
        "http://localhost:11434/v1"
    );
    assert_eq!(
        validate_loopback_base_url("http://[::1]:1234")
            .unwrap()
            .as_str(),
        "http://[::1]:1234"
    );
}

#[test]
fn secret_is_not_in_error_or_gateway_trace() {
    let secret = "sk-trace-secret-456";
    let transport = Arc::new(MockTransport::new(vec![Ok(http_error(401, Vec::new()))]));
    let backend = Arc::new(backend_with(transport, secret, false));
    let trace = Arc::new(InMemoryTraceSink::new());
    let mut gateway =
        ModelGateway::new(Arc::new(ManualClock::new(1_000))).with_trace_sink(trace.clone());
    gateway.register_model(descriptor()).unwrap();
    gateway.register_backend(backend).unwrap();

    let error = gateway.invoke(&request(), &CallControl::new()).unwrap_err();
    assert_eq!(error.code(), ErrorCode::CapabilityUnavailable);
    assert!(!error.to_json_string().contains(secret));
    let record = trace.last().expect("trace record");
    assert!(!record.to_json_string().contains(secret));
    assert!(!format!("{:?}", record).contains(secret));
}

#[test]
fn gateway_round_trip_with_openai_backend_traces_location_and_usage() {
    let secret = "sk-gateway-success-secret";
    let response_body = chat_response(Some("decided"), Vec::new(), "stop", 5, 2);
    let (address, captured, handle) = spawn_server(http_bytes(&response_body), Duration::ZERO);
    let backend = OpenAiCompatBackend::new(
        "p-local",
        OpenAiCompatConfig::new(format!("http://{address}/v1"), "qwen-test")
            .with_api_key(secret)
            .with_timeout_ms(2_000),
    )
    .unwrap();
    let trace = Arc::new(InMemoryTraceSink::new());
    let mut gateway =
        ModelGateway::new(Arc::new(ManualClock::new(1_000))).with_trace_sink(trace.clone());
    gateway.register_model(descriptor()).unwrap();
    gateway.register_backend(Arc::new(backend)).unwrap();

    let response = gateway
        .invoke(&request(), &CallControl::new().with_trace_id("trace-g2"))
        .unwrap();
    assert_eq!(response.text_content(), "decided");
    assert_eq!(response.usage, Usage::new(5, 2, 0));
    assert_eq!(response.binding.locality(), ModelLocality::Local);
    assert_eq!(response.binding.device_id(), Some("pc-test"));
    assert_eq!(
        response.location_evidence.source,
        LocationEvidenceSource::Execution
    );
    let record = trace.last().expect("trace record");
    assert_eq!(record.trace_id.as_deref(), Some("trace-g2"));
    assert_eq!(record.locality, ModelLocality::Local);
    assert_eq!(record.usage, Usage::new(5, 2, 0));
    assert!(!record.to_json_string().contains(secret));

    let captured = captured.recv_timeout(Duration::from_secs(2)).unwrap();
    let text = std::str::from_utf8(&captured).unwrap();
    assert!(text.starts_with("POST /v1/chat/completions HTTP/1.1"));
    let expected_header = format!("authorization: bearer {}", secret).to_ascii_lowercase();
    assert!(text.to_ascii_lowercase().contains(expected_header.as_str()));
    let _ = handle.join();
}
#[test]
fn default_gateway_does_not_auto_register_openai_backend() {
    let gateway = ModelGateway::new(Arc::new(ManualClock::new(1_000)));
    let error = gateway.invoke(&request(), &CallControl::new()).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert_eq!(error.details().reason, Some("model_ref_not_found"));
}

#[test]
fn loopback_http_transport_round_trip_with_bearer() {
    let secret = "sk-loopback-secret";
    let response_body = chat_response(Some("ok"), Vec::new(), "stop", 1, 2);
    let (address, captured, handle) = spawn_server(http_bytes(&response_body), Duration::ZERO);
    let backend = OpenAiCompatBackend::new(
        "p-local",
        OpenAiCompatConfig::new(format!("http://{address}/v1"), "qwen-test")
            .with_api_key(secret)
            .with_timeout_ms(2_000),
    )
    .unwrap();

    let output = backend
        .invoke(
            &request(),
            &binding("qwen-test", ModelLocality::Local),
            &CallControl::new(),
        )
        .unwrap();
    assert_eq!(output.text_content(), "ok");
    assert_eq!(output.usage, Usage::new(1, 2, 0));
    let captured = captured.recv_timeout(Duration::from_secs(2)).unwrap();
    let text = std::str::from_utf8(&captured).unwrap();
    assert!(text.starts_with("POST /v1/chat/completions HTTP/1.1"));
    let expected_header = format!("authorization: bearer {}", secret).to_ascii_lowercase();
    assert!(text.to_ascii_lowercase().contains(expected_header.as_str()));
    assert!(!text.contains("extra-header"));
    let _ = handle.join();
}

#[test]
fn loopback_timeout_maps_to_transport_timeout() {
    let response = chat_response(Some("late"), Vec::new(), "stop", 1, 1);
    let (address, _captured, handle) =
        spawn_server(http_bytes(&response), Duration::from_millis(300));
    let backend = OpenAiCompatBackend::new(
        "p-local",
        OpenAiCompatConfig::new(format!("http://{address}/v1"), "qwen-test")
            .with_api_key("secret")
            .with_timeout_ms(40),
    )
    .unwrap();
    let error = backend
        .invoke(
            &request(),
            &binding("qwen-test", ModelLocality::Local),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::TransportTimeout);
    assert_eq!(error.details().reason, Some("read_timeout"));
    let _ = handle.join();
}

fn http_bytes(response: &HttpResponse) -> Vec<u8> {
    let mut bytes = format!(
        "HTTP/1.1 {} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.status,
        response.body.len()
    )
    .into_bytes();
    bytes.extend_from_slice(&response.body);
    bytes
}

fn spawn_server(
    response: Vec<u8>,
    delay: Duration,
) -> (SocketAddr, Receiver<Vec<u8>>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let request = read_client_request(&mut stream).unwrap_or_default();
            let _ = sender.send(request);
            thread::sleep(delay);
            let _ = stream.write_all(&response);
            let _ = stream.flush();
            let _ = stream.shutdown(Shutdown::Both);
        }
    });
    (address, receiver, handle)
}

fn read_client_request(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut bytes = Vec::new();
    let mut header_end: Option<usize> = None;
    let mut content_length = 0usize;
    loop {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if header_end.is_none() {
            if let Some(position) = find_header_end(&bytes) {
                header_end = Some(position + 4);
                let head = std::str::from_utf8(&bytes[..position]).unwrap_or("");
                for line in head.split("\r\n") {
                    if let Some(value) = line.strip_prefix("Content-Length:") {
                        content_length = value.trim().parse::<usize>().unwrap_or(0);
                    }
                }
            }
        }
        if let Some(end) = header_end {
            if bytes.len() >= end.saturating_add(content_length) {
                break;
            }
        }
    }
    Ok(bytes)
}

fn find_header_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

#[test]
#[ignore = "manual live loopback smoke; set KITX_OPENAI_SMOKE_BASE_URL and KITX_OPENAI_SMOKE_MODEL (optional KITX_OPENAI_SMOKE_API_KEY)"]
fn live_loopback_smoke_is_opt_in() {
    let Ok(base_url) = std::env::var("KITX_OPENAI_SMOKE_BASE_URL") else {
        return;
    };
    let Ok(model_id) = std::env::var("KITX_OPENAI_SMOKE_MODEL") else {
        return;
    };
    let mut config = OpenAiCompatConfig::new(base_url, model_id.clone())
        .with_timeout_ms(30_000)
        .with_api_key_env("");
    if let Ok(api_key) = std::env::var("KITX_OPENAI_SMOKE_API_KEY") {
        config = config.with_api_key(api_key);
    }
    let backend = OpenAiCompatBackend::new("p-local", config).unwrap();
    let request = ModelRequest::new(ModelRef::new(model_id.clone()))
        .with_message(Message::user("Reply with the single word pong."));
    let output = backend
        .invoke(
            &request,
            &binding(&model_id, ModelLocality::Local),
            &CallControl::new().with_timeout_ms(30_000),
        )
        .unwrap();
    println!(
        "live smoke model={model_id} output_len={}",
        output.text_content().len()
    );
    assert!(!output.text_content().trim().is_empty());
}

#[test]
fn sse_stream_aggregates_text_tool_calls_usage_and_trace() {
    let secret = "sk-sse-secret";
    let chunks = vec![
        to_json_string(&sse_content_chunk("水")),
        to_json_string(&sse_content_chunk("彩")),
        to_json_string(&sse_tool_chunk(
            0,
            Some("call-1"),
            Some("kitx_system_info_v1"),
            r#"{"x""#,
            None,
            None,
        )),
        to_json_string(&sse_tool_chunk(
            0,
            None,
            None,
            ":1}",
            Some("tool_calls"),
            Some((9, 4)),
        )),
    ];
    let refs: Vec<&str> = chunks.iter().map(String::as_str).collect();
    let (address, captured, handle) =
        spawn_server(http_bytes(&sse_response(&refs, true)), Duration::ZERO);
    let backend = OpenAiCompatBackend::new(
        "p-local",
        OpenAiCompatConfig::new(format!("http://{address}/v1"), "qwen-test")
            .with_api_key(secret)
            .with_timeout_ms(2_000),
    )
    .unwrap();
    let trace = Arc::new(InMemoryTraceSink::new());
    let mut gateway =
        ModelGateway::new(Arc::new(ManualClock::new(1_000))).with_trace_sink(trace.clone());
    gateway
        .register_model(descriptor().with_streaming(true))
        .unwrap();
    gateway.register_backend(Arc::new(backend)).unwrap();

    let streamed = gateway
        .stream(&request(), &CallControl::new().with_trace_id("trace-sse"))
        .unwrap();
    assert_eq!(streamed.finish_reason, FinishReason::ToolCalls);
    assert_eq!(streamed.usage, Usage::new(9, 4, 0));
    assert_eq!(streamed.events.len(), 4);
    assert_eq!(streamed.binding.locality(), ModelLocality::Local);
    assert_eq!(
        streamed.location_evidence.source,
        LocationEvidenceSource::Execution
    );

    let aggregated = streamed.to_model_response().unwrap();
    assert_eq!(aggregated.text_content(), "水彩");
    assert_eq!(aggregated.tool_calls.len(), 1);
    assert_eq!(aggregated.tool_calls[0].id, "call-1");
    assert_eq!(aggregated.tool_calls[0].name, "kitx_system_info_v1");
    assert_eq!(aggregated.tool_calls[0].arguments_json, r#"{"x":1}"#);
    assert_eq!(aggregated.usage, Usage::new(9, 4, 0));
    assert_eq!(aggregated.call_id, streamed.call_id);

    let record = trace.last().expect("trace record");
    assert!(record.streamed);
    assert_eq!(record.trace_id.as_deref(), Some("trace-sse"));
    assert_eq!(record.locality, ModelLocality::Local);
    assert_eq!(record.usage, Usage::new(9, 4, 0));
    assert_eq!(record.tool_calls, vec!["kitx_system_info_v1".to_string()]);
    assert!(!record.to_json_string().contains(secret));

    let captured = captured.recv_timeout(Duration::from_secs(2)).unwrap();
    let request_text = std::str::from_utf8(&captured).unwrap();
    assert!(request_text.starts_with("POST /v1/chat/completions HTTP/1.1"));
    let expected_header = format!("authorization: bearer {}", secret).to_ascii_lowercase();
    assert!(request_text
        .to_ascii_lowercase()
        .contains(expected_header.as_str()));
    let body_text = request_text.split("\r\n\r\n").nth(1).unwrap();
    let body = parse_json(body_text).unwrap();
    assert_eq!(
        body.lookup("stream").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        body.lookup("stream_options")
            .and_then(|value| value.lookup("include_usage"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let _ = handle.join();
}

#[test]
fn sse_stream_failures_are_fail_closed() {
    let secret = "sk-sse-error-secret";
    let partial = to_json_string(&sse_content_chunk("partial"));
    let transport = Arc::new(MockTransport::new(vec![
        Ok(http_error(500, Vec::new())),
        Ok(sse_response(&["not-json"], true)),
        Ok(sse_response(&[partial.as_str()], false)),
    ]));
    let backend = backend_with(transport, secret, false);
    let binding = streaming_binding("qwen-test", ModelLocality::Local);

    let server_error = backend
        .stream(&request(), &binding, &CallControl::new())
        .unwrap_err();
    assert_eq!(server_error.code(), ErrorCode::ExecutionFailed);
    assert_eq!(server_error.details().reason, Some("provider_server_error"));
    assert!(!server_error.to_json_string().contains(secret));

    let invalid = backend
        .stream(&request(), &binding, &CallControl::new())
        .unwrap_err();
    assert_eq!(invalid.code(), ErrorCode::ProtocolError);
    assert_eq!(invalid.details().reason, Some("provider_stream_invalid"));
    assert!(!invalid.to_json_string().contains(secret));

    let incomplete = backend
        .stream(&request(), &binding, &CallControl::new())
        .unwrap_err();
    assert_eq!(incomplete.code(), ErrorCode::ProtocolError);
    assert_eq!(
        incomplete.details().reason,
        Some("provider_stream_incomplete")
    );
}

#[test]
fn sse_stream_pre_cancel_does_not_touch_transport() {
    let transport = Arc::new(MockTransport::new(Vec::new()));
    let backend = backend_with(transport.clone(), "secret", false);
    let cancel = CancelToken::new();
    cancel.cancel();
    let error = backend
        .stream(
            &request(),
            &streaming_binding("qwen-test", ModelLocality::Local),
            &CallControl::new().with_cancel(cancel),
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::Cancelled);
    assert!(transport.requests().is_empty());
}

#[test]
fn sse_stream_timeout_maps_to_transport_timeout() {
    let chunks = vec![to_json_string(&sse_content_chunk("late"))];
    let refs: Vec<&str> = chunks.iter().map(String::as_str).collect();
    let (address, _captured, handle) = spawn_server(
        http_bytes(&sse_response(&refs, true)),
        Duration::from_millis(300),
    );
    let backend = OpenAiCompatBackend::new(
        "p-local",
        OpenAiCompatConfig::new(format!("http://{address}/v1"), "qwen-test")
            .with_api_key("secret")
            .with_timeout_ms(40),
    )
    .unwrap();
    let error = backend
        .stream(
            &request(),
            &streaming_binding("qwen-test", ModelLocality::Local),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::TransportTimeout);
    assert_eq!(error.details().reason, Some("read_timeout"));
    let _ = handle.join();
}

#[test]
fn sse_stream_multiple_choices_are_rejected() {
    let chunk = to_json_string(&sse_two_choices_chunk());
    let transport = Arc::new(MockTransport::new(vec![Ok(sse_response(
        &[chunk.as_str()],
        true,
    ))]));
    let backend = backend_with(transport, "secret", false);
    let error = backend
        .stream(
            &request(),
            &streaming_binding("qwen-test", ModelLocality::Local),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ProtocolError);
    assert_eq!(error.details().reason, Some("provider_multiple_choices"));
}

#[test]
fn sse_stream_usage_only_final_chunk_is_allowed() {
    let chunk = to_json_string(&object(vec![
        ("choices", JsonValue::Array(Vec::new())),
        (
            "usage",
            object(vec![
                ("prompt_tokens", number(9)),
                ("completion_tokens", number(4)),
            ]),
        ),
    ]));
    let transport = Arc::new(MockTransport::new(vec![Ok(sse_response(
        &[chunk.as_str()],
        true,
    ))]));
    let backend = backend_with(transport, "secret", false);
    let output = backend
        .stream(
            &request(),
            &streaming_binding("qwen-test", ModelLocality::Local),
            &CallControl::new(),
        )
        .unwrap();
    assert!(output.events.is_empty());
    assert_eq!(output.usage, Usage::new(9, 4, 0));
    assert_eq!(output.finish_reason, FinishReason::Stop);
}

#[test]
fn invoke_multiple_choices_is_rejected() {
    let transport = Arc::new(MockTransport::new(vec![Ok(chat_response_two_choices())]));
    let backend = backend_with(transport, "secret", false);
    let error = backend
        .invoke(
            &request(),
            &binding("qwen-test", ModelLocality::Local),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ProtocolError);
    assert_eq!(error.details().reason, Some("provider_multiple_choices"));
}
