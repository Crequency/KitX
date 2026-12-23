//! 内存假实现。
//!
//! 这些实现**只**用于本轮演示与未运行的测试：没有进程隔离、没有真实签名、没有持久化。
//! 它们刻意小巧，用来证明 trait 形状够用，而不是替代 kernel / provider / gateway。

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::autonomy::{
    ActionClass, ActionFacts, ApprovalDecision, ApprovalKind, ApprovalRequest, ApprovalScope,
    AutonomyLevel, AutonomyPolicySet, PolicyOutcome,
};
use crate::capability::{
    BindingInfo, CapabilityCard, CapabilityTraits, Constraints, Device, DeviceRole, DeviceTrust,
    Implementation, IsolationLevel, MissingReason, PackageOffer, PinSpec, Requirement, Residency,
    Resolution,
};
use crate::model::{
    ModelDescriptor, ModelError, ModelLocation, ModelPlacement, ModelRunRequest, ModelRunResponse,
    ModelUsage,
};
use crate::traits::{
    confirm_reason, ApprovalClaims, AutonomyPolicy, BindingResolver, BindingStatus,
    CapabilityIndex, Clock, ConfirmationAuthority, ConfirmationCredential, ConfirmationRejection,
    DeviceDirectory, ExecuteError, ExecuteRequest, ExecuteResponse, Executor, GrantRecord,
    GrantStatus, GrantStore, InstallError, InstallProposal, InstalledPackage, Installer,
    MessageKind, MessageRole, ModelGateway, Registry, Session, SessionMessage,
};
use crate::value::{digest_bytes, digest_text, ResourceRef, Value};

// ---------------------------------------------------------------------------
// 时钟与索引
// ---------------------------------------------------------------------------

pub struct ManualClock {
    now: Cell<u64>,
}

impl ManualClock {
    pub fn new(start_ms: u64) -> Self {
        Self {
            now: Cell::new(start_ms),
        }
    }

    pub fn advance(&self, ms: u64) -> u64 {
        let next = self.now.get() + ms;
        self.now.set(next);
        next
    }

    pub fn set(&self, ms: u64) {
        self.now.set(ms);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> u64 {
        self.now.get()
    }
}

/// 契约 revision：用内容摘要模拟「契约摘要」。真实实现是 KCJ + sha256。
pub fn contract_revision(capability: &str, major: u32) -> String {
    digest_text(&format!("contract:{capability}@{major}"))
}

pub struct InMemoryIndex {
    cards: Vec<CapabilityCard>,
}

impl InMemoryIndex {
    pub fn new(cards: Vec<CapabilityCard>) -> Self {
        Self { cards }
    }

    pub fn with_card(mut self, card: CapabilityCard) -> Self {
        self.cards.push(card);
        self
    }

    pub fn demo() -> Self {
        Self::new(vec![
            latest_photo_card(),
            style_transfer_card(),
            wallpaper_card(),
            resize_card(),
        ])
    }
}

impl CapabilityIndex for InMemoryIndex {
    fn search(&self, query: &str, limit: usize) -> Vec<CapabilityCard> {
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|token| token.to_lowercase())
            .filter(|token| !token.is_empty())
            .collect();
        if tokens.is_empty() {
            return self.cards.iter().take(limit).cloned().collect();
        }
        let mut scored: Vec<(usize, &CapabilityCard)> = self
            .cards
            .iter()
            .filter_map(|card| {
                let haystack = card.searchable();
                let score = tokens
                    .iter()
                    .filter(|token| haystack.contains(token.as_str()))
                    .count();
                if score == 0 {
                    None
                } else {
                    Some((score, card))
                }
            })
            .collect();
        scored.sort_by(|left, right| right.0.cmp(&left.0));
        scored
            .into_iter()
            .take(limit)
            .map(|(_, card)| card.clone())
            .collect()
    }

    fn card(&self, capability: &str, major: u32) -> Option<CapabilityCard> {
        self.cards
            .iter()
            .find(|card| card.capability == capability && card.major == major)
            .cloned()
    }
}

pub fn latest_photo_card() -> CapabilityCard {
    CapabilityCard {
        capability: "kitx.gallery.latest-image".to_string(),
        major: 1,
        title: "读取设备最新照片".to_string(),
        summary: "从移动设备相册读取最近一张照片，返回图像资源引用（不复制原图）。".to_string(),
        tags: vec![
            "photo".to_string(),
            "照片".to_string(),
            "相册".to_string(),
            "最新".to_string(),
            "latest".to_string(),
            "media".to_string(),
        ],
        inputs: vec![PinSpec::new("mode", "Text")],
        outputs: vec![
            PinSpec::new("image", "ResourceRef<image>"),
            PinSpec::new("capturedAt", "DateTime"),
        ],
        effects: vec!["read:personal-media".to_string()],
        permissions: vec!["media.read".to_string()],
        traits: CapabilityTraits::pure().selector(),
        revision: contract_revision("kitx.gallery.latest-image", 1),
    }
}

pub fn style_transfer_card() -> CapabilityCard {
    CapabilityCard {
        capability: "kitx.image.style-transfer".to_string(),
        major: 1,
        title: "图像风格化".to_string(),
        summary:
            "用图像风格模型把输入图像转换为指定风格（水彩、吉卜力…）；模型运行位置由绑定决定。"
                .to_string(),
        tags: vec![
            "image".to_string(),
            "图片".to_string(),
            "风格".to_string(),
            "水彩".to_string(),
            "watercolor".to_string(),
            "style".to_string(),
            "model".to_string(),
            "本地模型".to_string(),
        ],
        inputs: vec![
            PinSpec::new("image", "ResourceRef<image>"),
            PinSpec::new("style", "Text"),
            PinSpec::new("strength", "Float"),
        ],
        outputs: vec![PinSpec::new("image", "ResourceRef<image>")],
        effects: vec!["model:image".to_string()],
        permissions: vec!["model.invoke.local".to_string()],
        traits: CapabilityTraits::pure().model(),
        revision: contract_revision("kitx.image.style-transfer", 1),
    }
}

