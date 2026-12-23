//! 能力契约索引与路由的数据形状（对应 06 §3 的 CapabilityCard、01 §2 的契约与 08 §4/§5 的绑定）。
//!
//! 关键边界：**索引按契约**（`capability@major`）列出，实现（Provider × 设备）是另一层；
//! 工作流只记录契约 + 绑定策略，绑定本身在运行时核验。

use crate::json::Json;
use crate::model::ModelPlacement;
use crate::value::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinSpec {
    pub name: String,
    pub ty: String,
}

impl PinSpec {
    pub fn new(name: impl Into<String>, ty: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ty: ty.into(),
        }
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("name", Json::str(self.name.clone())),
            ("type", Json::str(self.ty.clone())),
        ])
    }
}

/// 契约承诺的执行特性。`selection` 表示「取一个值」而不是「加工一个值」（如 kitx.gallery.latest-image），
/// 这类能力在 Trace→Workflow 时会被提炼成 Workflow 输入的选择器，而不是固定节点。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CapabilityTraits {
    pub deterministic: bool,
    pub idempotent: bool,
    pub cancellable: bool,
    pub streaming: bool,
    pub uses_model: bool,
    pub selection: bool,
}

impl CapabilityTraits {
    pub fn pure() -> Self {
        Self {
            deterministic: true,
            idempotent: true,
            cancellable: true,
            streaming: false,
            uses_model: false,
            selection: false,
        }
    }

    pub fn model(mut self) -> Self {
        self.deterministic = false;
        self.idempotent = false;
        self.uses_model = true;
        self
    }

    pub fn selector(mut self) -> Self {
        self.selection = true;
        self
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("deterministic", Json::bool(self.deterministic)),
            ("idempotent", Json::bool(self.idempotent)),
            ("cancellable", Json::bool(self.cancellable)),
            ("streaming", Json::bool(self.streaming)),
            ("usesModel", Json::bool(self.uses_model)),
            ("selection", Json::bool(self.selection)),
        ])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityCard {
    pub capability: String,
    pub major: u32,
    pub title: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub inputs: Vec<PinSpec>,
    pub outputs: Vec<PinSpec>,
    /// 副作用声明，例如 `read:personal-media` / `write:desktop-wallpaper` / `model:local`。
    pub effects: Vec<String>,
    /// 需要的宿主权限 scope，例如 `media.read` / `desktop.wallpaper.write`。
    pub permissions: Vec<String>,
    pub traits: CapabilityTraits,
    /// 契约 revision（摘要）。绑定锁定与重绑判定都用它。
    pub revision: String,
}

impl CapabilityCard {
    pub fn id(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }

    pub fn input(&self, name: &str) -> Option<&PinSpec> {
        self.inputs.iter().find(|pin| pin.name == name)
    }

    pub fn output(&self, name: &str) -> Option<&PinSpec> {
        self.outputs.iter().find(|pin| pin.name == name)
    }

    pub fn primary_output(&self) -> Option<&PinSpec> {
        self.outputs.first()
    }

    pub fn input_type(&self, name: &str) -> Option<&str> {
        self.input(name).map(|pin| pin.ty.as_str())
    }

    pub fn output_type(&self, name: &str) -> Option<&str> {
        self.output(name).map(|pin| pin.ty.as_str())
    }

    pub fn has_effect_prefix(&self, prefix: &str) -> bool {
        self.effects.iter().any(|effect| effect.starts_with(prefix))
    }

    pub fn reads_personal_data(&self) -> bool {
        self.has_effect_prefix("read:personal")
    }

    pub fn writes(&self) -> bool {
        self.has_effect_prefix("write:")
    }

