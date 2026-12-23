//! 内嵌的最小 Node（M2 Kernel + 轻量 Provider），供 C ABI v1 的 create/start 使用。
//!
//! - **不依赖文件系统标准目录**：契约文档用 `include_str!` 内嵌（读取仓库现有 standard/samples/contracts，
//!   不改 standard/**）；test-only 相机契约是对 runtime/remote/src/scenario.rs 同名契约的副本（见下）。
//! - 不经过 `kitx-provider-runtime` / KXP manifest（那条路径需要 `Standard` 目录）；这里为了移动端
//!   无文件系统可用，直接实现 `kitx_kernel::Provider`。Kernel 仍按同一契约做 KTM 校验/路由/额度/取消。
//! - 默认 authorizer **不是 AllowAll**：ABI v1 用例需要的 greet/system.info 没有 permissions，装
//!   `DenyUnlessNoPermissions` 恰好放行这些无权限契约，任何声明 permissions 的契约默认拒绝。
//! - test-only 的慢调用/模拟相机与 `AllowAllAuthorizer` 只在显式 Cargo feature `test-support` 下编译；
//!   config 的 `testSupport=true` 在该 feature 未启用时会被判 `lifecycle.invalid_config`（见 config.rs）。

#[cfg(feature = "test-support")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
#[cfg(feature = "test-support")]
use std::time::{Duration, Instant};

#[cfg(feature = "test-support")]
use kitx_kernel::AllowAllAuthorizer;
#[cfg(feature = "test-support")]
use kitx_kernel::ControlWait;
use kitx_kernel::{
    CapabilityClaim, ContractEntry, DenyUnlessNoPermissions, ErrorCode, JsonValue, Kernel,
    KernelError, Principal, Provider, ProviderCall, ProviderDescriptor,
};
use kitx_node::{Node, NodeConfig};
use kitx_remote::ResourceBytes;
use kitx_standard::json::Number;

#[cfg(feature = "test-support")]
use kitx_governance::ResourceOwner;
#[cfg(feature = "test-support")]
use kitx_remote::resource_ref_to_json;

use crate::config::FfiConfig;

/// 内嵌 greet 契约（仓库 standard/samples/contracts 原文，只读引用）。
const GREET_CONTRACT_JSON: &str =
    include_str!("../../../standard/samples/contracts/kitx.example.greet@1.contract.json");
/// 内嵌 system.info 契约（同上）。
const SYSTEM_INFO_CONTRACT_JSON: &str =
    include_str!("../../../standard/samples/contracts/kitx.system.info@1.contract.json");

/// 慢调用 test-only 契约的摘要前文档（digest 在运行时用 KCJ document_digest 注入）。
#[cfg(feature = "test-support")]
const SLOW_CONTRACT_WITHOUT_DIGEST: &str = r###"{
  "schema": "kitx.capability-contract/1",
  "capability": "kitx.test.ffi.slow",
  "major": 1,
  "minor": 0,
  "status": "draft",
  "summary": "FFI test-only cooperative wait used by ABI cancel/shutdown cases",
  "description": "Test-only capability for runtime/ffi ABI v1 tests: waits a fixed configured number of milliseconds, observing cooperative cancellation and the invocation deadline.",
  "request": {
    "kind": "record",
    "closed": true,
    "fields": [
      {
        "name": "tag",
        "required": true,
        "type": { "kind": "primitive", "name": "String", "constraints": { "minLength": 1, "maxLength": 32 } },
        "description": "Caller-chosen label; ignored by the simulated wait."
      }
    ]
  },
  "response": {
    "kind": "record",
    "closed": true,
    "fields": [
      {
        "name": "waitedMs",
        "required": true,
        "type": { "kind": "primitive", "name": "UInt32" },
        "description": "Configured wait in milliseconds."
      }
    ]
  },
  "errors": ["invalid_argument", "execution_failed"],
  "semantics": {
    "effects": "pure",
    "idempotency": "natural",
    "cancellation": "cooperative",
    "concurrency": "any",
    "approval": "never",
    "cost": "free",
    "deterministic": true,
    "defaultDeadlineMs": 30000,
    "maxDeadlineMs": 60000
  },
  "permissions": [],
  "resources": [],
  "examples": [
    { "name": "wait-returns", "request": { "tag": "sample" }, "response": { "waitedMs": 50 } },
    {
      "name": "wait-fails",
      "request": { "tag": "sample" },
      "error": { "code": "execution_failed", "layer": "contract", "retryable": false, "message": "simulated wait failed" }
    }
  ]
}"###;

