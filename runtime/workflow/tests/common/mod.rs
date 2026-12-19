//! 集成测试用的假实现：能力目录、invoker、时钟。
//!
//! 不连接真实 Kernel / Provider：这些测试验证的是「图语义与引擎语义」，
//! 与传输无关（引擎本身也只认 trait）。

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use kitx_workflow::kitx_standard::json::{parse_json, Number};
use kitx_workflow::{
    ApprovalBroker, ApprovalDecision, ApprovalReport, ApprovalRequest, BindingSnapshot,
    CancelToken, CapabilityInvoker, CapabilitySignature, Clock, InvokeContext, InvokeError,
    InvokeOutcome, JsonValue, PortType, RecordField, StaticCatalog, Usage,
};

// ---------------------------------------------------------------------------
// JSON 小工具
// ---------------------------------------------------------------------------

pub fn json(text_value: &str) -> JsonValue {
    parse_json(text_value).expect("测试数据必须是合法 JSON")
}

pub fn text(value: &str) -> JsonValue {
    JsonValue::String(value.to_string())
}

pub fn int(value: i64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

pub fn float(value: f64) -> JsonValue {
    JsonValue::Number(Number::new(format!("{}", value)))
}

pub fn boolean(value: bool) -> JsonValue {
    JsonValue::Bool(value)
}

// ---------------------------------------------------------------------------
// 能力契约（与 standard/samples/contracts 同形）
// ---------------------------------------------------------------------------

pub fn system_info_signature() -> CapabilitySignature {
    CapabilitySignature::new(
        "kitx.system.info",
        1,
        PortType::record(vec![RecordField::optional(
            "includeProcess",
            PortType::bool_(),
        )])
        .expect("request"),
        PortType::record(vec![
            RecordField::new("os", PortType::string()),
            RecordField::new("arch", PortType::string()),
            RecordField::new("cpuCount", PortType::u32_()),
            RecordField::new("pointerWidthBits", PortType::u32_()),
            RecordField::new("byteOrder", PortType::string()),
        ])
        .expect("response"),
    )
    .with_effects(&["pure"])
    .with_idempotency("none")
    .with_contract_digest("sha256:1702028c709dace452aeaa853c20a514f384916717c016d064721ae7a5a3eff1")
}

pub fn greet_signature() -> CapabilitySignature {
    CapabilitySignature::new(
        "kitx.example.greet",
        1,
        PortType::record(vec![RecordField::new("name", PortType::string())]).expect("request"),
        PortType::record(vec![RecordField::new("message", PortType::string())]).expect("response"),
    )
    .with_effects(&["pure"])
    .with_idempotency("natural")
    .with_contract_digest("sha256:9ce5af44123010a52228c7ec0d94ec74e918ebaea501be4a930d8eec2cce8f81")
}

pub fn gallery_signature() -> CapabilitySignature {
    CapabilitySignature::new(
        "kitx.gallery.latest-image",
        1,
        PortType::json(),
        PortType::record(vec![
            RecordField::new("image", PortType::resource_ref(Some("image/*"))),
            RecordField::new("capturedAt", PortType::datetime()),
        ])
        .expect("response"),
    )
    .with_effects(&["reads"])
    .with_permissions(&["resource.read"])
    .with_resources(&["image"])
}

pub fn style_transfer_signature() -> CapabilitySignature {
    CapabilitySignature::new(
        "kitx.image.style-transfer",
        1,
        PortType::record(vec![
            RecordField::new("image", PortType::resource_ref(Some("image/*"))),
            RecordField::new("style", PortType::string()),
            RecordField::optional("strength", PortType::f64_()),
        ])
        .expect("request"),
        PortType::record(vec![RecordField::new(
            "image",
            PortType::resource_ref(Some("image/*")),
        )])
        .expect("response"),
    )
    .with_effects(&["reads"])
    .with_permissions(&["resource.read", "resource.write"])
    .with_resources(&["image"])
}

pub fn set_wallpaper_signature() -> CapabilitySignature {
    CapabilitySignature::new(
        "kitx.desktop.set-wallpaper",
        1,
        PortType::record(vec![RecordField::new(
            "image",
            PortType::resource_ref(Some("image/*")),
        )])
        .expect("request"),
        PortType::record(vec![RecordField::new("applied", PortType::bool_())]).expect("response"),
    )
    .with_effects(&["writes"])
    .with_permissions(&["desktop.wallpaper"])
    .with_resources(&["image"])
}

/// 契约声明 `semantics.approval = required` 的能力（用于 P1-2 的契约审批测试）。
pub fn fs_write_signature() -> CapabilitySignature {
    CapabilitySignature::new(
        "kitx.fs.write",
        1,
        PortType::record(vec![
            RecordField::new("path", PortType::fs_path()),
            RecordField::new("text", PortType::string()),
        ])
        .expect("request"),
        PortType::record(vec![RecordField::new("bytes", PortType::u64_())]).expect("response"),
    )
    .with_effects(&["writes"])
    .with_approval("required")
    .with_permissions(&["fs.write"])
}

pub fn catalog() -> StaticCatalog {
    StaticCatalog::new()
        .with(system_info_signature())
        .with(greet_signature())
        .with(gallery_signature())
        .with(style_transfer_signature())
        .with(set_wallpaper_signature())
}

/// 带 `kitx.fs.write@1`（契约要求审批）的目录。
pub fn strict_catalog() -> StaticCatalog {
    catalog().with(fs_write_signature())
}

/// 带一个**未知 effects 词**的能力：fail-closed 下也应要求审批。
pub fn odd_effect_signature() -> CapabilitySignature {
    CapabilitySignature::new(
        "kitx.experimental.teleport",
        1,
        PortType::json(),
        PortType::json(),
    )
    .with_effects(&["teleport"])
}

pub fn odd_effect_catalog() -> StaticCatalog {
    StaticCatalog::new().with(odd_effect_signature())
}

/// 契约里没声明 effects 的能力（空列表在 fail-closed 下也算未知）。
pub fn undeclared_effect_signature() -> CapabilitySignature {
    CapabilitySignature::new(
        "kitx.experimental.silent",
        1,
        PortType::json(),
        PortType::json(),
    )
}

pub fn undeclared_effect_catalog() -> StaticCatalog {
    StaticCatalog::new().with(undeclared_effect_signature())
}

/// 只有 greet + system.info 的目录（用于「能力缺口」测试）。
pub fn small_catalog() -> StaticCatalog {
    StaticCatalog::new()
        .with(system_info_signature())
        .with(greet_signature())
}

/// 一张合法的 ResourceRef（字段对齐 spec/08 与契约样例）。
pub fn resource_ref(file_id: &str) -> JsonValue {
    json(&format!(
        "{{\"owner\":{{\"account\":\"acct-demo\",\"device\":\"dev-demo\"}},\"fileId\":\"{}\",\"revision\":\"1\",\"digest\":\"sha256:6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b\",\"size\":\"20480\",\"mediaType\":\"image/png\",\"immutable\":true,\"uploadedAt\":\"2026-12-18T00:00:00Z\"}}",
        file_id
    ))
}

// ---------------------------------------------------------------------------
// 可控时钟
// ---------------------------------------------------------------------------

pub struct ManualClock {
    now_ms: Mutex<u64>,
}

impl ManualClock {
    pub fn new(now_ms: u64) -> Self {
        ManualClock {
            now_ms: Mutex::new(now_ms),
        }
    }

    pub fn advance(&self, delta: u64) {
        let mut guard = self.now_ms.lock().expect("clock lock");
        *guard = guard.saturating_add(delta);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> u64 {
        *self.now_ms.lock().expect("clock lock")
    }
}

// ---------------------------------------------------------------------------
// 假审批者
// ---------------------------------------------------------------------------

/// 固定结论的审批者，用来验证审批节点的记录与审计字段。
pub struct ScriptedBroker {
    decision: ApprovalDecision,
    scope: Option<String>,
    automatic: bool,
    reason: Option<String>,
}

impl ScriptedBroker {
    pub fn approved() -> Self {
        ScriptedBroker {
            decision: ApprovalDecision::Approved,
            scope: Some("once".to_string()),
            automatic: false,
            reason: Some("测试：用户点击允许".to_string()),
        }
    }

    pub fn denied(reason: &str) -> Self {
        ScriptedBroker {
            decision: ApprovalDecision::Denied,
            scope: None,
            automatic: false,
            reason: Some(reason.to_string()),
        }
    }

    pub fn with_automatic(mut self, automatic: bool) -> Self {
        self.automatic = automatic;
        self
    }

    pub fn with_scope(mut self, scope: &str) -> Self {
        self.scope = Some(scope.to_string());
        self
    }
}

impl ApprovalBroker for ScriptedBroker {
    fn decide(&self, _request: &ApprovalRequest, _ctx: &InvokeContext<'_>) -> ApprovalDecision {
        self.decision
    }

    fn report(
        &self,
        _request: &ApprovalRequest,
        _ctx: &InvokeContext<'_>,
        decision: ApprovalDecision,
    ) -> ApprovalReport {
        let mut report = ApprovalReport::new(decision).with_automatic(self.automatic);
        if let Some(scope) = &self.scope {
            report = report.with_scope(scope.clone());
        }
        if let Some(reason) = &self.reason {
            report = report.with_reason(reason.clone());
        }
        report
    }
}

// ---------------------------------------------------------------------------
// 假 invoker
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Behaviour {
    /// 正常返回与契约一致的输出。
    Default,
    /// 第一次调用失败（execution_failed），之后成功。
    FailFirstCall,
    /// 一律 permission.denied。
    AlwaysDeny,
    /// 一律报告执行方确认取消。
    AlwaysCancel,
    /// 一律报告期限已到。
    DeadlineExceeded,
    /// 返回与契约 response 不符的形状。
    WrongShape,
    /// 每次调用把时钟往前推 5000ms（超过节点 timeout）。
    Slow,
    /// 第一次调用成功后请求取消。
    CancelAfterFirstCall,
}

#[derive(Debug, Clone)]
pub struct FakeCall {
    pub capability: String,
    pub major: u32,
    pub node_id: String,
    pub input: JsonValue,
    pub deadline_ms: Option<u64>,
}

pub struct FakeInvoker {
    calls: Mutex<Vec<FakeCall>>,
    behaviour: Behaviour,
    clock: Option<Arc<ManualClock>>,
    cancel: Option<CancelToken>,
}

impl FakeInvoker {
    pub fn new(behaviour: Behaviour) -> Self {
        FakeInvoker {
            calls: Mutex::new(Vec::new()),
            behaviour,
            clock: None,
            cancel: None,
        }
    }

    pub fn with_clock(mut self, clock: Arc<ManualClock>) -> Self {
        self.clock = Some(clock);
        self
    }

    pub fn with_cancel(mut self, cancel: CancelToken) -> Self {
        self.cancel = Some(cancel);
        self
    }

    pub fn call_count(&self) -> usize {
        self.calls.lock().expect("calls lock").len()
    }

    pub fn calls(&self) -> Vec<FakeCall> {
        self.calls.lock().expect("calls lock").clone()
    }

    pub fn inputs(&self) -> Vec<JsonValue> {
        self.calls().into_iter().map(|call| call.input).collect()
    }
}

fn default_output(capability: &str, input: &JsonValue, index: usize) -> JsonValue {
    match capability {
        "kitx.system.info" => json(
            "{\"os\":\"windows\",\"arch\":\"x86_64\",\"cpuCount\":8,\"pointerWidthBits\":64,\"byteOrder\":\"little\"}",
        ),
        "kitx.example.greet" => {
            let name = input
                .lookup("name")
                .and_then(|value| value.as_str())
                .unwrap_or("stranger");
            JsonValue::Object(vec![(
                "message".to_string(),
                text(&format!("Hello, {}!", name)),
            )])
        }
        "kitx.gallery.latest-image" => JsonValue::Object(vec![
            (
                "image".to_string(),
                resource_ref("9f1c2d3e-4b5a-4dc6-8e7f-001122334455"),
            ),
            (
                "capturedAt".to_string(),
                text("2026-12-18T12:00:00Z"),
            ),
        ]),
        "kitx.image.style-transfer" => JsonValue::Object(vec![(
            "image".to_string(),
            resource_ref(&format!("00000000-0000-4000-8000-{:012}", index)),
        )]),
        "kitx.desktop.set-wallpaper" => {
            JsonValue::Object(vec![("applied".to_string(), boolean(true))])
        }
        "kitx.fs.write" => json("{\"bytes\":\"23\"}"),
        _ => JsonValue::Object(vec![("echo".to_string(), input.clone())]),
    }
}

impl CapabilityInvoker for FakeInvoker {
    fn invoke_capability(
        &self,
        context: &InvokeContext<'_>,
        capability: &str,
        major: u32,
        input: &JsonValue,
    ) -> Result<InvokeOutcome, InvokeError> {
        let index = {
            let mut calls = self.calls.lock().expect("calls lock");
            calls.push(FakeCall {
                capability: capability.to_string(),
                major,
                node_id: context.node_id.to_string(),
                input: input.clone(),
                deadline_ms: context.deadline_ms,
            });
            calls.len()
        };

        match self.behaviour {
            Behaviour::AlwaysDeny => Err(InvokeError::denied("测试：没有该能力的授权")),
            Behaviour::AlwaysCancel => Err(InvokeError::Cancelled),
            Behaviour::DeadlineExceeded => Err(InvokeError::DeadlineExceeded),
            Behaviour::WrongShape => Ok(InvokeOutcome::new(text("not-a-record"))),
            Behaviour::FailFirstCall => {
                if index == 1 {
                    Err(InvokeError::failed("execution_failed", "第一次调用失败"))
                } else {
                    Ok(InvokeOutcome::new(default_output(capability, input, index))
                        .with_invocation_id(format!("inv-{}", index))
                        .with_binding(BindingSnapshot::new("kitx.builtin", "0.1.0"))
                        .with_usage(Usage {
                            nodes: 0,
                            calls: 0,
                            bytes: 12,
                            tokens: 0,
                            cost_units: 0,
                        }))
                }
            }
            Behaviour::Slow => {
                if let Some(clock) = &self.clock {
                    clock.advance(5_000);
                }
                Ok(InvokeOutcome::new(default_output(capability, input, index))
                    .with_usage(Usage::default()))
            }
            Behaviour::CancelAfterFirstCall => {
                if index == 1 {
                    if let Some(cancel) = &self.cancel {
                        cancel.cancel();
                    }
                }
                Ok(InvokeOutcome::new(default_output(capability, input, index))
                    .with_usage(Usage::default()))
            }
            Behaviour::Default => Ok(InvokeOutcome::new(default_output(capability, input, index))
                .with_invocation_id(format!("inv-{}", index))
                .with_binding(BindingSnapshot::new("kitx.builtin", "0.1.0"))
                .with_usage(Usage {
                    nodes: 0,
                    calls: 0,
                    bytes: 12,
                    tokens: 0,
                    cost_units: 0,
                })),
        }
    }
}
