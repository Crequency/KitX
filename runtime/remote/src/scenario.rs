//! 「电脑调用手机拍照并保存」的最小内存场景（不要求真机）。
//!
//! 流程：
//! 1. 手机 Node 注册 test-only 契约 `kitx.camera.capture@1` 与 SimulatedCamera provider；
//!    手机 governance GrantStore 给「电脑设备」授予相机能力与资源读取能力。
//! 2. 发现目录（来自手机 Kernel catalogue 的广告）→ 路由到手机。
//! 3. 电脑 `RemoteClient::call` → 签名信封（session/transcript/nonce/deadline）→
//!    手机 RemoteService 校验 → Kernel 执行 → 返回 photo ResourceRef（含 digest/size）。
//! 4. 电脑分块读取 ResourceRef（每帧签名+授权）→ 完整 SHA-256/size 校验 → 保存。
//!
//! 时间：场景创建时取一次系统时钟（与 governance Kernel 适配器内部 now_unix_ms() 对齐），
//! 之后每个入站/出站调用都显式传入该 now_ms；不联网、不依赖 m3-session 的实际加密。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use kitx_governance::kernel_adapter::GovernanceAuthorizer;
use kitx_governance::{
    Authorizer as GovernanceEngine, Constraints, Grant, GrantStore, ResourceKind, ResourceOwner,
    ResourcePattern, ResourceRef,
};
use kitx_kernel::{
    CapabilityClaim, Kernel, KernelError, Provider, ProviderCall, ProviderDescriptor,
};
use kitx_standard::json::{parse_json, JsonValue};

use crate::client::{CallRequest, RemoteClient};
use crate::directory::{RemoteDirectory, Route, RouteQuery};
use crate::envelope::{sign_call, RemoteBudget, RemoteCall, RemoteResult, REMOTE_PROTOCOL_VERSION};
use crate::error::RemoteError;
use crate::identity_bridge::SessionTrustCheck;
use crate::replay::nonce_for;
use crate::resources::{
    resource_ref_from_json, resource_ref_to_json, verify_resource_bytes, ResourceBytes,
};
use crate::scope::RemoteScope;
use crate::service::RemoteService;
use crate::session::{SessionView, VerifiedPeer};
use crate::signing::{SimulatedSigner, SimulatedVerifier};
use crate::transport::{simulated_session_pair, RemoteTransport, SimulatedIdentity, SimulatedLink};
use crate::util::{empty_object, obj, sha256_digest};

/// 仅用于内存模拟 `PhotoWorld`：模拟身份没有真实证书/吊销 oracle，模拟会话在构造 `VerifiedPeer`
/// 时已假定可信（真实路径必须用 `IdentityAdapterTrustCheck`，见 identity_bridge）。
struct SimulatedTrustCheck;

impl SessionTrustCheck for SimulatedTrustCheck {
    fn check_session_peer(&self, _peer: &VerifiedPeer, _now_ms: i64) -> Result<(), RemoteError> {
        Ok(())
    }
}

pub const PHOTO_CAPABILITY: &str = "kitx.camera.capture";
pub const PHOTO_MAJOR: u32 = 1;
pub const CAMERA_PROVIDER_ID: &str = "kitx.sim.camera";
pub const CAMERA_PROVIDER_VERSION: &str = "0.1.0-m3";
pub const PHOTO_MEDIA_TYPE: &str = "image/png";
pub const PHOTO_TTL_MS: u64 = 600_000;
pub const SIM_ISSUER_ID: &str = "issuer-kitx-sim";
pub const SIM_ACCOUNT_ID: &str = "acct-photo";
pub const PHONE_NODE_ID: &str = "dev-phone-sim";
pub const COMPUTER_NODE_ID: &str = "dev-computer-sim";
pub const SIM_SESSION_ID: &str = "c2Vzc2lvbi1zaW0tMDAx";

/// test-only 契约文档（无 digest；`camera_contract_document` 会按 KCJ 计算并注入 digest）。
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
        "type": {
          "kind": "optional",
          "inner": { "kind": "enum", "values": ["back", "front"] }
        },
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