/// test-only 模拟相机契约（与 `runtime/remote/src/scenario.rs` 的 CAMERA_CONTRACT_WITHOUT_DIGEST 对齐；
/// 注意 `facing` 是可选项，KTM 要求 required=false 的字段 type 必须包一层 optional）。
/// 只有启用 Cargo feature `test-support`（且 `config.testSupport=true`）才注册；digest 由 KCJ runtime 注入。
#[cfg(feature = "test-support")]
const CAMERA_CONTRACT_WITHOUT_DIGEST: &str = r###"{
  "schema": "kitx.capability-contract/1",
  "capability": "kitx.camera.capture",
  "major": 1,
  "minor": 0,
  "status": "draft",
  "summary": "模拟相机拍摄一张照片并返回 ResourceRef",
  "description": "M3 远程调用验收用 test-only 契约：模拟相机 provider 产出不可变 image/png 资源（合成占位字节，只用于协议与摘要校验）。",
  "request": {
    "kind": "record",
    "closed": true,
    "fields": [
      {
        "name": "facing",
        "required": false,
        "type": { "kind": "optional", "inner": { "kind": "enum", "values": ["back", "front"] } },
        "description": "可选镜头方向；缺省 back"
      }
    ]
  },
  "response": {
    "kind": "record",
    "closed": true,
    "fields": [
      {
        "name": "photo",
        "required": true,
        "type": {
          "kind": "resourceRef",
          "constraints": { "mediaType": "image/*", "immutable": true }
        },
        "description": "拍摄结果：owner 为本机、不可变、带 digest 与 size"
      }
    ]
  },
  "errors": ["invalid_argument", "execution_failed"],
  "semantics": {
    "effects": "external",
    "idempotency": "none",
    "cancellation": "cooperative",
    "concurrency": "any",
    "approval": "never",
    "cost": "free",
    "deterministic": false,
    "defaultDeadlineMs": 10000,
    "maxDeadlineMs": 60000
  },
  "permissions": [
    { "scope": "camera.capture", "resource": "device:camera", "reason": "使用相机拍照" }
  ],
  "resources": [
    { "role": "produces", "kind": "image", "mediaType": "image/*", "immutable": true, "ttlMs": 600000 }
  ],
  "examples": [
    {
      "name": "capture-photo",
      "request": {},
      "response": {
        "photo": {
          "owner": { "account": "acct-demo", "device": "dev-demo" },
          "fileId": "9f1c2d3e-4b5a-4c6d-8e7f-001122334455",
          "revision": "1",
          "digest": "sha256:6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b",
          "size": "32",
          "mediaType": "image/png",
          "immutable": true,
          "uploadedAt": "2026-12-18T00:00:00Z"
        }
      }
    },
    {
      "name": "camera-unavailable",
      "request": {},
      "error": { "code": "execution_failed", "layer": "provider", "retryable": true, "message": "simulated camera is not available" }
    }
  ]
}"###;

/// `kitx.camera.capture` test-only capability id（mock 相机）。
#[cfg(feature = "test-support")]
pub const CAMERA_CAPABILITY: &str = "kitx.camera.capture";
#[cfg(feature = "test-support")]
pub const CAMERA_PROVIDER_ID: &str = "kitx.sim.camera";
#[cfg(feature = "test-support")]
pub const CAMERA_PROVIDER_VERSION: &str = "0.1.0-m3";
/// `kitx.test.ffi.slow` test-only capability id（取消/关闭测试）。
#[cfg(feature = "test-support")]
pub const SLOW_CAPABILITY: &str = "kitx.test.ffi.slow";

/// Build 阶段错误：code 只会是 ABI 非契约命名空间（lifecycle.invalid_config / ffi.internal）。
#[derive(Clone, Debug)]
pub struct BuildError {
    pub code: &'static str,
    pub message: String,
}

impl BuildError {
    fn config(message: impl Into<String>) -> Self {
        Self {
            code: "lifecycle.invalid_config",
            message: message.into(),
        }
    }
    fn internal(message: impl Into<String>) -> Self {
        Self {
            code: "ffi.internal",
            message: message.into(),
        }
    }
}

