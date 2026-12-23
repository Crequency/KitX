//! CLI 的组合根（M2）：把 Kernel、标准契约、内置 Provider、Governance 授权器接起来。
//!
//! - 契约事实源：`standard/`（`KITX_STANDARD` / `KITX_STANDARD_DIR`，否则从 cwd/exe 向上找 `standard/VERSION.json`）。
//! - Provider：通过 `kitx-provider-kernel-adapter` 的 `register_builtins(&kernel, &standard)` 注册内建
//!   `kitx.system.info@1`；已安装的 KXP Provider 由 `PackageStore` 清单绑定后注册（见 `providers.rs`）。
//! - 授权：**始终安装** governance 的 `kernel_adapter::GovernanceAuthorizer`（真实走 governance 判定；
//!   feature `kernel-adapter`，不在本模块重复实现）。未显式给 `--identity` 时默认主体 `u-local`
//!   没有任何 Grant，带权限要求的契约会被拒绝。
//! - 隔离测试身份：`--identity <label>` → `IsolatedIdentity`（`u-kitx-test-<label>`）+ 测试 Grant。
//!   默认给该身份 `*` 能力模式；`--grant <pattern>` 可重复给出以收窄（用于验证权限拒绝）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use kitx_governance::kernel_adapter::{GovernanceApproval, GovernanceAuthorizer};
use kitx_governance::{
    ApprovalChallenge, Authorizer, Grant, GrantStore, IsolatedIdentity,
    Principal as GovernancePrincipal,
};
use kitx_kernel::{Kernel, Principal as KernelPrincipal};
use kitx_node::wire::{self, WireError};
use kitx_node::{Node, NodeConfig, PackageHost};
use kitx_standard::json::JsonValue;

/// per-run 的实际审批 recorder 路由表（Console/stdin Agent run 的 ApprovalRegistry 决定后，
/// agent runtime 写的 approved 记录在此被 GovernanceApproval 按 challenge.context.run_id 查询）。
#[derive(Default)]
struct RecorderRegistry {
    by_run: Mutex<HashMap<String, Arc<kitx_node::approval::RuntimeApprovalRecorder>>>,
}

impl RecorderRegistry {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn recorder_for(
        &self,
        run_id: &str,
    ) -> Option<Arc<kitx_node::approval::RuntimeApprovalRecorder>> {
        self.by_run
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(run_id)
            .cloned()
    }
}

impl kitx_node::agent_run::RecorderRoute for RecorderRegistry {
    fn register(&self, run_id: &str, recorder: Arc<kitx_node::approval::RuntimeApprovalRecorder>) {
        self.by_run
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(run_id.to_string(), recorder);
    }

    fn unregister(&self, run_id: &str) {
        self.by_run
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(run_id);
    }
}

/// 把 actual-approval recorder 适配成 governance 审批 handler（R5-A / 第四波 + Console 多 run）。
/// 逐项匹配 challenge 的 run/trace/principal/capability/requestId/effects；不再 capability-only。
/// - 固定 recorder（CLI agent/workflow 的 approval_recorder）：保持原行为；
/// - 否则按 challenge.context.runId 在 RecorderRegistry 中查找 per-run recorder（Console approvals）。
struct RecorderGovernanceApproval {
    recorder: Option<Arc<kitx_node::approval::RuntimeApprovalRecorder>>,
    routes: Option<Arc<RecorderRegistry>>,
}

impl GovernanceApproval for RecorderGovernanceApproval {
    fn approve(&self, challenge: &ApprovalChallenge) -> bool {
        // stdio Node 的 GovernanceAuthorizer 没有 per-run run_id（通常为 None）。Agent runtime 的
        // recorder 记录 run_id=trace_id，因此路由与 view 都要在 run_id 缺省时回退到 trace_id。
        let route_id = challenge.run_id().or_else(|| challenge.trace_id());
        let Some(route_id) = route_id else {
            return false;
        };
        let recorder = match &self.recorder {
            Some(recorder) => Arc::clone(recorder),
            None => {
                let Some(routes) = self.routes.as_ref() else {
                    return false;
                };
                let Some(recorder) = routes.recorder_for(route_id) else {
                    return false;
                };
                recorder
            }
        };
        let capability_key = format!("{}@{}", challenge.capability, challenge.major);
        let view = kitx_node::approval::ApprovalChallengeView {
            run_id: Some(route_id),
            trace_id: challenge.trace_id(),
            principal_kind: challenge.principal().kind.as_str(),
            principal_id: challenge.principal_id(),
            capability: &capability_key,
            request_id: challenge.request_id(),
            effects: challenge.effects().as_str(),
        };
        recorder.approve_challenge(&view)
    }
}