/// 返回带 digest 的 test-only 相机契约文档（digest 用 kitx-standard 的 KCJ document_digest）。
pub fn camera_contract_document() -> Result<JsonValue, RemoteError> {
    let mut document = parse_json(CAMERA_CONTRACT_WITHOUT_DIGEST)
        .map_err(|_| RemoteError::internal("embedded camera contract is not valid JSON"))?;
    let digest = kitx_standard::kcj::document_digest(&document).map_err(RemoteError::from)?;
    if let JsonValue::Object(pairs) = &mut document {
        pairs.retain(|(key, _)| key != "digest");
        pairs.push(("digest".to_string(), JsonValue::String(digest)));
    }
    Ok(document)
}

/// 模拟相机：每次调用生成不同的确定性合成字节并发布为不可变 ResourceRef。
pub struct SimulatedCamera {
    descriptor: ProviderDescriptor,
    owner: ResourceOwner,
    resources: Arc<ResourceBytes>,
    now_ms: i64,
    ttl_ms: u64,
    next_photo: AtomicU64,
    wait_for_cancel: AtomicBool,
    /// CLI 长驻 listener 用：每次 invoke 取当前系统时钟（默认 false，PhotoWorld 仍用固定 now_ms 保持确定性）。
    use_system_clock: bool,
}

impl SimulatedCamera {
    pub fn new(
        owner: ResourceOwner,
        resources: Arc<ResourceBytes>,
        contract_digest: &str,
        now_ms: i64,
    ) -> Self {
        let descriptor = ProviderDescriptor::new(
            CAMERA_PROVIDER_ID,
            CAMERA_PROVIDER_VERSION,
            vec![CapabilityClaim::new(
                PHOTO_CAPABILITY,
                PHOTO_MAJOR,
                contract_digest,
            )],
        )
        .with_test_only(true);
        Self {
            descriptor,
            owner,
            resources,
            now_ms,
            ttl_ms: PHOTO_TTL_MS,
            next_photo: AtomicU64::new(0),
            wait_for_cancel: AtomicBool::new(false),
            use_system_clock: false,
        }
    }

    /// CLI 长驻 `kitx node --listen --listen-sim-camera` 用：每次 capture 用当前系统时钟刷新
    /// uploadedAt/expiresAt（默认 PhotoWorld 仍固定 `now_ms`，确定性测试不受影响）。
    pub fn with_system_clock(mut self) -> Self {
        self.use_system_clock = true;
        self
    }

    /// 测试取消：让 invoke 循环等待 control.request_cancel() 直到被取消。
    pub fn set_cancel_wait(&self, wait: bool) {
        self.wait_for_cancel.store(wait, Ordering::SeqCst);
    }

    pub fn owner(&self) -> &ResourceOwner {
        &self.owner
    }
}