/// 按 FfiConfig 构造一个未 start 的内嵌 Node（Node state = Created）。
///
/// 兼容入口：使用新建的 `ResourceBytes`（test-support 相机也不共享给外层）。
/// 需要远程 camera→ResourceRef→download 的 FFI 路径用 `build_node_with_resources` 注入共享存储。
pub fn build_node(config: &FfiConfig) -> Result<Node, BuildError> {
    build_node_with_resources(config, Arc::new(ResourceBytes::new()))
}

/// 与 `build_node` 相同，但把 `ResourceBytes` 共享给内嵌 test-only 模拟相机；
/// 网络启动（`NetworkRuntime::start_with_resources`）必须传入同一个 Arc，
/// 否则 capture 返回的 ResourceRef 会找不到 bytes。
pub fn build_node_with_resources(
    config: &FfiConfig,
    resources: Arc<ResourceBytes>,
) -> Result<Node, BuildError> {
    let _ = &resources;
    let instance_id = config
        .instance_id
        .clone()
        .unwrap_or_else(kitx_node::ulid::new_instance_id);
    let kernel = Kernel::new(instance_id.clone());

    // 契约：先注册，再 provider（Kernel 注册 provider 时校验 digest）。
    let greet_digest: Option<String> = if config.providers.greet {
        let document = parse_embedded("greet", GREET_CONTRACT_JSON)?;
        let entry = register_contract(&kernel, "greet", document)?;
        Some(entry.digest.clone())
    } else {
        None
    };
    let system_digest: Option<String> = if config.providers.system_info {
        let document = parse_embedded("system.info", SYSTEM_INFO_CONTRACT_JSON)?;
        let entry = register_contract(&kernel, "system.info", document)?;
        Some(entry.digest.clone())
    } else {
        None
    };
    if config.test_support {
        #[cfg(feature = "test-support")]
        {
            // test-only：允许带 permissions 的模拟相机契约；发布构建不应启用 test-support。
            kernel.set_authorizer(Arc::new(AllowAllAuthorizer));
        }
        #[cfg(not(feature = "test-support"))]
        {
            return Err(BuildError::config(
                "config.testSupport is unavailable: this build was compiled without the 'test-support' Cargo feature",
            ));
        }
    } else {
        kernel.set_authorizer(Arc::new(DenyUnlessNoPermissions));
    }

    if let Some(digest) = &greet_digest {
        let provider = GreetProvider::new(digest);
        kernel
            .register_provider(Arc::new(provider))
            .map_err(|error| {
                BuildError::internal(format!(
                    "embedded greet provider rejected: {}",
                    error.message()
                ))
            })?;
    }
    if let Some(digest) = &system_digest {
        let provider = SystemInfoProvider::new(digest);
        kernel
            .register_provider(Arc::new(provider))
            .map_err(|error| {
                BuildError::internal(format!(
                    "embedded system.info provider rejected: {}",
                    error.message()
                ))
            })?;
    }
    #[cfg(feature = "test-support")]
    register_test_support(&kernel, config, &resources)?;

    let mut node_config = NodeConfig::default();
    node_config.instance_id = instance_id;
    node_config.node_version = config
        .node_version
        .clone()
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    node_config.isolated_test_identity = config.isolated_test_identity;
    if let Some(value) = &config.principal {
        let principal = Principal::from_json(value).map_err(|error| {
            BuildError::config(format!(
                "config.principal is not a valid principal: {}",
                error.message()
            ))
        })?;
        node_config.default_principal = principal.to_json();
    }
    Ok(Node::new(Arc::new(kernel), node_config))
}

