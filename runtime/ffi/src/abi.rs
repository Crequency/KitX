//! C ABI v1 的导出实现（`include/kitx_node.h` 的声明逐项对应）。
//!
//! 生命周期：create → start → (submit… / cancel…) → shutdown → destroy。
//! 线程：submit 立即返回；每个被受理请求的完成回调在独立线程/线程安全的上层投递。
//! 回调不持有本模块的锁；回调中可调用 cancel / release_completion（不可同步 destroy/shutdown，见 abi-v1.md）。
//!
//! `error_out` 的 JSON 只在本次调用期间有效（thread-local 复用缓冲）；调用方必须在返回前复制。
//! 成功时 error_out 被清成 {ptr: null, len: 0}。
//!
//! **M3 additive**：`kitx_node_release_completion(handle, request_id)` 是 v1 的追加导出。
//! 完成回调的 payload 指针在回调返回后仍保持有效，直到宿主调用它（或同一 request_id 再次 submit /
//! destroy）；同步 C 宿主可以在回调内复制后立刻调用它，Dart 的 NativeCallable.listener 在异步
//! 回调体里复制后再调用它。详见 abi-v1.md §1/§7。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use kitx_kernel::{Authorizer, DenyUnlessNoPermissions};
use kitx_node::protocol::{CancelTarget, InvokeWire};
use kitx_node::wire::WireError;
use kitx_node::{Node, NodeError, NodeState, PendingInvocation};
use kitx_standard::json::{parse_json, JsonValue};

use crate::config::FfiConfig;
use crate::embedded::{build_node_with_resources, BuildError};
use crate::network::{not_started_status, NetworkRuntime};
use crate::payload::completion_from_result_frame;

/// C ABI 主版本（`KITX_NODE_ABI_VERSION`）。
pub const KITX_NODE_ABI_VERSION: u32 = 1;

/// 导出函数返回码（与 abi-v1.md §1 一致；除 1/3/-1 的具体用途外，其它非 0 都表示未受理）。
pub const KITX_OK: i32 = 0;
/// cancel：没有在途请求；shutdown：有在途未清（timeout）或已抑制。
pub const KITX_NOT_FOUND: i32 = 1;
/// 未受理 / 生命周期拒绝（error_out 给出 code）。
pub const KITX_REFUSED: i32 = 2;
/// suspend/resume：未实现（lifecycle.unsupported_operation）。
pub const KITX_UNSUPPORTED: i32 = 3;
/// 无效句柄 / 内部错误。
pub const KITX_INVALID_HANDLE: i32 = -1;

/// C `kitx_slice`：长度定界 UTF-8 字节，不依赖 NUL。
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct KitxSlice {
    pub ptr: *const u8,
    pub len: usize,
}

/// 完成回调（C 签名）。ok 只使用 1（成功）/ 0（契约错误）。
pub type KitxCompleteCb = unsafe extern "C" fn(u64, i32, *const u8, usize, *mut c_void);
/// 事件回调（ABI v1 保留；M2/M3 最小节点不产生事件）。
pub type KitxEventCb = unsafe extern "C" fn(*const u8, usize, *mut c_void);

struct SyncState {
    /// 已受理、尚未交付完完成回调的 request_id（在途）。
    inflight: HashSet<u64>,
    /// 已完成、等待宿主 `release_completion` 的 payload（Arc 使回调内 release 后本地仍安全）。
    retained: HashMap<u64, Arc<Vec<u8>>>,
    /// shutdown/destroy 已开始：不再进入新回调。
    suppressed: bool,
    /// 已越过 suppressed 门闩、正在执行的完成回调数。
    active_callbacks: usize,
}

impl SyncState {
    fn new() -> Self {
        Self {
            inflight: HashSet::new(),
            retained: HashMap::new(),
            suppressed: false,
            active_callbacks: 0,
        }
    }
}

struct HandleInner {
    node: Node,
    local_authorizer: Arc<dyn Authorizer>,
    /// WP3：与内嵌 CameraProvider 共享的 ResourceBytes；network_start 把它交给 RemoteService。
    resources: Arc<kitx_remote::ResourceBytes>,
    allow_test_network: bool,
    network: Mutex<NetworkSlot>,
    sync: Mutex<SyncState>,
    cond: Condvar,
}

#[derive(Default)]
struct NetworkSlot {
    runtime: Option<NetworkRuntime>,
    last_status: Option<JsonValue>,
    /// stop 已取出 runtime、正在（锁外）关闭；阻止并发 start。
    stopping: bool,
}

