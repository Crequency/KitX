//! 系统底线（06 §4）的真实数据模型与判据。
//!
//! 这里回答的是「按已知事实，这个动作的**系统底线**是否可确认满足」：签名有效、来源未吊销、
//! 平台兼容、权限清单可解析。它不是 Permission/Grant 判定，也不是自主性档位。
//!
//! 设计原则：
//! - **三值加不适用**：`Pass` 只在有正面证据时出现；`Fail` 表示已知违反；`Unknown` 表示缺少
//!   证据或无法验证（例如包签名存在但未做密码学验签）。`Unknown` 与 `Fail` 一样**阻断**
//!   （`is_clear()` 为 false）；只有 `NotApplicable` 表示该维度对这类动作没有意义。
//! - **事实与判据分离**：宿主（Node）填 `BaselineFacts`，本模块的 `evaluate_baseline` 给结论。
//!   宿主不能直接写一个 `BaselineReport::clear()` 当作通过。
//! - **内建/仓内 Provider 没有包签名语义**：这类来源的签名/发布者吊销维度是 `NotApplicable`，
//!   并在 notes 说明来源与 `testOnly`；这不是「签名已验证」。
//! - **Grant / WorkflowSave 不执行 Provider 代码**：四维 `NotApplicable`；Grant 资格仍由
//!   Kernel/Governance 判定，不因签名语义被卡住。

use std::collections::BTreeSet;

use kitx_standard::json::JsonValue;

use crate::approval::ActionRequest;
use crate::autonomy::ActionClass;
use crate::host::BaselineGuard;
use crate::json::{strings, Obj};

/// 单个底线维度的结论。`Unknown` 与 `Fail` 都阻断；`NotApplicable` 不阻断。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaselineCheck {
    Pass,
    Fail,
    Unknown,
    NotApplicable,
}

impl BaselineCheck {
    pub fn as_str(self) -> &'static str {
        match self {
            BaselineCheck::Pass => "pass",
            BaselineCheck::Fail => "fail",
            BaselineCheck::Unknown => "unknown",
            BaselineCheck::NotApplicable => "not_applicable",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "pass" => BaselineCheck::Pass,
            "fail" => BaselineCheck::Fail,
            "unknown" => BaselineCheck::Unknown,
            "not_applicable" => BaselineCheck::NotApplicable,
            _ => return None,
        })
    }

    /// 该结论是否阻止动作（Fail 与 Unknown 都阻止）。
    pub fn blocks(self) -> bool {
        matches!(self, BaselineCheck::Fail | BaselineCheck::Unknown)
    }

    pub fn is_pass(self) -> bool {
        matches!(self, BaselineCheck::Pass)
    }
}

/// 四维基线报告。只有四项都不阻断时才 `is_clear()`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaselineReport {
    pub signature: BaselineCheck,
    pub source_revocation: BaselineCheck,
    pub platform: BaselineCheck,
    pub permissions: BaselineCheck,
    /// 事实、判据与缺失说明；必须能解释为什么是 Unknown/Fail。
    pub notes: Vec<String>,
}

impl Default for BaselineReport {
    /// 安全的缺省：未提供任何事实 → 全部 Unknown（阻断），不是 clear。
    fn default() -> Self {
        Self::unknown("未提供基线事实（默认 Unknown，不放行）")
    }
}

impl BaselineReport {
    /// 四项全部 Pass。**仅用于测试替身或明确信任的调用方**；真实宿主应使用
    /// `evaluate_baseline`，不能拿它当默认值。
    pub fn clear() -> Self {
        Self {
            signature: BaselineCheck::Pass,
            source_revocation: BaselineCheck::Pass,
            platform: BaselineCheck::Pass,
            permissions: BaselineCheck::Pass,
            notes: Vec::new(),
        }
    }

    /// 四项全部 Unknown，附一条说明。
    pub fn unknown(note: impl Into<String>) -> Self {
        Self {
            signature: BaselineCheck::Unknown,
            source_revocation: BaselineCheck::Unknown,
            platform: BaselineCheck::Unknown,
            permissions: BaselineCheck::Unknown,
            notes: vec![note.into()],
        }
    }