/// test-support feature 专用：注册慢调用/模拟相机契约与 provider。
#[cfg(feature = "test-support")]
fn register_test_support(
    kernel: &Kernel,
    config: &FfiConfig,
    resources: &Arc<ResourceBytes>,
) -> Result<(), BuildError> {
    let slow_digest: Option<String> = if config.providers.test_slow {
        let document = parse_embedded("test.ffi.slow", SLOW_CONTRACT_WITHOUT_DIGEST)?;
        let document = stamp_digest(document, "test.ffi.slow")?;
        let entry = register_contract(kernel, "test.ffi.slow", document)?;
        Some(entry.digest.clone())
    } else {
        None
    };
    let camera_digest: Option<String> = if config.providers.test_camera {
        let document = parse_embedded("camera.capture", CAMERA_CONTRACT_WITHOUT_DIGEST)?;
        let document = stamp_digest(document, "camera.capture")?;
        let entry = register_contract(kernel, "camera.capture", document)?;
        Some(entry.digest.clone())
    } else {
        None
    };

    if let Some(digest) = &slow_digest {
        let provider = SlowProvider::new(
            digest,
            Duration::from_millis(config.test_slow_ms),
            config.test_slow_ignore_cancel,
        );
        kernel
            .register_provider(Arc::new(provider))
            .map_err(|error| {
                BuildError::internal(format!(
                    "embedded slow test provider rejected: {}",
                    error.message()
                ))
            })?;
    }
    if let Some(digest) = &camera_digest {
        let provider = CameraProvider::new(digest, Arc::clone(resources));
        kernel
            .register_provider(Arc::new(provider))
            .map_err(|error| {
                BuildError::internal(format!(
                    "embedded camera test provider rejected: {}",
                    error.message()
                ))
            })?;
    }
    Ok(())
}

fn parse_embedded(label: &str, text: &str) -> Result<JsonValue, BuildError> {
    kitx_standard::json::parse_json(text).map_err(|error| {
        BuildError::internal(format!(
            "embedded {label} contract is not valid JSON: {error:?}"
        ))
    })
}

#[cfg(feature = "test-support")]
fn stamp_digest(mut document: JsonValue, label: &str) -> Result<JsonValue, BuildError> {
    let digest = kitx_standard::kcj::document_digest(&document).map_err(|error| {
        BuildError::internal(format!(
            "embedded {label} contract digest failed: {}",
            error.message
        ))
    })?;
    match &mut document {
        JsonValue::Object(pairs) => {
            pairs.retain(|(key, _)| key != "digest");
            pairs.push(("digest".to_string(), JsonValue::String(digest)));
        }
        _ => {
            return Err(BuildError::internal(format!(
                "embedded {label} contract must be an object"
            )))
        }
    }
    Ok(document)
}

fn register_contract(
    kernel: &Kernel,
    label: &str,
    document: JsonValue,
) -> Result<ContractEntry, BuildError> {
    kernel.register_contract(document).map_err(|error| {
        BuildError::internal(format!(
            "embedded {label} contract rejected: {}",
            error.message()
        ))
    })
}

fn uint(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn host_os() -> Option<&'static str> {
    match std::env::consts::OS {
        "windows" => Some("windows"),
        "linux" => Some("linux"),
        "macos" => Some("macos"),
        "android" => Some("android"),
        "ios" => Some("ios"),
        _ => None,
    }
}

fn host_arch() -> Option<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Some("x86_64"),
        "aarch64" => Some("aarch64"),
        "x86" => Some("x86"),
        "arm" => Some("armv7"),
        _ => None,
    }
}

fn unsupported_os_error() -> KernelError {
    KernelError::new(
        ErrorCode::EXECUTION_FAILED,
        "the current operating system is not supported by kitx.system.info@1",
    )
}

fn unsupported_arch_error() -> KernelError {
    KernelError::new(
        ErrorCode::EXECUTION_FAILED,
        "the current CPU architecture is not supported by kitx.system.info@1",
    )
}

/// 内嵌 `kitx.example.greet@1`：行为与 M2 的 hello-kitx provider 一致（`Hello, {name}!`）。
#[derive(Clone, Debug)]
pub struct GreetProvider {
    descriptor: ProviderDescriptor,
}

impl GreetProvider {
    pub fn new(contract_digest: &str) -> Self {
        Self {
            descriptor: ProviderDescriptor::new(
                "kitx.ffi.greet",
                env!("CARGO_PKG_VERSION"),
                vec![CapabilityClaim::new(
                    "kitx.example.greet",
                    1,
                    contract_digest,
                )],
            ),
        }
    }
}

impl Provider for GreetProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        self.descriptor.clone()
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, KernelError> {
        if call.control.is_cancel_requested() {
            return Err(KernelError::new(
                ErrorCode::CANCELLED,
                "invocation was cancelled before completion",
            ));
        }
        let name = call
            .input()
            .lookup("name")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .unwrap_or("");
        if name.is_empty() {
            return Err(KernelError::new(
                ErrorCode::INVALID_ARGUMENT,
                "name must not be empty after trimming whitespace",
            )
            .with_reason("constraint_violation"));
        }
        let message = format!("Hello, {}!", name);
        Ok(JsonValue::Object(vec![(
            "message".to_string(),
            JsonValue::String(message),
        )]))
    }
}

