//! 最小确定性测试（未运行）：本地/远程/云端路由、工具 schema 投影、预算、超时、取消、
//! 错误标准化与 Trace。只用 ManualClock + DeterministicMockBackend，不联网、不加载模型。

use std::sync::Arc;

use kitx_model_gateway::*;

fn local_model() -> ModelDescriptor {
    ModelDescriptor::new(
        "qwen2.5-vl-7b",
        "p-local",
        ModelLocality::Local,
        Some("pc-kitx-01"),
        "qwen2.5",
    )
    .with_input_modalities(vec![Modality::Text, Modality::Image])
    .with_context_window(32_768)
    .with_tools(true)
    .with_privacy(PrivacyClass::LocalOnly)
    .with_prompt_template("kitx.style-transfer.chat", "2026-12-18.3")
}

fn remote_model() -> ModelDescriptor {
    ModelDescriptor::new(
        "qwen2.5-vl-7b-remote",
        "p-remote",
        ModelLocality::RemoteNode,
        Some("phone-kitx-02"),
        "qwen2.5",
    )
    .with_input_modalities(vec![Modality::Text, Modality::Image])
    .with_context_window(32_768)
    .with_tools(true)
    .with_privacy(PrivacyClass::PrivateNetwork)
    .with_estimated_cost_micros(500)
    .with_prompt_template("kitx.style-transfer.chat", "2026-12-18.3")
}

fn cloud_model() -> ModelDescriptor {
    ModelDescriptor::new(
        "cloud-vision-pro",
        "p-cloud",
        ModelLocality::Cloud,
        None,
        "cloud-vision",
    )
    .with_gateway_id("account-gw-1")
    .with_input_modalities(vec![Modality::Text, Modality::Image])
    .with_context_window(131_072)
    .with_tools(true)
    .with_privacy(PrivacyClass::PublicCloud)
    .with_estimated_cost_micros(2_000)
    .with_prompt_template("kitx.style-transfer.chat", "2026-12-18.3")
}

fn local_requirement() -> ModelRequirement {
    ModelRequirement::new()
        .with_locality(ModelLocality::Local)
        .require_input_modality(Modality::Text)
        .require_input_modality(Modality::Image)
        .with_require_tools(true)
        .with_max_privacy(PrivacyClass::LocalOnly)
}

fn user_with_image() -> Message {
    Message::new(
        Role::User,
        vec![
            ContentPart::text("把手机最新照片用电脑本地模型处理成水彩画"),
            ContentPart::image("kitx-fs://phone/photos/latest.jpg"),
        ],
    )
}

