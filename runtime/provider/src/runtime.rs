//! Provider 扩展面、注册表与执行后端。
//!
//! `ProviderRuntime` 是**执行后端**：它不定义 Invocation 状态机、结果信封、Grant 或路由策略。
//! Kernel 持有契约目录与路由；本运行时持有已注册的 Provider（manifest 视图 + 实现），
//! 负责 manifest 校验/注册、入参/出参 KTM 校验、协作取消检查、panic 隔离与错误映射。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use kitx_standard::contract::Standard;
use kitx_standard::json::JsonValue;

use crate::control::CancelSignal;
use crate::error::ProviderError;
use crate::manifest::{ManifestFlags, PermissionRequirement, ProviderManifest};
use crate::store::{ContractCatalog, ContractDocument};
use crate::util::{object, string, uint};

/// 原生 Provider 实现面（M2 仅支持 in-process `rust-native`）。
///
/// `manifest()` 返回完整的 `kitx.provider-manifest/1` 文档；注册时由运行时校验并固化。
/// `invoke()` 只会在输入已按契约校验、能力/主版本已匹配本 manifest 的 `provides` 后被调用。
/// 实现应在检查点调用 [`ProviderCall::check_cancelled`]；返回 `Err(cancelled)` 才表示已确认取消。
pub trait Provider: Send + Sync {
    fn manifest(&self) -> JsonValue;
    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, ProviderError>;
}

/// 一次能力调用的 handler 上下文。
pub struct ProviderCall<'a> {
    pub capability: &'a str,
    pub major: u32,
    /// 已按契约 `request` 校验过的输入。
    pub input: &'a JsonValue,
    /// 完整契约文档（供实现检查可选字段等；schema 已保证类型）。
    pub contract: &'a JsonValue,
    /// 协作取消观察者（可为 Kernel CallControl 的适配）。
    pub control: &'a dyn CancelSignal,
}

impl ProviderCall<'_> {
    pub fn is_cancelled(&self) -> bool {
        self.control.is_cancel_requested()
    }

    /// 检查点：已收到取消请求则返回 `cancelled`；否则 Ok。
    pub fn check_cancelled(&self) -> Result<(), ProviderError> {
        if self.is_cancelled() {
            Err(ProviderError::cancelled(
                "invocation was cancelled before completion",
            ))
        } else {
            Ok(())
        }
    }
}

/// 目录中的一条能力供给：宿主展示/路由所需的元数据快照。
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogEntry {
    pub capability: String,
    pub major: u32,
    /// 契约文档的 minor（非 Provider 版本）。
    pub minor: u32,
    pub contract_digest: String,
    pub summary: String,
    /// 契约状态：draft / stable / deprecated / removed。
    pub status: String,
    pub provider_id: String,
    pub provider_version: String,
    pub manifest_digest: String,
    pub runtime_kind: String,
    pub flags: ManifestFlags,
    pub permissions: Vec<PermissionRequirement>,
    pub contract: Arc<ContractDocument>,
}

impl CatalogEntry {
    pub fn key(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }

    /// 面向 IPC / CLI 的 JSON 形状（camelCase；只读展示，不是调用信封）。
    pub fn to_json(&self) -> JsonValue {
        let mut flag_fields: Vec<(&str, JsonValue)> = vec![
            ("testOnly", JsonValue::Bool(self.flags.test_only)),
            ("deprecated", JsonValue::Bool(self.flags.deprecated)),
            ("experimental", JsonValue::Bool(self.flags.experimental)),
        ];
        if let Some(replaced_by) = &self.flags.replaced_by {
            flag_fields.push(("replacedBy", string(replaced_by.clone())));
        }
        let permissions = self
            .permissions
            .iter()
            .map(|permission| {
                let mut fields: Vec<(&str, JsonValue)> =
                    vec![("scope", string(permission.scope.clone()))];
                if let Some(resource) = &permission.resource {
                    fields.push(("resource", string(resource.clone())));
                }
                if let Some(reason) = &permission.reason {
                    fields.push(("reason", string(reason.clone())));
                }
                object(fields)
            })
            .collect();
        object(vec![
            ("capability", string(self.capability.clone())),
            ("major", uint(self.major)),
            ("minor", uint(self.minor)),
            ("contractDigest", string(self.contract_digest.clone())),
            ("summary", string(self.summary.clone())),
            ("status", string(self.status.clone())),
            ("providerId", string(self.provider_id.clone())),
            ("providerVersion", string(self.provider_version.clone())),
            ("manifestDigest", string(self.manifest_digest.clone())),
            ("runtimeKind", string(self.runtime_kind.clone())),
            ("flags", object(flag_fields)),
            ("permissions", JsonValue::Array(permissions)),
        ])
    }
}