/// 内嵌 `kitx.system.info@1`：与 M2 内建 provider 的响应字段一致（不读文件/网络/用户名）。
#[derive(Clone, Debug)]
pub struct SystemInfoProvider {
    descriptor: ProviderDescriptor,
}

impl SystemInfoProvider {
    pub fn new(contract_digest: &str) -> Self {
        Self {
            descriptor: ProviderDescriptor::new(
                "kitx.ffi.system",
                env!("CARGO_PKG_VERSION"),
                vec![CapabilityClaim::new("kitx.system.info", 1, contract_digest)],
            ),
        }
    }
}

impl Provider for SystemInfoProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        self.descriptor.clone()
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, KernelError> {
        if call.control.is_cancel_requested() {
            return Err(KernelError::new(
                ErrorCode::CANCELLED,
                "invocation was cancelled before completion",
            ));
        }
        let include_process = call
            .input()
            .lookup("includeProcess")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let os = host_os().ok_or_else(unsupported_os_error)?;
        let arch = host_arch().ok_or_else(unsupported_arch_error)?;
        let cpu_count = std::thread::available_parallelism()
            .map(|parallelism| parallelism.get() as u64)
            .unwrap_or(1)
            .max(1);
        let pointer_width_bits = usize::BITS as u64;
        let byte_order = if cfg!(target_endian = "little") {
            "little"
        } else {
            "big"
        };
        let mut fields = vec![
            ("os".to_string(), JsonValue::String(os.to_string())),
            ("arch".to_string(), JsonValue::String(arch.to_string())),
            ("cpuCount".to_string(), uint(cpu_count)),
            ("pointerWidthBits".to_string(), uint(pointer_width_bits)),
            (
                "byteOrder".to_string(),
                JsonValue::String(byte_order.to_string()),
            ),
        ];
        if include_process {
            fields.push(("processId".to_string(), uint(std::process::id() as u64)));
        }
        Ok(JsonValue::Object(fields))
    }
}

/// 内嵌 test-only 慢调用：等待固定时间，协作观察取消与 deadline。
#[cfg(feature = "test-support")]
#[derive(Clone, Debug)]
pub struct SlowProvider {
    descriptor: ProviderDescriptor,
    wait: Duration,
    wait_ms: u64,
    ignore_cancel: bool,
}

#[cfg(feature = "test-support")]
impl SlowProvider {
    pub fn new(contract_digest: &str, wait: Duration, ignore_cancel: bool) -> Self {
        let wait_ms = wait.as_millis() as u64;
        Self {
            descriptor: ProviderDescriptor::new(
                "kitx.ffi.test.slow",
                env!("CARGO_PKG_VERSION"),
                vec![CapabilityClaim::new(SLOW_CAPABILITY, 1, contract_digest)],
            )
            .with_test_only(true),
            wait,
            wait_ms,
            ignore_cancel,
        }
    }
}

#[cfg(feature = "test-support")]
impl Provider for SlowProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        self.descriptor.clone()
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, KernelError> {
        if self.ignore_cancel {
            // test-only：忽略协作取消（用于 shutdown(timeout) 必须超时的用例）。
            std::thread::sleep(self.wait);
            return Ok(JsonValue::Object(vec![(
                "waitedMs".to_string(),
                uint(self.wait_ms),
            )]));
        }
        let started = Instant::now();
        loop {
            if call.control.is_cancel_requested() {
                return Err(KernelError::new(
                    ErrorCode::CANCELLED,
                    "simulated slow invocation was cancelled",
                ));
            }
            if call.control.deadline_exceeded() {
                return Err(KernelError::new(
                    ErrorCode::TIMED_OUT,
                    "simulated slow invocation exceeded its deadline",
                ));
            }
            let elapsed = started.elapsed();
            if elapsed >= self.wait {
                break;
            }
            match call.control.wait_timeout(self.wait - elapsed) {
                ControlWait::Cancelled => {
                    return Err(KernelError::new(
                        ErrorCode::CANCELLED,
                        "simulated slow invocation was cancelled",
                    ));
                }
                ControlWait::DeadlineExceeded => {
                    return Err(KernelError::new(
                        ErrorCode::TIMED_OUT,
                        "simulated slow invocation exceeded its deadline",
                    ));
                }
                ControlWait::Finished => break,
                ControlWait::TimedOut => break,
            }
        }
        Ok(JsonValue::Object(vec![(
            "waitedMs".to_string(),
            uint(self.wait_ms),
        )]))
    }
}