fn sample_schema(capability_id: &str, name: &str, digest: &str) -> ToolSchema {
    ToolSchema {
        capability_id: capability_id.to_string(),
        name: name.to_string(),
        description: "测试用工具 schema".to_string(),
        input_schema_json:
            r#"{"type":"object","properties":{"style":{"type":"string"}},"required":["style"],"additionalProperties":false}"#
                .to_string(),
        contract_digest: digest.to_string(),
        closed_world: true,
    }
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn local_tool_call_is_routed_and_traced() {
    assert_send_sync::<ModelGateway>();

    let clock = Arc::new(ManualClock::new(1_000_000));
    let trace = Arc::new(InMemoryTraceSink::new());
    let schemas = Arc::new(StaticToolSchemaSource::new(vec![sample_schema(
        "kitx.image.styleTransfer@1",
        "kitx_image_style_transfer_v1",
        "sha256:abc",
    )]));
    let mut gateway = ModelGateway::new(clock.clone())
        .with_tool_schema_source(schemas)
        .with_trace_sink(trace.clone());
    gateway.register_model(local_model()).unwrap();

    let backend =
        Arc::new(DeterministicMockBackend::new("p-local").with_advance_clock(clock.clone(), 25));
    let tool_call = ToolCall::new(
        "tc-1",
        "kitx_image_style_transfer_v1",
        r#"{"style":"watercolor"}"#,
    );
    backend.enqueue_response(ModelOutput::tool_calls(
        vec![tool_call.clone()],
        Usage::new(40, 12, 0),
    ));
    gateway.register_backend(backend.clone()).unwrap();

    let capability_ids = vec!["kitx.image.styleTransfer@1".to_string()];
    let tools = gateway.tool_definitions_for(&capability_ids);
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "kitx_image_style_transfer_v1");
    assert!(tools[0].input_schema_json.contains("\"style\""));

    let request = ModelRequest::new(local_requirement())
        .with_system("你是 KitX 助手。")
        .with_message(user_with_image())
        .with_tools(tools)
        .with_max_output_tokens(512)
        .with_estimated_prompt_tokens(120)
        .with_prompt_template_version("2026-12-18.3");
    let control = CallControl::new()
        .with_timeout_ms(5_000)
        .with_trace_id("trace-m4-1")
        .with_request_id("req-1");

    let response = gateway.invoke(&request, &control).unwrap();

    assert_eq!(response.call_id, "call-1");
    assert_eq!(response.finish_reason, FinishReason::ToolCalls);
    assert_eq!(response.tool_calls, vec![tool_call]);
    assert_eq!(response.usage, Usage::new(40, 12, 0));
    assert_eq!(response.duration_ms, 25);
    assert_eq!(response.binding.source, BindingSource::RequirementMatch);
    assert_eq!(response.binding.locality(), ModelLocality::Local);
    assert_eq!(response.binding.device_id(), Some("pc-kitx-01"));
    assert_eq!(response.binding.model_id(), "qwen2.5-vl-7b");
    assert_eq!(response.binding.provider_id(), "p-local");
    assert_eq!(response.binding.context_window(), 32_768);
    assert_eq!(response.binding.prompt_template_version(), "2026-12-18.3");
    assert_eq!(backend.calls(), 1);

    let records = trace.records();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.call_id, response.call_id);
    assert_eq!(record.trace_id.as_deref(), Some("trace-m4-1"));
    assert_eq!(record.request_id.as_deref(), Some("req-1"));
    assert_eq!(record.model_id, "qwen2.5-vl-7b");
    assert_eq!(record.provider_id, "p-local");
    assert_eq!(record.locality, ModelLocality::Local);
    assert_eq!(record.device_id.as_deref(), Some("pc-kitx-01"));
    assert_eq!(record.context_window, 32_768);
    assert_eq!(record.prompt_template_id, "kitx.style-transfer.chat");
    assert_eq!(record.prompt_template_version, "2026-12-18.3");
    assert_eq!(record.started_at_ms, 1_000_000);
    assert_eq!(record.duration_ms, 25);
    assert_eq!(record.usage, Usage::new(40, 12, 0));
    assert_eq!(record.outcome, CallOutcome::Succeeded);
    assert_eq!(record.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(
        record.tool_calls,
        vec!["kitx_image_style_transfer_v1".to_string()]
    );
    assert!(!record.streamed);

    let json = record.to_json_string();
    assert!(json.contains("\"modelId\":\"qwen2.5-vl-7b\""));
    assert!(json.contains("\"providerId\":\"p-local\""));
    assert!(json.contains("\"deviceId\":\"pc-kitx-01\""));
    assert!(json.contains("\"locality\":\"local\""));
    assert!(json.contains("\"contextWindow\":32768"));
    assert!(json.contains("\"promptTemplateVersion\":\"2026-12-18.3\""));
    assert!(json.contains("\"durationMs\":25"));
    assert!(json.contains("\"outcome\":\"succeeded\""));
    assert!(json.contains("\"totalTokens\":52"));
}

