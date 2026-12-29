//! 协议 1 的请求帧解析与归一（stdio NDJSON）。
//!
//! 归一职责（spec/06 §3.1）：`capability@major` 内联别名 → `capability`+`major`；
//! `params.params`（M0）→ `input`；其余可选字段原样保留给 Node 转成 Kernel 请求。
//! 解析/形态错误在这里变成 `Rejection`（协议错误帧）；语义错误（未知能力、期限冲突、
//! 契约不符…）不在这里判，交给 Kernel 产生标准结果信封。

use kitx_standard::json::JsonValue;

use crate::wire::{WireError, MAX_REQUEST_ID_CHARS};

#[derive(Debug, Clone)]
pub struct Rejection {
    pub id: Option<String>,
    pub error: WireError,
    /// 依据 spec/10 §4：协议版本不认识时回包后关闭连接。
    pub close_connection: bool,
}

impl Rejection {
    fn new(id: Option<String>, error: WireError) -> Self {
        Self {
            id,
            error,
            close_connection: false,
        }
    }

    fn closing(id: Option<String>, error: WireError) -> Self {
        Self {
            id,
            error,
            close_connection: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelTarget {
    RequestId(String),
    InvocationId(String),
}

#[derive(Debug, Clone)]
pub struct InvokeWire {
    pub capability: String,
    pub major: u32,
    pub input: JsonValue,
    pub principal: Option<JsonValue>,
    pub timeout_ms: Option<u64>,
    pub deadline: Option<String>,
    pub budget: Option<JsonValue>,
    pub binding: Option<JsonValue>,
    pub idempotency_key: Option<String>,
    pub expected_contract_digest: Option<String>,
    pub trace_id: Option<String>,
    pub parent_invocation_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StatusWire {
    pub invocation_id: Option<String>,
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AuditListWire {
    pub limit: usize,
    pub offset: usize,
}

#[derive(Debug, Clone)]
pub struct InvocationsListWire {
    pub limit: usize,
    pub offset: usize,
    pub status: Option<String>,
    pub capability: Option<String>,
    pub major: Option<u32>,
    pub trace_id: Option<String>,
    /// 只匹配 AgentRunHost observer 写入的 agent tool call；普通 invoke 的 None 不匹配。
    pub agent_run_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ApprovalsListWire {
    pub limit: usize,
    pub offset: usize,
    pub status: Option<String>,
    pub include_resolved: bool,
    pub run_id: Option<String>,
    pub source: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ApprovalsResolveWire {
    pub approval_id: String,
    pub decision: String,
    pub reason: Option<String>,
    pub expected_card_digest: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RunStartWire {
    pub kind: String,
    pub goal: Option<String>,
    pub goal_id: Option<String>,
    pub trace_id: Option<String>,
    pub script: Option<JsonValue>,
    /// kind=workflow：inline workflow IR（JSON object 或 JSON text string）。
    pub workflow: Option<JsonValue>,
    /// kind=workflow：工作流输入对象（键=输入名）。
    pub inputs: Option<JsonValue>,
    /// kind=workflow：可由宿主指定 runId（缺省 host 生成）。
    pub run_id: Option<String>,
    /// kind=workflow：绝对 Unix 毫秒 deadline（缺省无 deadline）。
    pub deadline_ms: Option<u64>,
    /// kind=workflow：用户对 workflow.validate 返回的 authorizationPlan.planDigest 的显式同意。
    /// 唯一允许的客户端授权字段（不是 scope）；缺失则 run.start 不安装任何 plan grants（fail closed）。
    pub authorization_plan_digest: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkflowValidateWire {
    /// IR 对象或 JSON 文本；解析/校验交给 WorkflowRunHost。
    pub workflow: JsonValue,
}

#[derive(Debug, Clone)]
pub struct RunTraceWire {
    pub run_id: String,
    pub after_seq: Option<u64>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct RunAuthorizeWire {
    pub run_id: String,
    pub approval_id: String,
    pub expected_card_digest: String,
}

#[derive(Debug, Clone)]
pub enum Request {
    Invoke(InvokeWire),
    Cancel(CancelTarget),
    Status(StatusWire),
    Capabilities {
        include_test_only: bool,
    },
    Ping,
    Shutdown,
    GrantsList,
    /// devices.list：只读账户 confirmed 设备快照（params 可省 / null / {}；无分页）。
    DevicesList,
    /// discovery.list：只读发现表快照（params 可省 / null / {}；无分页/无过滤）。
    DiscoveryList,
    GrantsRevoke {
        grant_id: String,
    },
    AuditList(AuditListWire),
    InvocationsList(InvocationsListWire),
    ApprovalsList(ApprovalsListWire),
    ApprovalsResolve(ApprovalsResolveWire),
    RunStart(RunStartWire),
    WorkflowValidate(WorkflowValidateWire),
    RunTrace(RunTraceWire),
    RunAuthorize(RunAuthorizeWire),
    RunStatus {
        run_id: String,
    },
    RunCancel {
        run_id: String,
    },
    ResolveApproval {
        request_id: String,
        approved: bool,
    },
    /// package.list / package.install / package.remove（本地扩展；实现由 PackageHost 注入）。
    Package {
        method: String,
        params: Option<JsonValue>,
    },
}

#[derive(Debug, Clone)]
pub struct Envelope {
    pub id: String,
    pub request: Request,
}

fn lookup<'a>(object: &'a [(String, JsonValue)], key: &str) -> Option<&'a JsonValue> {
    object
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn text<'a>(object: &'a [(String, JsonValue)], key: &str) -> Option<&'a str> {
    lookup(object, key).and_then(JsonValue::as_str)
}

fn protocol_error(id: &str, message: &str) -> Rejection {
    Rejection::new(
        Some(id.to_string()),
        WireError::protocol("protocol.error", message),
    )
}

/// 解析一行请求；`Ok` 为已归一的请求，`Err` 为应回的协议错误帧。
pub fn parse_request(line: &str) -> Result<Envelope, Rejection> {
    let trimmed = line.trim_end_matches('\n').trim_end_matches('\r');
    let value = match kitx_standard::json::parse_json(trimmed) {
        Ok(value) => value,
        Err(kitx_standard::json::ParseError::DuplicateKey(key)) => {
            return Err(Rejection::new(
                None,
                WireError::protocol(
                    "protocol.duplicate_key",
                    format!("duplicate object key: {key}"),
                ),
            ));
        }
        Err(kitx_standard::json::ParseError::Limit(_)) => {
            return Err(Rejection::new(
                None,
                WireError::protocol("protocol.error", "frame exceeds the JSON nesting limit"),
            ));
        }
        Err(_) => {
            return Err(Rejection::new(
                None,
                WireError::protocol("protocol.error", "frame is not valid JSON"),
            ));
        }
    };
    let object = match value.as_object() {
        Some(object) => object,
        None => {
            return Err(Rejection::new(
                None,
                WireError::protocol("protocol.error", "frame root must be a JSON object"),
            ));
        }
    };

    // id 先尽力取出，用于后续错误帧的关联；不合法时不带 id。
    let id = match text(object, "id") {
        Some(id) if !id.is_empty() && id.chars().count() <= MAX_REQUEST_ID_CHARS => id.to_string(),
        _ => {
            return Err(Rejection::new(
                None,
                WireError::protocol(
                    "protocol.error",
                    "request id must be a string of 1..=128 characters",
                ),
            ));
        }
    };

    // 0.4 协议版本（spec/03 §7.1）：缺失是坏帧，其它值是版本不支持并关闭连接。
    match lookup(object, "protocol") {
        None => {
            return Err(Rejection::closing(
                Some(id),
                WireError::protocol("protocol.error", "missing required field: protocol"),
            ));
        }
        Some(value) => match value.as_integer() {
            Some(1) => {}
            Some(_) => {
                return Err(Rejection::closing(
                    Some(id),
                    WireError::protocol(
                        "protocol.version_unsupported",
                        "protocol version is not supported; this node speaks protocol 1",
                    ),
                ));
            }
            None => {
                return Err(Rejection::closing(
                    Some(id),
                    WireError::protocol("protocol.error", "protocol must be an integer"),
                ));
            }
        },
    }

    let method = match text(object, "method") {
        Some(method) if !method.is_empty() => method,
        _ => return Err(protocol_error(&id, "missing required field: method")),
    };
    let params = lookup(object, "params");

    let request = match method {
        "invoke" => parse_invoke(&id, params)?,
        "cancel" => parse_cancel(&id, params)?,
        "status" => parse_status(&id, params)?,
        "capabilities" => parse_capabilities(&id, params)?,
        "ping" => Request::Ping,
        "shutdown" => Request::Shutdown,
        "approvals.list" => Request::ApprovalsList(parse_approvals_list(&id, params)?),
        "approvals.resolve" => Request::ApprovalsResolve(parse_approvals_resolve(&id, params)?),
        "run.start" => Request::RunStart(parse_run_start(&id, params)?),
        "workflow.validate" => Request::WorkflowValidate(parse_workflow_validate(&id, params)?),
        "run.trace" => Request::RunTrace(parse_run_trace(&id, params)?),
        "run.authorize" => Request::RunAuthorize(parse_run_authorize(&id, params)?),
        "run.status" => Request::RunStatus {
            run_id: parse_run_id(&id, params, "run.status")?,
        },
        "run.cancel" => Request::RunCancel {
            run_id: parse_run_id(&id, params, "run.cancel")?,
        },
        "resolve_approval" => parse_resolve_approval(&id, params)?,
        "grants.list" => {
            let _ = optional_params_object(&id, params, "grants.list")?;
            Request::GrantsList
        }
        "devices.list" => parse_devices_list(&id, params)?,
        "discovery.list" => parse_discovery_list(&id, params)?,
        "grants.revoke" => parse_grants_revoke(&id, params)?,
        "audit.list" => Request::AuditList(parse_audit_list(&id, params)?),
        "invocations.list" => Request::InvocationsList(parse_invocations_list(&id, params)?),
        "package.list" | "package.install" | "package.remove" => {
            if let Some(value) = params {
                if value.as_object().is_none() {
                    return Err(protocol_error(
                        &id,
                        "package methods require an object field params",
                    ));
                }
            }
            Request::Package {
                method: method.to_string(),
                params: params.cloned(),
            }
        }
        _ => return Err(protocol_error(&id, "unknown method")),
    };

    Ok(Envelope { id, request })
}

fn params_object<'a>(
    id: &str,
    params: Option<&'a JsonValue>,
    method: &str,
) -> Result<&'a [(String, JsonValue)], Rejection> {
    match params.and_then(JsonValue::as_object) {
        Some(object) => Ok(object.as_slice()),
        None => Err(protocol_error(
            id,
            &format!("method {method} requires an object field params"),
        )),
    }
}

fn parse_invoke(id: &str, params: Option<&JsonValue>) -> Result<Request, Rejection> {
    let object = params_object(id, params, "invoke")?;
    let capability_raw = match text(object, "capability") {
        Some(value) if !value.is_empty() => value,
        _ => {
            return Err(protocol_error(
                id,
                "invoke.params.capability must be a non-empty string",
            ))
        }
    };

    // 0.6 内联 @major 别名：与显式 major 同时出现必须一致。
    let explicit_major = match lookup(object, "major") {
        None => None,
        Some(value) => match value.as_integer() {
            Some(major) if major >= 1 && major <= u32::MAX as i128 => Some(major as u32),
            _ => {
                return Err(protocol_error(
                    id,
                    "invoke.params.major must be a positive integer",
                ));
            }
        },
    };
    let (capability, major) = match capability_raw.rsplit_once('@') {
        Some((base, suffix)) => {
            if base.is_empty() || base.contains('@') || suffix.is_empty() {
                return Err(protocol_error(
                    id,
                    "invoke.params.capability has an invalid @major alias",
                ));
            }
            if !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(protocol_error(
                    id,
                    "invoke.params.capability has an invalid @major alias",
                ));
            }
            let alias_major: u32 = match suffix.parse() {
                Ok(major) if major >= 1 => major,
                _ => {
                    return Err(protocol_error(
                        id,
                        "invoke.params.capability has an invalid @major alias",
                    ));
                }
            };
            if let Some(explicit) = explicit_major {
                if explicit != alias_major {
                    return Err(protocol_error(
                        id,
                        "capability @major conflicts with params.major",
                    ));
                }
            }
            (base.to_string(), alias_major)
        }
        None => match explicit_major {
            Some(major) => (capability_raw.to_string(), major),
            None => {
                return Err(protocol_error(
                    id,
                    "invoke.params.major is required when capability has no @major alias",
                ));
            }
        },
    };

    // input 别名归一：input 优先；两者同时出现拒绝。缺省空对象（v1 便利，等价于空 input）。
    let input = match (lookup(object, "input"), lookup(object, "params")) {
        (Some(_), Some(_)) => {
            return Err(protocol_error(
                id,
                "invoke.params.input and invoke.params.params must not both be present",
            ));
        }
        (Some(value), None) => value.clone(),
        (None, Some(value)) => value.clone(),
        (None, None) => JsonValue::Object(Vec::new()),
    };
    if input.as_object().is_none() {
        return Err(protocol_error(
            id,
            "invoke.params.input must be a JSON object",
        ));
    }

    let timeout_ms = match lookup(object, "timeoutMs") {
        None => None,
        Some(value) => match value.as_integer() {
            Some(value) if value >= 0 && value <= u64::MAX as i128 => Some(value as u64),
            _ => {
                return Err(protocol_error(
                    id,
                    "invoke.params.timeoutMs must be a non-negative integer",
                ));
            }
        },
    };

    let deadline = match lookup(object, "deadline") {
        None => None,
        Some(value) => match value.as_str() {
            Some(text) => Some(text.to_string()),
            None => {
                return Err(protocol_error(
                    id,
                    "invoke.params.deadline must be a string",
                ))
            }
        },
    };

    let budget = optional_object(id, object, "budget")?;
    let binding = optional_object(id, object, "binding")?;
    let principal = optional_object(id, object, "principal")?;
    let idempotency_key = optional_string(id, object, "idempotencyKey")?;
    let expected_contract_digest = optional_string(id, object, "expectedContractDigest")?;
    let trace_id = optional_string(id, object, "traceId")?;
    if let Some(trace) = &trace_id {
        if trace.chars().count() > 128 {
            return Err(protocol_error(
                id,
                "invoke.params.traceId must be at most 128 characters",
            ));
        }
    }
    let parent_invocation_id = optional_string(id, object, "parentInvocationId")?;

    Ok(Request::Invoke(InvokeWire {
        capability,
        major,
        input,
        principal,
        timeout_ms,
        deadline,
        budget,
        binding,
        idempotency_key,
        expected_contract_digest,
        trace_id,
        parent_invocation_id,
    }))
}

fn optional_object(
    id: &str,
    object: &[(String, JsonValue)],
    key: &str,
) -> Result<Option<JsonValue>, Rejection> {
    match lookup(object, key) {
        None => Ok(None),
        Some(value) if value.as_object().is_some() => Ok(Some(value.clone())),
        Some(_) => Err(protocol_error(
            id,
            &format!("invoke.params.{key} must be a JSON object"),
        )),
    }
}

fn optional_string(
    id: &str,
    object: &[(String, JsonValue)],
    key: &str,
) -> Result<Option<String>, Rejection> {
    match lookup(object, key) {
        None => Ok(None),
        Some(value) => match value.as_str() {
            Some(text) => Ok(Some(text.to_string())),
            None => Err(protocol_error(
                id,
                &format!("invoke.params.{key} must be a string"),
            )),
        },
    }
}

fn parse_cancel(id: &str, params: Option<&JsonValue>) -> Result<Request, Rejection> {
    let object = params_object(id, params, "cancel")?;
    let request_id = text(object, "requestId").filter(|value| !value.is_empty());
    let invocation_id = text(object, "invocationId").filter(|value| !value.is_empty());
    match (request_id, invocation_id) {
        (Some(_), Some(_)) => Err(protocol_error(
            id,
            "cancel.params.requestId and cancel.params.invocationId are mutually exclusive",
        )),
        (Some(request_id), None) => Ok(Request::Cancel(CancelTarget::RequestId(
            request_id.to_string(),
        ))),
        (None, Some(invocation_id)) => Ok(Request::Cancel(CancelTarget::InvocationId(
            invocation_id.to_string(),
        ))),
        (None, None) => Err(protocol_error(
            id,
            "cancel.params requires exactly one of requestId or invocationId",
        )),
    }
}

fn parse_status(id: &str, params: Option<&JsonValue>) -> Result<Request, Rejection> {
    let object = params_object(id, params, "status")?;
    let invocation_id = text(object, "invocationId").filter(|value| !value.is_empty());
    let idempotency_key = text(object, "idempotencyKey").filter(|value| !value.is_empty());
    match (invocation_id, idempotency_key) {
        (Some(_), Some(_)) => Err(protocol_error(
            id,
            "status.params.invocationId and status.params.idempotencyKey are mutually exclusive",
        )),
        (Some(invocation_id), None) => Ok(Request::Status(StatusWire {
            invocation_id: Some(invocation_id.to_string()),
            idempotency_key: None,
        })),
        (None, Some(key)) => Ok(Request::Status(StatusWire {
            invocation_id: None,
            idempotency_key: Some(key.to_string()),
        })),
        (None, None) => Err(protocol_error(
            id,
            "status.params requires exactly one of invocationId or idempotencyKey",
        )),
    }
}

fn parse_capabilities(id: &str, params: Option<&JsonValue>) -> Result<Request, Rejection> {
    match params {
        None => Ok(Request::Capabilities {
            include_test_only: false,
        }),
        Some(value) => {
            let object = match value.as_object() {
                Some(object) => object,
                None => {
                    return Err(protocol_error(
                        id,
                        "capabilities.params must be a JSON object",
                    ))
                }
            };
            match lookup(object, "includeTestOnly") {
                None => Ok(Request::Capabilities {
                    include_test_only: false,
                }),
                Some(value) => match value.as_bool() {
                    Some(flag) => Ok(Request::Capabilities {
                        include_test_only: flag,
                    }),
                    None => Err(protocol_error(
                        id,
                        "capabilities.params.includeTestOnly must be a boolean",
                    )),
                },
            }
        }
    }
}

fn parse_resolve_approval(id: &str, params: Option<&JsonValue>) -> Result<Request, Rejection> {
    let object = params_object(id, params, "resolve_approval")?;
    let request_id = match text(object, "requestId") {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => {
            return Err(protocol_error(
                id,
                "resolve_approval.params.requestId is required",
            ))
        }
    };
    let approved = match lookup(object, "approved").and_then(JsonValue::as_bool) {
        Some(flag) => flag,
        None => {
            return Err(protocol_error(
                id,
                "resolve_approval.params.approved must be a boolean",
            ))
        }
    };
    Ok(Request::ResolveApproval {
        request_id,
        approved,
    })
}

fn optional_params_object<'a>(
    id: &str,
    params: Option<&'a JsonValue>,
    method: &str,
) -> Result<Option<&'a [(String, JsonValue)]>, Rejection> {
    match params {
        None => Ok(None),
        Some(value) => match value.as_object() {
            Some(object) => Ok(Some(object.as_slice())),
            None => Err(protocol_error(
                id,
                &format!("method {method} params must be a JSON object when present"),
            )),
        },
    }
}

fn parse_limit_offset(
    id: &str,
    params: Option<&JsonValue>,
    method: &str,
) -> Result<(usize, usize), Rejection> {
    let object = optional_params_object(id, params, method)?;
    let limit = match object.and_then(|object| lookup(object, "limit")) {
        None => crate::console_api::DEFAULT_LIST_LIMIT,
        Some(value) => match value.as_integer() {
            Some(value) if value >= 1 && value <= crate::console_api::MAX_LIST_LIMIT as i128 => {
                value as usize
            }
            _ => {
                return Err(protocol_error(
                    id,
                    &format!(
                        "{method}.params.limit must be an integer in 1..={}",
                        crate::console_api::MAX_LIST_LIMIT
                    ),
                ))
            }
        },
    };
    let offset = match object.and_then(|object| lookup(object, "offset")) {
        None => 0,
        Some(value) => match value.as_integer() {
            Some(value) if value >= 0 && value <= u32::MAX as i128 => value as usize,
            _ => {
                return Err(protocol_error(
                    id,
                    &format!("{method}.params.offset must be a non-negative integer"),
                ))
            }
        },
    };
    Ok((limit, offset))
}

fn parse_audit_list(id: &str, params: Option<&JsonValue>) -> Result<AuditListWire, Rejection> {
    let (limit, offset) = parse_limit_offset(id, params, "audit.list")?;
    Ok(AuditListWire { limit, offset })
}

/// devices.list：params 可省、null 或对象（v1 无分页/无过滤；未知字段忽略）。
fn parse_devices_list(id: &str, params: Option<&JsonValue>) -> Result<Request, Rejection> {
    match params {
        None | Some(JsonValue::Null) => Ok(Request::DevicesList),
        Some(value) if value.is_object() => Ok(Request::DevicesList),
        Some(_) => Err(protocol_error(
            id,
            "method devices.list params must be a JSON object when present",
        )),
    }
}

/// discovery.list：params 可省、null 或对象（v1 无分页/无过滤；未知字段忽略）。
fn parse_discovery_list(id: &str, params: Option<&JsonValue>) -> Result<Request, Rejection> {
    match params {
        None | Some(JsonValue::Null) => Ok(Request::DiscoveryList),
        Some(value) if value.is_object() => Ok(Request::DiscoveryList),
        Some(_) => Err(protocol_error(
            id,
            "method discovery.list params must be a JSON object when present",
        )),
    }
}

fn parse_grants_revoke(id: &str, params: Option<&JsonValue>) -> Result<Request, Rejection> {
    let object = params_object(id, params, "grants.revoke")?;
    let grant_id = match text(object, "grantId") {
        Some(value) if !value.is_empty() && value.chars().count() <= 128 => value.to_string(),
        _ => {
            return Err(protocol_error(
                id,
                "grants.revoke.params.grantId must be a non-empty string (at most 128 chars)",
            ))
        }
    };
    Ok(Request::GrantsRevoke { grant_id })
}

fn parse_invocations_list(
    id: &str,
    params: Option<&JsonValue>,
) -> Result<InvocationsListWire, Rejection> {
    let (limit, offset) = parse_limit_offset(id, params, "invocations.list")?;
    let object = optional_params_object(id, params, "invocations.list")?;
    let mut read_optional_text = |key: &str| -> Result<Option<String>, Rejection> {
        match object.and_then(|object| lookup(object, key)) {
            None => Ok(None),
            Some(value) => match value.as_str() {
                Some(text) if !text.is_empty() => Ok(Some(text.to_string())),
                _ => Err(protocol_error(
                    id,
                    &format!("invocations.list.params.{key} must be a non-empty string"),
                )),
            },
        }
    };
    let status = read_optional_text("status")?;
    let capability = read_optional_text("capability")?;
    let trace_id = read_optional_text("traceId")?;
    let agent_run_id = read_optional_text("agentRunId")?;
    let major = match object.and_then(|object| lookup(object, "major")) {
        None => None,
        Some(value) => match value.as_integer() {
            Some(value) if value >= 1 && value <= u32::MAX as i128 => Some(value as u32),
            _ => {
                return Err(protocol_error(
                    id,
                    "invocations.list.params.major must be a positive integer",
                ))
            }
        },
    };
    Ok(InvocationsListWire {
        limit,
        offset,
        status,
        capability,
        major,
        trace_id,
        agent_run_id,
    })
}

fn invalid_argument(id: &str, message: impl Into<String>) -> Rejection {
    Rejection::new(
        Some(id.to_string()),
        WireError::from_code("invalid_argument", message.into()),
    )
}

fn parse_approvals_list(
    id: &str,
    params: Option<&JsonValue>,
) -> Result<ApprovalsListWire, Rejection> {
    let (limit, offset) = parse_limit_offset(id, params, "approvals.list")?;
    let object = optional_params_object(id, params, "approvals.list")?;
    let read_optional_text = |key: &str| -> Result<Option<String>, Rejection> {
        match object.and_then(|object| lookup(object, key)) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(value) => match value.as_str() {
                Some(text) if !text.is_empty() => Ok(Some(text.to_string())),
                _ => Err(invalid_argument(
                    id,
                    format!("approvals.list.params.{key} must be a non-empty string"),
                )),
            },
        }
    };
    let status = read_optional_text("status")?;
    let run_id = read_optional_text("runId")?;
    let source = read_optional_text("source")?;
    if let Some(status) = status.as_deref() {
        if !matches!(
            status,
            "pending" | "all" | "approved" | "denied" | "expired" | "cancelled"
        ) {
            return Err(invalid_argument(
                id,
                format!("approvals.list.params.status is unknown: {status}"),
            ));
        }
    }
    let include_resolved = match object.and_then(|object| lookup(object, "includeResolved")) {
        None | Some(JsonValue::Null) => false,
        Some(JsonValue::Bool(value)) => *value,
        Some(_) => {
            return Err(invalid_argument(
                id,
                "approvals.list.params.includeResolved must be a boolean",
            ))
        }
    };
    Ok(ApprovalsListWire {
        limit,
        offset,
        status,
        include_resolved,
        run_id,
        source,
    })
}

fn parse_approvals_resolve(
    id: &str,
    params: Option<&JsonValue>,
) -> Result<ApprovalsResolveWire, Rejection> {
    let object = params_object(id, params, "approvals.resolve")?;
    let approval_id = text(object, "approvalId").filter(|value| !value.is_empty());
    let request_id = text(object, "requestId").filter(|value| !value.is_empty());
    let chosen = match (approval_id, request_id) {
        (Some(approval), Some(request)) if approval != request => {
            return Err(invalid_argument(
                id,
                "approvals.resolve approvalId and requestId must be equal when both are given",
            ))
        }
        (Some(approval), _) => approval,
        (None, Some(request)) => request,
        (None, None) => {
            return Err(invalid_argument(
                id,
                "approvals.resolve requires approvalId (or requestId alias)",
            ))
        }
    };
    if chosen.chars().count() > 128 {
        return Err(invalid_argument(
            id,
            "approvals.resolve approvalId must be at most 128 characters",
        ));
    }
    let decision = match text(object, "decision") {
        Some("approve") => "approve".to_string(),
        Some("deny") => "deny".to_string(),
        _ => {
            return Err(invalid_argument(
                id,
                "approvals.resolve.params.decision must be approve or deny",
            ))
        }
    };
    let reason = match lookup(object, "reason") {
        None | Some(JsonValue::Null) => None,
        Some(value) => match value.as_str() {
            Some(value) => {
                let sanitized: String = value.chars().filter(|ch| !ch.is_control()).collect();
                if sanitized.chars().count() > 512 {
                    return Err(invalid_argument(
                        id,
                        "approvals.resolve.params.reason must be at most 512 characters",
                    ));
                }
                Some(sanitized)
            }
            None => {
                return Err(protocol_error(
                    id,
                    "approvals.resolve.params.reason must be a string",
                ))
            }
        },
    };
    let expected_card_digest = match lookup(object, "expectedCardDigest") {
        None | Some(JsonValue::Null) => None,
        Some(value) => match value.as_str() {
            Some(value) if !value.is_empty() && value.chars().count() <= 256 => {
                Some(value.to_string())
            }
            _ => {
                return Err(invalid_argument(
                    id,
                    "approvals.resolve.params.expectedCardDigest must be a non-empty string (<=256 chars)",
                ))
            }
        },
    };
    Ok(ApprovalsResolveWire {
        approval_id: chosen.to_string(),
        decision,
        reason,
        expected_card_digest,
    })
}

fn parse_run_authorize(
    id: &str,
    params: Option<&JsonValue>,
) -> Result<RunAuthorizeWire, Rejection> {
    let object = params_object(id, params, "run.authorize")?;
    // 严格 allow-list：只有 runId / approvalId / expectedCardDigest；其它任何 key（包括
    // capabilities/resources/subject/issuer/expiry/maxCalls/principal/policy/reason）一律拒绝。
    for (key, _) in object {
        if !matches!(key.as_str(), "runId" | "approvalId" | "expectedCardDigest") {
            return Err(invalid_argument(
                id,
                format!("run.authorize does not accept field: {key}"),
            ));
        }
    }
    let required = |key: &str, max_chars: usize| -> Result<String, Rejection> {
        match text(object, key) {
            Some(value) if !value.is_empty() && value.chars().count() <= max_chars => {
                Ok(value.to_string())
            }
            _ => Err(invalid_argument(
                id,
                format!(
                    "run.authorize.params.{key} must be a non-empty string (<= {max_chars} chars)"
                ),
            )),
        }
    };
    let run_id = required("runId", 128)?;
    let approval_id = required("approvalId", 128)?;
    let expected_card_digest = required("expectedCardDigest", 256)?;
    Ok(RunAuthorizeWire {
        run_id,
        approval_id,
        expected_card_digest,
    })
}

fn parse_run_start(id: &str, params: Option<&JsonValue>) -> Result<RunStartWire, Rejection> {
    let object = params_object(id, params, "run.start")?;
    for forbidden in [
        "principal",
        "policy",
        "grant",
        "grantStore",
        "providerManifests",
        "candidatePackage",
        "candidatePackagePath",
        "candidatePackages",
        "providerRuntime",
        // round27：workflow run 授权只接受 server-derived authorizationPlan 的 digest（下面单独读取）。
        // 客户端不得自报 scope 数组；出现即 invalid_argument（绝不静默当授权）。
        "authorizationScope",
        "authorizationPlan",
        "scope",
        "capabilities",
        "resources",
        "grants",
    ] {
        if lookup(object, forbidden).is_some() {
            return Err(invalid_argument(
                id,
                format!("run.start does not accept client field {forbidden}"),
            ));
        }
    }
    let kind = match text(object, "kind") {
        Some(kind) if !kind.is_empty() && kind.chars().count() <= 32 => kind.to_string(),
        _ => {
            return Err(invalid_argument(
                id,
                "run.start.params.kind must be a non-empty string",
            ))
        }
    };
    let mut read_optional_text = |key: &str| -> Result<Option<String>, Rejection> {
        match lookup(object, key) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(value) => match value.as_str() {
                Some(text) if !text.is_empty() => Ok(Some(text.to_string())),
                _ => Err(invalid_argument(
                    id,
                    format!("run.start.params.{key} must be a non-empty string"),
                )),
            },
        }
    };
    let goal = read_optional_text("goal")?;
    let goal_id = read_optional_text("goalId")?;
    let trace_id = read_optional_text("traceId")?;
    let script = match lookup(object, "script") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::Array(items)) => Some(JsonValue::Array(items.clone())),
        Some(_) => {
            return Err(invalid_argument(
                id,
                "run.start.params.script must be a JSON array of model decisions",
            ))
        }
    };
    let workflow = match lookup(object, "workflow") {
        None | Some(JsonValue::Null) => None,
        Some(value) if matches!(value, JsonValue::Object(_) | JsonValue::String(_)) => {
            Some(value.clone())
        }
        Some(_) => {
            return Err(invalid_argument(
                id,
                "run.start.params.workflow must be a JSON object or JSON text string",
            ))
        }
    };
    let inputs = match lookup(object, "inputs") {
        None | Some(JsonValue::Null) => None,
        Some(value) => Some(value.clone()),
    };
    let run_id = read_optional_text("runId")?;
    let authorization_plan_digest = read_optional_text("authorizationPlanDigest")?;
    let deadline_ms = match lookup(object, "deadline") {
        None | Some(JsonValue::Null) => None,
        Some(value) => match value.as_integer() {
            Some(value) if value >= 0 && value <= u64::MAX as i128 => Some(value as u64),
            _ => {
                return Err(invalid_argument(
                    id,
                    "run.start.params.deadline must be a non-negative integer (unix ms)",
                ))
            }
        },
    };
    match kind.as_str() {
        "workflow" => {
            if goal.is_some() || goal_id.is_some() || script.is_some() {
                return Err(invalid_argument(
                    id,
                    "run.start kind=workflow does not accept agent fields goal/goalId/script",
                ));
            }
            // 有授权意愿的客户端必须明确传 digest；不带 digest 是允许的，但不会安装任何 plan grants。
            if workflow.is_none() {
                return Err(invalid_argument(
                    id,
                    "run.start kind=workflow requires params.workflow (JSON object or JSON text)",
                ));
            }
            if let Some(value) = &inputs {
                if value.as_object().is_none() {
                    return Err(invalid_argument(
                        id,
                        "run.start.params.inputs must be a JSON object keyed by workflow input name",
                    ));
                }
            }
        }
        "agent" => {
            if workflow.is_some()
                || inputs.is_some()
                || run_id.is_some()
                || deadline_ms.is_some()
                || authorization_plan_digest.is_some()
            {
                return Err(invalid_argument(
                    id,
                    "run.start kind=agent does not accept workflow fields workflow/inputs/runId/deadline/authorizationPlanDigest",
                ));
            }
        }
        _ => {}
    }
    Ok(RunStartWire {
        kind,
        goal,
        goal_id,
        trace_id,
        script,
        workflow,
        inputs,
        run_id,
        deadline_ms,
        authorization_plan_digest,
    })
}