/// 执行后端的结果（Kernel 适配层负责把它映射为结果信封/错误类型）。
#[derive(Clone, Debug, PartialEq)]
pub enum ProviderOutcome {
    Succeeded { output: JsonValue },
    Failed { error: ProviderError },
    Cancelled { error: ProviderError },
}

impl ProviderOutcome {
    pub fn status(&self) -> &'static str {
        match self {
            ProviderOutcome::Succeeded { .. } => "succeeded",
            ProviderOutcome::Failed { .. } => "failed",
            ProviderOutcome::Cancelled { .. } => "cancelled",
        }
    }

    pub fn is_succeeded(&self) -> bool {
        matches!(self, ProviderOutcome::Succeeded { .. })
    }

    pub fn output(&self) -> Option<&JsonValue> {
        match self {
            ProviderOutcome::Succeeded { output } => Some(output),
            _ => None,
        }
    }

    pub fn error(&self) -> Option<&ProviderError> {
        match self {
            ProviderOutcome::Failed { error } | ProviderOutcome::Cancelled { error } => Some(error),
            ProviderOutcome::Succeeded { .. } => None,
        }
    }
}

/// 已注册的 Provider：manifest 视图 + 实现 + 它贡献的目录条目。
#[derive(Clone)]
pub struct RegisteredProvider {
    manifest: ProviderManifest,
    handler: Arc<dyn Provider>,
    entries: Vec<CatalogEntry>,
}

impl RegisteredProvider {
    pub fn manifest(&self) -> &ProviderManifest {
        &self.manifest
    }

    pub fn provider_id(&self) -> &str {
        self.manifest.id()
    }

    pub fn provider_version(&self) -> &str {
        self.manifest.version()
    }

    pub fn package_digest(&self) -> Option<&str> {
        self.manifest.package_digest()
    }

    pub fn test_only(&self) -> bool {
        self.manifest.test_only()
    }

    pub fn entries(&self) -> &[CatalogEntry] {
        &self.entries
    }
}

#[derive(Default)]
struct RuntimeState {
    providers: Vec<Arc<RegisteredProvider>>,
    catalog: Vec<CatalogEntry>,
}

fn rebuild_catalog(state: &mut RuntimeState) {
    let mut catalog: Vec<CatalogEntry> = state
        .providers
        .iter()
        .flat_map(|provider| provider.entries.iter().cloned())
        .collect();
    catalog.sort_by(|left, right| {
        left.capability
            .cmp(&right.capability)
            .then_with(|| left.major.cmp(&right.major))
            .then_with(|| left.provider_id.cmp(&right.provider_id))
            .then_with(|| left.provider_version.cmp(&right.provider_version))
    });
    state.catalog = catalog;
}

/// M2 最小 Provider Runtime：注册表 + 执行后端。内部用 RwLock，注册可在运行时热增删。
pub struct ProviderRuntime {
    standard: Standard,
    contracts: ContractCatalog,
    state: RwLock<RuntimeState>,
}

impl ProviderRuntime {
    /// 从标准目录（`<root>/samples/contracts/*.contract.json`）载入全部契约；不访问网络。
    pub fn new(standard: &Standard) -> Result<Self, ProviderError> {
        let contracts = ContractCatalog::load_standard_dir(&standard.root)?;
        Ok(Self {
            standard: standard.clone(),
            contracts,
            state: RwLock::new(RuntimeState::default()),
        })
    }

    /// 标准根取 `KITX_STANDARD` / `KITX_STANDARD_DIR` / `./standard`（同 kitx-standard）。
    pub fn from_env() -> Result<Self, ProviderError> {
        Self::new(&Standard::from_env())
    }

    pub fn standard(&self) -> &Standard {
        &self.standard
    }

    pub fn contracts(&self) -> &ContractCatalog {
        &self.contracts
    }

    pub fn contract(&self, capability: &str, major: u32) -> Option<Arc<ContractDocument>> {
        self.contracts.get(capability, major).cloned()
    }