#[test]
fn requirement_routing_spans_local_remote_and_cloud() {
    let mut catalog = ModelCatalog::new();
    catalog.register(local_model()).unwrap();
    catalog.register(remote_model()).unwrap();
    catalog.register(cloud_model()).unwrap();

    let remote = catalog
        .match_requirement(&ModelRequirement::new().with_locality(ModelLocality::RemoteNode))
        .unwrap();
    assert_eq!(remote.source, BindingSource::RequirementMatch);
    assert_eq!(remote.locality(), ModelLocality::RemoteNode);
    assert_eq!(remote.device_id(), Some("phone-kitx-02"));
    assert_eq!(remote.descriptor.privacy, PrivacyClass::PrivateNetwork);
    assert_eq!(remote.descriptor.estimated_cost_micros, 500);

    let cloud = catalog
        .match_requirement(&ModelRequirement::new().with_locality(ModelLocality::Cloud))
        .unwrap();
    assert_eq!(cloud.locality(), ModelLocality::Cloud);
    assert_eq!(cloud.device_id(), None);
    assert_eq!(cloud.gateway_id(), Some("account-gw-1"));

    // 隐私上限：只允许本地 → 即便不指定 locality 也只能选 local。
    let local_only = catalog
        .match_requirement(
            &ModelRequirement::new()
                .with_max_privacy(PrivacyClass::LocalOnly)
                .require_input_modality(Modality::Image),
        )
        .unwrap();
    assert_eq!(local_only.locality(), ModelLocality::Local);
    assert_eq!(local_only.provider_id(), "p-local");

    // 上下文窗口约束：local/remote 32k 不够，只有 cloud 131k 合格。
    let large = catalog
        .match_requirement(
            &ModelRequirement::new()
                .with_min_context_window(100_000)
                .require_input_modality(Modality::Image),
        )
        .unwrap();
    assert_eq!(large.model_id(), "cloud-vision-pro");

    // 约束组合没有候选时给出明确缺口，不得随便降级/换模型。
    let none = catalog
        .match_requirement(
            &ModelRequirement::new()
                .with_locality(ModelLocality::RemoteNode)
                .with_max_privacy(PrivacyClass::LocalOnly),
        )
        .unwrap_err();
    assert_eq!(none.code(), ErrorCode::CapabilityUnavailable);
    assert_eq!(none.details().reason, Some("no_model_candidate"));
    assert!(!none.retryable());
}

#[test]
fn explicit_model_refs_pin_provider_and_device_and_ambiguity_is_rejected() {
    let mut catalog = ModelCatalog::new();
    catalog.register(local_model()).unwrap();

    // 同一 model_id 在另一 provider/设备上也有声明 → 裸 ModelRef 是有歧义的。
    let remote_same_id = ModelDescriptor::new(
        "qwen2.5-vl-7b",
        "p-remote",
        ModelLocality::RemoteNode,
        Some("phone-kitx-02"),
        "qwen2.5",
    )
    .with_input_modalities(vec![Modality::Text, Modality::Image])
    .with_context_window(32_768)
    .with_tools(true)
    .with_privacy(PrivacyClass::PrivateNetwork);
    catalog.register(remote_same_id).unwrap();

    let exact = catalog
        .resolve_reference(
            &ModelRef::new("qwen2.5-vl-7b")
                .with_provider_id("p-local")
                .with_device_id("pc-kitx-01"),
        )
        .unwrap();
    assert_eq!(exact.source, BindingSource::ExplicitRef);
    assert_eq!(exact.provider_id(), "p-local");
    assert_eq!(exact.device_id(), Some("pc-kitx-01"));

    let ambiguous = catalog
        .resolve_reference(&ModelRef::new("qwen2.5-vl-7b"))
        .unwrap_err();
    assert_eq!(ambiguous.code(), ErrorCode::InvalidArgument);
    assert_eq!(ambiguous.details().reason, Some("ambiguous_model_ref"));

    let missing = catalog
        .resolve_reference(&ModelRef::new("missing-model"))
        .unwrap_err();
    assert_eq!(missing.details().reason, Some("model_ref_not_found"));
    assert_eq!(missing.details().missing, vec!["missing-model".to_string()]);

    let duplicate = catalog.register(local_model()).unwrap_err();
    assert_eq!(duplicate.details().reason, Some("duplicate_model_binding"));

    let bad_local = ModelDescriptor::new("bad", "p-x", ModelLocality::Local, None, "f")
        .with_context_window(1024)
        .validate()
        .unwrap_err();
    assert_eq!(bad_local.details().reason, Some("missing_device_id"));

    let bad_cloud = ModelDescriptor::new("bad-cloud", "p-cloud", ModelLocality::Cloud, None, "f")
        .with_context_window(1024)
        .validate()
        .unwrap_err();
    assert_eq!(bad_cloud.details().reason, Some("missing_gateway_id"));
    let cloud = ModelDescriptor::new("ok-cloud", "p-cloud", ModelLocality::Cloud, None, "f")
        .with_gateway_id("account-gw-1")
        .with_context_window(1024);
    assert!(cloud.validate().is_ok());
}