/// 组合根失败：码、消息、CLI 退出码。
#[derive(Clone, Debug)]
pub struct AssemblyError {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
}

impl AssemblyError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        let exit_code = kitx_standard::error::exit_code_for(code)
            .map(i32::from)
            .unwrap_or(70);
        Self {
            code: code.to_string(),
            message: message.into(),
            exit_code,
        }
    }
}

impl std::fmt::Display for AssemblyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

/// 无头 Node 的组装选项（来自 CLI flags）；`Default` = 不带身份、带内置 Provider。
#[derive(Clone, Debug, Default)]
pub struct HeadlessOptions {
    /// 隔离测试身份 label（`--identity`）。None = 缺省未授权主体 `u-local`。
    pub identity: Option<String>,
    /// 隔离测试身份的能力模式（空 → 默认 `*`）。`none` 表示不预置任何 Grant。
    pub grant_patterns: Vec<String>,
    /// 隔离测试身份 Grant 的资源模式（`--grant-resource`，可重复，如 media:image/*）。
    /// 只与该测试身份 Grant 一起使用；未给 --identity 时会被拒绝。
    pub grant_resources: Vec<String>,
    /// 显式启用 testOnly 场景模拟 Provider（gallery/style-transfer/set-wallpaper）。
    /// 不用于生产；不打开该 flag 时目录里永远不会出现 testOnly offer。
    pub with_scenario_providers: bool,
    /// 仅显式 --with-simulated-camera：注册 test-only SimulatedCamera（kitx.camera.capture@1）
    /// 并把发布字节的 ResourceBytes 交给 node listener 的 RemoteService 复用。
    pub with_simulated_camera: bool,
    /// 仅 testOnly scenario + CLI 显式审批 opt-in：本次运行的 actual-approval recorder。
    /// None → 不安装 governance approval handler（默认 fail-closed）；没有静态 allow-list。
    pub approval_recorder: Option<Arc<kitx_node::approval::RuntimeApprovalRecorder>>,
    /// 第四波：写入 GovernanceAuthorizer 的 run_id，使 approval challenge.context 可绑定本次 run。
    /// workflow 用本次 runId（CLI 先选定）；agent 用 trace_id 作为本次 run 标识。
    pub approval_run_id: Option<String>,
    /// 仅 kitx agent run：为这个 AgentSession 主体（onBehalfOf 测试身份）追加同等范围的测试 Grant。
    /// 它是 CLI 宿主显式预置的测试身份权限，不是 Agent 自己签发。
    pub agent_session: Option<String>,
    /// AI-G2：显式 opt-in 真实 OpenAI-compatible 决策模型；None 默认 ScriptedGatewayModel。
    /// base_url/model_id 必须由 CLI/宿主显式给出；api key 只给 env 名（默认 KITX_OPENAI_API_KEY）。
    pub gateway_model: Option<kitx_node::agent::GatewayDecisionModelConfig>,
    /// 不注册任何内置/示例 Provider（M0 `--without-provider` 迁移；验证 capability_unavailable）。
    pub without_providers: bool,
    /// 隔离状态目录（可选；包存储默认放 `<state-dir>/kxp-store`）。
    pub state_dir: Option<PathBuf>,
    /// 显式包 store 根（可选；覆盖 state_dir 推导）。
    pub store_dir: Option<PathBuf>,
    /// Wave10：显式信任根（--trusted-keys 文件已解析）。None/空=不信任任何 key。
    pub trusted_keys: Option<kitx_packages::TrustedKeySet>,
    /// Wave10：显式 operator 本地吊销快照（--revocation-list）；None=未检查。
    pub revocation_list: Option<kitx_packages::RevocationList>,
    /// WP6 operator peer Grant 文件（--operator-grant-file，可重复）：显式 operator 配置，
    /// 由 kitx_node::operator_grant 解析校验后装入 GrantStore；没有缺省 wildcard。
    pub operator_grant_files: Vec<PathBuf>,
    /// 仅测试 fixture：为远程 peer 添加的 --listen Grant（(accountScope, nodeId)）。
    pub listen_e2e_grants: Vec<(String, String)>,
    /// 仅测试 fixture：CLI --listen 时发布的一个 text/plain 资源。
    pub listen_e2e_resource: Option<String>,
}