pub fn wallpaper_card() -> CapabilityCard {
    CapabilityCard {
        capability: "kitx.desktop.set-wallpaper".to_string(),
        major: 1,
        title: "设置桌面壁纸".to_string(),
        summary: "把一张图片设置为当前用户桌面的壁纸。".to_string(),
        tags: vec![
            "desktop".to_string(),
            "壁纸".to_string(),
            "wallpaper".to_string(),
            "桌面".to_string(),
        ],
        inputs: vec![PinSpec::new("image", "ResourceRef<image>")],
        outputs: vec![PinSpec::new("applied", "Bool")],
        effects: vec!["write:desktop-wallpaper".to_string()],
        permissions: vec!["desktop.wallpaper.write".to_string()],
        traits: CapabilityTraits::pure(),
        revision: contract_revision("kitx.desktop.set-wallpaper", 1),
    }
}

pub fn resize_card() -> CapabilityCard {
    CapabilityCard {
        capability: "image.resize".to_string(),
        major: 1,
        title: "图像缩放".to_string(),
        summary: "按目标宽高等比/非等比缩放图像。".to_string(),
        tags: vec![
            "image".to_string(),
            "图片".to_string(),
            "缩放".to_string(),
            "resize".to_string(),
        ],
        inputs: vec![
            PinSpec::new("image", "ResourceRef<image>"),
            PinSpec::new("width", "UInt32"),
            PinSpec::new("height", "UInt32"),
        ],
        outputs: vec![PinSpec::new("image", "ResourceRef<image>")],
        effects: Vec::new(),
        permissions: Vec::new(),
        traits: CapabilityTraits::pure(),
        revision: contract_revision("image.resize", 1),
    }
}

// ---------------------------------------------------------------------------
// 设备与 Provider 注册表
// ---------------------------------------------------------------------------

pub struct InMemoryDevices {
    devices: Vec<Device>,
}

impl InMemoryDevices {
    pub fn new(devices: Vec<Device>) -> Self {
        Self { devices }
    }

    pub fn demo() -> Self {
        Self::new(vec![
            Device {
                id: "phone-1".to_string(),
                label: "Pixel 9（手机）".to_string(),
                role: DeviceRole::Phone,
                platform: "android-15".to_string(),
                online: true,
                trust: DeviceTrust::Personal,
            },
            Device {
                id: "pc-1".to_string(),
                label: "工作站（Windows 11）".to_string(),
                role: DeviceRole::Computer,
                platform: "windows-11".to_string(),
                online: true,
                trust: DeviceTrust::Personal,
            },
            Device {
                id: "cloud-gateway".to_string(),
                label: "KitX Cloud AI Gateway".to_string(),
                role: DeviceRole::Server,
                platform: "linux".to_string(),
                online: true,
                trust: DeviceTrust::External,
            },
        ])
    }
}

impl DeviceDirectory for InMemoryDevices {
    fn devices(&self) -> Vec<Device> {
        self.devices.clone()
    }

    fn device(&self, id: &str) -> Option<Device> {
        self.devices.iter().find(|device| device.id == id).cloned()
    }
}

pub struct InMemoryRegistry {
    implementations: RefCell<Vec<Implementation>>,
    offers: RefCell<Vec<PackageOffer>>,
}

impl InMemoryRegistry {
    pub fn new() -> Self {
        Self {
            implementations: RefCell::new(Vec::new()),
            offers: RefCell::new(Vec::new()),
        }
    }

    pub fn add_implementation(&self, implementation: Implementation) {
        self.implementations.borrow_mut().push(implementation);
    }

    pub fn add_offer(&self, offer: PackageOffer) {
        self.offers.borrow_mut().push(offer);
    }

    pub fn snapshot(&self) -> Vec<Implementation> {
        self.implementations.borrow().clone()
    }

    /// 模拟 Provider 升级（用于验证 pin 失配时必须 NeedsRebind，不得静默替换）。
    pub fn set_provider_version(&self, device_id: &str, capability: &str, version: &str) {
        for implementation in self.implementations.borrow_mut().iter_mut() {
            if implementation.device_id == device_id && implementation.capability == capability {
                implementation.provider_version = version.to_string();
            }
        }
    }

    pub fn demo() -> Self {
        let registry = Self::new();
        let latest_revision = contract_revision("kitx.gallery.latest-image", 1);
        let style_revision = contract_revision("kitx.image.style-transfer", 1);
        let wallpaper_revision = contract_revision("kitx.desktop.set-wallpaper", 1);
        let resize_revision = contract_revision("image.resize", 1);

        registry.add_implementation(Implementation {
            capability: "kitx.gallery.latest-image".to_string(),
            major: 1,
            revision: latest_revision,
            provider_id: "kitx.builtin.media".to_string(),
            provider_version: "0.1.0".to_string(),
            device_id: "phone-1".to_string(),
            device_label: "Pixel 9（手机）".to_string(),
            available: true,
            unavailable_reason: None,
            model: None,
            cost_units: 1,
            package_digest: None,
        });

        registry.add_implementation(Implementation {
            capability: "kitx.image.style-transfer".to_string(),
            major: 1,
            revision: style_revision.clone(),
            provider_id: "kitx.styles.mobile".to_string(),
            provider_version: "0.9.0".to_string(),
            device_id: "phone-1".to_string(),
            device_label: "Pixel 9（手机）".to_string(),
            available: false,
            unavailable_reason: Some(
                "移动端不支持本地 30 亿参数扩散模型（需 ≥8 GB 显存）".to_string(),
            ),
            model: Some(ModelPlacement {
                model_id: "style-diffusion-mini".to_string(),
                node_id: "phone-1".to_string(),
                location: ModelLocation::Local,
            }),
            cost_units: 12,
            package_digest: None,
        });

        registry.add_implementation(Implementation {
            capability: "kitx.image.style-transfer".to_string(),
            major: 1,
            revision: style_revision,
            provider_id: "kitx.cloud.styles".to_string(),
            provider_version: "2.1.0".to_string(),
            device_id: "cloud-gateway".to_string(),
            device_label: "KitX Cloud AI Gateway".to_string(),
            available: true,
            unavailable_reason: None,
            model: Some(ModelPlacement {
                model_id: "cloud-style-pro".to_string(),
                node_id: "cloud-gateway".to_string(),
                location: ModelLocation::Cloud,
            }),
            cost_units: 40,
            package_digest: None,
        });

        registry.add_implementation(Implementation {
            capability: "kitx.desktop.set-wallpaper".to_string(),
            major: 1,
            revision: wallpaper_revision,
            provider_id: "kitx.builtin.desktop".to_string(),
            provider_version: "0.1.0".to_string(),
            device_id: "pc-1".to_string(),
            device_label: "工作站（Windows 11）".to_string(),
            available: true,
            unavailable_reason: None,
            model: None,
            cost_units: 1,
            package_digest: None,
        });

        registry.add_implementation(Implementation {
            capability: "image.resize".to_string(),
            major: 1,
            revision: resize_revision,
            provider_id: "kitx.builtin.image".to_string(),
            provider_version: "0.1.0".to_string(),
            device_id: "pc-1".to_string(),
            device_label: "工作站（Windows 11）".to_string(),
            available: true,
            unavailable_reason: None,
            model: None,
            cost_units: 1,
            package_digest: None,
        });

        registry.add_offer(PackageOffer {
            package_id: "kitx.styles.watercolor".to_string(),
            title: "水彩风格本地模型".to_string(),
            version: "1.0.0".to_string(),
            publisher: "KitX Official".to_string(),
            signature: Some("ed25519:demo-signature".to_string()),
            provides: vec![("kitx.image.style-transfer".to_string(), 1)],
            revision: contract_revision("kitx.image.style-transfer", 1),
            trust: IsolationLevel::Isolated,
            permissions: vec!["model.invoke.local".to_string(), "gpu.local".to_string()],
            size_bytes: 1_960_000_000,
            platforms: vec![
                "windows".to_string(),
                "linux".to_string(),
                "macos".to_string(),
            ],
            models: vec!["watercolor-diffusion-v1".to_string()],
            description: "本地水彩扩散模型（约 1.9 GB），在目标设备本地推理，数据不出设备。"
                .to_string(),
        });

        registry
    }
}