    /// 检索用文本：契约 id + 标题 + 摘要 + 标签（小写）。
    pub fn searchable(&self) -> String {
        let mut text = format!(
            "{} {} {} {}",
            self.capability,
            self.title,
            self.summary,
            self.tags.join(" ")
        );
        text.make_ascii_lowercase();
        text
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("capability", Json::str(self.capability.clone())),
            ("major", Json::int(i64::from(self.major))),
            ("title", Json::str(self.title.clone())),
            ("summary", Json::str(self.summary.clone())),
            (
                "tags",
                Json::arr(self.tags.iter().map(|tag| Json::str(tag.clone())).collect()),
            ),
            ("revision", Json::str(self.revision.clone())),
            (
                "effects",
                Json::arr(
                    self.effects
                        .iter()
                        .map(|effect| Json::str(effect.clone()))
                        .collect(),
                ),
            ),
            (
                "permissions",
                Json::arr(
                    self.permissions
                        .iter()
                        .map(|p| Json::str(p.clone()))
                        .collect(),
                ),
            ),
            ("traits", self.traits.to_json()),
            (
                "inputs",
                Json::arr(self.inputs.iter().map(PinSpec::to_json).collect()),
            ),
            (
                "outputs",
                Json::arr(self.outputs.iter().map(PinSpec::to_json).collect()),
            ),
        ])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceRole {
    Phone,
    Computer,
    Server,
}

impl DeviceRole {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceRole::Phone => "phone",
            DeviceRole::Computer => "computer",
            DeviceRole::Server => "server",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "phone" => DeviceRole::Phone,
            "computer" => DeviceRole::Computer,
            "server" => DeviceRole::Server,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceTrust {
    /// 用户自己的设备。
    Personal,
    /// 共享设备（家庭电视、公司机器）。
    Shared,
    /// 外部 / 云端实例。
    External,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub label: String,
    pub role: DeviceRole,
    pub platform: String,
    pub online: bool,
    pub trust: DeviceTrust,
}

impl Device {
    pub fn is_personal(&self) -> bool {
        self.trust == DeviceTrust::Personal
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("id", Json::str(self.id.clone())),
            ("label", Json::str(self.label.clone())),
            ("role", Json::str(self.role.as_str())),
            ("platform", Json::str(self.platform.clone())),
            ("online", Json::bool(self.online)),
        ])
    }
}

/// 某个 Provider 在某台设备上的可用性（Provider Availability）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Implementation {
    pub capability: String,
    pub major: u32,
    pub revision: String,
    pub provider_id: String,
    pub provider_version: String,
    pub device_id: String,
    pub device_label: String,
    pub available: bool,
    pub unavailable_reason: Option<String>,
    pub model: Option<ModelPlacement>,
    pub cost_units: u64,
    pub package_digest: Option<String>,
}

impl Implementation {
    pub fn key(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }

    pub fn binding(&self, device: &Device) -> BindingInfo {
        BindingInfo {
            capability: self.capability.clone(),
            major: self.major,
            revision: self.revision.clone(),
            provider_id: self.provider_id.clone(),
            provider_version: self.provider_version.clone(),
            device_id: self.device_id.clone(),
            device_label: device.label.clone(),
            device_role: device.role,
            model: self.model.clone(),
        }
    }

    pub fn to_json(&self) -> Json {
        let mut obj = Json::obj(vec![
            ("capability", Json::str(self.capability.clone())),
            ("major", Json::int(i64::from(self.major))),
            ("revision", Json::str(self.revision.clone())),
            ("providerId", Json::str(self.provider_id.clone())),
            ("providerVersion", Json::str(self.provider_version.clone())),
            ("deviceId", Json::str(self.device_id.clone())),
            ("deviceLabel", Json::str(self.device_label.clone())),
            ("available", Json::bool(self.available)),
        ]);
        if let Some(reason) = &self.unavailable_reason {
            obj = obj.put("unavailableReason", Json::str(reason.clone()));
        }
        if let Some(model) = &self.model {
            obj = obj.put("model", model.to_json());
        }
        obj
    }
}