impl HandleInner {
    fn lock(&self) -> MutexGuard<'_, SyncState> {
        self.sync
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_network(&self) -> MutexGuard<'_, NetworkSlot> {
        self.network
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 在已持锁时等待条件唤醒（毒化锁也恢复）。
    fn wait<'a>(&self, state: MutexGuard<'a, SyncState>) -> MutexGuard<'a, SyncState> {
        self.cond
            .wait(state)
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 置 suppressed 并等待已经越过门闩的完成回调返回。之后保证不再进入任何回调。
    fn suppress_and_wait(&self) {
        let mut state = self.lock();
        state.suppressed = true;
        while state.active_callbacks > 0 {
            state = self.wait(state);
        }
    }
}

/// C 句柄（不透明）。`inner` 是 Arc：等待结果的线程在destroy 之后仍可安全收尾。
pub struct KitxNodeHandle {
    inner: Arc<HandleInner>,
}

thread_local! {
    static LAST_ERROR: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static LAST_STATUS: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn clear_error(error_out: *mut KitxSlice) {
    if error_out.is_null() {
        return;
    }
    unsafe {
        *error_out = KitxSlice {
            ptr: ptr::null(),
            len: 0,
        };
    }
}

fn json_error(code: &str, message: &str, details: Option<JsonValue>) -> JsonValue {
    let mut fields = vec![
        ("code".to_string(), JsonValue::String(code.to_string())),
        (
            "message".to_string(),
            JsonValue::String(message.to_string()),
        ),
    ];
    if let Some(details) = details {
        fields.push(("details".to_string(), details));
    }
    JsonValue::Object(fields)
}

/// 把非契约 error_out（JSON 对象）写入 thread-local 缓冲并写到调用方的 slice 指针。
fn write_error(error_out: *mut KitxSlice, code: &str, message: &str, details: Option<JsonValue>) {
    if error_out.is_null() {
        return;
    }
    let object = json_error(code, message, details);
    let mut text = String::new();
    kitx_standard::json::write_json(&object, &mut text);
    let bytes = text.into_bytes();
    LAST_ERROR.with(|slot| {
        let mut buffer = slot.borrow_mut();
        *buffer = bytes;
        let slice = KitxSlice {
            ptr: buffer.as_ptr(),
            len: buffer.len(),
        };
        unsafe {
            *error_out = slice;
        }
    });
}

fn clear_status(out_status: *mut KitxSlice) {
    if out_status.is_null() {
        return;
    }
    unsafe {
        *out_status = KitxSlice {
            ptr: ptr::null(),
            len: 0,
        };
    }
}

/// 把状态 JSON 写入 thread-local 缓冲；调用方必须在下一次 FFI 调用前复制。
fn write_status(out_status: *mut KitxSlice, status: &JsonValue) {
    if out_status.is_null() {
        return;
    }
    let mut text = String::new();
    kitx_standard::json::write_json(status, &mut text);
    let bytes = text.into_bytes();
    LAST_STATUS.with(|slot| {
        let mut buffer = slot.borrow_mut();
        *buffer = bytes;
        let slice = KitxSlice {
            ptr: buffer.as_ptr(),
            len: buffer.len(),
        };
        unsafe {
            *out_status = slice;
        }
    });
}

fn local_authorizer_for(config: &FfiConfig) -> Arc<dyn Authorizer> {
    #[cfg(feature = "test-support")]
    if config.test_support {
        return Arc::new(kitx_kernel::AllowAllAuthorizer);
    }
    let _ = config;
    Arc::new(DenyUnlessNoPermissions)
}
fn state_details(state: &str) -> JsonValue {
    JsonValue::Object(vec![(
        "state".to_string(),
        JsonValue::String(state.to_string()),
    )])
}

fn pending_details(count: usize) -> JsonValue {
    JsonValue::Object(vec![(
        "pending".to_string(),
        JsonValue::Number(kitx_standard::json::Number::new(count.to_string())),
    )])
}

unsafe fn handle_ref<'a>(handle: *mut KitxNodeHandle) -> Option<&'a KitxNodeHandle> {
    if handle.is_null() {
        None
    } else {
        Some(&*handle)
    }
}

unsafe fn raw_bytes<'a>(pointer: *const u8, len: usize) -> Result<&'a [u8], String> {
    if len == 0 {
        return Ok(&[]);
    }
    if pointer.is_null() {
        return Err("pointer is null while length is non-zero".to_string());
    }
    Ok(std::slice::from_raw_parts(pointer, len))
}

/// 把 FFI 的 canonical request JSON 解析成 Node 的 `InvokeWire`。
/// 形态错误 → `protocol.invalid_request`（不是契约错误、不产生回调）。
fn parse_invoke_request(bytes: &[u8]) -> Result<InvokeWire, String> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| "request_json must be valid UTF-8".to_string())?;
    let value =
        parse_json(text).map_err(|error| format!("request_json is not valid JSON: {error:?}"))?;
    if value.as_object().is_none() {
        return Err("request_json root must be a JSON object".to_string());
    }
    let capability = value
        .lookup("capability")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "request.capability must be a string".to_string())?;
    if capability.is_empty() {
        return Err("request.capability must not be empty".to_string());
    }
    if capability.contains('@') {
        return Err(
            "request.capability must not include '@major'; pass major separately".to_string(),
        );
    }
    let major_integer = value
        .lookup("major")
        .and_then(JsonValue::as_integer)
        .ok_or_else(|| "request.major must be a positive integer".to_string())?;
    let major = u32::try_from(major_integer)
        .map_err(|_| "request.major must be a positive integer".to_string())?;
    if major == 0 {
        return Err("request.major must be a positive integer".to_string());
    }
    let params = value
        .lookup("params")
        .ok_or_else(|| "request.params must be a JSON object".to_string())?;
    if params.as_object().is_none() {
        return Err("request.params must be a JSON object".to_string());
    }
    Ok(InvokeWire {
        capability: capability.to_string(),
        major,
        input: params.clone(),
        principal: optional_object(&value, "principal")?,
        timeout_ms: optional_u64(&value, "timeoutMs")?,
        deadline: optional_string(&value, "deadline")?,
        budget: optional_object(&value, "budget")?,
        binding: optional_object(&value, "binding")?,
        idempotency_key: optional_string(&value, "idempotencyKey")?,
        expected_contract_digest: optional_string(&value, "expectedContractDigest")?,
        trace_id: optional_string(&value, "traceId")?,
        parent_invocation_id: optional_string(&value, "parentInvocationId")?,
    })
}