impl Default for InMemoryRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl Registry for InMemoryRegistry {
    fn implementations(&self, capability: &str, major: u32) -> Vec<Implementation> {
        self.implementations
            .borrow()
            .iter()
            .filter(|implementation| {
                implementation.capability == capability && implementation.major == major
            })
            .cloned()
            .collect()
    }

    fn offers(&self, capability: &str, major: u32) -> Vec<PackageOffer> {
        self.offers
            .borrow()
            .iter()
            .filter(|offer| {
                offer
                    .provides
                    .iter()
                    .any(|(id, offer_major)| id == capability && *offer_major == major)
            })
            .cloned()
            .collect()
    }
}

// ---------------------------------------------------------------------------
// 绑定解析
// ---------------------------------------------------------------------------

pub struct RuleResolver;

impl BindingResolver for RuleResolver {
    fn resolve(
        &self,
        requirement: &Requirement,
        registry: &dyn Registry,
        devices: &dyn DeviceDirectory,
    ) -> Resolution {
        let implementations = registry.implementations(&requirement.capability, requirement.major);
        let mut reasons: Vec<String> = Vec::new();
        let mut bound: Vec<(Implementation, Device)> = Vec::new();

        for implementation in &implementations {
            let device = match devices.device(&implementation.device_id) {
                Some(device) => device,
                None => {
                    reasons.push(format!("{}：设备不在目录中", implementation.device_label));
                    continue;
                }
            };
            if !implementation.available {
                reasons.push(format!(
                    "{}：{}（{}）",
                    device.label,
                    "实现不可用",
                    implementation
                        .unavailable_reason
                        .clone()
                        .unwrap_or_else(|| "未说明原因".to_string())
                ));
                continue;
            }
            match &requirement.constraints.residency {
                Residency::PersonalDevicesOnly => {
                    if !device.is_personal() {
                        reasons.push(format!(
                            "{}：隐私约束要求个人设备，该设备是 {:?}",
                            device.label, device.trust
                        ));
                        continue;
                    }
                }
                Residency::SpecificDevice(id) => {
                    if &implementation.device_id != id {
                        reasons.push(format!("{}：不是指定的设备 {id}", device.label));
                        continue;
                    }
                }
                Residency::AnyWhere => {}
            }
            if let Some(role) = requirement.constraints.device_role {
                if device.role != role {
                    reasons.push(format!(
                        "{}：设备角色是 {}，需要 {}",
                        device.label,
                        device.role.as_str(),
                        role.as_str()
                    ));
                    continue;
                }
            }
            if let Some(model_requirement) = &requirement.constraints.model {
                match &implementation.model {
                    None => {
                        reasons.push(format!("{}：该实现不提供模型推理", device.label));
                        continue;
                    }
                    Some(model) => {
                        if model_requirement.privacy == crate::capability::ModelPrivacy::NoCloud
                            && model.location != ModelLocation::Local
                        {
                            reasons.push(format!(
                                "{}：模型在 {}，违反「不离开个人设备」",
                                device.label,
                                model.location.as_str()
                            ));
                            continue;
                        }
                    }
                }
            }
            if let Some(max_cost) = requirement.constraints.max_cost_units {
                if implementation.cost_units > max_cost {
                    reasons.push(format!(
                        "{}：成本 {} 超过上限 {max_cost}",
                        device.label, implementation.cost_units
                    ));
                    continue;
                }
            }
            bound.push((implementation.clone(), device));
        }

        if bound.is_empty() {
            let offers = registry.offers(&requirement.capability, requirement.major);
            if !offers.is_empty() {
                let reason = if implementations.is_empty() {
                    MissingReason::NotInstalled
                } else {
                    MissingReason::AllCandidatesFiltered
                };
                return Resolution::Missing {
                    requirement: requirement.clone(),
                    reason,
                    offers,
                    reasons,
                };
            }
            return Resolution::NoCandidate {
                requirement: requirement.clone(),
                reasons,
            };
        }

        bound.sort_by(|left, right| {
            left.0
                .cost_units
                .cmp(&right.0.cost_units)
                .then_with(|| left.0.device_id.cmp(&right.0.device_id))
        });
        let (implementation, device) = bound.remove(0);
        Resolution::Bound {
            implementation,
            device,
        }
    }
}

// ---------------------------------------------------------------------------
// 模型网关
// ---------------------------------------------------------------------------