    /// 四项全部 NotApplicable，附一条说明。
    pub fn not_applicable(note: impl Into<String>) -> Self {
        Self {
            signature: BaselineCheck::NotApplicable,
            source_revocation: BaselineCheck::NotApplicable,
            platform: BaselineCheck::NotApplicable,
            permissions: BaselineCheck::NotApplicable,
            notes: vec![note.into()],
        }
    }

    /// 是否不存在阻断项（Pass 或 NotApplicable）。
    pub fn is_clear(&self) -> bool {
        !(self.signature.blocks()
            || self.source_revocation.blocks()
            || self.platform.blocks()
            || self.permissions.blocks())
    }

    /// 首个（汇总的）阻断原因；`None` 表示四项都可确认不阻断。
    pub fn first_violation(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        for (label, check) in [
            ("签名", self.signature),
            ("来源吊销", self.source_revocation),
            ("平台兼容", self.platform),
            ("权限清单", self.permissions),
        ] {
            if check.blocks() {
                parts.push(format!("{}={}", label, check.as_str()));
            }
        }
        if parts.is_empty() {
            return None;
        }
        let mut message = parts.join("、");
        if !self.notes.is_empty() {
            message.push_str("；");
            message.push_str(&self.notes.join("；"));
        }
        Some(message)
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("signature", self.signature.as_str())
            .str("sourceRevocation", self.source_revocation.as_str())
            .str("platform", self.platform.as_str())
            .str("permissions", self.permissions.as_str())
            .bool("clear", self.is_clear())
            .value("notes", strings(&self.notes))
            .build()
    }
}

/// 动作背后 Provider 的来源类别（由宿主据真实登记/安装事实填写）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderOrigin {
    /// 内建或仓内实现（编译进宿主/随源码分发）：没有包签名和外部发布者吊销语义。
    BuiltinOrInRepo { kind: String, test_only: bool },
    /// KXP 包：签名、吊销、平台等事实来自包管理器/发布者信任根。
    Package { package_digest: Option<String> },
    /// 宿主无法确定来源（如未知 provider、索引缺 offer）。
    Unknown { reason: String },
}

impl ProviderOrigin {
    pub fn unknown(reason: impl Into<String>) -> Self {
        ProviderOrigin::Unknown {
            reason: reason.into(),
        }
    }
}

/// 包签名事实。`Verified` 只能来自真实的密码学验证；M2 的 `SignatureReport.verified` 恒为
/// false，因此当前只能得到 `Absent` / `PresentUnverified`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignatureFacts {
    Verified {
        key_id: Option<String>,
    },
    Invalid {
        reason: String,
    },
    /// 包内没有签名文件（manifest 的 signatures / signatures 目录均为空）。
    Absent,
    /// 签名文件存在，但宿主没有完成验签（不得称为已验签）。
    PresentUnverified {
        artifacts: Vec<String>,
        reason: String,
    },
    Unknown {
        reason: String,
    },
}

/// 来源（发布者/包）吊销事实。当前仓库没有发布者吊销列表；不得编造 `NotRevoked`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevocationFacts {
    NotRevoked {
        source: String,
    },
    Revoked {
        source: String,
        detail: Option<String>,
    },
    /// 没有可查询的发布者吊销源（未知，阻断）。
    NoRevocationSource {
        reason: String,
    },
    Unknown {
        reason: String,
    },
}

/// 平台声明与宿主平台。使用 Provider manifest 的命名：os = windows/linux/macos/android/ios，
/// arch = x86_64/aarch64/x86/armv7。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformFacts {
    pub declared_os: Vec<String>,
    pub declared_arch: Vec<String>,
    pub host_os: String,
    pub host_arch: String,
}

/// 权限清单事实：契约/manifest 声明是否成功解析、声明项、动作事实携带的项。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PermissionFacts {
    /// `Some(true)` 已解析；`Some(false)` 解析失败；`None` 无信息。
    pub declarations_parsed: Option<bool>,
    /// 声明的要求（scope 字符串）；`None` = 未知；`Some(vec![])` = 已知无权限要求。
    pub declared: Option<Vec<String>>,
    /// 动作事实（ActionRequest.permissions）中携带的权限项。
    pub effective: Vec<String>,
    pub notes: Vec<String>,
}

/// 宿主对当前动作收集的基线事实。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaselineFacts {
    /// 这些事实属于哪个 Provider id（不含 `@version`）。
    pub provider_id: Option<String>,
    pub origin: ProviderOrigin,
    pub signature: SignatureFacts,
    pub revocation: RevocationFacts,
    pub platform: Option<PlatformFacts>,
    pub permissions: PermissionFacts,
    pub notes: Vec<String>,
}