/// 一次解析出的实际绑定（工作流保存的是策略；每次运行都记录这个具体值）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingInfo {
    pub capability: String,
    pub major: u32,
    pub revision: String,
    pub provider_id: String,
    pub provider_version: String,
    pub device_id: String,
    pub device_label: String,
    pub device_role: DeviceRole,
    pub model: Option<ModelPlacement>,
}

impl BindingInfo {
    pub fn describe(&self) -> String {
        let model = match &self.model {
            Some(model) => format!("；模型 {}", model.describe()),
            None => String::new(),
        };
        format!(
            "{}@{}/{} {}（{}）{}",
            self.capability,
            self.major,
            self.provider_id,
            self.provider_version,
            self.device_label,
            model
        )
    }

    /// 两次绑定是否是同一实现（同契约、同 Provider 版本、同设备、同模型落点）。
    pub fn same_implementation(&self, other: &BindingInfo) -> bool {
        self.capability == other.capability
            && self.major == other.major
            && self.provider_id == other.provider_id
            && self.provider_version == other.provider_version
            && self.device_id == other.device_id
            && self.model == other.model
    }

    pub fn to_json(&self) -> Json {
        let mut obj = Json::obj(vec![
            ("capability", Json::str(self.capability.clone())),
            ("major", Json::int(i64::from(self.major))),
            ("revision", Json::str(self.revision.clone())),
            ("providerId", Json::str(self.provider_id.clone())),
            ("providerVersion", Json::str(self.provider_version.clone())),
            ("deviceId", Json::str(self.device_id.clone())),
            ("deviceLabel", Json::str(self.device_label.clone())),
            ("deviceRole", Json::str(self.device_role.as_str())),
        ]);
        if let Some(model) = &self.model {
            obj = obj.put("model", model.to_json());
        }
        obj
    }
}

/// 08 §6 的执行信任等级。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IsolationLevel {
    Restricted,
    Isolated,
    Trusted,
}

impl IsolationLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            IsolationLevel::Restricted => "restricted",
            IsolationLevel::Isolated => "isolated",
            IsolationLevel::Trusted => "trusted",
        }
    }
}