impl Provider for SimulatedCamera {
    fn descriptor(&self) -> ProviderDescriptor {
        self.descriptor.clone()
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, KernelError> {
        if self.wait_for_cancel.load(Ordering::SeqCst) {
            while !call.control.is_cancel_requested() {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        if call.control.is_cancel_requested() {
            return Err(KernelError::cancelled(
                "simulated camera was cancelled before capture completed",
            ));
        }
        let sequence = self.next_photo.fetch_add(1, Ordering::SeqCst);
        let bytes = synthetic_photo_bytes(sequence);
        let file_id = photo_file_id(&self.owner.device, sequence);
        let now_ms = if self.use_system_clock {
            current_unix_ms().unwrap_or(self.now_ms)
        } else {
            self.now_ms
        };
        let reference = self
            .resources
            .publish_bytes(
                self.owner.clone(),
                file_id,
                1,
                PHOTO_MEDIA_TYPE,
                &bytes,
                now_ms,
                Some(self.ttl_ms),
            )
            .map_err(remote_to_kernel_error)?;
        Ok(obj(vec![("photo", resource_ref_to_json(&reference))]))
    }
}

fn remote_to_kernel_error(error: RemoteError) -> KernelError {
    let mut converted = KernelError::new(error.code, error.message.clone());
    if let Some(details) = &error.details {
        converted = converted.with_details(details.clone());
    }
    converted
}

fn current_unix_ms() -> Option<i64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
}

/// CLI `--listen` 显式启用 test-only SimulatedCamera 后返回的审计摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimulatedCameraInstall {
    pub contract_digest: String,
    pub provider_id: String,
    pub provider_version: String,
    pub capability: String,
    pub owner_account: String,
    pub owner_device: String,
    pub ttl_ms: u64,
}

impl SimulatedCameraInstall {
    /// 稳定单行启动日志（明确 testOnly，便于 LAN 证据标注 simulated）。
    pub fn to_line(&self) -> String {
        format!(
            "[sim-camera] provider={} capability={} contractDigest={} owner={}/{} ttlMs={} testOnly=true",
            self.provider_id,
            self.capability,
            self.contract_digest,
            self.owner_account,
            self.owner_device,
            self.ttl_ms
        )
    }
}

/// CLI/Node 的 SimulatedCamera owner 约定：account 固定 `acct-photo`（operator read grant 用
/// concrete resource `resource:acct-photo`），device 为 `dev-<nodeId>`。
pub fn simulated_camera_owner(node_id: &str) -> ResourceOwner {
    ResourceOwner::new(SIM_ACCOUNT_ID, format!("dev-{node_id}"))
}

/// 显式把 test-only 的 SimulatedCamera 契约 + provider 注册进已有 Kernel；调用方必须传入与
/// `RemoteService` 共享的同一个 `Arc<ResourceBytes>`，否则 ResourceRef 找不到 bytes。
///
/// 默认生产路径不要调用；CLI 只在显式 test-only flag（例如 `--listen-sim-camera`）时走这里。
/// 返回的摘要含 providerId / capability / contractDigest / owner / ttl，可打审计日志。
pub fn install_simulated_camera(
    kernel: &Kernel,
    resources: Arc<ResourceBytes>,
    owner: ResourceOwner,
    now_ms: i64,
) -> Result<SimulatedCameraInstall, RemoteError> {
    let document = camera_contract_document()?;
    let contract = kernel
        .register_contract(document)
        .map_err(RemoteError::from)?;
    let owner_account = owner.account.clone();
    let owner_device = owner.device.clone();
    let provider = Arc::new(
        SimulatedCamera::new(owner, resources, &contract.digest, now_ms).with_system_clock(),
    );
    let descriptor = kernel
        .register_provider(provider)
        .map_err(RemoteError::from)?;
    Ok(SimulatedCameraInstall {
        contract_digest: contract.digest,
        provider_id: descriptor.id,
        provider_version: descriptor.version,
        capability: format!("{PHOTO_CAPABILITY}@{PHOTO_MAJOR}"),
        owner_account,
        owner_device,
        ttl_ms: PHOTO_TTL_MS,
    })
}

/// 便利入口：owner 按 `simulated_camera_owner(node_id)` 约定生成；其余同 `install_simulated_camera`。
pub fn install_simulated_camera_for_node(
    kernel: &Kernel,
    resources: Arc<ResourceBytes>,
    node_id: &str,
    now_ms: i64,
) -> Result<SimulatedCameraInstall, RemoteError> {
    install_simulated_camera(kernel, resources, simulated_camera_owner(node_id), now_ms)
}

/// 合成照片字节：有 PNG 魔数 + 可区分的序列内容；**不是可解码图片**，只用于协议/摘要测试。
pub fn synthetic_photo_bytes(sequence: u64) -> Vec<u8> {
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

/// 由设备名 + 序列号确定性生成 UUID 形态的 fileId（shape 合法即可，非 UUIDv4 语义）。
pub fn photo_file_id(device: &str, sequence: u64) -> String {
    let hash =
        kitx_standard::sha256::sha256_hex(format!("kitx-sim-photo|{device}|{sequence}").as_bytes());
    format!(
        "{}-{}-{}-{}-{}",
        &hash[0..8],
        &hash[8..12],
        &hash[12..16],
        &hash[16..20],
        &hash[20..32]
    )
}

/// 电脑端保存结果：字节 + 引用（调用方可用 `verify_digest` 复核）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedPhoto {
    pub reference: ResourceRef,
    pub bytes: Vec<u8>,
    pub path: String,
}

impl SavedPhoto {
    pub fn verify_digest(&self) -> bool {
        verify_resource_bytes(&self.reference, &self.bytes).is_ok()
    }