fn parse_workflow_validate(
    id: &str,
    params: Option<&JsonValue>,
) -> Result<WorkflowValidateWire, Rejection> {
    let object = params_object(id, params, "workflow.validate")?;
    // include_test_only 由 Node 装配（with_scenario_providers）决定，不从请求 params 读取；
    // 其它未知字段按现有 query parser 口径忽略。workflow 接受 JSON object 或 JSON text string。
    let workflow = match lookup(object, "workflow") {
        Some(value) if matches!(value, JsonValue::Object(_) | JsonValue::String(_)) => {
            value.clone()
        }
        _ => {
            return Err(invalid_argument(
                id,
                "workflow.validate.params.workflow must be a JSON object or JSON text string",
            ))
        }
    };
    Ok(WorkflowValidateWire { workflow })
}

fn parse_run_trace(id: &str, params: Option<&JsonValue>) -> Result<RunTraceWire, Rejection> {
    let run_id = parse_run_id(id, params, "run.trace")?;
    let object = params_object(id, params, "run.trace")?;
    let after_seq = match lookup(object, "afterSeq") {
        None | Some(JsonValue::Null) => None,
        Some(value) => match value.as_integer() {
            Some(value) if value >= 0 && value <= u64::MAX as i128 => Some(value as u64),
            _ => {
                return Err(invalid_argument(
                    id,
                    "run.trace.params.afterSeq must be a non-negative integer",
                ))
            }
        },
    };
    let limit = match lookup(object, "limit") {
        None | Some(JsonValue::Null) => None,
        Some(value) => match value.as_integer() {
            Some(value) if value >= 0 && value <= usize::MAX as i128 => Some(value as usize),
            _ => {
                return Err(invalid_argument(
                    id,
                    "run.trace.params.limit must be a non-negative integer",
                ))
            }
        },
    };
    Ok(RunTraceWire {
        run_id,
        after_seq,
        limit,
    })
}