#[test]
fn capability_schema_projection_and_unsupported_tools_are_rejected() {
    let trace = Arc::new(InMemoryTraceSink::new());
    let source = StaticToolSchemaSource::new(vec![
        sample_schema(
            "kitx.image.styleTransfer@1",
            "kitx_image_style_transfer_v1",
            "sha256:aaa",
        ),
        sample_schema(
            "kitx.camera.latestPhoto@1",
            "kitx_camera_latest_photo_v1",
            "sha256:bbb",
        ),
    ]);
    assert!(source.tool_schema("kitx.missing@1").is_none());

    let mut gateway = ModelGateway::new(Arc::new(ManualClock::new(1000)))
        .with_tool_schema_source(Arc::new(source))
        .with_trace_sink(trace.clone());
    let ids = vec![
        "kitx.image.styleTransfer@1".to_string(),
        "kitx.camera.latestPhoto@1".to_string(),
        "kitx.missing@1".to_string(),
    ];
    let definitions = gateway.tool_definitions_for(&ids);
    assert_eq!(definitions.len(), 2);
    assert_eq!(definitions[0].name, "kitx_image_style_transfer_v1");
    assert_eq!(definitions[1].name, "kitx_camera_latest_photo_v1");
    assert!(!definitions.iter().any(|d| d.name.contains("missing")));

    let full = gateway.tool_schemas_for(&ids);
    assert_eq!(full.len(), 2);
    assert_eq!(full[0].contract_digest, "sha256:aaa");
    assert!(full[0].closed_world);
    assert_eq!(full[1].capability_id, "kitx.camera.latestPhoto@1");

    gateway
        .register_model(
            ModelDescriptor::new(
                "text-only",
                "p-local",
                ModelLocality::Local,
                Some("pc-1"),
                "tiny",
            )
            .with_context_window(4096),
        )
        .unwrap();
    let backend = Arc::new(DeterministicMockBackend::new("p-local"));
    gateway.register_backend(backend.clone()).unwrap();

    // text-only 未声明 supports_tools → 带 tools 的请求被拒绝，backend 未被调用，无 Trace。
    let request = ModelRequest::new(ModelRef::new("text-only"))
        .with_message(Message::user("hi"))
        .with_tools(definitions);
    let err = gateway.invoke(&request, &CallControl::new()).unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidArgument);
    assert_eq!(err.details().reason, Some("tools_not_supported"));
    assert_eq!(backend.calls(), 0);
    assert!(trace.is_empty());
}