pub struct LocalModelGateway {
    models: Vec<ModelDescriptor>,
}

impl LocalModelGateway {
    pub fn demo() -> Self {
        Self {
            models: vec![
                ModelDescriptor {
                    model_id: "watercolor-diffusion-v1".to_string(),
                    node_id: "pc-1".to_string(),
                    location: ModelLocation::Local,
                    family: "image-diffusion".to_string(),
                    modality: "image>image".to_string(),
                    context_tokens: 77,
                    cost_units_per_kilo: 0,
                    license: "KitX Model License".to_string(),
                },
                ModelDescriptor {
                    model_id: "cloud-style-pro".to_string(),
                    node_id: "cloud-gateway".to_string(),
                    location: ModelLocation::Cloud,
                    family: "image-diffusion".to_string(),
                    modality: "image>image".to_string(),
                    context_tokens: 77,
                    cost_units_per_kilo: 20,
                    license: "vendor".to_string(),
                },
            ],
        }
    }
}

impl ModelGateway for LocalModelGateway {
    fn catalog(&self) -> Vec<ModelDescriptor> {
        self.models.clone()
    }

    fn run(&self, request: ModelRunRequest) -> Result<ModelRunResponse, ModelError> {
        let descriptor = self
            .models
            .iter()
            .find(|model| model.model_id == request.model_id && model.node_id == request.node_id)
            .ok_or_else(|| ModelError::NoSuchModel {
                model_id: request.model_id.clone(),
                node_id: request.node_id.clone(),
            })?;
        let input = request
            .input
            .as_resource()
            .ok_or_else(|| ModelError::Failed {
                message: "风格化输入必须是图像资源".to_string(),
            })?;
        let style = request
            .params
            .iter()
            .find(|(name, _)| name == "style")
            .and_then(|(_, value)| value.as_text())
            .unwrap_or("watercolor");
        let strength = request
            .params
            .iter()
            .find(|(name, _)| name == "strength")
            .and_then(|(_, value)| value.as_float())
            .unwrap_or(0.85);
        let seed = format!(
            "{}|{}|{}|{}|{}",
            descriptor.model_id, input.digest, style, strength, descriptor.node_id
        );
        let output = ResourceRef::new(
            digest_text(&seed),
            (input.size as f64 * 1.12) as u64,
            "image/png",
        )
        .with_origin(descriptor.node_id.clone());
        Ok(ModelRunResponse {
            output: Value::Resource(output),
            usage: ModelUsage {
                model_id: descriptor.model_id.clone(),
                node_id: descriptor.node_id.clone(),
                location: descriptor.location,
                prompt_tokens: 24,
                output_tokens: 1,
            },
        })
    }
}

// ---------------------------------------------------------------------------
// 安装器、Grant、自主性、审批、会话
// ---------------------------------------------------------------------------

pub struct InMemoryInstaller {
    registry: Rc<InMemoryRegistry>,
    installed: RefCell<Vec<InstalledPackage>>,
}

impl InMemoryInstaller {
    pub fn new(registry: Rc<InMemoryRegistry>) -> Self {
        Self {
            registry,
            installed: RefCell::new(Vec::new()),
        }
    }

    pub fn installed(&self) -> Vec<InstalledPackage> {
        self.installed.borrow().clone()
    }
}

impl Installer for InMemoryInstaller {
    fn propose(&self, offer: &PackageOffer, device_id: &str) -> InstallProposal {
        InstallProposal {
            proposal_id: format!("prop-{}-{}", offer.package_id, device_id),
            offer: offer.clone(),
            device_id: device_id.to_string(),
            device_label: String::new(),
            grants: offer.permissions.clone(),
            notes: vec![
                "签名：ed25519（demo）".to_string(),
                format!("执行信任等级：{}", offer.trust.as_str()),
                "安装后仍需用户授予运行时权限".to_string(),
            ],
        }
    }

    fn install(
        &self,
        proposal: &InstallProposal,
        decision: &ApprovalDecision,
    ) -> Result<InstalledPackage, InstallError> {
        if !decision.approved {
            return Err(InstallError::Denied);
        }
        if proposal.offer.signature.is_none() {
            return Err(InstallError::SignatureInvalid);
        }
        let offer = &proposal.offer;
        if let Some(existing) = self
            .installed
            .borrow()
            .iter()
            .find(|package| {
                package.package_id == offer.package_id && package.device_id == proposal.device_id
            })
            .cloned()
        {
            return Ok(existing);
        }

        let model = offer
            .models
            .first()
            .map(|model_id| ModelPlacement::local(model_id.clone(), proposal.device_id.clone()));
        for (capability, major) in &offer.provides {
            self.registry.add_implementation(Implementation {
                capability: capability.clone(),
                major: *major,
                revision: offer.revision.clone(),
                provider_id: offer.package_id.clone(),
                provider_version: offer.version.clone(),
                device_id: proposal.device_id.clone(),
                device_label: proposal.device_label.clone(),
                available: true,
                unavailable_reason: None,
                model: model.clone(),
                cost_units: 5,
                package_digest: offer.signature.clone(),
            });
        }

        let package = InstalledPackage {
            package_id: offer.package_id.clone(),
            version: offer.version.clone(),
            device_id: proposal.device_id.clone(),
            provides: offer
                .provides
                .iter()
                .map(|(capability, major)| format!("{capability}@{major}"))
                .collect(),
            installed_at_ms: decision.decided_at_ms,
        };
        self.installed.borrow_mut().push(package.clone());
        Ok(package)
    }
}

pub struct InMemoryGrants {
    grants: RefCell<Vec<GrantRecord>>,
}

impl InMemoryGrants {
    pub fn new() -> Self {
        Self {
            grants: RefCell::new(Vec::new()),
        }
    }

    pub fn snapshot(&self) -> Vec<GrantRecord> {
        self.grants.borrow().clone()
    }
}

impl Default for InMemoryGrants {
    fn default() -> Self {
        Self::new()
    }
}