impl BaselineFacts {
    /// 完全没有事实的保守占位：来源 Unknown，四维都会是 Unknown。
    pub fn unknown(provider_id: Option<String>, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            provider_id,
            origin: ProviderOrigin::Unknown {
                reason: reason.clone(),
            },
            signature: SignatureFacts::Unknown {
                reason: reason.clone(),
            },
            revocation: RevocationFacts::Unknown { reason },
            platform: None,
            permissions: PermissionFacts::default(),
            notes: Vec::new(),
        }
    }
}

/// 宿主侧的事实源：`EvaluatedBaselineGuard` 调它拿事实，再按统一判据评估。
/// 实现方必须只返回查到的真实事实；查不到用 `Unknown` 并写 notes，不能填 `Verified`/`NotRevoked`。
pub trait BaselineFactSource {
    fn facts_for(&self, action: &ActionRequest) -> BaselineFacts;
}

/// 把 `BaselineFactSource` 适配成 Runtime 需要的 `BaselineGuard`。
pub struct EvaluatedBaselineGuard<S> {
    source: S,
}

impl<S> EvaluatedBaselineGuard<S> {
    pub fn new(source: S) -> Self {
        Self { source }
    }

    pub fn source(&self) -> &S {
        &self.source
    }
}

impl<S: BaselineFactSource> BaselineGuard for EvaluatedBaselineGuard<S> {
    fn check(&self, action: &ActionRequest) -> BaselineReport {
        evaluate_baseline(action, &self.source.facts_for(action))
    }
}

/// 取 Provider 的基础 id（去掉 `@version` 后缀）。
pub fn provider_base_id(provider: &str) -> &str {
    provider
        .split_once('@')
        .map(|(id, _)| id)
        .unwrap_or(provider)
}

/// 把 `std::env::consts::OS` 归一成 manifest 命名。
pub fn host_os_for_manifest() -> String {
    match std::env::consts::OS {
        "windows" => "windows".to_string(),
        "linux" => "linux".to_string(),
        "macos" => "macos".to_string(),
        "android" => "android".to_string(),
        "ios" => "ios".to_string(),
        other => other.to_string(),
    }
}

/// 把 `std::env::consts::ARCH` 归一成 manifest 命名（ARMv7 的 `target_arch` 在 Rust 里是
/// `arm`，manifest 用 `armv7`；只有真的启用了 v7 特性才映射）。
pub fn host_arch_for_manifest() -> String {
    if std::env::consts::ARCH == "arm" {
        if cfg!(all(target_arch = "arm", target_feature = "v7")) {
            "armv7".to_string()
        } else {
            "arm".to_string()
        }
    } else {
        std::env::consts::ARCH.to_string()
    }
}