#[test]
fn budget_is_checked_after_usage_is_reported() {
    let clock = Arc::new(ManualClock::new(2000));
    let trace = Arc::new(InMemoryTraceSink::new());
    let mut gateway = ModelGateway::new(clock.clone()).with_trace_sink(trace.clone());
    gateway
        .register_model(
            ModelDescriptor::new(
                "local-budget-test",
                "p-local",
                ModelLocality::Local,
                Some("pc-1"),
                "tiny",
            )
            .with_context_window(4096),
        )
        .unwrap();
    let backend = Arc::new(DeterministicMockBackend::new("p-local"));
    backend.enqueue_response(ModelOutput::text("first", Usage::new(60, 50, 120)));
    backend.enqueue_response(ModelOutput::text("second", Usage::new(60, 50, 120)));
    backend.enqueue_response(ModelOutput::text("third", Usage::new(60, 50, 120)));
    backend.enqueue_response(ModelOutput::text("ok", Usage::new(30, 20, 100)));
    gateway.register_backend(backend.clone()).unwrap();

    let request = |budget: Budget| {
        ModelRequest::new(ModelRef::new("local-budget-test"))
            .with_message(Message::user("budget test"))
            .with_budget(budget)
    };

    let err = gateway
        .invoke(
            &request(Budget::new().with_max_total_tokens(100)),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::BudgetExceeded);
    assert_eq!(err.details().reason, Some("max_total_tokens"));
    assert_eq!(
        err.details().limit,
        Some(ErrorLimit {
            name: "maxTotalTokens",
            value: 100
        })
    );
    assert_eq!(err.details().actual, Some(110));
    assert!(!err.retryable());
    let json = err.to_json_string();
    assert!(json.contains("\"code\":\"budget_exceeded\""));
    assert!(json.contains("\"layer\":\"contract\""));
    assert!(json.contains("\"limit\":{\"name\":\"maxTotalTokens\",\"value\":100}"));
    assert!(json.contains("\"actual\":110"));

    let err = gateway
        .invoke(
            &request(Budget::new().with_max_output_tokens(49)),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(err.details().reason, Some("max_output_tokens"));
    assert_eq!(err.details().actual, Some(50));

    let err = gateway
        .invoke(
            &request(Budget::new().with_max_cost_micros(100)),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(err.details().reason, Some("max_cost_micros"));
    assert_eq!(err.details().actual, Some(120));

    let ok = gateway
        .invoke(
            &request(
                Budget::new()
                    .with_max_total_tokens(100)
                    .with_max_output_tokens(50)
                    .with_max_cost_micros(100),
            ),
            &CallControl::new(),
        )
        .unwrap();
    assert_eq!(ok.text_content(), "ok");
    assert_eq!(backend.calls(), 4);

    let records = trace.records();
    assert_eq!(records.len(), 4);
    assert_eq!(
        records[0].outcome,
        CallOutcome::Failed {
            code: ErrorCode::BudgetExceeded,
            reason: Some("max_total_tokens")
        }
    );
    assert_eq!(records[0].usage, Usage::new(60, 50, 120));
    assert_eq!(records[0].finish_reason, Some(FinishReason::Stop));
    assert_eq!(records[0].duration_ms, 0);
    assert_eq!(records[3].outcome, CallOutcome::Succeeded);
    assert_eq!(records[3].usage, Usage::new(30, 20, 100));

    // 边界：无限制或恰好等于上限通过；少 1 即超限。
    assert_eq!(Budget::new().check_usage(&Usage::new(60, 50, 120)), Ok(()));
    assert_eq!(
        Budget::new()
            .with_max_total_tokens(110)
            .check_usage(&Usage::new(60, 50, 120)),
        Ok(())
    );
    assert!(Budget::new()
        .with_max_total_tokens(109)
        .check_usage(&Usage::new(60, 50, 120))
        .is_err());
}

#[test]
fn timeout_before_and_after_dispatch_is_reported() {
    let clock = Arc::new(ManualClock::new(1000));
    let trace = Arc::new(InMemoryTraceSink::new());
    let mut gateway = ModelGateway::new(clock.clone()).with_trace_sink(trace.clone());
    gateway.register_model(local_model()).unwrap();
    let backend =
        Arc::new(DeterministicMockBackend::new("p-local").with_advance_clock(clock.clone(), 60));
    backend.enqueue_response(ModelOutput::text("late", Usage::new(10, 5, 0)));
    gateway.register_backend(backend.clone()).unwrap();
    let request = ModelRequest::new(local_requirement()).with_message(user_with_image());

    // 调用前期限已到（timeout=0）→ 不调 backend，时长 0。
    let err = gateway
        .invoke(&request, &CallControl::new().with_timeout_ms(0))
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::TimedOut);
    assert_eq!(err.details().reason, Some("deadline_exceeded"));
    assert_eq!(err.exit_code(), 7);
    assert_eq!(backend.calls(), 0);

    // backend 执行了 60ms 才返回，timer 在 50ms 到期 → 即使有输出也返回 timed_out。
    let err = gateway
        .invoke(&request, &CallControl::new().with_timeout_ms(50))
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::TimedOut);
    assert_eq!(backend.calls(), 1);

    let records = trace.records();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].duration_ms, 0);
    assert_eq!(
        records[0].outcome,
        CallOutcome::Failed {
            code: ErrorCode::TimedOut,
            reason: Some("deadline_exceeded")
        }
    );
    assert_eq!(records[1].duration_ms, 60);
    assert_eq!(records[1].usage, Usage::new(10, 5, 0));
    assert_eq!(records[1].finish_reason, Some(FinishReason::Stop));
    assert_eq!(records[1].outcome.error_code(), Some(ErrorCode::TimedOut));
}