impl GrantStore for InMemoryGrants {
    fn status(&self, device_id: &str, permission: &str, session_id: &str) -> GrantStatus {
        // 本内存实现不追踪「一次性」授权的消费；真实 GrantStore 必须在用后作废。
        for grant in self.grants.borrow().iter() {
            if grant.device_id != device_id || grant.permission != permission {
                continue;
            }
            let applies = match grant.scope {
                ApprovalScope::Always => true,
                ApprovalScope::Session => grant.session_id.as_deref() == Some(session_id),
                ApprovalScope::Once => grant.session_id.as_deref() == Some(session_id),
            };
            if applies {
                return GrantStatus::Granted;
            }
        }
        GrantStatus::NotGranted
    }

    fn record(&self, grant: GrantRecord) {
        self.grants.borrow_mut().push(grant);
    }
}

/// 演示用自主性策略：安装/授权/副作用问人；本地模型调用由预设提示词自动放行（留痕）。
pub struct DemoAutonomy {
    levels: AutonomyPolicySet,
}

impl Default for DemoAutonomy {
    fn default() -> Self {
        Self {
            levels: AutonomyPolicySet::default()
                .with(ActionClass::InstallPackage, AutonomyLevel::Ask)
                .with(ActionClass::GrantPermission, AutonomyLevel::Ask)
                .with(ActionClass::SideEffectCall, AutonomyLevel::Ask)
                .with(ActionClass::ReadPersonalData, AutonomyLevel::Ask)
                .with(ActionClass::ModelInvocation, AutonomyLevel::ModelDecides),
        }
    }
}

impl DemoAutonomy {
    pub fn levels(&self) -> &AutonomyPolicySet {
        &self.levels
    }
}

impl AutonomyPolicy for DemoAutonomy {
    fn level(&self, class: ActionClass) -> AutonomyLevel {
        self.levels.level(class)
    }

    fn decide(&self, class: ActionClass, facts: &ActionFacts) -> PolicyOutcome {
        match self.level(class) {
            AutonomyLevel::Forbidden => PolicyOutcome::Forbidden {
                reason: format!("动作类别 {} 被设为禁止", class.as_str()),
            },
            AutonomyLevel::Ask => PolicyOutcome::Ask,
            AutonomyLevel::ModelDecides => {
                let local_model = facts.model_location == Some(ModelLocation::Local);
                let free = facts.cost_units == 0;
                let no_write = !facts
                    .effects
                    .iter()
                    .any(|effect| effect.starts_with("write:"));
                if local_model && free && no_write {
                    PolicyOutcome::AutoAllow {
                        reason: "本地模型、零费用、无写副作用：符合已保存的授权预设".to_string(),
                    }
                } else {
                    PolicyOutcome::Ask
                }
            }
        }
    }
}

/// 模拟用户：在审批卡上批准，并记录 Scope。
pub struct ApprovalLog {
    clock: Rc<ManualClock>,
    requests: Vec<ApprovalRequest>,
    decisions: Vec<ApprovalDecision>,
}

impl ApprovalLog {
    pub fn new(clock: Rc<ManualClock>) -> Self {
        Self {
            clock,
            requests: Vec::new(),
            decisions: Vec::new(),
        }
    }

    pub fn requests(&self) -> &[ApprovalRequest] {
        &self.requests
    }

    pub fn decisions(&self) -> &[ApprovalDecision] {
        &self.decisions
    }

    fn scope_for(kind: ApprovalKind) -> ApprovalScope {
        match kind {
            ApprovalKind::Install => ApprovalScope::Session,
            ApprovalKind::Permission => ApprovalScope::Always,
            ApprovalKind::SideEffect => ApprovalScope::Always,
            ApprovalKind::ModelInvocation => ApprovalScope::Session,
        }
    }
}

impl crate::traits::Approver for ApprovalLog {
    fn review(&mut self, request: &ApprovalRequest) -> ApprovalDecision {
        // 模拟用户读完审批卡再点批准（时间前进 800ms，让 Trace 有明显的人工等待）。
        self.clock.advance(800);
        let kind = match request.action.class {
            ActionClass::InstallPackage => ApprovalKind::Install,
            ActionClass::GrantPermission => ApprovalKind::Permission,
            ActionClass::SideEffectCall => ApprovalKind::SideEffect,
            ActionClass::ReadPersonalData => ApprovalKind::Permission,
            ActionClass::ModelInvocation => ApprovalKind::ModelInvocation,
        };
        let decision = ApprovalDecision::manual(
            request.approval_id.clone(),
            true,
            Self::scope_for(kind),
            self.clock.now_ms(),
        );
        self.requests.push(request.clone());
        self.decisions.push(decision.clone());
        decision
    }
}

pub struct InMemorySession {
    id: String,
    messages: Vec<SessionMessage>,
}

impl InMemorySession {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            messages: Vec::new(),
        }
    }

    pub fn push(
        &mut self,
        role: MessageRole,
        kind: MessageKind,
        text: impl Into<String>,
        at_ms: u64,
    ) {
        self.messages.push(SessionMessage {
            role,
            kind,
            text: text.into(),
            at_ms,
        });
    }
}

impl Session for InMemorySession {
    fn id(&self) -> &str {
        &self.id
    }

    fn append(&mut self, message: SessionMessage) {
        self.messages.push(message);
    }

    fn messages(&self) -> &[SessionMessage] {
        &self.messages
    }
}

// ---------------------------------------------------------------------------
// 设备侧假实现（相册 / 桌面）与执行器
// ---------------------------------------------------------------------------

pub struct FakePhoneGallery {
    node_id: String,
    photos: RefCell<Vec<ResourceRef>>,
}

impl FakePhoneGallery {
    pub fn demo() -> Self {
        let gallery = Self {
            node_id: "phone-1".to_string(),
            photos: RefCell::new(Vec::new()),
        };
        gallery.add_photo(b"photo-2026-12-18T11:32:07+08:00".as_slice());
        gallery.add_photo(b"photo-2026-12-18T12:04:55+08:00".as_slice());
        gallery.add_photo(b"photo-2026-12-18T12:58:31+08:00".as_slice());
        gallery
    }

    pub fn add_photo(&self, bytes: &[u8]) -> ResourceRef {
        let photo = ResourceRef::new(digest_bytes(bytes), bytes.len() as u64, "image/jpeg")
            .with_origin(self.node_id.clone());
        self.photos.borrow_mut().push(photo.clone());
        photo
    }