    pub fn digest_hex(&self) -> String {
        sha256_digest(&self.bytes)
    }
}

/// 双设备内存模拟世界：持有手机 Node/服务与电脑 client，以及发现目录与两条互补会话视图。
pub struct PhotoWorld {
    pub now_ms: i64,
    pub contract_digest: String,
    pub account_scope: String,
    pub phone_node: String,
    pub computer_node: String,
    pub phone_kernel: Arc<Kernel>,
    pub phone_governance: Arc<GovernanceEngine>,
    pub phone_resources: Arc<ResourceBytes>,
    pub phone_service: Arc<RemoteService>,
    pub camera: Arc<SimulatedCamera>,
    pub phone_signer: Arc<SimulatedSigner>,
    pub computer_signer: Arc<SimulatedSigner>,
    pub phone_verifier: Arc<SimulatedVerifier>,
    pub computer_verifier: Arc<SimulatedVerifier>,
    pub directory: RemoteDirectory,
    pub client_session: SessionView,
    pub server_session: SessionView,
    pub link: Arc<SimulatedLink>,
    pub client: RemoteClient,
}

impl PhotoWorld {
    pub fn new() -> Result<Self, RemoteError> {
        // 注意：现有 kitx-governance 的 Kernel 适配器在 authorize 时用系统时钟 now_unix_ms()，
        // 因此这里取同一来源的系统时钟作为场景时间基准（此后所有调用显式携带此 now_ms）。
        let now_ms = kitx_governance::now_unix_ms();
        let expires_at_ms = now_ms + 3_600_000;
        let account_scope = format!("{SIM_ISSUER_ID}/{SIM_ACCOUNT_ID}");
        let transcript_digest =
            sha256_digest(format!("kitx-remote-sim-transcript|{SIM_SESSION_ID}").as_bytes());

        // 手机 Kernel：注册 test-only 相机契约 + 模拟相机 provider。
        let mut kernel = Kernel::new(PHONE_NODE_ID);
        let contract = kernel
            .register_contract(camera_contract_document()?)
            .map_err(RemoteError::from)?;
        let contract_digest = contract.digest.clone();

        // 手机 governance：给「电脑设备」授予相机 + 资源读取的 Grant（有期限、有限额）。
        let store = Arc::new(GrantStore::new());
        let issuer_principal = kitx_governance::Principal::account(account_scope.clone());
        let computer_subject = kitx_governance::Principal::device(COMPUTER_NODE_ID)
            .with_account_id(account_scope.clone())
            .with_device_id(COMPUTER_NODE_ID.to_string());
        let camera_grant = Grant::new(
            "grant-camera-sim",
            issuer_principal.clone(),
            computer_subject.clone(),
            vec!["kitx.camera.capture@1".to_string()],
            vec![ResourcePattern::parse("device:camera").map_err(RemoteError::from)?],
        )
        .with_constraints(Constraints {
            expires_at: Some(now_ms + 1_800_000),
            max_calls: Some(4),
            ..Default::default()
        });
        store.insert(camera_grant).map_err(RemoteError::from)?;
        // standard/spec/08：ResourceRef.owner.account 形如 acct-…、device 形如 dev-…；
        // governance 的 resource 资源模式按 owner account 匹配（这里用原始 accountId）。
        let read_grant = Grant::new(
            "grant-tmpfs-read-sim",
            issuer_principal,
            computer_subject,
            vec!["kitx.tmpfs.read@1".to_string()],
            vec![
                ResourcePattern::new(ResourceKind::Resource, SIM_ACCOUNT_ID.to_string())
                    .map_err(RemoteError::from)?,
            ],
        )
        .with_constraints(Constraints {
            expires_at: Some(now_ms + 1_800_000),
            max_calls: Some(200),
            max_bytes: Some(4_000_000),
            ..Default::default()
        });
        store.insert(read_grant).map_err(RemoteError::from)?;
        let governance = Arc::new(GovernanceEngine::new(store));

        // 把同一个 governance 实例安装到 Kernel（授权只计一次，audit 共用一份）。
        let kernel_authorizer: Arc<dyn kitx_kernel::Authorizer> =
            Arc::new(GovernanceAuthorizer::new(governance.clone()));
        kernel.set_authorizer(kernel_authorizer);

        let resources = Arc::new(ResourceBytes::new());
        let owner = ResourceOwner::new(SIM_ACCOUNT_ID, PHONE_NODE_ID);
        let camera = Arc::new(SimulatedCamera::new(
            owner,
            resources.clone(),
            &contract_digest,
            now_ms,
        ));
        let camera_provider: Arc<dyn Provider> = camera.clone();
        kernel
            .register_provider(camera_provider)
            .map_err(RemoteError::from)?;
        let phone_kernel = Arc::new(kernel);

        // 模拟设备密钥（仅模拟；生产为 m3-identity 的 Ed25519）。
        let phone_secret = b"kitx-sim-phone-shared-secret".to_vec();
        let computer_secret = b"kitx-sim-computer-shared-secret".to_vec();
        let phone_signer = Arc::new(SimulatedSigner::new(PHONE_NODE_ID, phone_secret.clone()));
        let computer_signer = Arc::new(SimulatedSigner::new(
            COMPUTER_NODE_ID,
            computer_secret.clone(),
        ));
        let phone_verifier =
            Arc::new(SimulatedVerifier::new().with_key(COMPUTER_NODE_ID, computer_secret.clone()));
        let computer_verifier =
            Arc::new(SimulatedVerifier::new().with_key(PHONE_NODE_ID, phone_secret.clone()));

        let phone_service = Arc::new(RemoteService::new(
            PHONE_NODE_ID,
            phone_kernel.clone(),
            governance.clone(),
            phone_signer.clone(),
            phone_verifier.clone(),
            resources.clone(),
            Arc::new(SimulatedTrustCheck),
        ));

        // 会话视图：电脑侧看到对端=手机，手机侧看到对端=电脑；session/transcript 一致。
        let phone_identity = SimulatedIdentity::new(
            PHONE_NODE_ID,
            SIM_ISSUER_ID,
            SIM_ACCOUNT_ID,
            "cert-phone-sim",
        );
        let computer_identity = SimulatedIdentity::new(
            COMPUTER_NODE_ID,
            SIM_ISSUER_ID,
            SIM_ACCOUNT_ID,
            "cert-computer-sim",
        );
        let (client_session, server_session) = simulated_session_pair(
            SIM_SESSION_ID,
            &transcript_digest,
            expires_at_ms,
            &computer_identity,
            &phone_identity,
        );

        let link = Arc::new(SimulatedLink::new(
            client_session.clone(),
            server_session.clone(),
            phone_service.clone(),
        ));
        let transport: Arc<dyn RemoteTransport> = link.clone();
        let client = RemoteClient::new(
            transport,
            computer_signer.clone(),
            computer_verifier.clone(),
        );

        // 发现：把手机 Kernel 的 catalogue 当广告灌入目录（只是线索）。
        let directory = RemoteDirectory::new();
        directory.upsert_catalogue(PHONE_NODE_ID, &phone_kernel.catalogue(), now_ms);

        Ok(Self {
            now_ms,
            contract_digest,
            account_scope,
            phone_node: PHONE_NODE_ID.to_string(),
            computer_node: COMPUTER_NODE_ID.to_string(),
            phone_kernel,
            phone_governance: governance,
            phone_resources: resources,
            phone_service,
            camera,
            phone_signer,
            computer_signer,
            phone_verifier,
            computer_verifier,
            directory,
            client_session,
            server_session,
            link,
            client,
        })
    }

