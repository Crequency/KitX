//! C ABI v1 的 Rust 验收用例（M3 已写，**本轮未运行**：轻量阶段禁止 cargo）。
//!
//! 覆盖 abi-v1.md §9 的 1–20 中的核心情形。用例以 C 导出函数为入口，不引用私有状态；
//! 回调把 payload 复制后发送到 mpsc channel，主线程按需 release_completion。

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use kitx_node_ffi::{
    kitx_node_abi_version, kitx_node_cancel, kitx_node_create, kitx_node_destroy,
    kitx_node_release_completion, kitx_node_resume, kitx_node_shutdown, kitx_node_start,
    kitx_node_submit, kitx_node_suspend, KitxNodeHandle, KitxSlice,
};

const GREET_OK: &str =
    r#"{"capability":"kitx.example.greet","major":1,"params":{"name":"Dynesshely"}}"#;
const GREET_MISSING: &str = r#"{"capability":"kitx.example.greet","major":1,"params":{}}"#;
#[cfg(feature = "test-support")]
const SLOW_PING: &str = r#"{"capability":"kitx.test.ffi.slow","major":1,"params":{"tag":"x"}}"#;
#[cfg(feature = "test-support")]
const CAMERA_CAPTURE: &str = r#"{"capability":"kitx.camera.capture","major":1,"params":{}}"#;

#[derive(Debug, Clone)]
struct CompletionEvent {
    request_id: u64,
    ok: i32,
    payload: Vec<u8>,
}

fn empty_slice() -> KitxSlice {
    KitxSlice {
        ptr: ptr::null(),
        len: 0,
    }
}

unsafe fn slice_bytes(slice: &KitxSlice) -> Vec<u8> {
    if slice.ptr.is_null() || slice.len == 0 {
        Vec::new()
    } else {
        std::slice::from_raw_parts(slice.ptr, slice.len).to_vec()
    }
}

fn read_error(slice: &KitxSlice) -> String {
    let bytes = unsafe { slice_bytes(slice) };
    String::from_utf8_lossy(&bytes).into_owned()
}

fn field_text(bytes: &[u8], field: &str) -> String {
    let text = std::str::from_utf8(bytes).expect("payload is utf8 JSON");
    let value = kitx_standard::json::parse_json(text).expect("payload is JSON");
    value
        .lookup(field)
        .and_then(|found| found.as_str())
        .unwrap_or("")
        .to_string()
}

fn error_code_from_text(text: &str) -> String {
    match kitx_standard::json::parse_json(text) {
        Ok(value) => value
            .lookup("code")
            .and_then(|found| found.as_str())
            .unwrap_or("")
            .to_string(),
        Err(_) => String::new(),
    }
}

unsafe extern "C" fn record_callback(
    request_id: u64,
    ok: i32,
    payload: *const u8,
    payload_len: usize,
    user_data: *mut c_void,
) {
    let bytes = if payload_len == 0 || payload.is_null() {
        Vec::new()
    } else {
        std::slice::from_raw_parts(payload, payload_len).to_vec()
    };
    let sender = &*(user_data as *const Sender<CompletionEvent>);
    let _ = sender.send(CompletionEvent {
        request_id,
        ok,
        payload: bytes,
    });
}

struct SubmitOutcome {
    code: i32,
    error: Option<String>,
}

impl SubmitOutcome {
    fn accepted(&self) -> bool {
        self.code == 0
    }

    fn error_code(&self) -> String {
        error_code_from_text(self.error.as_deref().unwrap_or(""))
    }
}

struct Harness {
    handle: *mut KitxNodeHandle,
    sender: Box<Sender<CompletionEvent>>,
    receiver: Receiver<CompletionEvent>,
    destroyed: bool,
}