    pub fn latest(&self) -> Option<ResourceRef> {
        self.photos.borrow().last().cloned()
    }

    pub fn all(&self) -> Vec<ResourceRef> {
        self.photos.borrow().clone()
    }

    pub fn get(&self, index: usize) -> Option<ResourceRef> {
        self.photos.borrow().get(index).cloned()
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }
}

pub struct FakeDesktop {
    node_id: String,
    label: String,
    wallpaper: RefCell<Option<ResourceRef>>,
}

impl FakeDesktop {
    pub fn new(node_id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            label: label.into(),
            wallpaper: RefCell::new(None),
        }
    }

    pub fn set_wallpaper(&self, image: ResourceRef) {
        *self.wallpaper.borrow_mut() = Some(image);
    }

    pub fn wallpaper(&self) -> Option<ResourceRef> {
        self.wallpaper.borrow().clone()
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }
}

pub struct FakeExecutor {
    registry: Rc<InMemoryRegistry>,
    gateway: Rc<LocalModelGateway>,
    phone: Rc<FakePhoneGallery>,
    desktop: Rc<FakeDesktop>,
    clock: Rc<ManualClock>,
}

impl FakeExecutor {
    pub fn new(
        registry: Rc<InMemoryRegistry>,
        gateway: Rc<LocalModelGateway>,
        phone: Rc<FakePhoneGallery>,
        desktop: Rc<FakeDesktop>,
        clock: Rc<ManualClock>,
    ) -> Self {
        Self {
            registry,
            gateway,
            phone,
            desktop,
            clock,
        }
    }

    fn input<'a>(inputs: &'a [(String, Value)], name: &str) -> Option<&'a Value> {
        inputs
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, value)| value)
    }
}

impl Executor for FakeExecutor {
    fn binding_status(&self, binding: &BindingInfo) -> BindingStatus {
        let implementations = self
            .registry
            .implementations(&binding.capability, binding.major);
        let found = implementations.iter().find(|implementation| {
            implementation.device_id == binding.device_id
                && implementation.provider_id == binding.provider_id
        });
        match found {
            None => BindingStatus::Unavailable {
                reason: format!(
                    "{} 上找不到 {} 的 {} 实现",
                    binding.device_label, binding.capability, binding.provider_id
                ),
            },
            Some(implementation) if !implementation.available => BindingStatus::Unavailable {
                reason: implementation
                    .unavailable_reason
                    .clone()
                    .unwrap_or_else(|| "实现不可用".to_string()),
            },
            Some(implementation) if implementation.provider_version != binding.provider_version => {
                BindingStatus::NeedsRebind {
                    reason: format!(
                        "Provider 版本从 {} 变为 {}，需显式重绑",
                        binding.provider_version, implementation.provider_version
                    ),
                }
            }
            Some(implementation) if implementation.revision != binding.revision => {
                BindingStatus::NeedsRebind {
                    reason: "契约 revision 与绑定不一致".to_string(),
                }
            }
            Some(_) => BindingStatus::Ready,
        }
    }

    fn execute(&self, request: ExecuteRequest) -> Result<ExecuteResponse, ExecuteError> {
        let started_ms = self.clock.now_ms();
        match request.capability.as_str() {
            "kitx.gallery.latest-image" => {
                self.clock.advance(120);
                let photo = self.phone.latest().ok_or_else(|| ExecuteError::Failed {
                    code: "media.empty".to_string(),
                    message: "相册里没有照片".to_string(),
                })?;
                Ok(ExecuteResponse {
                    outputs: vec![
                        ("image".to_string(), Value::Resource(photo)),
                        (
                            "capturedAt".to_string(),
                            Value::text("2026-12-18T04:03:07Z"),
                        ),
                    ],
                    started_ms,
                    ended_ms: self.clock.now_ms(),
                    cost_units: 1,
                    model_usage: None,
                    notes: vec!["从相册取最近一张；只交接资源引用，不复制原图".to_string()],
                })
            }
            "kitx.image.style-transfer" => {
                self.clock.advance(2_400);
                let image = FakeExecutor::input(&request.inputs, "image")
                    .and_then(Value::as_resource)
                    .cloned()
                    .ok_or_else(|| ExecuteError::Failed {
                        code: "input.invalid".to_string(),
                        message: "缺少图像输入".to_string(),
                    })?;
                let style = FakeExecutor::input(&request.inputs, "style")
                    .and_then(Value::as_text)
                    .unwrap_or("watercolor")
                    .to_string();
                let strength = FakeExecutor::input(&request.inputs, "strength")
                    .and_then(Value::as_float)
                    .unwrap_or(0.85);
                let model = request
                    .binding
                    .model
                    .clone()
                    .ok_or_else(|| ExecuteError::Failed {
                        code: "binding.no-model".to_string(),
                        message: "绑定额外缺少模型落点".to_string(),
                    })?;
                let response = self
                    .gateway
                    .run(ModelRunRequest {
                        node_id: model.node_id.clone(),
                        model_id: model.model_id.clone(),
                        stage: "style-transfer".to_string(),
                        params: vec![
                            ("style".to_string(), Value::text(style.clone())),
                            ("strength".to_string(), Value::Float(strength)),
                        ],
                        input: Value::Resource(image),
                    })
                    .map_err(|error| ExecuteError::Failed {
                        code: "model.failed".to_string(),
                        message: error.message(),
                    })?;
                Ok(ExecuteResponse {
                    outputs: vec![("image".to_string(), response.output)],
                    started_ms,
                    ended_ms: self.clock.now_ms(),
                    cost_units: 5,
                    model_usage: Some(response.usage),
                    notes: vec![format!(
                        "本地模型 {} 完成风格化（style={style}, strength={strength}）",
                        model.model_id
                    )],
                })
            }
            "kitx.desktop.set-wallpaper" => {
                self.clock.advance(60);
                let image = FakeExecutor::input(&request.inputs, "image")
                    .and_then(Value::as_resource)
                    .cloned()
                    .ok_or_else(|| ExecuteError::Failed {
                        code: "input.invalid".to_string(),
                        message: "缺少图像输入".to_string(),
                    })?;
                self.desktop.set_wallpaper(image.clone());
                Ok(ExecuteResponse {
                    outputs: vec![("applied".to_string(), Value::Bool(true))],
                    started_ms,
                    ended_ms: self.clock.now_ms(),
                    cost_units: 1,
                    model_usage: None,
                    notes: vec![format!("已设置为 {} 的桌面壁纸", self.desktop.label())],
                })
            }
            other => Err(ExecuteError::Unavailable {
                reason: format!("内存执行器不支持 {other}"),
            }),
        }
    }
}