    /// 发现 → 路由 → 调用的完整电脑侧发起路径。
    pub fn call_capture(&self, now_ms: i64) -> Result<RemoteResult, RemoteError> {
        let route = self.directory.route(
            &RouteQuery::new(PHOTO_CAPABILITY, PHOTO_MAJOR)
                .with_expected_contract_digest(self.contract_digest.clone()),
        )?;
        self.call_route(&route, now_ms)
    }

    pub fn call_route(&self, route: &Route, now_ms: i64) -> Result<RemoteResult, RemoteError> {
        let request = CallRequest::new(
            route.node_id.clone(),
            route.capability.clone(),
            route.major,
            empty_object(),
            5_000,
        )
        .with_contract_digest(route.contract_digest.clone());
        self.client.call(&request, now_ms)
    }

    /// 读取拍照结果里的 photo ResourceRef（仅从成功 output 中取）。
    pub fn photo_from_result(result: &RemoteResult) -> Result<ResourceRef, RemoteError> {
        let output = result
            .output()
            .ok_or_else(|| RemoteError::internal("successful camera result is missing output"))?;
        let photo = output
            .lookup("photo")
            .ok_or_else(|| RemoteError::internal("camera output is missing `photo`"))?;
        resource_ref_from_json(photo)
    }

    /// 分块下载并校验完整 digest/size → 保存为内存照片。
    pub fn save_photo(&self, photo: &ResourceRef, now_ms: i64) -> Result<SavedPhoto, RemoteError> {
        let bytes = self
            .client
            .download_resource(photo, now_ms, 5_000, 64 * 1024)?;
        Ok(SavedPhoto {
            path: format!("photos/{}-r{}.png", photo.file_id, photo.revision),
            reference: photo.clone(),
            bytes,
        })
    }