impl Harness {
    fn new(config: &str) -> Harness {
        let mut handle: *mut KitxNodeHandle = ptr::null_mut();
        let mut error = empty_slice();
        let bytes = config.as_bytes();
        let rc = unsafe { kitx_node_create(bytes.as_ptr(), bytes.len(), &mut handle, &mut error) };
        assert_eq!(rc, 0, "create failed: {}", read_error(&error));
        assert!(!handle.is_null(), "create returned no handle");
        let rc = unsafe { kitx_node_start(handle, &mut error) };
        assert_eq!(rc, 0, "start failed: {}", read_error(&error));
        let (sender, receiver) = mpsc::channel::<CompletionEvent>();
        Harness {
            handle,
            sender: Box::new(sender),
            receiver,
            destroyed: false,
        }
    }

    fn submit(&self, request_id: u64, request_json: &str) -> SubmitOutcome {
        let mut error = empty_slice();
        let bytes = request_json.as_bytes();
        let user_data = &*self.sender as *const Sender<CompletionEvent> as *mut c_void;
        let code = unsafe {
            kitx_node_submit(
                self.handle,
                request_id,
                bytes.as_ptr(),
                bytes.len(),
                Some(record_callback),
                None,
                user_data,
                &mut error,
            )
        };
        SubmitOutcome {
            code,
            error: if code == 0 {
                None
            } else {
                Some(read_error(&error))
            },
        }
    }

    fn submit_bytes(
        &self,
        request_id: u64,
        bytes: &[u8],
        callback: Option<unsafe extern "C" fn(u64, i32, *const u8, usize, *mut c_void)>,
        user_data: *mut c_void,
    ) -> SubmitOutcome {
        let mut error = empty_slice();
        let code = unsafe {
            kitx_node_submit(
                self.handle,
                request_id,
                bytes.as_ptr(),
                bytes.len(),
                callback,
                None,
                user_data,
                &mut error,
            )
        };
        SubmitOutcome {
            code,
            error: if code == 0 {
                None
            } else {
                Some(read_error(&error))
            },
        }
    }

    fn expect_event(&self) -> CompletionEvent {
        self.receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("completion callback within 5s")
    }

    fn no_event(&self, wait: Duration) -> bool {
        self.receiver.recv_timeout(wait).is_err()
    }

    fn cancel(&self, request_id: u64) -> i32 {
        unsafe { kitx_node_cancel(self.handle, request_id) }
    }

    fn release(&self, request_id: u64) {
        unsafe { kitx_node_release_completion(self.handle, request_id) };
    }

    fn shutdown(&self, timeout_ms: u32) -> (i32, String) {
        let mut error = empty_slice();
        let code = unsafe { kitx_node_shutdown(self.handle, timeout_ms, &mut error) };
        (code, read_error(&error))
    }