/// 真实判据：按动作类别与事实给 `BaselineReport`。
pub fn evaluate_baseline(action: &ActionRequest, facts: &BaselineFacts) -> BaselineReport {
    match action.class {
        ActionClass::GrantRequest => {
            return BaselineReport::not_applicable(
                "Grant 申请不执行 Provider 代码：签名/吊销/平台/权限清单不适用；资格仍由 Kernel/Governance 判定",
            );
        }
        ActionClass::WorkflowSave => {
            return BaselineReport::not_applicable(
                "Workflow 保存不执行代码：不在代码信任基线范围，走 harness/workflow 审批",
            );
        }
        ActionClass::ReadOnlyTool | ActionClass::SideEffectTool | ActionClass::ProviderInstall => {}
    }

    let mut notes = facts.notes.clone();
    let expected_provider = match action.class {
        ActionClass::ProviderInstall => action
            .install
            .as_ref()
            .map(|install| install.provider_id.clone())
            .or_else(|| action.provider.clone()),
        _ => action
            .provider
            .as_ref()
            .map(|provider| provider_base_id(provider).to_string()),
    };
    let expected_provider = match expected_provider {
        Some(provider) if !provider.trim().is_empty() => provider,
        _ => {
            return report_all_unknown(
                notes,
                "动作没有 provider 标识，无法把基线事实绑定到实际实现",
            );
        }
    };
    match &facts.provider_id {
        Some(provider) if provider == &expected_provider => {}
        Some(provider) => {
            return report_all_unknown(
                notes,
                format!("基线事实属于 provider {provider}，与动作的 {expected_provider} 不一致"),
            );
        }
        None => {
            return report_all_unknown(notes, "基线事实没有 provider_id，无法确认归属");
        }
    }

    let action_package_digest = match action.class {
        ActionClass::ProviderInstall => action
            .install
            .as_ref()
            .and_then(|install| install.package_digest.clone()),
        _ => None,
    };

    match &facts.origin {
        ProviderOrigin::Unknown { reason } => {
            report_all_unknown(notes, format!("Provider 来源未知：{reason}"))
        }
        ProviderOrigin::BuiltinOrInRepo { kind, test_only } => {
            notes.push(format!(
                "Provider 来源：{kind}（内建/仓内），没有包签名与发布者吊销语义"
            ));
            if *test_only {
                notes.push("注意：该 Provider 标记 testOnly（测试/模拟实现）".to_string());
            }
            // 内建/仓内实现编译进宿主（in-process），平台兼容由构建保证；只有 manifest 明确声明
            // 了平台列表时才据其比对。
            let platform = match facts.platform.as_ref() {
                Some(platform) => evaluate_platform(Some(platform), &mut notes),
                None => {
                    notes.push(
                        "内建/仓内实现编译进宿主，平台兼容由构建保证（无 manifest 平台声明）"
                            .to_string(),
                    );
                    BaselineCheck::NotApplicable
                }
            };
            let permissions = evaluate_permissions(action, &facts.permissions, &mut notes);
            BaselineReport {
                signature: BaselineCheck::NotApplicable,
                source_revocation: BaselineCheck::NotApplicable,
                platform,
                permissions,
                notes,
            }
        }
        ProviderOrigin::Package { package_digest } => {
            let signature = evaluate_signature(
                &facts.signature,
                package_digest.as_deref(),
                action_package_digest.as_deref(),
                &mut notes,
            );
            let source_revocation = evaluate_revocation(&facts.revocation, &mut notes);
            let platform = evaluate_platform(facts.platform.as_ref(), &mut notes);
            let permissions = evaluate_permissions(action, &facts.permissions, &mut notes);
            BaselineReport {
                signature,
                source_revocation,
                platform,
                permissions,
                notes,
            }
        }
    }
}

fn report_all_unknown(mut notes: Vec<String>, reason: impl Into<String>) -> BaselineReport {
    notes.push(reason.into());
    BaselineReport {
        signature: BaselineCheck::Unknown,
        source_revocation: BaselineCheck::Unknown,
        platform: BaselineCheck::Unknown,
        permissions: BaselineCheck::Unknown,
        notes,
    }
}

fn evaluate_signature(
    signature: &SignatureFacts,
    facts_digest: Option<&str>,
    action_digest: Option<&str>,
    notes: &mut Vec<String>,
) -> BaselineCheck {
    if let (Some(facts_digest), Some(action_digest)) = (facts_digest, action_digest) {
        if facts_digest != action_digest {
            notes.push(format!(
                "包摘要不一致：事实 {facts_digest} ≠ 动作 {action_digest}，签名结论不能用于该包"
            ));
            return BaselineCheck::Unknown;
        }
    }
    match signature {
        SignatureFacts::Verified { key_id } => {
            notes.push(match key_id {
                Some(key_id) => format!("包签名已验证（key {key_id}）"),
                None => "包签名已验证".to_string(),
            });
            BaselineCheck::Pass
        }
        SignatureFacts::Invalid { reason } => {
            notes.push(format!("包签名无效：{reason}"));
            BaselineCheck::Fail
        }
        SignatureFacts::Absent => {
            notes.push("包没有签名文件（absent）：签名无效".to_string());
            BaselineCheck::Fail
        }
        SignatureFacts::PresentUnverified { artifacts, reason } => {
            notes.push(format!(
                "包签名存在但未验证（{} 个签名文件）：{reason}",
                artifacts.len()
            ));
            BaselineCheck::Unknown
        }
        SignatureFacts::Unknown { reason } => {
            notes.push(format!("签名状态未知：{reason}"));
            BaselineCheck::Unknown
        }
    }
}