fn optional_string(value: &JsonValue, key: &str) -> Result<Option<String>, String> {
    match value.lookup(key) {
        None => Ok(None),
        Some(found) => found
            .as_str()
            .map(|text| Some(text.to_string()))
            .ok_or_else(|| format!("request.{key} must be a string")),
    }
}

fn optional_object(value: &JsonValue, key: &str) -> Result<Option<JsonValue>, String> {
    match value.lookup(key) {
        None => Ok(None),
        Some(found) => {
            if found.as_object().is_some() {
                Ok(Some(found.clone()))
            } else {
                Err(format!("request.{key} must be an object"))
            }
        }
    }
}

fn optional_u64(value: &JsonValue, key: &str) -> Result<Option<u64>, String> {
    match value.lookup(key) {
        None => Ok(None),
        Some(found) => found
            .as_integer()
            .and_then(|number| u64::try_from(number).ok())
            .map(Some)
            .ok_or_else(|| format!("request.{key} must be an unsigned integer")),
    }
}

fn map_wire_error(error: &WireError) -> (&'static str, String, Option<JsonValue>) {
    if error.code == "protocol.error" {
        if let Some(details) = &error.details {
            if details.lookup("reason").and_then(JsonValue::as_str) == Some("duplicate_request_id")
            {
                return ("protocol.duplicate_request_id", error.message.clone(), None);
            }
        }
        return ("protocol.invalid_request", error.message.clone(), None);
    }
    match error.code.as_str() {
        "lifecycle.not_ready" | "lifecycle.stopping" => {
            ("lifecycle.not_ready", error.message.clone(), None)
        }
        "lifecycle.unsupported_operation" => (
            "lifecycle.unsupported_operation",
            error.message.clone(),
            None,
        ),
        // 任何契约码/其它 wire 码都不得放进 error_out.code；这是 FFI 请求形态未受理。
        _ => ("protocol.invalid_request", error.message.clone(), None),
    }
}

/// 清理一次完成投递的 RAII 守卫：正常返回或投递前段逻辑 panic 时，都清理 inflight、递减激活计数并唤醒。
/// 注：宿主回调是 `extern "C" fn`，它自身 panic 会按 Rust ABI 规则 abort（catch_unwind 接不到）。
struct DeliveryGuard {
    inner: Arc<HandleInner>,
    request_id: u64,
    active: bool,
}

impl Drop for DeliveryGuard {
    fn drop(&mut self) {
        let mut state = self.inner.lock();
        if self.active {
            state.active_callbacks = state.active_callbacks.saturating_sub(1);
        }
        state.inflight.remove(&self.request_id);
        self.inner.cond.notify_all();
    }
}