#[test]
fn cancellation_before_and_during_call_wins_over_late_output() {
    let clock = Arc::new(ManualClock::new(1000));
    let trace = Arc::new(InMemoryTraceSink::new());
    let mut gateway = ModelGateway::new(clock.clone()).with_trace_sink(trace.clone());
    gateway.register_model(local_model()).unwrap();
    let during = CancelToken::new();
    let backend =
        Arc::new(DeterministicMockBackend::new("p-local").with_cancel_during_call(during.clone()));
    backend.enqueue_response(ModelOutput::text("late", Usage::new(3, 4, 0)));
    gateway.register_backend(backend.clone()).unwrap();
    let request = ModelRequest::new(local_requirement()).with_message(user_with_image());

    let pre = CancelToken::new();
    pre.cancel();
    let err = gateway
        .invoke(&request, &CallControl::new().with_cancel(pre))
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Cancelled);
    assert_eq!(err.details().reason, Some("call_cancelled"));
    assert_eq!(err.exit_code(), 6);
    assert_eq!(backend.calls(), 0);

    // backend 执行中 cancel() 了同一 token → 迟到的输出被丢弃，返回 cancelled。
    let err = gateway
        .invoke(&request, &CallControl::new().with_cancel(during.clone()))
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Cancelled);
    assert_eq!(backend.calls(), 1);

    let records = trace.records();
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|record| !record.is_success()));
    assert_eq!(
        records[1].outcome,
        CallOutcome::Failed {
            code: ErrorCode::Cancelled,
            reason: Some("call_cancelled")
        }
    );
    assert_eq!(records[1].usage, Usage::new(3, 4, 0));
}