fn evaluate_revocation(revocation: &RevocationFacts, notes: &mut Vec<String>) -> BaselineCheck {
    match revocation {
        RevocationFacts::NotRevoked { source } => {
            notes.push(format!("来源未吊销（{source}）"));
            BaselineCheck::Pass
        }
        RevocationFacts::Revoked { source, detail } => {
            notes.push(match detail {
                Some(detail) => format!("来源已吊销（{source}）：{detail}"),
                None => format!("来源已吊销（{source}）"),
            });
            BaselineCheck::Fail
        }
        RevocationFacts::NoRevocationSource { reason } => {
            notes.push(format!("没有可查询的发布者吊销源：{reason}"));
            BaselineCheck::Unknown
        }
        RevocationFacts::Unknown { reason } => {
            notes.push(format!("来源吊销状态未知：{reason}"));
            BaselineCheck::Unknown
        }
    }
}

fn evaluate_platform(platform: Option<&PlatformFacts>, notes: &mut Vec<String>) -> BaselineCheck {
    let Some(platform) = platform else {
        notes.push("没有平台声明事实".to_string());
        return BaselineCheck::Unknown;
    };
    let host_os = platform.host_os.trim().to_ascii_lowercase();
    let host_arch = platform.host_arch.trim().to_ascii_lowercase();
    if host_os.is_empty() || host_arch.is_empty() {
        notes.push("宿主平台未知".to_string());
        return BaselineCheck::Unknown;
    }
    if platform.declared_os.is_empty() || platform.declared_arch.is_empty() {
        notes.push("平台声明为空（未声明 os/arch）".to_string());
        return BaselineCheck::Unknown;
    }
    let os_ok = platform
        .declared_os
        .iter()
        .any(|os| os.trim().eq_ignore_ascii_case(&host_os));
    let arch_ok = platform
        .declared_arch
        .iter()
        .any(|arch| arch.trim().eq_ignore_ascii_case(&host_arch));
    if os_ok && arch_ok {
        notes.push(format!("平台兼容：声明包含宿主 {host_os}/{host_arch}"));
        BaselineCheck::Pass
    } else {
        notes.push(format!(
            "平台不兼容：宿主 {host_os}/{host_arch}，声明 os=[{}] arch=[{}]",
            platform.declared_os.join(","),
            platform.declared_arch.join(",")
        ));
        BaselineCheck::Fail
    }
}

fn permission_string_is_valid(scope: &str) -> bool {
    let trimmed = scope.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= 256
        && !trimmed.chars().any(|character| character.is_control())
}