fn wait_and_deliver(
    inner: Arc<HandleInner>,
    request_id: u64,
    pending: PendingInvocation,
    callback: KitxCompleteCb,
    user_data_address: usize,
) {
    let mut guard = DeliveryGuard {
        inner: Arc::clone(&inner),
        request_id,
        active: false,
    };
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let frame = pending.wait();
        let completion = completion_from_result_frame(&frame);
        let payload = Arc::new(completion.payload);
        let ok = completion.ok;

        let mut state = guard.inner.lock();
        if state.suppressed {
            return;
        }
        // 先挂进 retained（回调里的 release_completion 可命中），再释放锁去调用宿主回调。
        state.retained.insert(request_id, Arc::clone(&payload));
        state.active_callbacks += 1;
        guard.active = true;
        drop(state);

        let pointer = payload.as_ptr();
        let length = payload.len();
        unsafe {
            callback(
                request_id,
                ok,
                pointer,
                length,
                user_data_address as *mut c_void,
            );
        }
    }));
    if outcome.is_err() {
        eprintln!(
            "[kitx-ffi] completion waiter panicked; invocation {request_id} finished without a callback"
        );
    }
}

unsafe fn submit_inner(
    handle: *mut KitxNodeHandle,
    request_id: u64,
    request_json: *const u8,
    request_len: usize,
    on_complete: Option<KitxCompleteCb>,
    _on_event: Option<KitxEventCb>,
    user_data: *mut c_void,
    error_out: *mut KitxSlice,
) -> i32 {
    let Some(handle) = handle_ref(handle) else {
        write_error(error_out, "ffi.internal", "handle is null", None);
        return KITX_INVALID_HANDLE;
    };
    let Some(callback) = on_complete else {
        write_error(
            error_out,
            "protocol.invalid_request",
            "on_complete callback must not be null",
            None,
        );
        return KITX_REFUSED;
    };
    if request_id == 0 {
        write_error(
            error_out,
            "protocol.invalid_request",
            "request_id must be non-zero",
            None,
        );
        return KITX_REFUSED;
    }
    let bytes = match raw_bytes(request_json, request_len) {
        Ok(bytes) => bytes,
        Err(message) => {
            write_error(error_out, "protocol.invalid_request", &message, None);
            return KITX_REFUSED;
        }
    };
    let invoke = match parse_invoke_request(bytes) {
        Ok(invoke) => invoke,
        Err(message) => {
            write_error(error_out, "protocol.invalid_request", &message, None);
            return KITX_REFUSED;
        }
    };

    let inner = Arc::clone(&handle.inner);
    let state = inner.node.state();
    if state != NodeState::Ready {
        write_error(
            error_out,
            "lifecycle.not_ready",
            &format!(
                "node is not ready to accept invocations (state: {})",
                state.as_str()
            ),
            Some(state_details(state.as_str())),
        );
        return KITX_REFUSED;
    }

    let mut guard = inner.lock();
    if guard.inflight.contains(&request_id) {
        drop(guard);
        write_error(
            error_out,
            "protocol.duplicate_request_id",
            "request id is already in flight",
            None,
        );
        return KITX_REFUSED;
    }
    let request_id_text = request_id.to_string();
    let pending = match inner.node.begin_invoke(&request_id_text, invoke) {
        Ok(pending) => pending,
        Err(error) => {
            drop(guard);
            let (code, message, details) = map_wire_error(&error);
            write_error(error_out, code, &message, details);
            return KITX_REFUSED;
        }
    };
    // 同一 request_id 的新提交隐式释放上一次完成但未 release 的载荷（见 abi-v1.md §7）。
    guard.retained.remove(&request_id);
    guard.inflight.insert(request_id);
    drop(guard);

    let user_data_address = user_data as usize;
    let waiter_inner = Arc::clone(&inner);
    let spawn_result = thread::Builder::new()
        .name(format!("kitx-ffi-wait-{request_id}"))
        .spawn(move || {
            wait_and_deliver(
                waiter_inner,
                request_id,
                pending,
                callback,
                user_data_address,
            );
        });
    if let Err(error) = spawn_result {
        {
            let mut state = inner.lock();
            state.inflight.remove(&request_id);
            inner.cond.notify_all();
        }
        let _ = inner.node.cancel(&CancelTarget::RequestId(request_id_text));
        write_error(
            error_out,
            "ffi.internal",
            &format!("failed to spawn completion waiter: {error}"),
            None,
        );
        return KITX_REFUSED;
    }
    KITX_OK
}

unsafe fn start_inner(handle: *mut KitxNodeHandle, error_out: *mut KitxSlice) -> i32 {
    let Some(handle) = handle_ref(handle) else {
        write_error(error_out, "ffi.internal", "handle is null", None);
        return KITX_INVALID_HANDLE;
    };
    match handle.inner.node.start() {
        Ok(()) => KITX_OK,
        Err(NodeError::InvalidState { actual, .. }) => {
            write_error(
                error_out,
                "lifecycle.invalid_state",
                &format!("cannot start node while it is {}", actual.as_str()),
                Some(state_details(actual.as_str())),
            );
            KITX_REFUSED
        }
        Err(NodeError::Io(error)) => {
            write_error(
                error_out,
                "ffi.internal",
                &format!("node start failed: {error}"),
                None,
            );
            KITX_REFUSED
        }
    }
}