// ---------------------------------------------------------------------------
// 确认权威（演示替身，不是生产实现）
// ---------------------------------------------------------------------------

/// 演示用确认权威。
///
/// 语义与 `kitx-agent-session` 的可审计确认对齐：一次性 token、绑定 draft / principal /
/// scope、有过期、消费后不可重放、可吊销。差别只在存储与摘要：这里放在内存、用本 crate 的
/// FNV-1a 演示摘要（[`crate::value::DIGEST_SCHEME`]），**不是**密码学强度。
///
/// 生产实现是 Node 侧适配器 → `kitx-agent-session` 的
/// `MemoryStore::begin_confirmation` / `confirm_draft`（token 摘要 SHA-256 落盘、一次性消费、
/// 确认事实写进长期记忆）。
pub struct DemoConfirmationAuthority {
    clock: Rc<ManualClock>,
    records: RefCell<BTreeMap<String, DemoConfirmationRecord>>,
    issued: Cell<u64>,
}

struct DemoConfirmationRecord {
    draft_id: String,
    principal: String,
    scope: String,
    token_digest: String,
    issued_at_ms: u64,
    expires_at_ms: u64,
    acknowledge_review: bool,
    display_digest: Option<String>,
    consumed_at_ms: Option<u64>,
    revoked_at_ms: Option<u64>,
}

impl DemoConfirmationAuthority {
    /// 绑定到一只假时钟（过期用同一只时钟判定）。
    pub fn new(clock: Rc<ManualClock>) -> Self {
        Self {
            clock,
            records: RefCell::new(BTreeMap::new()),
            issued: Cell::new(0),
        }
    }

    /// 模拟宿主在用户点下确认时签发凭证（默认范围 `draft.confirm`）。
    pub fn issue(
        &self,
        draft_id: &str,
        principal: &str,
        ttl_ms: u64,
        acknowledge_review: bool,
    ) -> ConfirmationCredential {
        self.issue_with(
            draft_id,
            principal,
            crate::draft::DRAFT_CONFIRM_SCOPE,
            ttl_ms,
            acknowledge_review,
            None,
        )
    }

    /// 指定范围 / 展示摘要的签发（用于负向测试与审计断言）。
    pub fn issue_with(
        &self,
        draft_id: &str,
        principal: &str,
        scope: &str,
        ttl_ms: u64,
        acknowledge_review: bool,
        display_digest: Option<String>,
    ) -> ConfirmationCredential {
        let sequence = self.issued.get() + 1;
        self.issued.set(sequence);
        let confirmation_id = format!("conf_demo_{sequence}");
        let token = demo_token(&format!("{confirmation_id}:{draft_id}:{principal}"));
        let issued_at_ms = self.clock.now_ms();
        self.records.borrow_mut().insert(
            confirmation_id.clone(),
            DemoConfirmationRecord {
                draft_id: draft_id.to_string(),
                principal: principal.to_string(),
                scope: scope.to_string(),
                token_digest: digest_text(&token),
                issued_at_ms,
                expires_at_ms: issued_at_ms.saturating_add(ttl_ms),
                acknowledge_review,
                display_digest,
                consumed_at_ms: None,
                revoked_at_ms: None,
            },
        );
        ConfirmationCredential {
            confirmation_id,
            token,
            principal: principal.to_string(),
            draft_id: draft_id.to_string(),
            scope: scope.to_string(),
        }
    }

    /// 已签发次数（用于断言「模型没有偷偷多签一张」）。
    pub fn issued_count(&self) -> u64 {
        self.issued.get()
    }

    /// 吊销一张未消费的凭证。
    pub fn revoke(&self, confirmation_id: &str) -> bool {
        let mut records = self.records.borrow_mut();
        match records.get_mut(confirmation_id) {
            Some(record) if record.consumed_at_ms.is_none() && record.revoked_at_ms.is_none() => {
                record.revoked_at_ms = Some(self.clock.now_ms());
                true
            }
            _ => false,
        }
    }

    /// 凭证是否已被消费（审计断言用）。
    pub fn is_consumed(&self, confirmation_id: &str) -> bool {
        self.records
            .borrow()
            .get(confirmation_id)
            .map(|record| record.consumed_at_ms.is_some())
            .unwrap_or(false)
    }

    /// 已消费的凭证数（回归断言用：门禁拒绝后必须仍为 0）。
    pub fn consumed_count(&self) -> usize {
        self.records
            .borrow()
            .values()
            .filter(|record| record.consumed_at_ms.is_some())
            .count()
    }
}