fn evaluate_permissions(
    action: &ActionRequest,
    facts: &PermissionFacts,
    notes: &mut Vec<String>,
) -> BaselineCheck {
    notes.extend(facts.notes.iter().cloned());
    match facts.declarations_parsed {
        Some(false) => {
            notes.push("权限声明无法解析".to_string());
            return BaselineCheck::Fail;
        }
        Some(true) => {}
        None => {
            notes.push("权限声明是否成功解析未知".to_string());
            return BaselineCheck::Unknown;
        }
    }
    let Some(declared) = &facts.declared else {
        notes.push("没有权限声明清单".to_string());
        return BaselineCheck::Unknown;
    };
    if declared
        .iter()
        .any(|scope| !permission_string_is_valid(scope))
    {
        notes.push("权限声明含空白/控制字符/超长项，无法解析".to_string());
        return BaselineCheck::Fail;
    }
    if action
        .permissions
        .iter()
        .any(|scope| !permission_string_is_valid(scope))
    {
        notes.push("动作事实的权限项无法解析".to_string());
        return BaselineCheck::Fail;
    }
    if action.class == ActionClass::ProviderInstall {
        // 安装动作没有已生效的权限；只检查候选包声明的权限清单可解析。
        notes.push(format!(
            "候选 Provider 的权限声明可解析（{} 项）",
            declared.len()
        ));
        return BaselineCheck::Pass;
    }
    let action_set: BTreeSet<&str> = action.permissions.iter().map(String::as_str).collect();
    let facts_set: BTreeSet<&str> = facts.effective.iter().map(String::as_str).collect();
    if action_set != facts_set {
        notes.push("动作事实的权限清单与基线事实的 effective 不一致".to_string());
        return BaselineCheck::Unknown;
    }
    let declared_set: BTreeSet<&str> = declared.iter().map(String::as_str).collect();
    if declared_set == facts_set {
        notes.push(format!(
            "权限清单可解析且与契约声明一致（{} 项）",
            declared.len()
        ));
        BaselineCheck::Pass
    } else {
        notes.push(format!(
            "动作权限清单与契约声明不一致：声明 {} 项 / 动作 {} 项",
            declared.len(),
            facts_set.len()
        ));
        BaselineCheck::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::CapabilityRef;
    use crate::capability::{GrantRequest, InstallRequest};
    use kitx_kernel::Effects;

    fn tool_action() -> ActionRequest {
        ActionRequest::for_tool(
            CapabilityRef::new("kitx.demo.echo", 1),
            "调用 kitx.demo.echo@1",
            Effects::Reads,
            false,
        )
        .with_provider("example.provider@1.0.0")
        .with_permissions(vec!["demo.read".to_string()])
        .with_node("node-a")
        .with_input(JsonValue::Null)
    }

    fn builtin_facts() -> BaselineFacts {
        BaselineFacts {
            provider_id: Some("example.provider".to_string()),
            origin: ProviderOrigin::BuiltinOrInRepo {
                kind: "in_repo".to_string(),
                test_only: false,
            },
            signature: SignatureFacts::Absent,
            revocation: RevocationFacts::NoRevocationSource {
                reason: "内建/仓内无发布者吊销源".to_string(),
            },
            platform: Some(PlatformFacts {
                declared_os: vec!["windows".to_string(), "linux".to_string()],
                declared_arch: vec!["x86_64".to_string(), "aarch64".to_string()],
                host_os: "windows".to_string(),
                host_arch: "x86_64".to_string(),
            }),
            permissions: PermissionFacts {
                declarations_parsed: Some(true),
                declared: Some(vec!["demo.read".to_string()]),
                effective: vec!["demo.read".to_string()],
                notes: Vec::new(),
            },
            notes: Vec::new(),
        }
    }

    fn package_facts() -> BaselineFacts {
        let mut facts = builtin_facts();
        facts.origin = ProviderOrigin::Package {
            package_digest: Some("sha256:aaaa".to_string()),
        };
        facts.signature = SignatureFacts::Verified {
            key_id: Some("publisher-key-1".to_string()),
        };
        facts.revocation = RevocationFacts::NotRevoked {
            source: "test-revocation-source".to_string(),
        };
        facts
    }

    #[test]
    fn default_report_is_unknown_and_blocks() {
        let report = BaselineReport::default();
        assert!(!report.is_clear());
        assert_eq!(report.signature, BaselineCheck::Unknown);
        assert!(report
            .first_violation()
            .expect("violation")
            .contains("签名=unknown"));
    }

    #[test]
    fn only_pass_or_not_applicable_counts_as_clear() {
        assert!(BaselineReport::clear().is_clear());
        assert_eq!(BaselineReport::clear().first_violation(), None);
        assert!(BaselineReport::not_applicable("no code").is_clear());
        assert!(!BaselineReport::unknown("no facts").is_clear());
        let mut report = BaselineReport::clear();
        report.platform = BaselineCheck::Unknown;
        assert!(!report.is_clear());
        assert!(report
            .first_violation()
            .expect("violation")
            .contains("平台兼容=unknown"));
    }

    #[test]
    fn reports_serialize_all_four_checks_and_clear_flag() {
        let report = BaselineReport::unknown("缺事实");
        let json = report.to_json();
        assert_eq!(
            json.lookup("signature").and_then(|value| value.as_str()),
            Some("unknown")
        );
        assert_eq!(
            json.lookup("sourceRevocation")
                .and_then(|value| value.as_str()),
            Some("unknown")
        );
        assert_eq!(
            json.lookup("platform").and_then(|value| value.as_str()),
            Some("unknown")
        );
        assert_eq!(
            json.lookup("permissions").and_then(|value| value.as_str()),
            Some("unknown")
        );
        assert_eq!(
            json.lookup("clear").and_then(|value| value.as_bool()),
            Some(false)
        );
    }

    #[test]
    fn builtin_or_in_repo_is_clear_without_claiming_signature_verified() {
        let report = evaluate_baseline(&tool_action(), &builtin_facts());
        assert!(report.is_clear(), "notes: {:?}", report.notes);
        assert_eq!(report.signature, BaselineCheck::NotApplicable);
        assert_eq!(report.source_revocation, BaselineCheck::NotApplicable);
        assert!(report.notes.iter().any(|note| note.contains("in_repo")));
    }

    #[test]
    fn builtin_without_manifest_platform_is_not_applicable_not_unknown() {
        let mut facts = builtin_facts();
        facts.platform = None;
        let report = evaluate_baseline(&tool_action(), &facts);
        assert!(report.is_clear(), "notes: {:?}", report.notes);
        assert_eq!(report.platform, BaselineCheck::NotApplicable);
        assert!(report.notes.iter().any(|note| note.contains("构建保证")));
    }

    #[test]
    fn test_only_provider_is_flagged_in_notes_but_does_not_change_origin_semantics() {
        let mut facts = builtin_facts();
        facts.origin = ProviderOrigin::BuiltinOrInRepo {
            kind: "in_repo".to_string(),
            test_only: true,
        };
        let report = evaluate_baseline(&tool_action(), &facts);
        assert!(report.is_clear());
        assert!(report.notes.iter().any(|note| note.contains("testOnly")));
    }

    #[test]
    fn package_with_verified_signature_and_revocation_source_passes() {
        let report = evaluate_baseline(&tool_action(), &package_facts());
        assert!(report.is_clear(), "notes: {:?}", report.notes);
        assert_eq!(report.signature, BaselineCheck::Pass);
        assert_eq!(report.source_revocation, BaselineCheck::Pass);
    }

    #[test]
    fn present_unverified_signature_is_unknown_not_pass() {
        let mut facts = package_facts();
        facts.signature = SignatureFacts::PresentUnverified {
            artifacts: vec!["signatures/a.sig".to_string()],
            reason: "Ed25519 验签未实现".to_string(),
        };
        let report = evaluate_baseline(&tool_action(), &facts);
        assert_eq!(report.signature, BaselineCheck::Unknown);
        assert!(!report.is_clear());
    }

    #[test]
    fn absent_or_invalid_signature_fails() {
        let mut facts = package_facts();
        facts.signature = SignatureFacts::Absent;
        assert_eq!(
            evaluate_baseline(&tool_action(), &facts).signature,
            BaselineCheck::Fail
        );
        facts.signature = SignatureFacts::Invalid {
            reason: "digest mismatch".to_string(),
        };
        assert_eq!(
            evaluate_baseline(&tool_action(), &facts).signature,
            BaselineCheck::Fail
        );
    }

    #[test]
    fn revoked_source_fails_and_missing_revocation_source_is_unknown() {
        let mut facts = package_facts();
        facts.revocation = RevocationFacts::Revoked {
            source: "publisher-registry".to_string(),
            detail: Some("withdrawn".to_string()),
        };
        assert_eq!(
            evaluate_baseline(&tool_action(), &facts).source_revocation,
            BaselineCheck::Fail
        );
        facts.revocation = RevocationFacts::NoRevocationSource {
            reason: "no publisher revocation list".to_string(),
        };
        assert_eq!(
            evaluate_baseline(&tool_action(), &facts).source_revocation,
            BaselineCheck::Unknown
        );
    }

    #[test]
    fn platform_mismatch_fails_and_missing_declaration_is_unknown() {
        let mut facts = builtin_facts();
        facts.platform.as_mut().expect("platform").host_arch = "riscv64".to_string();
        assert_eq!(
            evaluate_baseline(&tool_action(), &facts).platform,
            BaselineCheck::Fail
        );
        // builtin/in-repo 无 manifest 平台声明是 NotApplicable（由构建保证，已由
        // builtin_without_manifest_platform_is_not_applicable_not_unknown 覆盖）；
        // 这里用 Package 来源验证「平台事实缺失 → Unknown」。
        facts.origin = ProviderOrigin::Package {
            package_digest: None,
        };
        facts.platform = None;
        assert_eq!(
            evaluate_baseline(&tool_action(), &facts).platform,
            BaselineCheck::Unknown
        );
        let mut facts = builtin_facts();
        facts.platform.as_mut().expect("platform").declared_os = Vec::new();
        assert_eq!(
            evaluate_baseline(&tool_action(), &facts).platform,
            BaselineCheck::Unknown
        );
    }

    #[test]
    fn permissions_parse_failure_or_mismatch_is_not_clear() {
        let mut facts = builtin_facts();
        facts.permissions.declarations_parsed = Some(false);
        assert_eq!(
            evaluate_baseline(&tool_action(), &facts).permissions,
            BaselineCheck::Fail
        );
        let mut facts = builtin_facts();
        facts.permissions.declared = None;
        assert_eq!(
            evaluate_baseline(&tool_action(), &facts).permissions,
            BaselineCheck::Unknown
        );
        let mut facts = builtin_facts();
        facts.permissions.declared = Some(vec!["demo.read".to_string(), "demo.write".to_string()]);
        assert_eq!(
            evaluate_baseline(&tool_action(), &facts).permissions,
            BaselineCheck::Unknown
        );
        let mut facts = builtin_facts();
        facts.permissions.declared = Some(vec!["bad\nscope".to_string()]);
        assert_eq!(
            evaluate_baseline(&tool_action(), &facts).permissions,
            BaselineCheck::Fail
        );
    }

    #[test]
    fn provider_mismatch_or_missing_provider_blocks_everything() {
        let mut facts = builtin_facts();
        facts.provider_id = Some("other.provider".to_string());
        let report = evaluate_baseline(&tool_action(), &facts);
        assert!(!report.is_clear());
        assert!(report.notes.iter().any(|note| note.contains("不一致")));
        let report = evaluate_baseline(
            &ActionRequest::new(ActionClass::ReadOnlyTool, "no provider"),
            &builtin_facts(),
        );
        assert!(!report.is_clear());
        assert_eq!(report.signature, BaselineCheck::Unknown);
    }

    #[test]
    fn unknown_origin_returns_all_unknown() {
        let mut facts = builtin_facts();
        facts.origin = ProviderOrigin::Unknown {
            reason: "no offer".to_string(),
        };
        let report = evaluate_baseline(&tool_action(), &facts);
        assert_eq!(report.signature, BaselineCheck::Unknown);
        assert_eq!(report.platform, BaselineCheck::Unknown);
        assert!(report.notes.iter().any(|note| note.contains("no offer")));
    }

    #[test]
    fn grant_and_workflow_save_are_not_applicable() {
        let grant = GrantRequest::new(
            kitx_kernel::Principal::agent_session("as-1"),
            vec!["kitx.demo.echo@1".to_string()],
            "test",
        );
        let action = ActionRequest::for_grant(grant, "申请授权");
        let report = evaluate_baseline(&action, &BaselineFacts::unknown(None, "unused"));
        assert!(report.is_clear());
        assert_eq!(report.signature, BaselineCheck::NotApplicable);
        let action = ActionRequest::new(ActionClass::WorkflowSave, "保存工作流");
        let report = evaluate_baseline(&action, &BaselineFacts::unknown(None, "unused"));
        assert!(report.is_clear());
        assert_eq!(report.permissions, BaselineCheck::NotApplicable);
    }

    #[test]
    fn install_uses_install_provider_and_checks_package_digest_binding() {
        let mut action = ActionRequest::for_install(
            InstallRequest::new("example.watercolor", "缺失水彩能力"),
            "安装 example.watercolor",
        );
        action.install = Some(
            InstallRequest::new("example.watercolor", "缺失水彩能力")
                .with_package_digest("sha256:bbbb"),
        );
        let mut facts = package_facts();
        facts.provider_id = Some("example.watercolor".to_string());
        facts.origin = ProviderOrigin::Package {
            package_digest: Some("sha256:aaaa".to_string()),
        };
        let report = evaluate_baseline(&action, &facts);
        assert_eq!(report.signature, BaselineCheck::Unknown);
        assert!(report
            .notes
            .iter()
            .any(|note| note.contains("包摘要不一致")));
    }

    struct BuiltinSource;

    impl BaselineFactSource for BuiltinSource {
        fn facts_for(&self, _action: &ActionRequest) -> BaselineFacts {
            builtin_facts()
        }
    }

    #[test]
    fn evaluated_guard_wraps_a_fact_source() {
        let guard = EvaluatedBaselineGuard::new(BuiltinSource);
        assert!(guard.check(&tool_action()).is_clear());
    }

    #[test]
    fn host_platform_helpers_are_non_empty() {
        assert!(!host_os_for_manifest().is_empty());
        assert!(!host_arch_for_manifest().is_empty());
    }
}