unsafe fn cancel_inner(handle: *mut KitxNodeHandle, request_id: u64) -> i32 {
    let Some(handle) = handle_ref(handle) else {
        return KITX_INVALID_HANDLE;
    };
    if request_id == 0 {
        return KITX_NOT_FOUND;
    }
    let inner = &handle.inner;
    let present = { inner.lock().inflight.contains(&request_id) };
    if !present {
        return KITX_NOT_FOUND;
    }
    let outcome = inner
        .node
        .cancel(&CancelTarget::RequestId(request_id.to_string()));
    if outcome.cancelled {
        return KITX_OK;
    }
    match outcome.reason.as_str() {
        // 已终态（含 outcome_unknown）→ 视为没有待取消的在途请求。
        "not_found" | "already_completed" | "outcome_unknown" => KITX_NOT_FOUND,
        // 在途但 provider 不可取消（contract cancellation=none）：FFI inflight 口径仍返回 0；
        // 本次没有实际发出取消，最终结果看完成回调（见 abi-v1.md §4.4）。
        _ => KITX_OK,
    }
}

unsafe fn shutdown_inner(
    handle: *mut KitxNodeHandle,
    timeout_ms: u32,
    error_out: *mut KitxSlice,
) -> i32 {
    let Some(handle) = handle_ref(handle) else {
        write_error(error_out, "ffi.internal", "handle is null", None);
        return KITX_INVALID_HANDLE;
    };
    let inner = &handle.inner;
    stop_network_for_shutdown(inner, Duration::from_millis(timeout_ms as u64));

    if timeout_ms == 0 {
        // 立即置 suppressed（不再开始新回调），等已经进入的回调返回，立刻调用 Node shutdown(0)。
        inner.suppress_and_wait();
        let report = inner.node.shutdown(Duration::from_millis(0));
        if report.completed {
            KITX_OK
        } else {
            write_error(
                error_out,
                "lifecycle.shutdown_timeout",
                "shutdown(0) suppressed pending invocations; callbacks will not be delivered",
                Some(pending_details(report.pending_invocations.len())),
            );
            KITX_NOT_FOUND
        }
    } else {
        // 给 timeout 窗口：Node 会取消在途；期间到达的完成回调仍可交付（不是 shutdown 之后）。
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        let report = inner
            .node
            .shutdown(Duration::from_millis(timeout_ms as u64));
        if !report.completed {
            inner.suppress_and_wait();
            write_error(
                error_out,
                "lifecycle.shutdown_timeout",
                "shutdown timed out before in-flight invocations finished",
                Some(pending_details(report.pending_invocations.len())),
            );
            return KITX_NOT_FOUND;
        }

        // report.completed=true：Node 自己的 in-flight 表已清空；还要等 FFI waiter 投递完成并移除 inflight。
        let mut state = inner.lock();
        if state.suppressed {
            // 之前的 shutdown(0) / 超时已经抑制过：重复 shutdown 幂等，不再等旧 waiter（否则可能永久阻塞）。
            // 仍要等已进入的回调返回，保证任何并发调用者返回后不再有回调在执行。
            while state.active_callbacks > 0 {
                state = inner.wait(state);
            }
            return KITX_OK;
        }
        while !state.inflight.is_empty() {
            let now = Instant::now();
            if now >= deadline {
                // 窗口已尽：转为抑制并等待已经进入的回调返回，保证返回后不再有回调。
                state.suppressed = true;
                while state.active_callbacks > 0 {
                    state = inner.wait(state);
                }
                drop(state);
                write_error(
                    error_out,
                    "lifecycle.shutdown_timeout",
                    "shutdown timed out while completion callbacks were still being delivered",
                    None,
                );
                return KITX_NOT_FOUND;
            }
            let wait = deadline.saturating_duration_since(now);
            let (next, _) = inner
                .cond
                .wait_timeout(state, wait)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
        }
        state.suppressed = true;
        KITX_OK
    }
}

unsafe fn destroy_inner(handle: *mut KitxNodeHandle) {
    if handle.is_null() {
        return;
    }
    let inner = Arc::clone(&(*handle).inner);
    // 等价于 shutdown(0) + 抑制 + 释放；不等待 Node 的等待窗口。
    stop_network_for_shutdown(&inner, Duration::from_millis(0));
    inner.suppress_and_wait();
    let _ = inner.node.shutdown(Duration::from_millis(0));
    {
        let mut state = inner.lock();
        state.retained.clear();
        state.inflight.clear();
        inner.cond.notify_all();
    }
    // 释放根句柄；waiter 线程仍持有的 Arc<HandleInner> 让它在 suppressed 分支安全收尾。
    drop(Box::from_raw(handle));
}