#[test]
fn backend_transport_error_keeps_standard_error_object_shape() {
    let clock = Arc::new(ManualClock::new(1000));
    let trace = Arc::new(InMemoryTraceSink::new());
    let mut gateway = ModelGateway::new(clock.clone()).with_trace_sink(trace.clone());
    gateway.register_model(local_model()).unwrap();
    let backend = Arc::new(DeterministicMockBackend::new("p-local"));
    backend.enqueue_error(
        GatewayError::new(
            ErrorCode::TransportUnreachable,
            "model device is unreachable\n(remote node)",
        )
        .with_reason("device_offline")
        .with_retry_after_ms(250),
    );
    gateway.register_backend(backend.clone()).unwrap();
    let request = ModelRequest::new(local_requirement()).with_message(user_with_image());

    let err = gateway.invoke(&request, &CallControl::new()).unwrap_err();
    assert_eq!(err.code(), ErrorCode::TransportUnreachable);
    assert_eq!(err.code_str(), "transport.unreachable");
    assert_eq!(err.layer(), "transport");
    assert!(err.retryable());
    assert_eq!(err.exit_code(), 10);
    assert_eq!(err.retry_after_ms(), Some(250));
    assert_eq!(err.details().reason, Some("device_offline"));
    assert_eq!(err.message(), "model device is unreachable (remote node)");
    let json = err.to_json_string();
    assert!(json.contains("\"code\":\"transport.unreachable\""));
    assert!(json.contains("\"layer\":\"transport\""));
    assert!(json.contains("\"retryable\":true"));
    assert!(json.contains("\"details\":{\"reason\":\"device_offline\"}"));
    assert!(json.contains("\"retryAfterMs\":250"));
    assert!(!json.contains('\n'));
    assert_eq!(
        trace.last().unwrap().outcome,
        CallOutcome::Failed {
            code: ErrorCode::TransportUnreachable,
            reason: Some("device_offline")
        }
    );

    for code in ErrorCode::ALL {
        assert_eq!(ErrorCode::from_str(code.as_str()), Some(code));
        assert_eq!(code.as_str(), code.to_string());
    }
    assert_eq!(ErrorCode::InvalidArgument.layer(), "contract");
    assert_eq!(ErrorCode::InvalidArgument.exit_code(), 2);
    assert_eq!(ErrorCode::BudgetExceeded.exit_code(), 5);
    assert_eq!(ErrorCode::Cancelled.exit_code(), 6);
    assert_eq!(ErrorCode::TimedOut.exit_code(), 7);
    assert_eq!(ErrorCode::Internal.exit_code(), 70);
    assert_eq!(ErrorCode::ProtocolError.layer(), "protocol");
    assert!(!ErrorCode::ProtocolError.retryable());
    assert!(ErrorCode::TransportTimeout.retryable());
    assert_eq!(ErrorCode::from_str("not_a_code"), None);
}

#[test]
fn streaming_is_optional_and_traced_when_declared() {
    let clock = Arc::new(ManualClock::new(5000));
    let trace = Arc::new(InMemoryTraceSink::new());
    let mut gateway = ModelGateway::new(clock.clone()).with_trace_sink(trace.clone());
    let stream_model = ModelDescriptor::new(
        "local-stream",
        "p-local",
        ModelLocality::Local,
        Some("pc-1"),
        "tiny",
    )
    .with_context_window(8192)
    .with_tools(true)
    .with_streaming(true);
    let plain_model = ModelDescriptor::new(
        "local-plain",
        "p-other",
        ModelLocality::Local,
        Some("pc-1"),
        "tiny",
    )
    .with_context_window(8192);
    gateway.register_model(stream_model).unwrap();
    gateway.register_model(plain_model).unwrap();

    let backend = Arc::new(DeterministicMockBackend::new("p-local"));
    backend.enqueue_stream(ModelStreamOutput {
        events: vec![
            StreamEvent::TextDelta("水彩".to_string()),
            StreamEvent::TextDelta("画完成".to_string()),
            StreamEvent::ToolCallDelta {
                index: 0,
                id: Some("tc-1".to_string()),
                name: Some("kitx_image_resize_v1".to_string()),
                arguments_delta: "{\"width\":1920}".to_string(),
            },
        ],
        finish_reason: FinishReason::ToolCalls,
        usage: Usage::new(20, 5, 0),
    });
    gateway.register_backend(backend.clone()).unwrap();

    let request =
        ModelRequest::new(ModelRef::new("local-stream")).with_message(Message::user("流式输出"));
    let response = gateway.stream(&request, &CallControl::new()).unwrap();
    assert_eq!(response.call_id, "call-1");
    assert_eq!(response.events.len(), 3);
    assert_eq!(response.usage, Usage::new(20, 5, 0));
    assert_eq!(response.finish_reason, FinishReason::ToolCalls);
    assert_eq!(response.binding.locality(), ModelLocality::Local);
    assert_eq!(backend.stream_calls(), 1);
    assert_eq!(backend.calls(), 0);

    let records = trace.records();
    assert_eq!(records.len(), 1);
    assert!(records[0].streamed);
    assert_eq!(records[0].outcome, CallOutcome::Succeeded);
    assert_eq!(
        records[0].tool_calls,
        vec!["kitx_image_resize_v1".to_string()]
    );
    assert!(records[0].to_json_string().contains("\"streamed\":true"));

    // 未声明 streaming 的模型：参数错误，不调 backend，也不新增 trace。
    let unsupported_request =
        ModelRequest::new(ModelRef::new("local-plain")).with_message(Message::user("流式输出"));
    let err = gateway
        .stream(&unsupported_request, &CallControl::new())
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidArgument);
    assert_eq!(err.details().reason, Some("streaming_not_supported"));
    assert_eq!(backend.stream_calls(), 1);
    assert_eq!(trace.len(), 1);
}