/// 内嵌 test-only 模拟相机：每次调用向共享 `ResourceBytes` publish_bytes，输出新的不可变 ResourceRef。
///
/// 字节是 `runtime/remote/src/scenario.rs::synthetic_photo_bytes` 的合成占位字节（不是可解码 PNG），
/// digest/大小由 ResourceBytes 计算；FFI 网络启动必须共享同一 Arc，远程 ResourceService 才能读取。
/// 不接真实相机/真实照片存储（真实硬件另验）。
#[cfg(feature = "test-support")]
pub struct CameraProvider {
    descriptor: ProviderDescriptor,
    next_photo: AtomicU64,
    resources: Arc<ResourceBytes>,
}

#[cfg(feature = "test-support")]
impl CameraProvider {
    pub fn new(contract_digest: &str, resources: Arc<ResourceBytes>) -> Self {
        Self {
            descriptor: ProviderDescriptor::new(
                CAMERA_PROVIDER_ID,
                CAMERA_PROVIDER_VERSION,
                vec![CapabilityClaim::new(CAMERA_CAPABILITY, 1, contract_digest)],
            )
            .with_test_only(true),
            next_photo: AtomicU64::new(0),
            resources,
        }
    }
}

#[cfg(feature = "test-support")]
impl Provider for CameraProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        self.descriptor.clone()
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, KernelError> {
        if call.control.is_cancel_requested() {
            return Err(KernelError::new(
                ErrorCode::CANCELLED,
                "simulated camera was cancelled before capture completed",
            ));
        }
        let sequence = self.next_photo.fetch_add(1, Ordering::SeqCst);
        let bytes = synthetic_photo_bytes(sequence);
        let now_ms = kitx_node::ulid::now_unix_ms() as i64;
        let owner = ResourceOwner::new("acct-photo", "dev-phone-sim");
        // WP3：发布到共享 ResourceBytes（同一 Arc 交给 RemoteService）；bytes/digest 可被远程 read。
        let reference = self
            .resources
            .publish_bytes(
                owner,
                photo_file_id(sequence),
                1,
                "image/png",
                &bytes,
                now_ms,
                Some(600_000),
            )
            .map_err(remote_error_to_kernel)?;
        Ok(JsonValue::Object(vec![(
            "photo".to_string(),
            resource_ref_to_json(&reference),
        )]))
    }
}

#[cfg(feature = "test-support")]
fn remote_error_to_kernel(error: kitx_remote::RemoteError) -> KernelError {
    let mut converted = KernelError::new(error.code, error.message.clone());
    if let Some(details) = &error.details {
        converted = converted.with_details(details.clone());
    }
    converted
}

#[cfg(feature = "test-support")]
fn synthetic_photo_bytes(sequence: u64) -> Vec<u8> {
    let mut bytes: Vec<u8> = Vec::new();
    bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    bytes.extend_from_slice(format!("kitx-simulated-camera-photo-{sequence}").as_bytes());
    for index in 0..128u64 {
        bytes.push(
            ((sequence as u32)
                .wrapping_mul(31)
                .wrapping_add(index as u32)
                & 0xff) as u8,
        );
    }
    bytes
}

#[cfg(feature = "test-support")]
fn photo_file_id(sequence: u64) -> String {
    let hash = kitx_standard::sha256::sha256_hex(
        format!("kitx-sim-photo|dev-phone-sim|{sequence}").as_bytes(),
    );
    format!(
        "{}-{}-{}-{}-{}",
        &hash[0..8],
        &hash[8..12],
        &hash[12..16],
        &hash[16..20],
        &hash[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "test-support")]
    #[test]
    fn embedded_contracts_stamp_and_register_for_test_support() {
        let mut config = FfiConfig::default();
        config.test_support = true;
        config.providers.test_slow = true;
        config.providers.test_camera = true;
        let node = build_node(&config).expect("embedded node builds with all contracts");
        assert_eq!(node.kernel().contract_count(), 4);
    }

    #[test]
    fn default_config_has_only_greet_and_system_info() {
        let node = build_node(&FfiConfig::default()).expect("embedded node builds");
        assert_eq!(node.kernel().contract_count(), 2);
    }
}