// ---------------------------------------------------------------------------
// 导出函数（C 符号）。每个都 catch_unwind 隔离 panic，panic 不跨 FFI。
// ---------------------------------------------------------------------------

/// ABI 版本：宿主先比对，不兼容必须拒绝加载/调用。
#[no_mangle]
pub extern "C" fn kitx_node_abi_version() -> u32 {
    KITX_NODE_ABI_VERSION
}

/// create：config_json 为空/空串等价 `{}`；成功写 *out_handle 并返回 0。
#[no_mangle]
pub unsafe extern "C" fn kitx_node_create(
    config_json: *const u8,
    config_len: usize,
    out_handle: *mut *mut KitxNodeHandle,
    error_out: *mut KitxSlice,
) -> i32 {
    clear_error(error_out);
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        create_inner(config_json, config_len, out_handle, error_out)
    })) {
        Ok(code) => code,
        Err(_) => {
            write_error(error_out, "ffi.internal", "panic in kitx_node_create", None);
            KITX_INVALID_HANDLE
        }
    }
}

unsafe fn create_inner(
    config_json: *const u8,
    config_len: usize,
    out_handle: *mut *mut KitxNodeHandle,
    error_out: *mut KitxSlice,
) -> i32 {
    if out_handle.is_null() {
        write_error(
            error_out,
            "ffi.internal",
            "out_handle must not be null",
            None,
        );
        return KITX_INVALID_HANDLE;
    }
    *out_handle = ptr::null_mut();
    let bytes = if config_len == 0 {
        &b"{}"[..]
    } else {
        match raw_bytes(config_json, config_len) {
            Ok(bytes) => bytes,
            Err(message) => {
                write_error(error_out, "lifecycle.invalid_config", &message, None);
                return KITX_REFUSED;
            }
        }
    };
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => {
            write_error(
                error_out,
                "lifecycle.invalid_config",
                "config_json must be valid UTF-8",
                None,
            );
            return KITX_REFUSED;
        }
    };
    let value = match parse_json(text) {
        Ok(value) => value,
        Err(error) => {
            write_error(
                error_out,
                "lifecycle.invalid_config",
                &format!("config_json is not valid JSON: {error:?}"),
                None,
            );
            return KITX_REFUSED;
        }
    };
    let config = match FfiConfig::from_json(&value) {
        Ok(config) => config,
        Err(message) => {
            write_error(error_out, "lifecycle.invalid_config", &message, None);
            return KITX_REFUSED;
        }
    };
    let resources = Arc::new(kitx_remote::ResourceBytes::new());
    let node = match build_node_with_resources(&config, Arc::clone(&resources)) {
        Ok(node) => node,
        Err(BuildError { code, message }) => {
            write_error(error_out, code, &message, None);
            return if code == "ffi.internal" {
                KITX_INVALID_HANDLE
            } else {
                KITX_REFUSED
            };
        }
    };
    let local_authorizer = local_authorizer_for(&config);
    let allow_test_network = config.test_support;
    let inner = Arc::new(HandleInner {
        node,
        local_authorizer,
        resources,
        allow_test_network,
        network: Mutex::new(NetworkSlot::default()),
        sync: Mutex::new(SyncState::new()),
        cond: Condvar::new(),
    });
    let handle = Box::into_raw(Box::new(KitxNodeHandle { inner }));
    *out_handle = handle;
    KITX_OK
}

/// start：Created → Ready；已 Ready 幂等。
#[no_mangle]
pub unsafe extern "C" fn kitx_node_start(
    handle: *mut KitxNodeHandle,
    error_out: *mut KitxSlice,
) -> i32 {
    clear_error(error_out);
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        start_inner(handle, error_out)
    })) {
        Ok(code) => code,
        Err(_) => {
            write_error(error_out, "ffi.internal", "panic in kitx_node_start", None);
            KITX_INVALID_HANDLE
        }
    }
}

/// submit：ready 时受理；立即返回；每个受理的请求最多一次完成回调（shutdown/destroy 抑制）。
#[no_mangle]
pub unsafe extern "C" fn kitx_node_submit(
    handle: *mut KitxNodeHandle,
    request_id: u64,
    request_json: *const u8,
    request_len: usize,
    on_complete: Option<KitxCompleteCb>,
    on_event: Option<KitxEventCb>,
    user_data: *mut c_void,
    error_out: *mut KitxSlice,
) -> i32 {
    clear_error(error_out);
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        submit_inner(
            handle,
            request_id,
            request_json,
            request_len,
            on_complete,
            on_event,
            user_data,
            error_out,
        )
    })) {
        Ok(code) => code,
        Err(_) => {
            write_error(error_out, "ffi.internal", "panic in kitx_node_submit", None);
            KITX_INVALID_HANDLE
        }
    }
}