    fn destroy_now(&mut self) {
        if !self.destroyed {
            unsafe { kitx_node_destroy(self.handle) };
            self.destroyed = true;
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if !self.destroyed {
            unsafe { kitx_node_destroy(self.handle) };
        }
    }
}

#[test]
fn abi_version_is_one() {
    assert_eq!(kitx_node_abi_version(), 1);
}

#[test]
fn create_rejects_invalid_config_without_handle() {
    let mut handle: *mut KitxNodeHandle = std::ptr::dangling_mut::<KitxNodeHandle>();
    let mut error = empty_slice();
    let bad = b"{not json";
    let rc = unsafe { kitx_node_create(bad.as_ptr(), bad.len(), &mut handle, &mut error) };
    assert_ne!(rc, 0);
    assert!(handle.is_null(), "failed create must clear out_handle");
    assert_eq!(
        error_code_from_text(&read_error(&error)),
        "lifecycle.invalid_config"
    );

    let wrong_type = br#"{"testSupport":"yes"}"#;
    let rc = unsafe {
        kitx_node_create(
            wrong_type.as_ptr(),
            wrong_type.len(),
            &mut handle,
            &mut error,
        )
    };
    assert_ne!(rc, 0);
    assert!(handle.is_null());
    assert_eq!(
        error_code_from_text(&read_error(&error)),
        "lifecycle.invalid_config"
    );
}

#[test]
fn start_is_idempotent_and_greet_result_is_exact() {
    let harness = Harness::new("");
    let mut error = empty_slice();
    let rc = unsafe { kitx_node_start(harness.handle, &mut error) };
    assert_eq!(rc, 0, "repeat start is idempotent: {}", read_error(&error));

    let outcome = harness.submit(1, GREET_OK);
    assert!(
        outcome.accepted(),
        "greet submit refused: {:?}",
        outcome.error
    );
    let event = harness.expect_event();
    assert_eq!(event.request_id, 1);
    assert_eq!(event.ok, 1);
    assert_eq!(
        std::str::from_utf8(&event.payload).expect("utf8"),
        r#"{"message":"Hello, Dynesshely!"}"#
    );
    harness.release(event.request_id);
    assert!(harness.no_event(Duration::from_millis(50)));
}

#[test]
fn contract_error_codes_are_forwarded_verbatim() {
    let harness = Harness::new("");

    let outcome = harness.submit(2, GREET_MISSING);
    assert!(outcome.accepted());
    let event = harness.expect_event();
    assert_eq!(event.ok, 0);
    assert_eq!(field_text(&event.payload, "code"), "invalid_argument");
    harness.release(event.request_id);

    let unknown = harness.submit(
        3,
        r#"{"capability":"kitx.example.missing","major":1,"params":{}}"#,
    );
    assert!(unknown.accepted());
    let event = harness.expect_event();
    assert_eq!(event.ok, 0);
    assert_eq!(field_text(&event.payload, "code"), "capability_unavailable");
    harness.release(event.request_id);

    let wrong_major = harness.submit(
        4,
        r#"{"capability":"kitx.example.greet","major":2,"params":{}}"#,
    );
    assert!(wrong_major.accepted());
    let event = harness.expect_event();
    assert_eq!(event.ok, 0);
    assert_eq!(field_text(&event.payload, "code"), "version_not_supported");
    harness.release(event.request_id);
}

#[cfg(feature = "test-support")]
#[test]
fn duplicate_inflight_cancel_and_cooperative_cancel() {
    let harness = Harness::new(r#"{"testSupport":true,"testSlowMs":5000}"#);
    let first = harness.submit(100, SLOW_PING);
    assert!(first.accepted(), "slow submit refused: {:?}", first.error);

    let duplicate = harness.submit(100, SLOW_PING);
    assert!(
        !duplicate.accepted(),
        "duplicate inflight id must be refused"
    );
    assert_eq!(duplicate.error_code(), "protocol.duplicate_request_id");

    assert_eq!(harness.cancel(999), 1, "cancel unknown id -> 1");
    assert_eq!(harness.cancel(100), 0, "cancel in-flight id -> 0");

    let event = harness.expect_event();
    assert_eq!(event.request_id, 100);
    assert_eq!(event.ok, 0);
    assert_eq!(field_text(&event.payload, "code"), "cancelled");
    harness.release(event.request_id);
    wait_until_reusable(&harness, 100);

    assert_eq!(harness.cancel(100), 1, "cancel completed id -> 1");
    assert!(harness.no_event(Duration::from_millis(50)));
}

#[cfg(feature = "test-support")]
#[test]
fn shutdown_zero_suppresses_inflight_callbacks() {
    let harness = Harness::new(r#"{"testSupport":true,"testSlowMs":5000}"#);
    let outcome = harness.submit(11, SLOW_PING);
    assert!(outcome.accepted());

    let (code, error) = harness.shutdown(0);
    assert!(
        code == 0 || code == 1,
        "shutdown(0) returned {code}: {error}"
    );
    if code == 1 {
        assert_eq!(error_code_from_text(&error), "lifecycle.shutdown_timeout");
    }
    assert!(
        harness.no_event(Duration::from_millis(250)),
        "no completion callback may arrive after shutdown returned"
    );
}

#[cfg(feature = "test-support")]
#[test]
fn shutdown_timeout_reports_timeout_and_repeat_shutdown_does_not_hang() {
    fs_guard();
    let harness =
        Harness::new(r#"{"testSupport":true,"testSlowMs":400,"testSlowIgnoreCancel":true}"#);
    let outcome = harness.submit(12, SLOW_PING);
    assert!(outcome.accepted());

    let started = Instant::now();
    let (code, error) = harness.shutdown(5);
    assert_eq!(code, 1, "expected timeout, error was {error}");
    assert_eq!(error_code_from_text(&error), "lifecycle.shutdown_timeout");
    assert!(started.elapsed() < Duration::from_secs(2));

    assert!(
        harness.no_event(Duration::from_millis(100)),
        "no callback allowed after shutdown(timeout) returned"
    );
    // 回归：先前已被抑制后再次 shutdown(timeout>0) 不得再等旧 inflight，必须快速幂等返回 0。
    let repeat_started = Instant::now();
    let (repeat_code, _) = harness.shutdown(50);
    assert_eq!(repeat_code, 0, "repeated shutdown should be idempotent");
    assert!(repeat_started.elapsed() < Duration::from_secs(1));
}

fn fs_guard() {}

#[cfg(feature = "test-support")]
#[test]
fn destroy_without_shutdown_has_no_callbacks_and_suppresses() {
    let mut harness = Harness::new(r#"{"testSupport":true,"testSlowMs":5000}"#);
    let outcome = harness.submit(13, SLOW_PING);
    assert!(outcome.accepted());
    harness.destroy_now();
    assert!(
        harness.no_event(Duration::from_millis(250)),
        "destroy without shutdown must suppress pending callbacks"
    );
}

#[test]
fn suspend_and_resume_return_three_and_node_still_works() {
    let harness = Harness::new("");
    assert_eq!(unsafe { kitx_node_suspend(harness.handle) }, 3);
    assert_eq!(unsafe { kitx_node_resume(harness.handle) }, 3);
    let outcome = harness.submit(14, GREET_OK);
    assert!(outcome.accepted());
    let event = harness.expect_event();
    assert_eq!(event.ok, 1);
    assert_eq!(field_text(&event.payload, "message"), "Hello, Dynesshely!");
    harness.release(event.request_id);
}

fn wait_until_reusable(harness: &Harness, request_id: u64) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        // cancel 在 inflight 移除后返回 1；回调可能还没从 send 后的返回路径退出。
        if harness.cancel(request_id) == 1 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "request {request_id} still in flight after 2s"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_until_flag(flag: &AtomicBool, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !flag.load(Ordering::Acquire) {
        assert!(
            Instant::now() < deadline,
            "{label} did not finish within 2s"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

struct ReentrantContext {
    handle: *mut KitxNodeHandle,
    sender: Sender<CompletionEvent>,
    cancel_result: AtomicI32,
    finished: AtomicBool,
}

unsafe extern "C" fn reentrant_callback(
    request_id: u64,
    ok: i32,
    payload: *const u8,
    payload_len: usize,
    user_data: *mut c_void,
) {
    let context = &*(user_data as *const ReentrantContext);
    // 回归 ABI：回调不持锁，回调内 cancel 不阻塞/不死锁；此时已完成 -> 1。
    let code = kitx_node_cancel(context.handle, request_id);
    context.cancel_result.store(code, Ordering::SeqCst);
    let bytes = if payload_len == 0 {
        Vec::new()
    } else {
        std::slice::from_raw_parts(payload, payload_len).to_vec()
    };
    let _ = context.sender.send(CompletionEvent {
        request_id,
        ok,
        payload: bytes,
    });
    context.finished.store(true, Ordering::Release);
}

#[test]
fn cancel_from_inside_completion_callback_does_not_deadlock() {
    let harness = Harness::new("");
    let (sender, receiver) = mpsc::channel::<CompletionEvent>();
    let context = Box::new(ReentrantContext {
        handle: harness.handle,
        sender,
        cancel_result: AtomicI32::new(-99),
        finished: AtomicBool::new(false),
    });
    let context_pointer = Box::into_raw(context);
    let outcome = harness.submit_bytes(
        15,
        GREET_OK.as_bytes(),
        Some(reentrant_callback),
        context_pointer as *mut c_void,
    );
    assert!(outcome.accepted());
    let event = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("callback must return (no deadlock) within 5s");
    assert_eq!(event.ok, 1);
    let cancel_code = unsafe { (*context_pointer).cancel_result.load(Ordering::SeqCst) };
    assert!(
        cancel_code == 0 || cancel_code == 1,
        "cancel inside callback returned {cancel_code}"
    );
    unsafe {
        wait_until_flag(&(*context_pointer).finished, "reentrant callback");
    }
    unsafe { drop(Box::from_raw(context_pointer)) };
    harness.release(event.request_id);
}

#[test]
fn malformed_submit_is_refused_without_a_callback() {
    let harness = Harness::new("");
    let invalid_utf8: [u8; 2] = [0xff, 0xfe];
    let user_data = &*harness.sender as *const Sender<CompletionEvent> as *mut c_void;
    let outcome = harness.submit_bytes(16, &invalid_utf8, Some(record_callback), user_data);
    assert_ne!(outcome.code, 0);
    assert_eq!(outcome.error_code(), "protocol.invalid_request");
    assert!(harness.no_event(Duration::from_millis(50)));

    let invalid_json = harness.submit(17, "{");
    assert_ne!(invalid_json.code, 0);
    assert_eq!(invalid_json.error_code(), "protocol.invalid_request");

    let missing_params = harness.submit(18, r#"{"capability":"kitx.example.greet","major":1}"#);
    assert_ne!(missing_params.code, 0);
    assert_eq!(missing_params.error_code(), "protocol.invalid_request");

    let at_major = harness.submit(
        19,
        r#"{"capability":"kitx.example.greet@1","major":1,"params":{"name":"x"}}"#,
    );
    assert_ne!(at_major.code, 0);
    assert_eq!(at_major.error_code(), "protocol.invalid_request");
    assert!(harness.no_event(Duration::from_millis(50)));
}

struct RetainedContext {
    sender: Sender<(u64, i32, usize)>,
    address: AtomicUsize,
    length: AtomicUsize,
    finished: AtomicBool,
}

unsafe extern "C" fn retained_callback(
    request_id: u64,
    ok: i32,
    payload: *const u8,
    payload_len: usize,
    user_data: *mut c_void,
) {
    let context = &*(user_data as *const RetainedContext);
    context.address.store(payload as usize, Ordering::SeqCst);
    context.length.store(payload_len, Ordering::SeqCst);
    // 这里不复制：主线程会在回调返回之后、release 之前读取此指针（验证 M3 retained 语义）。
    let _ = context.sender.send((request_id, ok, payload_len));
    context.finished.store(true, Ordering::Release);
}

#[test]
fn payload_survives_callback_return_until_release_and_release_is_idempotent() {
    let harness = Harness::new("");
    let (sender, receiver) = mpsc::channel::<(u64, i32, usize)>();
    let context = Box::new(RetainedContext {
        sender,
        address: AtomicUsize::new(0),
        length: AtomicUsize::new(0),
        finished: AtomicBool::new(false),
    });
    let context_pointer = Box::into_raw(context);
    let outcome = harness.submit_bytes(
        20,
        GREET_OK.as_bytes(),
        Some(retained_callback),
        context_pointer as *mut c_void,
    );
    assert!(outcome.accepted());
    let (request_id, ok, length) = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("callback within 5s");
    assert_eq!(request_id, 20);
    assert_eq!(ok, 1);
    let address = unsafe { (*context_pointer).address.load(Ordering::SeqCst) };
    assert_ne!(address, 0);
    assert_eq!(length, unsafe {
        (*context_pointer).length.load(Ordering::SeqCst)
    });
    // 回调已返回（它只发了 channel 消息）；payload 仍有效直到显式 release。
    let bytes = unsafe { std::slice::from_raw_parts(address as *const u8, length) };
    assert_eq!(
        std::str::from_utf8(bytes).expect("utf8"),
        r#"{"message":"Hello, Dynesshely!"}"#
    );
    unsafe {
        wait_until_flag(&(*context_pointer).finished, "retained callback");
    }
    harness.release(20);
    harness.release(20); // idempotent
    harness.release(9999); // unknown id -> safe no-op
    unsafe { drop(Box::from_raw(context_pointer)) };
    // 等回调线程从 callback 返回并清 inflight（消息先到不代表 callback 已返回）。
    wait_until_reusable(&harness, 20);

    // release 之后同 id 可复用。
    let again = harness.submit(20, GREET_OK);
    assert!(again.accepted());
    let event = harness.expect_event();
    assert_eq!(event.request_id, 20);
    assert_eq!(event.ok, 1);
    harness.release(20);
}

#[test]
fn resubmitting_the_same_id_implicitly_replaces_the_retained_payload() {
    let harness = Harness::new("");
    let first = harness.submit(21, GREET_OK);
    assert!(first.accepted());
    let first_event = harness.expect_event();
    assert_eq!(first_event.ok, 1);
    wait_until_reusable(&harness, 21);
    // 故意不 release；同 id 再次 submit 隐式释放旧 retained payload。
    let second = harness.submit(21, GREET_OK);
    assert!(second.accepted());
    let second_event = harness.expect_event();
    assert_eq!(second_event.ok, 1);
    assert_eq!(
        field_text(&second_event.payload, "message"),
        "Hello, Dynesshely!"
    );
    harness.release(21);
}

#[cfg(feature = "test-support")]
#[test]
fn test_support_camera_provider_returns_a_valid_resource_ref() {
    let harness = Harness::new(r#"{"testSupport":true,"testSlowMs":0}"#);
    let outcome = harness.submit(22, CAMERA_CAPTURE);
    assert!(
        outcome.accepted(),
        "camera submit refused: {:?}",
        outcome.error
    );
    let event = harness.expect_event();
    assert_eq!(event.ok, 1);
    let text = std::str::from_utf8(&event.payload).expect("utf8");
    let value = kitx_standard::json::parse_json(text).expect("json");
    let photo = value.lookup("photo").expect("photo field");
    let digest = photo
        .lookup("digest")
        .and_then(|found| found.as_str())
        .unwrap_or("")
        .to_string();
    let size = photo
        .lookup("size")
        .and_then(|found| found.as_str())
        .unwrap_or("")
        .to_string();
    let media = photo
        .lookup("mediaType")
        .and_then(|found| found.as_str())
        .unwrap_or("")
        .to_string();
    assert_eq!(media, "image/png");
    // 与 src/embedded.rs::synthetic_photo_bytes(0) 一致（本 harness 的第一次相机调用）。
    let mut bytes: Vec<u8> = Vec::new();
    bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    bytes.extend_from_slice(b"kitx-simulated-camera-photo-0");
    for index in 0..128u64 {
        bytes.push(((0u32).wrapping_mul(31).wrapping_add(index as u32) & 0xff) as u8);
    }
    let expected = format!("sha256:{}", kitx_standard::sha256::sha256_hex(&bytes));
    assert_eq!(digest, expected);
    assert_eq!(size, bytes.len().to_string());
    assert_eq!(photo.lookup("revision").and_then(|v| v.as_str()), Some("1"));
    harness.release(event.request_id);
}