    /// 生成一个默认的 delegation **模板**（覆盖相机能力、设备与资源，remaining_calls=2）。
    /// 它不带 ticket id：delegation 必须由目标端 `RemoteService::issue_delegation_ticket` 签发，
    /// 调用方不能拿这个模板直接当已授权 delegation 使用（P1-04 第二轮）。
    pub fn camera_scope(&self) -> Result<RemoteScope, RemoteError> {
        RemoteScope::new(
            vec![PHOTO_CAPABILITY.to_string()],
            PHOTO_MAJOR,
            vec!["device:*".to_string()],
            Some(self.now_ms as u64 + 120_000),
            2,
            1_000_000,
            0,
        )
    }
}

/// 单个拍照并保存的结果。
#[derive(Clone, Debug)]
pub struct PhotoScenarioOutcome {
    pub photo: ResourceRef,
    pub saved: SavedPhoto,
    pub capture_result: RemoteResult,
}

/// 完整验收场景：拍照 → 分块取回 → 校验摘要 → 保存。
pub fn run_photo_scenario() -> Result<PhotoScenarioOutcome, RemoteError> {
    let mut outcomes = run_photo_scenario_repeated(1)?;
    outcomes
        .pop()
        .ok_or_else(|| RemoteError::internal("photo scenario produced no outcome"))
}

/// 在同一有效授权内重复调用 `count` 次（相机 Grant maxCalls=4；更多会 permission.denied）。
pub fn run_photo_scenario_repeated(count: usize) -> Result<Vec<PhotoScenarioOutcome>, RemoteError> {
    let world = PhotoWorld::new()?;
    let mut outcomes = Vec::with_capacity(count);
    for _ in 0..count {
        let capture_result = world.call_capture(world.now_ms)?;
        if !capture_result.is_success() {
            let code = capture_result.error_code().unwrap_or("unknown");
            return Err(RemoteError::protocol(
                "scenario_call_failed",
                format!("photo capture failed: {code}"),
            ));
        }
        let photo = PhotoWorld::photo_from_result(&capture_result)?;
        let saved = world.save_photo(&photo, world.now_ms)?;
        outcomes.push(PhotoScenarioOutcome {
            photo,
            saved,
            capture_result,
        });
    }
    Ok(outcomes)
}

/// 供测试/演示：构造一个带 `facing=front` 输入的调用，验证 input 进入真实契约校验。
pub fn capture_front_request(world: &PhotoWorld) -> CallRequest {
    let input = obj(vec![("facing", JsonValue::String("front".to_string()))]);
    CallRequest::new(PHONE_NODE_ID, PHOTO_CAPABILITY, PHOTO_MAJOR, input, 5_000)
        .with_contract_digest(world.contract_digest.clone())
}

/// 供测试：用 world 的设备密钥与当前会话构造一个已签名调用（不发送）。
pub fn build_signed_call(
    world: &PhotoWorld,
    invocation_id: &str,
    nonce: &str,
    deadline_unix_ms: u64,
) -> Result<RemoteCall, RemoteError> {
    let call = RemoteCall {
        protocol: REMOTE_PROTOCOL_VERSION,
        request_id: format!("rreq-test-{}", invocation_id),
        invocation_id: invocation_id.to_string(),
        trace_id: None,
        from_node: world.client_session.local_node_id.clone(),
        to_node: world.client_session.peer.node_id.clone(),
        session_id: world.client_session.peer.session_id.clone(),
        transcript_digest: world.client_session.peer.transcript_digest.clone(),
        capability: PHOTO_CAPABILITY.to_string(),
        major: PHOTO_MAJOR,
        contract_digest: Some(world.contract_digest.clone()),
        input: empty_object(),
        deadline_unix_ms,
        issued_at_unix_ms: world.now_ms.max(0) as u64,
        nonce: nonce.to_string(),
        budget: RemoteBudget::default(),
        delegation: None,
        idempotency_key: None,
        signature: None,
    };
    sign_call(call, world.computer_signer.as_ref())
}

/// 供测试：取一个未使用过的 nonce（避免与 client 计数器冲突）。
pub fn fresh_nonce(world: &PhotoWorld, seq: u64) -> String {
    nonce_for(
        &format!("test-forge-{}", world.client_session.peer.session_id),
        10_000 + seq,
    )
}
#[cfg(test)]
mod install_tests {
    use super::*;