/// cancel：在途 → 0（发出取消请求）；未知/已完成 → 1；无效句柄 ← -1。幂等，不产生回调。
#[no_mangle]
pub unsafe extern "C" fn kitx_node_cancel(handle: *mut KitxNodeHandle, request_id: u64) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        cancel_inner(handle, request_id)
    })) {
        Ok(code) => code,
        Err(_) => KITX_INVALID_HANDLE,
    }
}

/// suspend/resume：M3 最小节点仍未实现真正的挂起，固定返回 3。
#[no_mangle]
pub unsafe extern "C" fn kitx_node_suspend(handle: *mut KitxNodeHandle) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            KITX_INVALID_HANDLE
        } else {
            KITX_UNSUPPORTED
        }
    })) {
        Ok(code) => code,
        Err(_) => KITX_INVALID_HANDLE,
    }
}

/// suspend/resume：M3 最小节点仍未实现真正的挂起，固定返回 3。
#[no_mangle]
pub unsafe extern "C" fn kitx_node_resume(handle: *mut KitxNodeHandle) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            KITX_INVALID_HANDLE
        } else {
            KITX_UNSUPPORTED
        }
    })) {
        Ok(code) => code,
        Err(_) => KITX_INVALID_HANDLE,
    }
}

/// shutdown：停止受理、取消在途；返回后保证不再有回调。0 成功，1 超时/已抑制，-1 无效句柄。
#[no_mangle]
pub unsafe extern "C" fn kitx_node_shutdown(
    handle: *mut KitxNodeHandle,
    timeout_ms: u32,
    error_out: *mut KitxSlice,
) -> i32 {
    clear_error(error_out);
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        shutdown_inner(handle, timeout_ms, error_out)
    })) {
        Ok(code) => code,
        Err(_) => {
            write_error(
                error_out,
                "ffi.internal",
                "panic in kitx_node_shutdown",
                None,
            );
            KITX_INVALID_HANDLE
        }
    }
}

/// destroy：等价 shutdown(0) + 抑制 + 释放；返回后不可再用句柄；不得在回调内同步调用。
#[no_mangle]
pub unsafe extern "C" fn kitx_node_destroy(handle: *mut KitxNodeHandle) {
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe { destroy_inner(handle) }));
}

/// M3 additive：释放该 request_id 已完成回调后保留的 payload 缓冲。
/// 幂等；未知/已释放/已抑制的 id 安全无操作；无效句柄（包括 destroy 之后）不得调用。
#[no_mangle]
pub unsafe extern "C" fn kitx_node_release_completion(
    handle: *mut KitxNodeHandle,
    request_id: u64,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(handle) = unsafe { handle_ref(handle) } {
            let mut state = handle.inner.lock();
            state.retained.remove(&request_id);
        }
    }));
}

/// M3 additive：启动网络 listener（KSH-1 + RemoteService）。必须在 start 之后调用。
#[no_mangle]
pub unsafe extern "C" fn kitx_node_network_start(
    handle: *mut KitxNodeHandle,
    config_json: *const u8,
    config_len: usize,
    out_status: *mut KitxSlice,
    error_out: *mut KitxSlice,
) -> i32 {
    clear_error(error_out);
    clear_status(out_status);
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        network_start_inner(handle, config_json, config_len, out_status, error_out)
    })) {
        Ok(code) => code,
        Err(_) => {
            write_error(
                error_out,
                "ffi.internal",
                "panic in kitx_node_network_start",
                None,
            );
            KITX_INVALID_HANDLE
        }
    }
}

unsafe fn network_start_inner(
    handle: *mut KitxNodeHandle,
    config_json: *const u8,
    config_len: usize,
    out_status: *mut KitxSlice,
    error_out: *mut KitxSlice,
) -> i32 {
    let Some(handle) = handle_ref(handle) else {
        write_error(error_out, "ffi.internal", "handle is null", None);
        return KITX_INVALID_HANDLE;
    };
    if handle.inner.node.state() != NodeState::Ready {
        write_error(
            error_out,
            "lifecycle.not_ready",
            &format!(
                "network_start requires a ready node (state: {})",
                handle.inner.node.state().as_str()
            ),
            None,
        );
        return KITX_REFUSED;
    }
    let mut slot = handle.inner.lock_network();
    if slot.runtime.is_some() || slot.stopping {
        write_error(
            error_out,
            "lifecycle.invalid_state",
            "network listener is already running or stopping",
            None,
        );
        return KITX_REFUSED;
    }
    let bytes = if config_len == 0 {
        &b"{}"[..]
    } else {
        match raw_bytes(config_json, config_len) {
            Ok(bytes) => bytes,
            Err(message) => {
                write_error(error_out, "lifecycle.invalid_config", &message, None);
                return KITX_REFUSED;
            }
        }
    };
    match NetworkRuntime::start_with_resources(
        &handle.inner.node,
        Arc::clone(&handle.inner.local_authorizer),
        bytes,
        handle.inner.allow_test_network,
        Arc::clone(&handle.inner.resources),
    ) {
        Ok(runtime) => {
            let status = runtime.status_json();
            slot.runtime = Some(runtime);
            slot.last_status = Some(status.clone());
            write_status(out_status, &status);
            KITX_OK
        }
        Err(error) => {
            write_error(error_out, error.code, &error.message, None);
            KITX_REFUSED
        }
    }
}