    fn read_state(&self) -> RwLockReadGuard<'_, RuntimeState> {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_state(&self) -> RwLockWriteGuard<'_, RuntimeState> {
        self.state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 注册一个 Provider（校验 manifest、契约摘要、平台/trust 与冲突）。
    ///
    /// - Manifest 经 `kitx_standard::manifest::validate_manifest` 校验（含 contractDigest 逐字比对）。
    /// - 同一 `provider.id`：仅允许同版本同 manifest 摘要的重注册（替换实现，幂等）；否则 `provider_conflict`。
    /// - 任一 `capability@major` 已被其它 Provider 占用：`binding_conflict`，整份拒绝、不部分注册。
    /// - 返回本次注册贡献的目录条目（按 manifest `provides` 顺序）。
    pub fn register(
        &self,
        provider: Arc<dyn Provider>,
    ) -> Result<Vec<CatalogEntry>, ProviderError> {
        let manifest = ProviderManifest::parse(provider.manifest(), &self.standard)?;

        // 平台过滤：manifest 声明必须包含当前平台；不支持时拒绝加载（不静默降级）。
        if !manifest.supports_current_platform() {
            return Err(ProviderError::unsupported_operation(format!(
                "provider {} does not support the current platform",
                manifest.id()
            )));
        }
        // M2 只接受 in-process 的 rust-native 原生实现。
        if manifest.runtime_kind() != "rust-native" {
            return Err(ProviderError::unsupported_operation(format!(
                "provider {} uses runtime kind {}, which this M2 runtime does not support",
                manifest.id(),
                manifest.runtime_kind()
            )));
        }

        let mut state = self.write_state();
        let existing_index = state
            .providers
            .iter()
            .position(|registered| registered.manifest.id() == manifest.id());
        if let Some(index) = existing_index {
            let previous = &state.providers[index].manifest;
            if previous.version() != manifest.version() || previous.digest() != manifest.digest() {
                return Err(ProviderError::invalid_argument(
                    "provider id is already registered with a different version or manifest",
                )
                .with_reason("provider_conflict"));
            }
        }

        for offer in manifest.provides() {
            let taken_by_other = state
                .providers
                .iter()
                .enumerate()
                .any(|(index, registered)| {
                    Some(index) != existing_index
                        && registered.entries.iter().any(|entry| {
                            entry.capability == offer.capability && entry.major == offer.major
                        })
                });
            if taken_by_other {
                return Err(ProviderError::invalid_argument(format!(
                    "capability {}@{} already has an active provider",
                    offer.capability, offer.major
                ))
                .with_reason("binding_conflict"));
            }
        }

        let mut entries: Vec<CatalogEntry> = Vec::with_capacity(manifest.provides().len());
        for offer in manifest.provides() {
            let contract = self
                .contracts
                .get(&offer.capability, offer.major)
                .ok_or_else(|| {
                    ProviderError::capability_unavailable(format!(
                        "no contract is loaded for {}@{}",
                        offer.capability, offer.major
                    ))
                })?;
            if contract.digest() != offer.contract_digest {
                return Err(ProviderError::contract_mismatch(format!(
                    "provider {} declares a contract digest that does not match {}@{}",
                    manifest.id(),
                    offer.capability,
                    offer.major
                )));
            }
            entries.push(CatalogEntry {
                capability: offer.capability.clone(),
                major: offer.major,
                minor: contract.minor(),
                contract_digest: offer.contract_digest.clone(),
                summary: contract.summary().to_string(),
                status: contract.status().to_string(),
                provider_id: manifest.id().to_string(),
                provider_version: manifest.version().to_string(),
                manifest_digest: manifest.digest().to_string(),
                runtime_kind: manifest.runtime_kind().to_string(),
                flags: manifest.flags().clone(),
                permissions: contract.permissions(),
                contract: contract.clone(),
            });
        }

        let result = entries.clone();
        if let Some(index) = existing_index {
            state.providers.remove(index);
        }
        state.providers.push(Arc::new(RegisteredProvider {
            manifest,
            handler: provider,
            entries,
        }));
        rebuild_catalog(&mut state);
        Ok(result)
    }

    /// 移除某个 `provider.id` 的全部目录条目；返回是否确有移除。
    pub fn unregister(&self, provider_id: &str) -> bool {
        let mut state = self.write_state();
        let before = state.providers.len();
        state
            .providers
            .retain(|registered| registered.manifest.id() != provider_id);
        let removed = state.providers.len() != before;
        if removed {
            rebuild_catalog(&mut state);
        }
        removed
    }

    /// 目录快照（按 capability、major、provider_id、provider_version 排序，确定性）。
    pub fn catalog(&self) -> Vec<CatalogEntry> {
        self.read_state().catalog.clone()
    }

    /// 已注册 Provider 快照（按注册顺序）；供 Kernel 适配层构造 ProviderDescriptor。
    pub fn providers(&self) -> Vec<Arc<RegisteredProvider>> {
        self.read_state().providers.clone()
    }

    pub fn provider(&self, provider_id: &str) -> Option<Arc<RegisteredProvider>> {
        self.read_state()
            .providers
            .iter()
            .find(|registered| registered.manifest.id() == provider_id)
            .cloned()
    }

    /// 按 `capability@major` 执行（注册表保证同一 `capability@major` 最多一个 active Provider）。
    pub fn execute(
        &self,
        capability: &str,
        major: u32,
        input: &JsonValue,
        control: &dyn CancelSignal,
    ) -> ProviderOutcome {
        let selected = {
            let state = self.read_state();
            state.providers.iter().find_map(|registered| {
                registered
                    .entries
                    .iter()
                    .find(|entry| entry.capability == capability && entry.major == major)
                    .map(|entry| (registered.clone(), entry.clone()))
            })
        };
        match selected {
            Some((registered, entry)) => {
                execute_selected(registered.as_ref(), &entry, input, control)
            }
            None => {
                let state = self.read_state();
                let any_major = state.providers.iter().any(|registered| {
                    registered
                        .entries
                        .iter()
                        .any(|entry| entry.capability == capability)
                });
                drop(state);
                if any_major {
                    ProviderOutcome::Failed {
                        error: ProviderError::version_not_supported(format!(
                            "no provider supports {}@{}",
                            capability, major
                        ))
                        .with_reason("major_not_supported"),
                    }
                } else {
                    ProviderOutcome::Failed {
                        error: ProviderError::capability_unavailable(format!(
                            "no provider offers capability {}",
                            capability
                        )),
                    }
                }
            }
        }
    }

    /// 指定 Provider 的执行入口（Kernel 适配层用它把调用锁定到实际绑定的 Provider 对象）。
    pub fn execute_by_provider(
        &self,
        provider_id: &str,
        capability: &str,
        major: u32,
        input: &JsonValue,
        control: &dyn CancelSignal,
    ) -> ProviderOutcome {
        let selected = {
            let state = self.read_state();
            state
                .providers
                .iter()
                .find(|registered| registered.manifest.id() == provider_id)
                .and_then(|registered| {
                    registered
                        .entries
                        .iter()
                        .find(|entry| entry.capability == capability && entry.major == major)
                        .map(|entry| (registered.clone(), entry.clone()))
                })
        };
        match selected {
            Some((registered, entry)) => {
                execute_selected(registered.as_ref(), &entry, input, control)
            }
            None => ProviderOutcome::Failed {
                error: ProviderError::capability_unavailable(format!(
                    "provider {} does not offer {}@{}",
                    provider_id, capability, major
                )),
            },
        }
    }
}

/// 实际执行：取消预检 → 入参校验 → 调用 handler（catch_unwind）→ 出参校验。
fn execute_selected(
    registered: &RegisteredProvider,
    entry: &CatalogEntry,
    input: &JsonValue,
    control: &dyn CancelSignal,
) -> ProviderOutcome {
    if control.is_cancel_requested() {
        return ProviderOutcome::Cancelled {
            error: ProviderError::cancelled("invocation was cancelled before execution started"),
        };
    }

    let contract = entry.contract.as_ref();
    if let Err(error) = contract.validate_request(input) {
        return ProviderOutcome::Failed {
            error: ProviderError::from_kitx(&error),
        };
    }

    let capability = entry.capability.as_str();
    let major = entry.major;
    let provider_id = registered.manifest.id();
    let call = ProviderCall {
        capability,
        major,
        input,
        contract: contract.document(),
        control,
    };
    let result = catch_unwind(AssertUnwindSafe(|| registered.handler.invoke(call)));
    match result {
        Err(_) => ProviderOutcome::Failed {
            error: ProviderError::internal(format!(
                "provider {} panicked while executing {}@{}",
                provider_id, capability, major
            )),
        },
        Ok(Err(error)) => {
            if error.code() == "cancelled" {
                ProviderOutcome::Cancelled { error }
            } else {
                ProviderOutcome::Failed { error }
            }
        }
        Ok(Ok(output)) => match contract.validate_response(&output) {
            Ok(()) => ProviderOutcome::Succeeded { output },
            Err(error) => ProviderOutcome::Failed {
                error: ProviderError::internal(format!(
                    "provider {} produced output that does not match {}@{}: {}",
                    provider_id, capability, major, error.message
                )),
            },
        },
    }
}