fn parse_run_id(id: &str, params: Option<&JsonValue>, method: &str) -> Result<String, Rejection> {
    let object = params_object(id, params, method)?;
    match text(object, "runId") {
        Some(run_id) if !run_id.is_empty() && run_id.chars().count() <= 128 => {
            Ok(run_id.to_string())
        }
        _ => Err(invalid_argument(
            id,
            format!("{method}.params.runId must be a non-empty string (<=128 chars)"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Envelope, Rejection> {
        parse_request(text)
    }

    #[test]
    fn accepts_canonical_invoke() {
        let envelope = parse(r#"{"protocol":1,"id":"r-1","method":"invoke","params":{"capability":"kitx.system.info","major":1,"input":{}}}"#).unwrap();
        assert_eq!(envelope.id, "r-1");
        match envelope.request {
            Request::Invoke(invoke) => {
                assert_eq!(invoke.capability, "kitx.system.info");
                assert_eq!(invoke.major, 1);
            }
            other => panic!("unexpected request: {other:?}"),
        }
    }

    #[test]
    fn accepts_m0_aliases() {
        let envelope = parse(r#"{"protocol":1,"id":"r-1","method":"invoke","params":{"capability":"kitx.system.info@1","params":{}}}"#).unwrap();
        match envelope.request {
            Request::Invoke(invoke) => {
                assert_eq!(invoke.capability, "kitx.system.info");
                assert_eq!(invoke.major, 1);
            }
            other => panic!("unexpected request: {other:?}"),
        }
    }

    #[test]
    fn rejects_conflicting_aliases_and_missing_protocol() {
        let both = parse(
            r#"{"protocol":1,"id":"r-1","method":"invoke","params":{"capability":"kitx.system.info","major":1,"input":{},"params":{}}}"#,
        );
        assert_eq!(both.unwrap_err().error.code, "protocol.error");
        let missing = parse(r#"{"id":"r-1","method":"ping"}"#);
        assert_eq!(missing.unwrap_err().error.code, "protocol.error");
        let wrong = parse(r#"{"protocol":2,"id":"r-1","method":"ping"}"#);
        let rejection = wrong.unwrap_err();
        assert_eq!(rejection.error.code, "protocol.version_unsupported");
        assert!(rejection.close_connection);
    }

    #[test]
    fn duplicate_key_is_a_protocol_code() {
        let duplicate = parse(r#"{"protocol":1,"id":"r-1","method":"ping","id":"r-2"}"#);
        assert_eq!(duplicate.unwrap_err().error.code, "protocol.duplicate_key");
    }

    #[test]
    fn parses_console_grants_and_audit_requests() {
        let list = parse(r#"{"protocol":1,"id":"g-1","method":"grants.list"}"#).unwrap();
        assert!(matches!(list.request, Request::GrantsList));
        let revoke = parse(
            r#"{"protocol":1,"id":"g-2","method":"grants.revoke","params":{"grantId":"grant-console-test"}}"#,
        )
        .unwrap();
        match revoke.request {
            Request::GrantsRevoke { grant_id } => assert_eq!(grant_id, "grant-console-test"),
            other => panic!("unexpected: {other:?}"),
        }
        let audit = parse(
            r#"{"protocol":1,"id":"a-1","method":"audit.list","params":{"limit":7,"offset":3}}"#,
        )
        .unwrap();
        match audit.request {
            Request::AuditList(query) => {
                assert_eq!(query.limit, 7);
                assert_eq!(query.offset, 3);
            }
            other => panic!("unexpected: {other:?}"),
        }
        let default_audit = parse(r#"{"protocol":1,"id":"a-2","method":"audit.list"}"#).unwrap();
        match default_audit.request {
            Request::AuditList(query) => {
                assert_eq!(query.limit, crate::console_api::DEFAULT_LIST_LIMIT);
                assert_eq!(query.offset, 0);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn parses_invocations_list_with_filters_and_enforces_limit() {
        let parsed = parse(
            r#"{"protocol":1,"id":"i-1","method":"invocations.list","params":{"limit":10,"offset":2,"status":"succeeded","capability":"kitx.system.info","major":1,"traceId":"trace-x","agentRunId":"run-x"}}"#,
        )
        .unwrap();
        match parsed.request {
            Request::InvocationsList(query) => {
                assert_eq!(query.limit, 10);
                assert_eq!(query.offset, 2);
                assert_eq!(query.status.as_deref(), Some("succeeded"));
                assert_eq!(query.capability.as_deref(), Some("kitx.system.info"));
                assert_eq!(query.major, Some(1));
                assert_eq!(query.trace_id.as_deref(), Some("trace-x"));
                assert_eq!(query.agent_run_id.as_deref(), Some("run-x"));
            }
            other => panic!("unexpected: {other:?}"),
        }
        // 无 agentRunId 时保持 None（不改变原有过滤器行为）。
        let without =
            parse(r#"{"protocol":1,"id":"i-3","method":"invocations.list","params":{"limit":5}}"#)
                .unwrap();
        match without.request {
            Request::InvocationsList(query) => {
                assert!(query.agent_run_id.is_none());
                assert_eq!(query.limit, 5);
                assert_eq!(query.offset, 0);
            }
            other => panic!("unexpected: {other:?}"),
        }
        // 空字符串与其它可选 string filter 同口径拒绝（不是通配/全部）。
        let empty_agent = parse(
            r#"{"protocol":1,"id":"i-4","method":"invocations.list","params":{"agentRunId":""}}"#,
        )
        .unwrap_err();
        assert_eq!(empty_agent.error.code, "protocol.error");
        let too_large = parse(
            r#"{"protocol":1,"id":"i-2","method":"invocations.list","params":{"limit":201}}"#,
        )
        .unwrap_err();
        assert_eq!(too_large.error.code, "protocol.error");
        let revoked_missing =
            parse(r#"{"protocol":1,"id":"g-3","method":"grants.revoke","params":{}}"#).unwrap_err();
        assert_eq!(revoked_missing.error.code, "protocol.error");
    }

    #[test]
    fn parses_approvals_list_and_resolve_wire_shapes() {
        let list = parse(
            r#"{"protocol":1,"id":"a-1","method":"approvals.list","params":{"status":"pending","runId":"run-x","source":"agent","limit":10,"offset":2,"includeResolved":true}}"#,
        )
        .unwrap();
        match list.request {
            Request::ApprovalsList(query) => {
                assert_eq!(query.limit, 10);
                assert_eq!(query.offset, 2);
                assert_eq!(query.status.as_deref(), Some("pending"));
                assert_eq!(query.run_id.as_deref(), Some("run-x"));
                assert_eq!(query.source.as_deref(), Some("agent"));
                assert!(query.include_resolved);
            }
            other => panic!("unexpected: {other:?}"),
        }
        let default_list = parse(r#"{"protocol":1,"id":"a-2","method":"approvals.list"}"#).unwrap();
        match default_list.request {
            Request::ApprovalsList(query) => {
                assert_eq!(query.limit, crate::console_api::DEFAULT_LIST_LIMIT);
                assert_eq!(query.offset, 0);
                assert_eq!(query.status, None);
                assert!(!query.include_resolved);
            }
            other => panic!("unexpected: {other:?}"),
        }
        let resolve = parse(
            r#"{"protocol":1,"id":"a-3","method":"approvals.resolve","params":{"approvalId":"apr-1","decision":"approve","reason":"ok","expectedCardDigest":"sha256:abc"}}"#,
        )
        .unwrap();
        match resolve.request {
            Request::ApprovalsResolve(query) => {
                assert_eq!(query.approval_id, "apr-1");
                assert_eq!(query.decision, "approve");
                assert_eq!(query.reason.as_deref(), Some("ok"));
                assert_eq!(query.expected_card_digest.as_deref(), Some("sha256:abc"));
            }
            other => panic!("unexpected: {other:?}"),
        }
        let alias = parse(
            r#"{"protocol":1,"id":"a-4","method":"approvals.resolve","params":{"requestId":"apr-1","decision":"deny"}}"#,
        )
        .unwrap();
        match alias.request {
            Request::ApprovalsResolve(query) => assert_eq!(query.approval_id, "apr-1"),
            other => panic!("unexpected: {other:?}"),
        }
        let both = parse(
            r#"{"protocol":1,"id":"a-5","method":"approvals.resolve","params":{"approvalId":"apr-1","requestId":"apr-2","decision":"approve"}}"#,
        )
        .unwrap_err();
        assert_eq!(both.error.code, "invalid_argument");
        let bad_decision = parse(
            r#"{"protocol":1,"id":"a-6","method":"approvals.resolve","params":{"approvalId":"apr-1","decision":"always"}}"#,
        )
        .unwrap_err();
        assert_eq!(bad_decision.error.code, "invalid_argument");
        let bad_status = parse(
            r#"{"protocol":1,"id":"a-7","method":"approvals.list","params":{"status":"bogus"}}"#,
        )
        .unwrap_err();
        assert_eq!(bad_status.error.code, "invalid_argument");
    }

    #[test]
    fn parses_run_start_status_cancel_and_rejects_client_authority_fields() {
        let start = parse(
            r#"{"protocol":1,"id":"r-1","method":"run.start","params":{"kind":"agent","goal":"do it","goalId":"g-1","traceId":"t-1","script":[{"kind":"call_tool"}]}}"#,
        )
        .unwrap();
        match start.request {
            Request::RunStart(query) => {
                assert_eq!(query.kind, "agent");
                assert_eq!(query.goal.as_deref(), Some("do it"));
                assert_eq!(query.goal_id.as_deref(), Some("g-1"));
                assert_eq!(query.trace_id.as_deref(), Some("t-1"));
                assert!(matches!(query.script, Some(JsonValue::Array(_))));
                assert!(query.authorization_plan_digest.is_none());
            }
            other => panic!("unexpected: {other:?}"),
        }
        let workflow = parse(
            r#"{"protocol":1,"id":"r-2","method":"run.start","params":{"kind":"workflow","workflow":{"schema":"kitx.workflow/1","id":"wf-parse","nodes":[]},"inputs":{"flag":true},"runId":"run-wf-1","traceId":"trace-wf-1","deadline":1893456000000,"authorizationPlanDigest":"sha256:abc"}}"#,
        )
        .unwrap();
        match workflow.request {
            Request::RunStart(query) => {
                assert_eq!(query.kind, "workflow");
                assert!(matches!(query.workflow, Some(JsonValue::Object(_))));
                assert_eq!(
                    query
                        .inputs
                        .as_ref()
                        .and_then(|v| v.lookup("flag"))
                        .and_then(JsonValue::as_bool),
                    Some(true)
                );
                assert_eq!(query.run_id.as_deref(), Some("run-wf-1"));
                assert_eq!(query.trace_id.as_deref(), Some("trace-wf-1"));
                assert_eq!(query.deadline_ms, Some(1_893_456_000_000));
                assert!(query.script.is_none());
                assert!(query.goal.is_none());
                // 唯一允许的客户端授权字段是 server plan 的 digest；host 再做格式/重派生比对。
                assert_eq!(
                    query.authorization_plan_digest.as_deref(),
                    Some("sha256:abc")
                );
            }
            other => panic!("unexpected: {other:?}"),
        }
        // 客户端不能自报 scope 数组/authorizationPlan；只接受 digest。
        for field in [
            "authorizationScope",
            "authorizationPlan",
            "scope",
            "capabilities",
            "resources",
            "grants",
        ] {
            let line = format!(
                r#"{{"protocol":1,"id":"r-2-scope","method":"run.start","params":{{"kind":"workflow","workflow":{{}},"{field}":[]}}}}"#
            );
            let rejected = parse(&line).unwrap_err();
            assert_eq!(
                rejected.error.code, "invalid_argument",
                "client scope field {field} must be rejected"
            );
        }
        // kind=workflow 缺 workflow → invalid_argument；带 agent 字段也拒绝。
        for bad in [
            r#"{"protocol":1,"id":"r-2a","method":"run.start","params":{"kind":"workflow"}}"#,
            r#"{"protocol":1,"id":"r-2b","method":"run.start","params":{"kind":"workflow","workflow":{},"goal":"x"}}"#,
            r#"{"protocol":1,"id":"r-2c","method":"run.start","params":{"kind":"workflow","workflow":{},"script":[]}}"#,
            r#"{"protocol":1,"id":"r-2d","method":"run.start","params":{"kind":"workflow","workflow":{},"inputs":[]}}"#,
            r#"{"protocol":1,"id":"r-2e","method":"run.start","params":{"kind":"agent","workflow":{},"script":[]}}"#,
            r#"{"protocol":1,"id":"r-2f","method":"run.start","params":{"kind":"agent","inputs":{},"script":[]}}"#,
            r#"{"protocol":1,"id":"r-2g","method":"run.start","params":{"kind":"agent","runId":"r","script":[]}}"#,
            r#"{"protocol":1,"id":"r-2h","method":"run.start","params":{"kind":"agent","deadline":1,"script":[]}}"#,
            r#"{"protocol":1,"id":"r-2i","method":"run.start","params":{"kind":"workflow","workflow":{},"deadline":-1}}"#,
            r#"{"protocol":1,"id":"r-2j","method":"run.start","params":{"kind":"workflow","workflow":{},"authorizationPlanDigest":""}}"#,
            r#"{"protocol":1,"id":"r-2k","method":"run.start","params":{"kind":"workflow","workflow":{},"authorizationPlanDigest":7}}"#,
            r#"{"protocol":1,"id":"r-2l","method":"run.start","params":{"kind":"agent","authorizationPlanDigest":"sha256:abc","script":[]}}"#,
        ] {
            let rejected = parse(bad).unwrap_err();
            assert_eq!(rejected.error.code, "invalid_argument", "line: {bad}");
        }
        let forbidden = parse(
            r#"{"protocol":1,"id":"r-3","method":"run.start","params":{"kind":"agent","goal":"x","principal":{"kind":"local_user","id":"other"}}}"#,
        )
        .unwrap_err();
        assert_eq!(forbidden.error.code, "invalid_argument");
        let status =
            parse(r#"{"protocol":1,"id":"r-4","method":"run.status","params":{"runId":"run-1"}}"#)
                .unwrap();
        match status.request {
            Request::RunStatus { run_id } => assert_eq!(run_id, "run-1"),
            other => panic!("unexpected: {other:?}"),
        }
        let cancel =
            parse(r#"{"protocol":1,"id":"r-5","method":"run.cancel","params":{"runId":"run-1"}}"#)
                .unwrap();
        match cancel.request {
            Request::RunCancel { run_id } => assert_eq!(run_id, "run-1"),
            other => panic!("unexpected: {other:?}"),
        }
        let missing =
            parse(r#"{"protocol":1,"id":"r-6","method":"run.status","params":{}}"#).unwrap_err();
        assert_eq!(missing.error.code, "invalid_argument");
    }

    #[test]
    fn parses_workflow_validate_and_run_trace_wire_shapes() {
        let validated = parse(
            r#"{"protocol":1,"id":"w-1","method":"workflow.validate","params":{"workflow":{"schema":"kitx.workflow/1","id":"wf-1","nodes":[]}}}"#,
        )
        .unwrap();
        match validated.request {
            Request::WorkflowValidate(query) => {
                assert_eq!(
                    query.workflow.lookup("id").and_then(JsonValue::as_str),
                    Some("wf-1")
                );
            }
            other => panic!("unexpected: {other:?}"),
        }
        let text = parse(
            r#"{"protocol":1,"id":"w-2","method":"workflow.validate","params":{"workflow":"not-json text","includeTestOnly":true}}"#,
        )
        .unwrap();
        match text.request {
            Request::WorkflowValidate(query) => {
                // JSON 文本原样交给 host 解析；includeTestOnly 不参与 host config（显式装配决定）。
                assert_eq!(query.workflow.as_str(), Some("not-json text"));
            }
            other => panic!("unexpected: {other:?}"),
        }
        for bad in [
            r#"{"protocol":1,"id":"w-3","method":"workflow.validate","params":{}}"#,
            r#"{"protocol":1,"id":"w-4","method":"workflow.validate","params":{"workflow":5}}"#,
            r#"{"protocol":1,"id":"w-5","method":"workflow.validate","params":{"workflow":[]}}"#,
        ] {
            let rejected = parse(bad).unwrap_err();
            assert_eq!(rejected.error.code, "invalid_argument", "line: {bad}");
        }

        let trace = parse(
            r#"{"protocol":1,"id":"t-1","method":"run.trace","params":{"runId":"run-wf-1","afterSeq":7,"limit":10}}"#,
        )
        .unwrap();
        match trace.request {
            Request::RunTrace(query) => {
                assert_eq!(query.run_id, "run-wf-1");
                assert_eq!(query.after_seq, Some(7));
                assert_eq!(query.limit, Some(10));
            }
            other => panic!("unexpected: {other:?}"),
        }
        let trace_only = parse(
            r#"{"protocol":1,"id":"t-2","method":"run.trace","params":{"runId":"run-wf-2"}}"#,
        )
        .unwrap();
        match trace_only.request {
            Request::RunTrace(query) => {
                assert_eq!(query.run_id, "run-wf-2");
                assert_eq!(query.after_seq, None);
                assert_eq!(query.limit, None);
            }
            other => panic!("unexpected: {other:?}"),
        }
        let missing =
            parse(r#"{"protocol":1,"id":"t-3","method":"run.trace","params":{}}"#).unwrap_err();
        assert_eq!(missing.error.code, "invalid_argument");
        let negative = parse(
            r#"{"protocol":1,"id":"t-4","method":"run.trace","params":{"runId":"run-wf-1","afterSeq":-1}}"#,
        )
        .unwrap_err();
        assert_eq!(negative.error.code, "invalid_argument");
    }

    #[test]
    fn run_authorize_accepts_only_the_three_required_fields() {
        let valid = parse(
            r#"{"protocol":1,"id":"g-1","method":"run.authorize","params":{"runId":"run-1","approvalId":"apr-1","expectedCardDigest":"sha256:abc"}}"#,
        )
        .unwrap();
        match valid.request {
            Request::RunAuthorize(query) => {
                assert_eq!(query.run_id, "run-1");
                assert_eq!(query.approval_id, "apr-1");
                assert_eq!(query.expected_card_digest, "sha256:abc");
            }
            other => panic!("unexpected: {other:?}"),
        }
        for field in [
            "\"capabilities\":[\"*\"]",
            "\"resources\":[]",
            "\"subject\":{}",
            "\"issuer\":{}",
            "\"expiry\":1",
            "\"maxCalls\":1",
            "\"principal\":{}",
            "\"policy\":{}",
            "\"reason\":\"x\"",
        ] {
            let line = format!(
                "{{\"protocol\":1,\"id\":\"g-2\",\"method\":\"run.authorize\",\"params\":{{\"runId\":\"run-1\",\"approvalId\":\"apr-1\",\"expectedCardDigest\":\"sha256:abc\",{field}"
            ) + "}}";
            let rejected = parse(&line).unwrap_err();
            assert_eq!(
                rejected.error.code, "invalid_argument",
                "field {field} must be rejected"
            );
        }
        let missing = parse(
            r#"{"protocol":1,"id":"g-3","method":"run.authorize","params":{"runId":"run-1","approvalId":"apr-1"}}"#,
        )
        .unwrap_err();
        assert_eq!(missing.error.code, "invalid_argument");
        let empty_digest = parse(
            r#"{"protocol":1,"id":"g-4","method":"run.authorize","params":{"runId":"run-1","approvalId":"apr-1","expectedCardDigest":""}}"#,
        )
        .unwrap_err();
        assert_eq!(empty_digest.error.code, "invalid_argument");
    }
}