#[test]
fn request_validation_covers_context_modalities_templates_and_tools() {
    let clock = Arc::new(ManualClock::new(3000));
    let trace = Arc::new(InMemoryTraceSink::new());
    let mut gateway = ModelGateway::new(clock.clone()).with_trace_sink(trace.clone());
    gateway
        .register_model(
            ModelDescriptor::new(
                "text-only",
                "p-local",
                ModelLocality::Local,
                Some("pc-1"),
                "tiny",
            )
            .with_context_window(4096)
            .with_prompt_template("kitx.chat", "v2"),
        )
        .unwrap();
    let backend = Arc::new(DeterministicMockBackend::new("p-local"));
    backend.enqueue_response(ModelOutput::text("fine", Usage::new(3, 2, 0)));
    gateway.register_backend(backend.clone()).unwrap();

    let base = || ModelRequest::new(ModelRef::new("text-only"));

    let err = gateway.invoke(&base(), &CallControl::new()).unwrap_err();
    assert_eq!(err.details().reason, Some("empty_messages"));

    let err = gateway
        .invoke(
            &base()
                .with_message(Message::user("hi"))
                .with_max_output_tokens(200)
                .with_estimated_prompt_tokens(4000),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(err.details().reason, Some("context_window_exceeded"));

    let err = gateway
        .invoke(
            &base().with_message(Message::new(
                Role::User,
                vec![ContentPart::image("kitx-fs://x")],
            )),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(err.details().reason, Some("input_modality_not_supported"));

    let err = gateway
        .invoke(
            &base()
                .with_message(Message::user("hi"))
                .with_prompt_template_version("v1"),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(
        err.details().reason,
        Some("prompt_template_version_mismatch")
    );

    let err = gateway
        .invoke(
            &base()
                .with_message(Message::user("hi"))
                .with_tool_choice(ToolChoice::Required),
            &CallControl::new(),
        )
        .unwrap_err();
    assert_eq!(err.details().reason, Some("tool_choice_without_tools"));

    // 以上都是调用前校验失败：不消耗 backend 调用、不写 trace。
    assert_eq!(backend.calls(), 0);
    assert!(trace.is_empty());

    let ok_request = base()
        .with_message(Message::user("hi"))
        .with_max_output_tokens(200)
        .with_estimated_prompt_tokens(3000)
        .with_prompt_template_version("v2");
    let ok = gateway.invoke(&ok_request, &CallControl::new()).unwrap();
    assert_eq!(ok.text_content(), "fine");
    assert_eq!(backend.calls(), 1);
    assert_eq!(trace.len(), 1);
}