impl HeadlessOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// 包管理宿主使用的 store 根：store_dir → 环境变量 → state_dir/kxp-store。
    pub fn resolved_store_root(&self) -> Option<PathBuf> {
        if let Some(store) = &self.store_dir {
            return Some(store.clone());
        }
        for key in ["KITX_STORE_DIR", "KITX_PACKAGE_STORE"] {
            if let Ok(value) = std::env::var(key) {
                if !value.is_empty() {
                    return Some(PathBuf::from(value));
                }
            }
        }
        self.state_dir.as_ref().map(|dir| dir.join("kxp-store"))
    }
}

/// 定位标准目录（含 `VERSION.json` 与 `samples/contracts/`）。
pub fn locate_standard_root() -> Option<PathBuf> {
    for key in ["KITX_STANDARD", "KITX_STANDARD_DIR"] {
        if let Ok(value) = std::env::var(key) {
            if !value.is_empty() {
                let candidate = PathBuf::from(value);
                if candidate.join("VERSION.json").is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    let mut starts: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        starts.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            starts.push(dir.to_path_buf());
        }
    }
    for start in starts {
        let mut cursor: Option<&Path> = Some(start.as_path());
        while let Some(path) = cursor {
            let standard = path.join("standard");
            if standard.join("VERSION.json").is_file()
                && standard.join("samples").join("contracts").is_dir()
            {
                return Some(standard);
            }
            cursor = path.parent();
        }
    }
    None
}

/// 组装完成的无头 Node 及其组合根句柄（M3 监听入口需要同一个 Kernel 与 governance Authorizer）。
pub struct AssembledNode {
    pub node: Node,
    pub kernel: Arc<Kernel>,
    pub governance: Arc<kitx_governance::Authorizer>,
    /// ProviderRuntime 快照：agent BaselineGuard 只读其已注册 Provider manifests（平台/来源事实）。
    pub provider_runtime: Option<Arc<kitx_provider_runtime::ProviderRuntime>>,
    /// 远程资源内存库：SimulatedCamera 发布 → RemoteService 分块读取共用同一 store。
    pub remote_resources: Arc<kitx_remote::ResourceBytes>,
}

/// 组装一个 ready 前的无头 Node（调用方负责 `node.start()`）。
/// 测试身份 Grant 的 id 必须满足 `grant-[A-Za-z0-9._-]{1,64}`。
/// identity label（≤48）与 agent session（默认含 label）相加可能超过 64；
/// 超长时退化为稳定哈希后缀，避免 CLI 自己的预置 Grant 被 Governance 拒绝。
fn agent_grant_id(identity: &str, session_id: &str) -> String {
    let raw = format!("grant-agent-{identity}-{session_id}");
    if raw.len() <= 70 {
        return raw;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&raw, &mut hasher);
    format!("grant-agent-{:016x}", std::hash::Hasher::finish(&hasher))
}

pub fn build_node(options: &HeadlessOptions) -> Result<Node, AssemblyError> {
    Ok(build_assembled(options)?.node)
}

/// 组装无头 Node，并把组合根持有的 Kernel / governance Authorizer 一并返回（M3 listener 用）。
pub fn build_assembled(options: &HeadlessOptions) -> Result<AssembledNode, AssemblyError> {
    let standard_root = locate_standard_root().ok_or_else(|| {
        AssemblyError::new(
            "internal",
            "standard directory not found (set KITX_STANDARD or run from the repository root)",
        )
    })?;
    let standard = kitx_standard::contract::Standard::new(standard_root.clone());
    let instance_id = kitx_node::ulid::new_instance_id();
    let kernel = Kernel::new(&instance_id);

    kernel
        .load_standard_contracts(&standard)
        .map_err(|error| AssemblyError::new(error.code().as_str(), error.message().to_string()))?;

    let provider_runtime = if !options.without_providers {
        Some(
            crate::providers::register_builtins(&kernel, &standard).map_err(|error| {
                AssemblyError::new(error.code().as_str(), error.message().to_string())
            })?,
        )
    } else {
        None
    };

    // 仅显式 opt-in 才注册 testOnly 场景模拟 Provider（P1-R4-C）。
    if options.with_scenario_providers {
        let Some(runtime) = provider_runtime.as_ref() else {
            return Err(AssemblyError::new(
                "invalid_argument",
                "--with-scenario-providers 需要 Provider 已启用（不能与 --without-provider 同用）",
            ));
        };
        kitx_scenario_providers::register_simulated(runtime.as_ref()).map_err(|error| {
            AssemblyError::new(
                "internal",
                format!(
                    "scenario simulated provider registration failed: {}",
                    error.message()
                ),
            )
        })?;
        kitx_provider_kernel_adapter::register_provider(
            &kernel,
            runtime,
            kitx_scenario_providers::PROVIDER_ID,
        )
        .map_err(|error| AssemblyError::new(error.code().as_str(), error.message().to_string()))?;
    }

    // 远程资源库由 SimulatedCamera 的 publish 与 RemoteService 的 resourceRead 共用同一实例。
    let remote_resources = Arc::new(kitx_remote::ResourceBytes::new());
    // ---- 授权：始终安装 governance 适配器（不默认 AllowAll） ----
    let store = Arc::new(GrantStore::new());
    let mut default_principal = GovernancePrincipal::local_user("u-local");
    let mut isolated_test_identity = false;
    if options.identity.is_none() && !options.grant_resources.is_empty() {
        return Err(AssemblyError::new(
            "invalid_argument",
            "--grant-resource 只能与 --identity 一起使用（测试身份 Grant）",
        ));
    }
    if let Some(label) = &options.identity {
        let identity = IsolatedIdentity::new(label);
        default_principal = identity.principal().clone();
        isolated_test_identity = true;
        let patterns: Vec<String> = if options.grant_patterns.is_empty() {
            vec!["*".to_string()]
        } else {
            options
                .grant_patterns
                .iter()
                .filter(|pattern| pattern.as_str() != "none")
                .cloned()
                .collect()
        };
        if !patterns.is_empty() {
            let mut resource_patterns = Vec::new();
            for spec in &options.grant_resources {
                let pattern = kitx_governance::ResourcePattern::parse(spec).map_err(|error| {
                    AssemblyError::new(
                        "invalid_argument",
                        format!("--grant-resource {spec:?} 无效：{}", error.message()),
                    )
                })?;
                resource_patterns.push(pattern);
            }
            let grant_id = format!("grant-test-{}", identity.label());
            let grant = Grant::new(
                grant_id,
                identity.principal().clone(),
                identity.principal().clone(),
                patterns.clone(),
                resource_patterns.clone(),
            );
            store.insert(grant).map_err(|error| {
                AssemblyError::new(error.code_str(), error.message().to_string())
            })?;
            if let Some(session_id) = &options.agent_session {
                let agent_subject = GovernancePrincipal::agent_session(session_id.clone())
                    .with_on_behalf_of(default_principal.clone());
                let grant_id = agent_grant_id(identity.label(), session_id);
                let grant = Grant::new(
                    grant_id,
                    identity.principal().clone(),
                    agent_subject,
                    patterns,
                    resource_patterns,
                );
                store.insert(grant).map_err(|error| {
                    AssemblyError::new(error.code_str(), error.message().to_string())
                })?;
            }
        }
    }
    // 仅测试 fixture：--listen-e2e-grant-peer 给远程 peer 下 Grant（capability * + Resource acct-photo）。
    for (index, (account_scope, node_id)) in options.listen_e2e_grants.iter().enumerate() {
        let issuer = GovernancePrincipal::account(account_scope.clone());
        let subject = GovernancePrincipal::device(node_id.clone())
            .with_account_id(account_scope.clone())
            .with_device_id(node_id.clone());
        let mut resources = Vec::new();
        if let Ok(pattern) = kitx_governance::ResourcePattern::new(
            kitx_governance::ResourceKind::Resource,
            "acct-photo".to_string(),
        ) {
            resources.push(pattern);
        }
        let grant = Grant::new(
            format!("grant-listen-e2e-{index}"),
            issuer,
            subject,
            vec!["*".to_string()],
            resources,
        );
        store
            .insert(grant)
            .map_err(|error| AssemblyError::new(error.code_str(), error.message().to_string()))?;
    }
    // WP6：显式 operator 配置的 peer Grant 文件（--operator-grant-file）。
    // 与测试 fixture 的 --listen-e2e-grant-peer wildcard 无关；文件由
    // kitx_node::operator_grant 严格解析/校验后安装（审计摘要逐条打 stderr）。
    for path in &options.operator_grant_files {
        match kitx_node::operator_grant::install_operator_grant_file(&store, path) {
            Ok(summaries) => {
                for summary in summaries {
                    eprintln!("[kitx-cli] {}", summary.to_line());
                }
            }
            Err(error) => {
                return Err(AssemblyError::new(
                    "invalid_argument",
                    format!("--operator-grant-file {}: {error}", path.display()),
                ));
            }
        }
    }
    let grant_count = store.list().len();
    let governance = Arc::new(Authorizer::new(Arc::clone(&store)));
    let recorder_registry = RecorderRegistry::new();
    let mut kernel_authorizer = GovernanceAuthorizer::new(Arc::clone(&governance));
    if let Some(run_id) = &options.approval_run_id {
        kernel_authorizer = kernel_authorizer.with_run_id(run_id.clone());
    }
    // 始终安装 dispatcher：固定 recorder 时保持原行为；否则按 challenge.context.runId 路由到
    // 本次 Console agent run 的 per-run recorder。没有匹配路由时 approve=false（fail-closed，行为同未安装）。
    kernel_authorizer = kernel_authorizer.with_approval(Arc::new(RecorderGovernanceApproval {
        recorder: options.approval_recorder.clone(),
        routes: Some(Arc::clone(&recorder_registry)),
    }));
    kernel.set_authorizer(Arc::new(kernel_authorizer));

    // 默认主体用 kernel Principal 的 wire 形状（spec/06 §3 principal）。
    let kernel_default_principal = kernel_principal_from_governance(&default_principal);
    let config = NodeConfig {
        node_version: env!("CARGO_PKG_VERSION").to_string(),
        instance_id,
        default_principal: kernel_default_principal.to_json(),
        isolated_test_identity,
        grant_count: Some(grant_count),
    };

    let kernel = Arc::new(kernel);
    let node = Node::new(Arc::clone(&kernel), config);
    // Console 本地只读 API / Grant 撤销（grants.list/revoke、audit.list）走同一 governance Authorizer。
    node.set_governance_authorizer(Arc::clone(&governance));
    let store_root = options.resolved_store_root();
    let trusted_keys = options.trusted_keys.clone().unwrap_or_default();
    let revocation_list = options.revocation_list.clone();

    // 启动重放：把包存储里已安装的 Provider 逐个绑定并注册进 Kernel（持久化 store 重启可用）。
    // Wave14：重放只信安装目录 reverify 后的 providers + receipt_consistent，不信 list 回执的
    // package.providers（可被伪造指向另一个 manifest）。失败的候选只警告、不注册。
    if let (Some(runtime), Some(root)) = (&provider_runtime, &store_root) {
        let opened = kitx_packages::PackageStore::open(root.clone(), standard_root.clone())
            .map(|store| store.with_trusted_keys(trusted_keys.clone()))
            .map(|store| match &revocation_list {
                Some(list) => store.with_revocation_list(list.clone()),
                None => store,
            });
        match opened {
            Ok(store) => {
                let report = replay_installed_providers(&store, kernel.as_ref(), runtime);
                for skipped in &report.skipped {
                    eprintln!("[kitx-cli] {skipped}");
                }
            }
            Err(error) => eprintln!("[kitx-cli] package store unavailable: {}", error.message),
        }
    }

    // Console approvals / Agent run producer：只经 stdio 控制方法暴露（Remote listener 不认识这些方法）。
    // stdin owner 是 authority（同 OS 用户可信，无 caller auth）。真实 ProviderRuntime manifest 从
    // 组合根注入；缺失时 AgentRunHost::start 会 fail closed（不构造假 run）。
    let approval_registry = kitx_node::approvals::ApprovalRegistry::new();
    let provider_manifests: Vec<JsonValue> = provider_runtime
        .as_ref()
        .map(|runtime| {
            runtime
                .providers()
                .into_iter()
                .map(|provider| provider.manifest().document().clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let agent_run_host = Arc::new(kitx_node::agent_run::AgentRunHost::new(
        kitx_node::agent_run::AgentRunHostConfig {
            kernel: Arc::clone(&kernel),
            provider_manifests,
            default_principal: kernel_default_principal.clone(),
            grant_store: Some(Arc::clone(&store)),
            grant_issuer: Some(default_principal.clone()),
            registry: Arc::clone(&approval_registry),
            recorder_route: Arc::clone(&recorder_registry)
                as Arc<dyn kitx_node::agent_run::RecorderRoute>,
            limits: kitx_node::agent::RunLimits::default(),
            include_test_only: options.with_scenario_providers || options.with_simulated_camera,
            approval_ttl_ms: kitx_node::approvals::DEFAULT_APPROVAL_TTL_MS,
        },
    ));
    // AI-G2：只有显式 opt-in（HeadlessOptions.gateway_model=Some）才切真实 gateway 模型；
    // 默认 None 保持 scripted（run_agent）。必须在 set_agent_run_host/start 之前装。
    if let Some(config) = &options.gateway_model {
        agent_run_host
            .set_gateway_model(Some(config.clone()))
            .map_err(|message| AssemblyError::new("invalid_argument", message))?;
    }
    // WP-A：workflow run 控制面（与 AgentRunHost 共用 ApprovalRegistry；dev/test identity 的成功路径
    // 依赖宿主显式预置的测试 Grant，不是生产授权。testOnly availability 只随显式 scenario/camera opt-in 打开）。
    let workflow_run_host = Arc::new(kitx_node::workflow_run::WorkflowRunHost::new(
        kitx_node::workflow_run::WorkflowRunHostConfig::new(
            Arc::clone(&kernel),
            Arc::clone(&approval_registry),
            kernel_default_principal.to_json(),
        )
        .with_include_test_only(options.with_scenario_providers || options.with_simulated_camera)
        // workflow Approval 节点实际批准后，由 m4 host 的 recorder 写 ApprovedCapability，
        // 供 RecorderGovernanceApproval 满足 set-wallpaper 等契约的 approval=required challenge。
        .with_recorder_route(
            Arc::clone(&recorder_registry) as Arc<dyn kitx_node::agent_run::RecorderRoute>
        )
        // round27：workflow production grant 与 AgentRunHost 共用同一个 GrantStore/issuer。
        // grant_store 缺省 None 时 run.authorize 返回 agent.governance_missing（fail-closed）。
        .with_grant_store(Arc::clone(&store))
        .with_grant_issuer(default_principal.clone()),
    ));
    node.set_agent_run_host(agent_run_host, approval_registry);
    node.set_workflow_run_host(workflow_run_host);

    let provider_runtime_for_result = provider_runtime.clone();
    if let Some(store_root) = store_root {
        node.set_package_host(Arc::new(StorePackageHost {
            store_root,
            standard_root,
            kernel: Arc::clone(&kernel),
            provider_runtime,
            trusted_keys: trusted_keys.clone(),
            revocation_list: revocation_list.clone(),
        }));
    }
    Ok(AssembledNode {
        node,
        kernel: Arc::clone(&kernel),
        governance,
        provider_runtime: provider_runtime_for_result,
        remote_resources,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartupReplayReport {
    /// 本次启动重放成功注册的 provider id（仅来自 reverify 后的 providers）。
    pub registered_provider_ids: Vec<String>,
    /// 被跳过的包/provider 的原因（供 CLI eprintln 与测试）。
    pub skipped: Vec<String>,
}

/// Wave14 启动重放：只使用 store.reverify_installed 的 fresh 结果；绝不用 list 回执的
/// package.providers 找 manifest。要求 rv.receipt_consistent（m2 已把 providers 全字段+顺序
/// 纳入其中）且 receipt providers == rv.providers 才注册；Err/不一致 → 跳过并回报原因。
pub fn replay_installed_providers(
    store: &kitx_packages::PackageStore,
    kernel: &Kernel,
    runtime: &Arc<kitx_provider_runtime::ProviderRuntime>,
) -> StartupReplayReport {
    let mut report = StartupReplayReport::default();
    let packages = match store.list() {
        Ok(packages) => packages,
        Err(error) => {
            report
                .skipped
                .push(format!("installed package list failed: {}", error.message));
            return report;
        }
    };
    for package in packages {
        let reverified = match store.reverify_installed(&package) {
            Ok(reverified) => reverified,
            Err(error) => {
                report.skipped.push(format!(
                    "installed package {} skipped: reverify failed: {}",
                    package.package_id, error.message
                ));
                continue;
            }
        };
        if !reverified.receipt_consistent {
            report.skipped.push(format!(
                "installed package {} skipped: receipt_consistent=false: {}",
                reverified.package_id,
                reverified.receipt_issues.join("; ")
            ));
            continue;
        }
        // Defense in depth：m2 已把 providers 比较放进 receipt_consistent；这里再显式比较一次，
        // 防止 receipt 的 providers 被伪造而一致性布尔来自旧/错误实现。
        if package.providers != reverified.providers {
            report.skipped.push(format!(
                "installed package {} skipped: receipt providers differ from reverified providers",
                reverified.package_id
            ));
            continue;
        }
        for (index, provider) in reverified.providers.iter().enumerate() {
            // read_provider_manifest 按 rv.providers[index].manifest_path 从 rv.install_dir 读，
            // 且以该 provider 的 manifest_sha256 再核对；不符 Err file_digest（不注册）。
            let bytes = match reverified.read_provider_manifest(index) {
                Ok(bytes) => bytes,
                Err(error) => {
                    report.skipped.push(format!(
                        "installed provider {} skipped: manifest unreadable: {}",
                        provider.id, error.message
                    ));
                    continue;
                }
            };
            let text = match std::str::from_utf8(&bytes) {
                Ok(text) => text,
                Err(_) => {
                    report.skipped.push(format!(
                        "installed provider {} skipped: manifest not UTF-8",
                        provider.id
                    ));
                    continue;
                }
            };
            let manifest: JsonValue = match kitx_standard::json::parse_json(text) {
                Ok(manifest) => manifest,
                Err(error) => {
                    report.skipped.push(format!(
                        "installed provider {} skipped: manifest JSON invalid: {error}",
                        provider.id
                    ));
                    continue;
                }
            };
            match crate::providers::register_installed_manifest(kernel, runtime, &manifest) {
                Ok(_) => report.registered_provider_ids.push(provider.id.clone()),
                Err(error) => report.skipped.push(format!(
                    "installed provider {} skipped: {}",
                    provider.id,
                    error.message()
                )),
            }
        }
    }
    report
}

/// 可信重验后的已注册 Provider id 集合（供 package.remove 的注销前后比较用）：
/// 只统计 reverify Ok、receipt_consistent=true 且 receipt providers 与 rv.providers 完全一致的包。
fn trusted_replayable_provider_ids(store: &kitx_packages::PackageStore) -> Vec<String> {
    let Ok(packages) = store.list() else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for package in packages {
        let Ok(reverified) = store.reverify_installed(&package) else {
            continue;
        };
        if !reverified.receipt_consistent || package.providers != reverified.providers {
            continue;
        }
        ids.extend(reverified.providers.into_iter().map(|provider| provider.id));
    }
    ids
}

fn kernel_principal_from_governance(principal: &GovernancePrincipal) -> KernelPrincipal {
    let kind = kitx_kernel::PrincipalKind::parse(principal.kind.as_str())
        .unwrap_or(kitx_kernel::PrincipalKind::LocalUser);
    let mut converted = KernelPrincipal::new(kind, principal.id.clone());
    converted.account_id = principal.account_id.clone();
    converted.device_id = principal.device_id.clone();
    converted.on_behalf_of = principal
        .on_behalf_of
        .as_ref()
        .map(|parent| Box::new(kernel_principal_from_governance(parent)));
    converted
}

/// 用 `kitx_packages::PackageStore` 实现 Node 的 `package.*` 方法（由组合根注入）。
pub struct StorePackageHost {
    pub store_root: PathBuf,
    pub standard_root: PathBuf,
    /// 安装成功后把返回的 providers[] 绑定并注册进 Kernel 所需的句柄。
    pub kernel: Arc<Kernel>,
    pub provider_runtime: Option<Arc<kitx_provider_runtime::ProviderRuntime>>,
    /// 显式信任根（--trusted-keys）；默认为空集，不会自动信任包里的 key。
    pub trusted_keys: kitx_packages::TrustedKeySet,
    /// 显式 operator 本地吊销快照（--revocation-list）；None=未检查（unknown）。
    pub revocation_list: Option<kitx_packages::RevocationList>,
}

impl StorePackageHost {
    fn open_store(
        &self,
        require_signature: bool,
    ) -> Result<kitx_packages::PackageStore, kitx_packages::PackageError> {
        let mut store =
            kitx_packages::PackageStore::open(self.store_root.clone(), self.standard_root.clone())?
                .with_trusted_keys(self.trusted_keys.clone());
        if let Some(list) = &self.revocation_list {
            store = store.with_revocation_list(list.clone());
        }
        Ok(if require_signature {
            store.with_signature_policy(kitx_packages::SignaturePolicy::RequireSignature)
        } else {
            store
        })
    }

    /// Wave14：install / alreadyInstalled 之后不再遍历 InstallResult.providers（alreadyInstalled
    /// 时它来自 receipt），而是用同一份可信重放函数：reverify 安装目录 + receipt_consistent +
    /// rv.providers + read_provider_manifest。只警告并跳过不可信包，绝不注册 receipt 伪造的 provider。
    fn register_install_result(&self, store: &kitx_packages::PackageStore) {
        let Some(runtime) = &self.provider_runtime else {
            return;
        };
        let report = replay_installed_providers(store, &self.kernel, runtime);
        for skipped in &report.skipped {
            eprintln!("[kitx-cli] {skipped}");
        }
    }
}

fn package_error_to_wire(error: kitx_packages::PackageError) -> WireError {
    let json = error.to_json_value();
    WireError {
        code: json
            .lookup("code")
            .and_then(JsonValue::as_str)
            .unwrap_or("lifecycle.package_invalid")
            .to_string(),
        layer: json
            .lookup("layer")
            .and_then(JsonValue::as_str)
            .unwrap_or("lifecycle")
            .to_string(),
        retryable: json
            .lookup("retryable")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        message: json
            .lookup("message")
            .and_then(JsonValue::as_str)
            .unwrap_or("package operation failed")
            .to_string(),
        details: json.lookup("details").cloned(),
    }
}

impl PackageHost for StorePackageHost {
    fn call(&self, method: &str, params: Option<&JsonValue>) -> Result<JsonValue, WireError> {
        let empty: Vec<(String, JsonValue)> = Vec::new();
        let object = match params {
            None => &empty,
            Some(value) => match value.as_object() {
                Some(object) => object,
                None => {
                    return Err(WireError::protocol(
                        "protocol.error",
                        "package methods require a JSON object params",
                    ));
                }
            },
        };
        let lookup = |key: &str| {
            object
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value)
        };
        match method {
            "package.list" => {
                let store = self.open_store(false).map_err(package_error_to_wire)?;
                let packages = store.list().map_err(package_error_to_wire)?;
                let array: Vec<JsonValue> = packages
                    .iter()
                    .map(|package| package.to_json_value())
                    .collect();
                Ok(wire::object(vec![("packages", JsonValue::Array(array))]))
            }
            "package.install" => {
                let require_signature = lookup("requireSignature")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                let store = self
                    .open_store(require_signature)
                    .map_err(package_error_to_wire)?;
                let installed = match (
                    lookup("path").and_then(JsonValue::as_str),
                    lookup("bytesBase64").and_then(JsonValue::as_str),
                ) {
                    (Some(_), Some(_)) => {
                        return Err(WireError::protocol(
                            "protocol.error",
                            "package.install takes either path or bytesBase64, not both",
                        ));
                    }
                    (Some(path), None) => store
                        .install_path(Path::new(path))
                        .map_err(package_error_to_wire)?,
                    (None, Some(encoded)) => {
                        let bytes = decode_base64(encoded).ok_or_else(|| {
                            WireError::protocol(
                                "protocol.error",
                                "package.install bytesBase64 is not valid base64",
                            )
                        })?;
                        store.install_bytes(&bytes).map_err(package_error_to_wire)?
                    }
                    (None, None) => {
                        return Err(WireError::protocol(
                            "protocol.error",
                            "package.install requires params.path (or params.bytesBase64)",
                        ));
                    }
                };
                // 安装成功（含 alreadyInstalled）后立刻绑定并注册：安装示例 Provider 后即可调用。
                self.register_install_result(&store);
                Ok(installed.to_json_value())
            }
            "package.remove" => {
                let package_id =
                    lookup("packageId")
                        .and_then(JsonValue::as_str)
                        .ok_or_else(|| {
                            WireError::protocol(
                                "protocol.error",
                                "package.remove requires params.packageId",
                            )
                        })?;
                let version = lookup("version")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| {
                        WireError::protocol(
                            "protocol.error",
                            "package.remove requires params.version",
                        )
                    })?;
                let manifest_digest = lookup("manifestDigest").and_then(JsonValue::as_str);
                let store = self.open_store(false).map_err(package_error_to_wire)?;
                // P2：remove 成功后在内存 Kernel 里注销该包已不再提供的 Provider（否则同一进程内仍可调用）。
                // Wave14：before/remaining 的 provider id 也必须来自重验一致的 rv.providers，
                // 不再由 receipt.providers 决定（否则伪造回执可诱导注销别的合法 Provider）。
                let before_providers = trusted_replayable_provider_ids(&store);
                let removed = store
                    .remove(package_id, version, manifest_digest)
                    .map_err(package_error_to_wire)?;
                if self.provider_runtime.is_some() && !before_providers.is_empty() {
                    let remaining = trusted_replayable_provider_ids(&store);
                    for provider_id in &before_providers {
                        if !remaining.contains(provider_id) {
                            self.kernel.unregister_provider(provider_id);
                        }
                    }
                }
                Ok(removed.to_json_value())
            }
            _ => Err(WireError::lifecycle(
                "lifecycle.unsupported_operation",
                "unknown package method",
            )),
        }
    }
}

/// 最小 base64 解码（仅用于 package.install 的 `bytesBase64`；容忍空白）。
pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut output = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in text.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push(((buffer >> bits) & 0xFF) as u8);
        }
    }
    if bits >= 6 {
        return None;
    }
    Some(output)
}