/// 可安装的包（来自包目录 / 注册表）。安装前必须展示签名、来源、信任等级、权限。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageOffer {
    pub package_id: String,
    pub title: String,
    pub version: String,
    pub publisher: String,
    pub signature: Option<String>,
    pub provides: Vec<(String, u32)>,
    pub revision: String,
    pub trust: IsolationLevel,
    pub permissions: Vec<String>,
    pub size_bytes: u64,
    pub platforms: Vec<String>,
    /// 该包提供的模型（安装到目标设备后为本地模型）。
    pub models: Vec<String>,
    pub description: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelPrivacy {
    /// 模型与数据都不得离开个人设备。
    NoCloud,
    CloudAllowed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRequirement {
    pub family: String,
    pub modality: String,
    pub privacy: ModelPrivacy,
    pub max_cost_units: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Residency {
    /// 只允许用户本人的设备（不共享、不上云）。
    PersonalDevicesOnly,
    AnyWhere,
    SpecificDevice(String),
}

impl Default for Residency {
    fn default() -> Self {
        Residency::PersonalDevicesOnly
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Constraints {
    pub residency: Residency,
    pub device_role: Option<DeviceRole>,
    pub required_tags: Vec<String>,
    pub model: Option<ModelRequirement>,
    pub max_cost_units: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Requirement {
    pub capability: String,
    pub major: u32,
    pub constraints: Constraints,
}

impl Requirement {
    pub fn new(capability: impl Into<String>, major: u32) -> Self {
        Self {
            capability: capability.into(),
            major,
            constraints: Constraints::default(),
        }
    }

    pub fn with_residency(mut self, residency: Residency) -> Self {
        self.constraints.residency = residency;
        self
    }

    pub fn with_device_role(mut self, role: DeviceRole) -> Self {
        self.constraints.device_role = Some(role);
        self
    }

    pub fn with_tags(mut self, tags: &[&str]) -> Self {
        self.constraints.required_tags = tags.iter().map(|tag| tag.to_string()).collect();
        self
    }

    pub fn with_model(mut self, model: ModelRequirement) -> Self {
        self.constraints.model = Some(model);
        self
    }

    pub fn with_max_cost(mut self, units: u64) -> Self {
        self.constraints.max_cost_units = Some(units);
        self
    }

    pub fn id(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingReason {
    /// 目标设备上没有任何实现，但目录里存在可安装的包。
    NotInstalled,
    /// 有实现，但都被约束过滤（隐私、平台、模型位置、成本…）。
    AllCandidatesFiltered,
    /// 有实现但当前不可用（离线、显存不足）。
    Unavailable,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Resolution {
    Bound {
        implementation: Implementation,
        device: Device,
    },
    Missing {
        requirement: Requirement,
        reason: MissingReason,
        offers: Vec<PackageOffer>,
        /// 被过滤掉的候选及原因（给用户看的「为什么不是它」）。
        reasons: Vec<String>,
    },
    NoCandidate {
        requirement: Requirement,
        reasons: Vec<String>,
    },
}

impl Resolution {
    pub fn is_bound(&self) -> bool {
        matches!(self, Resolution::Bound { .. })
    }

    pub fn binding(&self) -> Option<BindingInfo> {
        match self {
            Resolution::Bound {
                implementation,
                device,
            } => Some(implementation.binding(device)),
            _ => None,
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            Resolution::Bound {
                implementation,
                device,
            } => Json::obj(vec![
                ("status", Json::str("bound")),
                ("implementation", implementation.to_json()),
                ("device", device.to_json()),
                ("binding", implementation.binding(device).to_json()),
            ]),
            Resolution::Missing {
                requirement,
                reason,
                offers,
                reasons,
            } => Json::obj(vec![
                ("status", Json::str("missing")),
                ("requirement", Json::str(requirement.id())),
                (
                    "reason",
                    Json::str(match reason {
                        MissingReason::NotInstalled => "not-installed",
                        MissingReason::AllCandidatesFiltered => "all-candidates-filtered",
                        MissingReason::Unavailable => "unavailable",
                    }),
                ),
                (
                    "offers",
                    Json::arr(
                        offers
                            .iter()
                            .map(|offer| {
                                Json::obj(vec![
                                    ("packageId", Json::str(offer.package_id.clone())),
                                    ("version", Json::str(offer.version.clone())),
                                    ("publisher", Json::str(offer.publisher.clone())),
                                    ("trust", Json::str(offer.trust.as_str())),
                                ])
                            })
                            .collect(),
                    ),
                ),
                (
                    "reasons",
                    Json::arr(
                        reasons
                            .iter()
                            .map(|reason| Json::str(reason.clone()))
                            .collect(),
                    ),
                ),
            ]),
            Resolution::NoCandidate {
                requirement,
                reasons,
            } => Json::obj(vec![
                ("status", Json::str("no-candidate")),
                ("requirement", Json::str(requirement.id())),
                (
                    "reasons",
                    Json::arr(
                        reasons
                            .iter()
                            .map(|reason| Json::str(reason.clone()))
                            .collect(),
                    ),
                ),
            ]),
        }
    }
}

/// 08 §5：保存的是「选择策略」，每次运行记录「实际绑定」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingPolicy {
    /// 严格锁定契约 revision、设备、Provider、版本、包摘要。
    Pinned,
    /// 允许在已批准的契约/实现/升级范围内替换。
    Compatible,
    /// 每次运行按已批准约束重选（仍受隐私/授权/费用约束）。
    Dynamic,
}

impl BindingPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            BindingPolicy::Pinned => "pinned",
            BindingPolicy::Compatible => "compatible",
            BindingPolicy::Dynamic => "dynamic",
        }
    }
}

/// 参数值在 Trace 里只有两种命运：常量参数，或连到上游输出。
pub fn value_type(value: &Value) -> String {
    value.type_name()
}