impl DemoConfirmationAuthority {
    /// 只读校验（`verify` 与 `consume` 共用）；不修改 `records`。
    fn check_voucher(
        &self,
        records: &BTreeMap<String, DemoConfirmationRecord>,
        draft_id: &str,
        credential: &ConfirmationCredential,
    ) -> Result<ApprovalClaims, ConfirmationRejection> {
        let record = records.get(&credential.confirmation_id).ok_or_else(|| {
            ConfirmationRejection::new(
                confirm_reason::UNKNOWN,
                format!("未知确认凭证 {:?}", credential.confirmation_id),
            )
        })?;
        if !is_demo_token(&credential.token) {
            return Err(ConfirmationRejection::new(
                confirm_reason::FORGED,
                "凭证 token 不是 64 位十六进制串",
            ));
        }
        if digest_text(&credential.token) != record.token_digest {
            return Err(ConfirmationRejection::new(
                confirm_reason::FORGED,
                "凭证 token 与签发记录不匹配",
            ));
        }
        if let Some(at_ms) = record.consumed_at_ms {
            return Err(ConfirmationRejection::new(
                confirm_reason::REPLAYED,
                format!("凭证已在 {at_ms} 被消费，重放被拒绝"),
            ));
        }
        if let Some(at_ms) = record.revoked_at_ms {
            return Err(ConfirmationRejection::new(
                confirm_reason::REVOKED,
                format!("凭证已在 {at_ms} 被吊销"),
            ));
        }
        let now = self.clock.now_ms();
        if now > record.expires_at_ms {
            return Err(ConfirmationRejection::new(
                confirm_reason::EXPIRED,
                format!(
                    "凭证已过期（expiresAtMs {} < nowMs {now}）",
                    record.expires_at_ms
                ),
            ));
        }
        if credential.principal != record.principal {
            return Err(ConfirmationRejection::new(
                confirm_reason::PRINCIPAL,
                format!(
                    "凭证签发给 {:?}，本次确认人 {:?}",
                    record.principal, credential.principal
                ),
            ));
        }
        if draft_id != record.draft_id || credential.draft_id != record.draft_id {
            return Err(ConfirmationRejection::new(
                confirm_reason::DRAFT,
                format!(
                    "凭证绑定草稿 {:?}，本次要确认 {:?}",
                    record.draft_id, draft_id
                ),
            ));
        }
        if credential.scope != record.scope || record.scope != crate::draft::DRAFT_CONFIRM_SCOPE {
            return Err(ConfirmationRejection::new(
                confirm_reason::SCOPE,
                format!("凭证范围 {:?} 不能用于草稿确认", record.scope),
            ));
        }
        Ok(ApprovalClaims {
            confirmation_id: credential.confirmation_id.clone(),
            draft_id: record.draft_id.clone(),
            principal: record.principal.clone(),
            scope: record.scope.clone(),
            issued_at_ms: record.issued_at_ms,
            expires_at_ms: record.expires_at_ms,
            acknowledge_review: record.acknowledge_review,
            display_digest: record.display_digest.clone(),
        })
    }
}

impl ConfirmationAuthority for DemoConfirmationAuthority {
    /// 第一阶段：只校验、不消费（同一张未消费凭证可以被 `verify` 多次）。
    fn verify(
        &self,
        draft_id: &str,
        credential: &ConfirmationCredential,
    ) -> Result<ApprovalClaims, ConfirmationRejection> {
        let records = self.records.borrow();
        self.check_voucher(&records, draft_id, credential)
    }

    /// 第二阶段：原子地重新校验并消费（置 `consumed_at_ms`）；失败不置 consumed。
    fn consume(
        &self,
        draft_id: &str,
        credential: &ConfirmationCredential,
    ) -> Result<(), ConfirmationRejection> {
        let mut records = self.records.borrow_mut();
        // 重新校验（状态 / 过期 / 草稿绑定）；失败直接返回，records 不变。
        self.check_voucher(&records, draft_id, credential)?;
        if let Some(record) = records.get_mut(&credential.confirmation_id) {
            record.consumed_at_ms = Some(self.clock.now_ms());
        }
        Ok(())
    }
}

/// 演示用 token：4 段独立的演示摘要拼成 64 位十六进制（只为形状与真凭据一致）。
fn demo_token(seed: &str) -> String {
    (0..4)
        .map(|index| {
            let digest = digest_text(&format!("{seed}#{index}"));
            digest
                .rsplit(':')
                .next()
                .unwrap_or("0000000000000000")
                .to_string()
        })
        .collect()
}

fn is_demo_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// 组合体：一场演示所需的全部内存实现，方便场景代码集中持有。
pub struct FakeWorld {
    pub clock: Rc<ManualClock>,
    pub index: InMemoryIndex,
    pub devices: InMemoryDevices,
    pub registry: Rc<InMemoryRegistry>,
    pub resolver: RuleResolver,
    pub gateway: Rc<LocalModelGateway>,
    pub installer: Rc<InMemoryInstaller>,
    pub grants: InMemoryGrants,
    pub autonomy: DemoAutonomy,
    pub approver: ApprovalLog,
    pub executor: FakeExecutor,
    pub session: InMemorySession,
    pub phone: Rc<FakePhoneGallery>,
    pub desktop: Rc<FakeDesktop>,
    /// 演示用确认权威：签发 / 校验一次性凭证（生产实现接 kitx-agent-session）。
    pub confirmations: DemoConfirmationAuthority,
}

impl FakeWorld {
    pub fn demo(start_ms: u64) -> Self {
        let clock = Rc::new(ManualClock::new(start_ms));
        let registry = Rc::new(InMemoryRegistry::demo());
        let gateway = Rc::new(LocalModelGateway::demo());
        let phone = Rc::new(FakePhoneGallery::demo());
        let desktop = Rc::new(FakeDesktop::new("pc-1", "工作站主显示器"));
        let installer = Rc::new(InMemoryInstaller::new(registry.clone()));
        let executor = FakeExecutor::new(
            registry.clone(),
            gateway.clone(),
            phone.clone(),
            desktop.clone(),
            clock.clone(),
        );
        let approver = ApprovalLog::new(clock.clone());
        let confirmations = DemoConfirmationAuthority::new(clock.clone());
        Self {
            clock,
            index: InMemoryIndex::demo(),
            devices: InMemoryDevices::demo(),
            registry,
            resolver: RuleResolver,
            gateway,
            installer,
            grants: InMemoryGrants::new(),
            autonomy: DemoAutonomy::default(),
            approver,
            executor,
            session: InMemorySession::new("sess-m4"),
            phone,
            desktop,
            confirmations,
        }
    }
}

/// 供自适应需求构造的辅助：本机电脑、只允许个人设备。
pub fn local_computer_requirement(capability: &str, major: u32) -> Requirement {
    Requirement::new(capability, major)
        .with_residency(Residency::PersonalDevicesOnly)
        .with_device_role(DeviceRole::Computer)
}

/// 供场景代码校验用：当前是否有指定能力的可用实现。
pub fn has_available_implementation(
    registry: &InMemoryRegistry,
    capability: &str,
    device_id: &str,
) -> bool {
    registry
        .implementations(capability, 1)
        .iter()
        .any(|implementation| implementation.device_id == device_id && implementation.available)
}

/// 空约束（仅用于演示「能力存在但设备不匹配」）。
pub fn unconstrained(capability: &str, major: u32) -> Requirement {
    Requirement {
        capability: capability.to_string(),
        major,
        constraints: Constraints::default(),
    }
}