    #[test]
    fn install_simulated_camera_registers_test_only_contract_and_shared_provider() {
        let kernel = Kernel::new("sim-camera-install-test");
        let resources = Arc::new(ResourceBytes::new());
        let install = install_simulated_camera_for_node(
            &kernel,
            Arc::clone(&resources),
            "node-cli-123",
            1_800_000_000_000,
        )
        .expect("install simulated camera");
        assert_eq!(install.capability, "kitx.camera.capture@1");
        assert_eq!(install.provider_id, CAMERA_PROVIDER_ID);
        assert_eq!(install.provider_version, CAMERA_PROVIDER_VERSION);
        assert_eq!(install.owner_account, "acct-photo");
        assert_eq!(install.owner_device, "dev-node-cli-123");
        assert!(install.contract_digest.starts_with("sha256:"));
        assert!(install.to_line().contains("testOnly=true"));

        let catalogue = kernel.catalogue();
        let camera = catalogue
            .iter()
            .find(|entry| entry.capability == PHOTO_CAPABILITY && entry.major == PHOTO_MAJOR)
            .expect("camera contract in catalogue");
        assert!(camera.available);
        assert!(camera.test_only);
        assert_eq!(camera.provider_id.as_deref(), Some(CAMERA_PROVIDER_ID));
        assert_eq!(camera.contract_digest, install.contract_digest);
        assert!(kernel
            .provider_ids()
            .iter()
            .any(|id| id == CAMERA_PROVIDER_ID));
        assert_eq!(
            resources.len(),
            0,
            "installation must not pre-publish bytes"
        );
    }
}