/// M3 additive：停止网络 listener（幂等；未运行时返回当前状态）。
#[no_mangle]
pub unsafe extern "C" fn kitx_node_network_stop(
    handle: *mut KitxNodeHandle,
    timeout_ms: u32,
    out_status: *mut KitxSlice,
    error_out: *mut KitxSlice,
) -> i32 {
    clear_error(error_out);
    clear_status(out_status);
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        network_stop_inner(handle, timeout_ms, out_status, error_out)
    })) {
        Ok(code) => code,
        Err(_) => {
            write_error(
                error_out,
                "ffi.internal",
                "panic in kitx_node_network_stop",
                None,
            );
            KITX_INVALID_HANDLE
        }
    }
}

unsafe fn network_stop_inner(
    handle: *mut KitxNodeHandle,
    timeout_ms: u32,
    out_status: *mut KitxSlice,
    error_out: *mut KitxSlice,
) -> i32 {
    let Some(handle) = handle_ref(handle) else {
        write_error(error_out, "ffi.internal", "handle is null", None);
        return KITX_INVALID_HANDLE;
    };
    let runtime = {
        let mut slot = handle.inner.lock_network();
        if slot.runtime.is_none() {
            let status = slot.last_status.clone().unwrap_or_else(not_started_status);
            write_status(out_status, &status);
            return KITX_OK;
        }
        slot.stopping = true;
        slot.runtime.take()
    };
    // stop 可能阻塞在 listener/refresh 线程；不要在持锁时做，避免 status/start 被卡住。
    let status = match runtime {
        Some(runtime) => runtime.stop(Duration::from_millis(timeout_ms as u64)),
        None => not_started_status(),
    };
    {
        let mut slot = handle.inner.lock_network();
        slot.stopping = false;
        slot.last_status = Some(status.clone());
    }
    write_status(out_status, &status);
    KITX_OK
}

/// M3 additive：读取网络 listener 状态（不启动/不停止）。
#[no_mangle]
pub unsafe extern "C" fn kitx_node_network_status(
    handle: *mut KitxNodeHandle,
    out_status: *mut KitxSlice,
    error_out: *mut KitxSlice,
) -> i32 {
    clear_error(error_out);
    clear_status(out_status);
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        network_status_inner(handle, out_status, error_out)
    })) {
        Ok(code) => code,
        Err(_) => {
            write_error(
                error_out,
                "ffi.internal",
                "panic in kitx_node_network_status",
                None,
            );
            KITX_INVALID_HANDLE
        }
    }
}

unsafe fn network_status_inner(
    handle: *mut KitxNodeHandle,
    out_status: *mut KitxSlice,
    error_out: *mut KitxSlice,
) -> i32 {
    let Some(handle) = handle_ref(handle) else {
        write_error(error_out, "ffi.internal", "handle is null", None);
        return KITX_INVALID_HANDLE;
    };
    let slot = handle.inner.lock_network();
    let status = match &slot.runtime {
        Some(runtime) => runtime.status_json(),
        None => slot.last_status.clone().unwrap_or_else(not_started_status),
    };
    write_status(out_status, &status);
    KITX_OK
}

/// shutdown/destroy 前停止 listener，避免 accept 线程继续接受新会话。
fn stop_network_for_shutdown(inner: &HandleInner, timeout: Duration) {
    let runtime = {
        let mut slot = inner.lock_network();
        slot.runtime.take()
    };
    if let Some(runtime) = runtime {
        let status = runtime.stop(timeout);
        let mut slot = inner.lock_network();
        slot.last_status = Some(status);
    }
}

/// 本 Crate 的上游 M2 节点状态名（诊断/测试用；不是新增 C 符号）。
pub fn node_state_name(handle: *mut KitxNodeHandle) -> Option<&'static str> {
    let handle = unsafe { handle_ref(handle) }?;
    Some(handle.inner.node.state().as_str())
}
