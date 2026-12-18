//! 最小 Harness：Agent 规划 → 能力检索 → 设备选择 → 缺失实现补装 → 授权 → 执行 → Trace。
//!
//! 只做编排：每个外部动作都通过 trait 走，Harness 自己不实现模型、不做路由、不存 Grant。
//! 这正是 06 §1 的形态：Harness 是访问客户端，Agent Runtime 在 Node 内；这里的 trait 是两者的缝。

use crate::autonomy::{
    ActionClass, ActionFacts, ActionRequest, ApprovalDecision, ApprovalKind, ApprovalOutcome,
    ApprovalRequest, ApprovalScope, PolicyOutcome,
};
use crate::capability::{
    BindingInfo, Device, DeviceRole, Implementation, MissingReason, ModelPrivacy, ModelRequirement,
    Requirement, Residency, Resolution,
};
use crate::json::Json;
use crate::model::ModelLocation;
use crate::trace::{
    ApprovalRef, CapabilityRef, InputSource, Origin, Span, SpanKind, Trace, TraceInput, TraceOutput,
};
use crate::traits::{
    Approver, AutonomyPolicy, BindingResolver, CapabilityIndex, Clock, DeviceDirectory,
    ExecuteError, ExecuteRequest, Executor, GrantRecord, GrantStatus, GrantStore, InstallError,
    InstallProposal, InstalledPackage, Installer, MessageKind, MessageRole, ModelGateway, Registry,
    Session, SessionMessage,
};
use crate::value::Value;

// ---------------------------------------------------------------------------
// 意图与计划
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Intent {
    pub text: String,
    pub at_ms: u64,
}

impl Intent {
    pub fn new(text: impl Into<String>, at_ms: u64) -> Self {
        Self {
            text: text.into(),
            at_ms,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ParamSource {
    Literal(Value),
    FromStep { step_id: String, field: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamOrigin {
    /// Agent 的默认值（例如 strength=0.85）。
    AgentDefault,
    /// 从用户原话派生（例如「水彩画」→ style=watercolor）。
    UtteranceDerived,
    /// 从环境捕获（设备、平台…）。
    Environment,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanParam {
    pub name: String,
    pub source: ParamSource,
    pub origin: ParamOrigin,
}

impl PlanParam {
    pub fn literal(name: impl Into<String>, value: Value, origin: ParamOrigin) -> Self {
        Self {
            name: name.into(),
            source: ParamSource::Literal(value),
            origin,
        }
    }

    pub fn from_step(
        name: impl Into<String>,
        step_id: impl Into<String>,
        field: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            source: ParamSource::FromStep {
                step_id: step_id.into(),
                field: field.into(),
            },
            origin: ParamOrigin::AgentDefault,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanStep {
    pub step_id: String,
    pub goal: String,
    pub requirement: Requirement,
    pub params: Vec<PlanParam>,
    pub depends_on: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub intent: String,
    pub steps: Vec<PlanStep>,
    pub notes: Vec<String>,
    /// 每次能力检索：查询词 → 命中的契约（演示「AI 检索能力」这一层）。
    pub searches: Vec<(String, Vec<String>)>,
}

impl Plan {
    pub fn capabilities(&self) -> Vec<String> {
        self.steps
            .iter()
            .map(|step| format!("{}@{}", step.requirement.capability, step.requirement.major))
            .collect()
    }

    pub fn render_text(&self) -> Vec<String> {
        let mut lines = vec![format!("计划（意图：{}）", self.intent)];
        for (query, hits) in &self.searches {
            lines.push(format!("  检索「{query}」→ {}", hits.join(", ")));
        }
        for step in &self.steps {
            lines.push(format!(
                "  {}：{}（{}；约束：{}）",
                step.step_id,
                step.goal,
                step.requirement.id(),
                describe_constraints(&step.requirement)
            ));
        }
        for note in &self.notes {
            lines.push(format!("  备注：{note}"));
        }
        lines
    }
}

fn describe_constraints(requirement: &Requirement) -> String {
    let mut parts = Vec::new();
    match &requirement.constraints.residency {
        Residency::PersonalDevicesOnly => parts.push("仅个人设备".to_string()),
        Residency::AnyWhere => parts.push("任意设备".to_string()),
        Residency::SpecificDevice(id) => parts.push(format!("设备 {id}")),
    }
    if let Some(role) = requirement.constraints.device_role {
        parts.push(format!("角色 {}", role.as_str()));
    }
    if let Some(model) = &requirement.constraints.model {
        parts.push(format!(
            "模型 {}/{}，{}",
            model.family,
            model.modality,
            if model.privacy == ModelPrivacy::NoCloud {
                "不上云"
            } else {
                "允许云端"
            }
        ));
    }
    parts.join("；")
}

pub trait Agent {
    fn plan(&self, intent: &Intent, index: &dyn CapabilityIndex) -> Plan;
}

/// 关键词 Agent：把意图里的能力词映射成 Requirement，并用**能力索引**确认契约存在。
pub struct KeywordAgent;

impl KeywordAgent {
    fn style_from(text: &str) -> Option<&'static str> {
        if text.contains("水彩") {
            Some("watercolor")
        } else if text.contains("吉卜力") || text.contains("ghibli") {
            Some("ghibli")
        } else if text.contains("素描") || text.contains("pencil") {
            Some("pencil")
        } else if text.contains("风格") {
            Some("watercolor")
        } else {
            None
        }
    }
}

impl Agent for KeywordAgent {
    fn plan(&self, intent: &Intent, index: &dyn CapabilityIndex) -> Plan {
        let text = intent.text.as_str();
        let mut steps: Vec<PlanStep> = Vec::new();
        let mut searches: Vec<(String, Vec<String>)> = Vec::new();
        let mut notes: Vec<String> = Vec::new();

        let wants_photo = text.contains("照片") || text.contains("相册") || text.contains("图片");
        let style = KeywordAgent::style_from(text);
        let wants_wallpaper = text.contains("壁纸") || text.contains("桌面");

        if wants_photo {
            let hits = index.search("手机 照片 最新", 3);
            let found = hits
                .iter()
                .any(|card| card.capability == "kitx.gallery.latest-image");
            searches.push((
                "手机 照片 最新".to_string(),
                hits.iter().map(|card| card.id()).collect(),
            ));
            if found {
                steps.push(PlanStep {
                    step_id: "s1".to_string(),
                    goal: "从手机相册取最新一张照片".to_string(),
                    requirement: Requirement::new("kitx.gallery.latest-image", 1)
                        .with_residency(Residency::PersonalDevicesOnly)
                        .with_device_role(DeviceRole::Phone),
                    params: vec![PlanParam::literal(
                        "mode",
                        Value::text("latest"),
                        ParamOrigin::UtteranceDerived,
                    )],
                    depends_on: Vec::new(),
                });
            } else {
                notes.push("索引里没有「读取最新照片」的契约：能力缺口".to_string());
            }
        }

        if let Some(style) = style {
            let hits = index.search("图片 风格 水彩 模型", 3);
            let found = hits
                .iter()
                .any(|card| card.capability == "kitx.image.style-transfer");
            searches.push((
                "图片 风格 水彩 模型".to_string(),
                hits.iter().map(|card| card.id()).collect(),
            ));
            if found {
                let mut params = vec![
                    PlanParam::literal("style", Value::text(style), ParamOrigin::UtteranceDerived),
                    PlanParam::literal("strength", Value::Float(0.85), ParamOrigin::AgentDefault),
                ];
                let mut depends_on = Vec::new();
                if steps.iter().any(|step| step.step_id == "s1") {
                    params.insert(0, PlanParam::from_step("image", "s1", "image"));
                    depends_on.push("s1".to_string());
                }
                steps.push(PlanStep {
                    step_id: "s2".to_string(),
                    goal: "用电脑本地模型把照片处理成指定风格".to_string(),
                    requirement: Requirement::new("kitx.image.style-transfer", 1)
                        .with_residency(Residency::PersonalDevicesOnly)
                        .with_device_role(DeviceRole::Computer)
                        .with_model(ModelRequirement {
                            family: "image-diffusion".to_string(),
                            modality: "image>image".to_string(),
                            privacy: ModelPrivacy::NoCloud,
                            max_cost_units: None,
                        }),
                    params,
                    depends_on,
                });
            } else {
                notes.push("索引里没有风格化契约：能力缺口".to_string());
            }
        }

        if wants_wallpaper {
            let hits = index.search("桌面 壁纸", 3);
            let found = hits
                .iter()
                .any(|card| card.capability == "kitx.desktop.set-wallpaper");
            searches.push((
                "桌面 壁纸".to_string(),
                hits.iter().map(|card| card.id()).collect(),
            ));
            if found {
                let previous = steps.last().map(|step| step.step_id.clone());
                let mut params = Vec::new();
                let mut depends_on = Vec::new();
                if let Some(previous) = previous {
                    params.push(PlanParam::from_step("image", previous.clone(), "image"));
                    depends_on.push(previous);
                }
                steps.push(PlanStep {
                    step_id: "s3".to_string(),
                    goal: "把处理结果设为电脑壁纸".to_string(),
                    requirement: Requirement::new("kitx.desktop.set-wallpaper", 1)
                        .with_residency(Residency::PersonalDevicesOnly)
                        .with_device_role(DeviceRole::Computer),
                    params,
                    depends_on,
                });
            } else {
                notes.push("索引里没有设置壁纸的契约：能力缺口".to_string());
            }
        }

        Plan {
            intent: intent.text.clone(),
            steps,
            notes,
            searches,
        }
    }
}

// ---------------------------------------------------------------------------
// 执行结果
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct StepExecution {
    pub step_id: String,
    pub goal: String,
    pub capability: String,
    pub device_label: String,
    pub binding: BindingInfo,
    pub outputs: Vec<(String, Value)>,
    pub span_id: String,
    pub approval_ids: Vec<String>,
    pub installs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanExecution {
    pub trace_id: String,
    pub session_id: String,
    pub steps: Vec<StepExecution>,
    pub approvals: Vec<ApprovalDecision>,
    pub installs: Vec<InstalledPackage>,
    pub resolutions: Vec<(String, String)>,
}

impl PlanExecution {
    pub fn output_of(&self, step_id: &str, field: &str) -> Option<&Value> {
        self.steps
            .iter()
            .find(|step| step.step_id == step_id)
            .and_then(|step| {
                step.outputs
                    .iter()
                    .find(|(name, _)| name == field)
                    .map(|(_, value)| value)
            })
    }

    pub fn manual_approval_ids(&self) -> Vec<String> {
        self.approvals
            .iter()
            .filter(|decision| !decision.auto)
            .map(|decision| decision.approval_id.clone())
            .collect()
    }

    pub fn render_text(&self) -> Vec<String> {
        let mut lines = vec![format!("执行完成（Trace {}）", self.trace_id)];
        for (capability, summary) in &self.resolutions {
            lines.push(format!("  解析 {capability}：{summary}"));
        }
        for step in &self.steps {
            let outputs = step
                .outputs
                .iter()
                .map(|(name, value)| format!("{name}={}", value.describe()))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!(
                "  {} {} → {} {}（span {}）",
                step.step_id, step.capability, step.device_label, outputs, step.span_id
            ));
        }
        for package in &self.installs {
            lines.push(format!(
                "  已安装 {} {} @ {}（{}）",
                package.package_id,
                package.version,
                package.device_id,
                package.provides.join(", ")
            ));
        }
        for decision in &self.approvals {
            lines.push(format!(
                "  审批 {}：{}{}（{}）",
                decision.approval_id,
                if decision.approved {
                    "批准"
                } else {
                    "拒绝"
                },
                if decision.auto { "，自动" } else { "" },
                decision.reason
            ));
        }
        lines
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HarnessError {
    MissingCapability {
        step_id: String,
        capability: String,
    },
    NoCandidate {
        step_id: String,
        reasons: Vec<String>,
    },
    MissingImplementation {
        step_id: String,
        reasons: Vec<String>,
    },
    InstallDenied {
        package_id: String,
    },
    InstallFailed {
        package_id: String,
        message: String,
    },
    ApprovalDenied {
        step_id: String,
        details: String,
    },
    Blocked {
        step_id: String,
        reason: String,
    },
    MissingUpstream {
        step_id: String,
        field: String,
    },
    Execution {
        step_id: String,
        message: String,
    },
    NoTargetDevice {
        step_id: String,
    },
}

impl HarnessError {
    pub fn message(&self) -> String {
        match self {
            HarnessError::MissingCapability {
                step_id,
                capability,
            } => format!("{step_id} 需要 {capability}，但索引中没有该契约"),
            HarnessError::NoCandidate { step_id, reasons } => {
                format!("{step_id} 没有合格实现：{}", reasons.join("；"))
            }
            HarnessError::MissingImplementation { step_id, reasons } => {
                format!("{step_id} 缺少实现：{}", reasons.join("；"))
            }
            HarnessError::InstallDenied { package_id } => format!("安装 {package_id} 被拒绝"),
            HarnessError::InstallFailed {
                package_id,
                message,
            } => format!("安装 {package_id} 失败：{message}"),
            HarnessError::ApprovalDenied { step_id, details } => {
                format!("{step_id} 的审批被拒绝：{details}")
            }
            HarnessError::Blocked { step_id, reason } => {
                format!("{step_id} 被策略阻止：{reason}")
            }
            HarnessError::MissingUpstream { step_id, field } => {
                format!("{step_id} 缺少上游值 {field}")
            }
            HarnessError::Execution { step_id, message } => {
                format!("{step_id} 执行失败：{message}")
            }
            HarnessError::NoTargetDevice { step_id } => {
                format!("{step_id} 找不到符合约束的目标设备")
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

pub struct Harness<'a> {
    pub index: &'a dyn CapabilityIndex,
    pub registry: &'a dyn Registry,
    pub devices: &'a dyn DeviceDirectory,
    pub resolver: &'a dyn BindingResolver,
    pub gateway: &'a dyn ModelGateway,
    pub installer: &'a dyn Installer,
    pub grants: &'a dyn GrantStore,
    pub autonomy: &'a dyn AutonomyPolicy,
    pub approver: &'a mut dyn Approver,
    pub executor: &'a dyn Executor,
    pub session: &'a mut dyn Session,
    pub trace: &'a mut Trace,
    pub clock: &'a dyn Clock,
    pub principal: String,
    approvals: Vec<ApprovalDecision>,
    installs: Vec<InstalledPackage>,
    next_approval: u32,
}

impl<'a> Harness<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        index: &'a dyn CapabilityIndex,
        registry: &'a dyn Registry,
        devices: &'a dyn DeviceDirectory,
        resolver: &'a dyn BindingResolver,
        gateway: &'a dyn ModelGateway,
        installer: &'a dyn Installer,
        grants: &'a dyn GrantStore,
        autonomy: &'a dyn AutonomyPolicy,
        approver: &'a mut dyn Approver,
        executor: &'a dyn Executor,
        session: &'a mut dyn Session,
        trace: &'a mut Trace,
        clock: &'a dyn Clock,
        principal: impl Into<String>,
    ) -> Self {
        Self {
            index,
            registry,
            devices,
            resolver,
            gateway,
            installer,
            grants,
            autonomy,
            approver,
            executor,
            session,
            trace,
            clock,
            principal: principal.into(),
            approvals: Vec::new(),
            installs: Vec::new(),
            next_approval: 0,
        }
    }

    pub fn plan(&mut self, agent: &dyn Agent, intent: &Intent) -> Plan {
        let plan = agent.plan(intent, self.index);
        self.session.append(SessionMessage {
            role: MessageRole::User,
            kind: MessageKind::Text,
            text: intent.text.clone(),
            at_ms: intent.at_ms,
        });
        let mut span = Span::new(
            format!("{}-plan", self.trace.trace_id),
            SpanKind::AgentTurn,
            Origin::AgentPlanned,
            intent.at_ms,
        )
        .note(format!(
            "生成 {} 步计划（仅规划，不产生副作用）",
            plan.steps.len()
        ));
        span.ended_ms = self.clock.now_ms();
        self.trace.record(span);
        self.session.append(SessionMessage {
            role: MessageRole::Agent,
            kind: MessageKind::Notice,
            text: format!(
                "计划 {} 步：{}",
                plan.steps.len(),
                plan.capabilities().join(" → ")
            ),
            at_ms: self.clock.now_ms(),
        });
        plan
    }

    pub fn execute_plan(&mut self, plan: &Plan) -> Result<PlanExecution, HarnessError> {
        let mut produced: Vec<((String, String), Value)> = Vec::new();
        let mut span_by_step: Vec<(String, String)> = Vec::new();
        let mut steps: Vec<StepExecution> = Vec::new();
        let mut resolutions: Vec<(String, String)> = Vec::new();

        for step in &plan.steps {
            let card = self
                .index
                .card(&step.requirement.capability, step.requirement.major)
                .ok_or_else(|| HarnessError::MissingCapability {
                    step_id: step.step_id.clone(),
                    capability: step.requirement.id(),
                })?;

            let mut step_approvals: Vec<String> = Vec::new();
            let mut step_installs: Vec<String> = Vec::new();

            let mut resolution =
                self.resolver
                    .resolve(&step.requirement, self.registry, self.devices);

            if let Resolution::Missing {
                offers,
                reasons,
                reason,
                ..
            } = &resolution
            {
                let offer =
                    offers
                        .first()
                        .cloned()
                        .ok_or_else(|| HarnessError::MissingImplementation {
                            step_id: step.step_id.clone(),
                            reasons: reasons.clone(),
                        })?;
                let device = self.target_device(&step.requirement).ok_or_else(|| {
                    HarnessError::NoTargetDevice {
                        step_id: step.step_id.clone(),
                    }
                })?;
                let proposal = self.installer.propose(&offer, &device.id);
                let why = match reason {
                    MissingReason::NotInstalled => "目标设备上没有实现",
                    MissingReason::AllCandidatesFiltered => "现有实现都被约束排除",
                    MissingReason::Unavailable => "现有实现不可用",
                };
                let facts = ActionFacts {
                    capability: Some(card.id()),
                    device_id: Some(device.id.clone()),
                    device_label: Some(device.label.clone()),
                    permissions: proposal.grants.clone(),
                    effects: card.effects.clone(),
                    cost_units: 0,
                    trust: Some(offer.trust),
                    model_location: None,
                    detail: vec![
                        (
                            "包".to_string(),
                            format!("{} {}", offer.title, offer.version),
                        ),
                        ("发布者".to_string(), offer.publisher.clone()),
                        (
                            "体积".to_string(),
                            format!("{} MB", offer.size_bytes / 1_000_000),
                        ),
                        ("平台".to_string(), offer.platforms.join(", ")),
                        ("签名".to_string(), "有效（demo）".to_string()),
                        (
                            "为什么需要".to_string(),
                            format!("{why}：{}", reasons.join("；")),
                        ),
                    ],
                };
                let decision = self.ask(
                    ApprovalKind::Install,
                    ActionClass::InstallPackage,
                    format!("安装 {} {} 到 {}", offer.title, offer.version, device.label),
                    &facts,
                )?;
                if !decision.approved {
                    return Err(HarnessError::InstallDenied {
                        package_id: offer.package_id.clone(),
                    });
                }
                let mut proposal = proposal;
                proposal.device_label = device.label.clone();
                let package = self.installer.install(&proposal, &decision).map_err(
                    |error: InstallError| HarnessError::InstallFailed {
                        package_id: offer.package_id.clone(),
                        message: error.message(),
                    },
                )?;
                for permission in &proposal.grants {
                    self.grants.record(GrantRecord {
                        device_id: device.id.clone(),
                        permission: permission.clone(),
                        scope: decision.scope,
                        session_id: Some(self.session.id().to_string()),
                        approval_id: decision.approval_id.clone(),
                        granted_at_ms: decision.decided_at_ms,
                    });
                }
                self.record_install_span(&proposal, &package, &decision);
                step_approvals.push(decision.approval_id.clone());
                step_installs.push(package.package_id.clone());
                resolutions.push((
                    card.id(),
                    format!(
                        "缺失（{why}：{}）→ 已安装 {}",
                        reasons.join("；"),
                        offer.package_id
                    ),
                ));
                self.installs.push(package);
                resolution = self
                    .resolver
                    .resolve(&step.requirement, self.registry, self.devices);
            }

            let (implementation, device) = match resolution {
                Resolution::Bound {
                    implementation,
                    device,
                } => (implementation, device),
                Resolution::Missing { reasons, .. } => {
                    return Err(HarnessError::MissingImplementation {
                        step_id: step.step_id.clone(),
                        reasons,
                    });
                }
                Resolution::NoCandidate { reasons, .. } => {
                    return Err(HarnessError::NoCandidate {
                        step_id: step.step_id.clone(),
                        reasons,
                    });
                }
            };

            let binding = implementation.binding(&device);
            resolutions.push((card.id(), format!("绑定 {}", binding.describe())));

            // 权限：逐个查 Grant，缺了就按策略问。
            for permission in &card.permissions {
                let status = self
                    .grants
                    .status(&device.id, permission, self.session.id());
                match status {
                    GrantStatus::Granted => {}
                    GrantStatus::Revoked => {
                        return Err(HarnessError::ApprovalDenied {
                            step_id: step.step_id.clone(),
                            details: format!("权限 {permission} 已被撤销"),
                        })
                    }
                    GrantStatus::NotGranted => {
                        let facts = ActionFacts {
                            capability: Some(card.id()),
                            device_id: Some(device.id.clone()),
                            device_label: Some(device.label.clone()),
                            permissions: vec![permission.clone()],
                            effects: card.effects.clone(),
                            cost_units: implementation.cost_units,
                            trust: None,
                            model_location: implementation
                                .model
                                .as_ref()
                                .map(|model| model.location),
                            detail: vec![("动作".to_string(), step.goal.clone())],
                        };
                        let decision = self.ask(
                            ApprovalKind::Permission,
                            ActionClass::GrantPermission,
                            format!(
                                "允许「{}」使用 {} 上的 {permission}",
                                step.goal, device.label
                            ),
                            &facts,
                        )?;
                        if !decision.approved {
                            return Err(HarnessError::ApprovalDenied {
                                step_id: step.step_id.clone(),
                                details: decision.reason,
                            });
                        }
                        self.grants.record(GrantRecord {
                            device_id: device.id.clone(),
                            permission: permission.clone(),
                            scope: decision.scope,
                            session_id: Some(self.session.id().to_string()),
                            approval_id: decision.approval_id.clone(),
                            granted_at_ms: decision.decided_at_ms,
                        });
                        step_approvals.push(decision.approval_id.clone());
                    }
                }
            }

            if card.traits.uses_model {
                let model_detail = implementation
                    .model
                    .as_ref()
                    .map(|model| model.describe())
                    .unwrap_or_default();
                let facts = ActionFacts {
                    capability: Some(card.id()),
                    device_id: Some(device.id.clone()),
                    device_label: Some(device.label.clone()),
                    permissions: Vec::new(),
                    effects: card.effects.clone(),
                    cost_units: 0,
                    trust: None,
                    model_location: implementation.model.as_ref().map(|model| model.location),
                    detail: vec![("模型".to_string(), model_detail)],
                };
                let decision = self.ask(
                    ApprovalKind::ModelInvocation,
                    ActionClass::ModelInvocation,
                    format!("执行模型推理（{}）", step.goal),
                    &facts,
                )?;
                if !decision.approved {
                    return Err(HarnessError::ApprovalDenied {
                        step_id: step.step_id.clone(),
                        details: decision.reason,
                    });
                }
                if !decision.auto {
                    step_approvals.push(decision.approval_id.clone());
                }
            }

            // 组装输入
            let mut inputs: Vec<(String, Value)> = Vec::new();
            let mut trace_inputs: Vec<TraceInput> = Vec::new();
            for param in &step.params {
                let (value, source) = match &param.source {
                    ParamSource::Literal(value) => {
                        let source = match param.origin {
                            ParamOrigin::UtteranceDerived => InputSource::UtteranceDerived,
                            ParamOrigin::Environment => InputSource::Environment,
                            ParamOrigin::AgentDefault => InputSource::Constant,
                        };
                        (value.clone(), source)
                    }
                    ParamSource::FromStep { step_id, field } => {
                        let value = produced
                            .iter()
                            .find(|((id, name), _)| id == step_id && name == field)
                            .map(|(_, value)| value.clone())
                            .ok_or_else(|| HarnessError::MissingUpstream {
                                step_id: step.step_id.clone(),
                                field: param.name.clone(),
                            })?;
                        let span_id = span_by_step
                            .iter()
                            .find(|(id, _)| id == step_id)
                            .map(|(_, span_id)| span_id.clone())
                            .unwrap_or_default();
                        (
                            value,
                            InputSource::Upstream {
                                span_id,
                                field: field.clone(),
                            },
                        )
                    }
                };
                inputs.push((param.name.clone(), value.clone()));
                trace_inputs.push(TraceInput::literal(param.name.clone(), value, source));
            }

            let span_id = format!("{}-{}", self.trace.trace_id, step.step_id);
            span_by_step.push((step.step_id.clone(), span_id.clone()));

            let request = ExecuteRequest {
                capability: step.requirement.capability.clone(),
                major: step.requirement.major,
                revision: card.revision.clone(),
                binding: binding.clone(),
                inputs,
                run_id: self.trace.trace_id.clone(),
                principal: self.principal.clone(),
                deadline_ms: Some(self.clock.now_ms() + 30_000),
            };
            let response = self
                .executor
                .execute(request)
                .map_err(|error: ExecuteError| HarnessError::Execution {
                    step_id: step.step_id.clone(),
                    message: error.message(),
                })?;

            let mut span = Span::capability(
                span_id.clone(),
                Origin::AgentPlanned,
                CapabilityRef {
                    capability: step.requirement.capability.clone(),
                    major: step.requirement.major,
                    revision: card.revision.clone(),
                },
                response.started_ms,
            )
            .with_binding(binding.clone())
            .with_end(response.ended_ms)
            .with_cost(response.cost_units)
            .with_inputs(trace_inputs)
            .with_outputs(
                response
                    .outputs
                    .iter()
                    .map(|(name, value)| TraceOutput::new(name.clone(), value.clone()))
                    .collect(),
            );
            if let Some(usage) = &response.model_usage {
                span = span.with_model_usage(usage.clone());
            }
            for note in &response.notes {
                span = span.note(note.clone());
            }
            self.trace.record(span);

            for (name, value) in &response.outputs {
                produced.push(((step.step_id.clone(), name.clone()), value.clone()));
            }
            self.session.append(SessionMessage {
                role: MessageRole::Agent,
                kind: MessageKind::Result,
                text: format!(
                    "{} 完成：{}",
                    step.goal,
                    response
                        .outputs
                        .iter()
                        .map(|(name, value)| format!("{name}={}", value.describe()))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                at_ms: self.clock.now_ms(),
            });

            steps.push(StepExecution {
                step_id: step.step_id.clone(),
                goal: step.goal.clone(),
                capability: step.requirement.id(),
                device_label: device.label.clone(),
                binding,
                outputs: response.outputs,
                span_id,
                approval_ids: step_approvals,
                installs: step_installs,
            });
        }

        Ok(PlanExecution {
            trace_id: self.trace.trace_id.clone(),
            session_id: self.session.id().to_string(),
            steps,
            approvals: self.approvals.clone(),
            installs: self.installs.clone(),
            resolutions,
        })
    }

    fn target_device(&self, requirement: &Requirement) -> Option<Device> {
        self.devices
            .devices()
            .into_iter()
            .filter(|device| device.online && device.is_personal())
            .filter(|device| match requirement.constraints.device_role {
                Some(role) => device.role == role,
                None => true,
            })
            .next()
    }

    fn ask(
        &mut self,
        kind: ApprovalKind,
        class: ActionClass,
        title: String,
        facts: &ActionFacts,
    ) -> Result<ApprovalDecision, HarnessError> {
        let level = self.autonomy.level(class);
        match self.autonomy.decide(class, facts) {
            PolicyOutcome::Forbidden { reason } => Err(HarnessError::Blocked {
                step_id: facts.capability.clone().unwrap_or_default(),
                reason,
            }),
            PolicyOutcome::Ask => {
                self.next_approval += 1;
                let request = ApprovalRequest {
                    approval_id: format!("appr-{}-{}", self.session.id(), self.next_approval),
                    action: ActionRequest::new(class, title).with_facts(facts.clone()),
                    level,
                    requested_at_ms: self.clock.now_ms(),
                };
                let decision = self.approver.review(&request);
                self.record_approval_span(&decision, kind);
                self.approvals.push(decision.clone());
                self.session.append(SessionMessage {
                    role: MessageRole::System,
                    kind: MessageKind::Approval,
                    text: format!(
                        "审批 {}：{}（scope={}）",
                        if decision.approved {
                            "已批准"
                        } else {
                            "已拒绝"
                        },
                        request.action.title,
                        decision.scope.as_str()
                    ),
                    at_ms: decision.decided_at_ms,
                });
                Ok(decision)
            }
            PolicyOutcome::AutoAllow { reason } => {
                self.next_approval += 1;
                let decision = ApprovalDecision::auto_allow(
                    format!("appr-auto-{}-{}", self.session.id(), self.next_approval),
                    ApprovalScope::Session,
                    self.clock.now_ms(),
                    reason.clone(),
                );
                self.record_approval_span(&decision, kind);
                self.approvals.push(decision.clone());
                self.session.append(SessionMessage {
                    role: MessageRole::System,
                    kind: MessageKind::Approval,
                    text: format!("自动放行（ModelDecides）：{reason}"),
                    at_ms: decision.decided_at_ms,
                });
                Ok(decision)
            }
        }
    }

    fn record_approval_span(&mut self, decision: &ApprovalDecision, kind: ApprovalKind) {
        let span = Span::new(
            format!("{}-{}", self.trace.trace_id, decision.approval_id),
            SpanKind::Approval,
            Origin::AgentPlanned,
            decision.decided_at_ms,
        )
        .with_approval(ApprovalRef {
            approval_id: decision.approval_id.clone(),
            kind,
            outcome: if decision.approved {
                ApprovalOutcome::Approved
            } else {
                ApprovalOutcome::Denied
            },
            scope: decision.scope,
            auto: decision.auto,
        })
        .note(decision.reason.clone());
        self.trace.record(span);
    }

    fn record_install_span(
        &mut self,
        proposal: &InstallProposal,
        package: &InstalledPackage,
        decision: &ApprovalDecision,
    ) {
        let span = Span::new(
            format!("{}-install-{}", self.trace.trace_id, package.package_id),
            SpanKind::Install,
            Origin::AgentPlanned,
            decision.decided_at_ms,
        )
        .with_approval(ApprovalRef {
            approval_id: decision.approval_id.clone(),
            kind: ApprovalKind::Install,
            outcome: ApprovalOutcome::Approved,
            scope: decision.scope,
            auto: decision.auto,
        })
        .note(format!(
            "安装 {} {} 到 {}（信任等级 {}）",
            package.package_id,
            package.version,
            proposal.device_label,
            proposal.offer.trust.as_str()
        ));
        self.trace.record(span);
    }
}

/// 计划渲染成 JSON（演示与测试断言用）。
pub fn plan_to_json(plan: &Plan) -> Json {
    Json::obj(vec![
        ("intent", Json::str(plan.intent.clone())),
        (
            "steps",
            Json::arr(
                plan.steps
                    .iter()
                    .map(|step| {
                        Json::obj(vec![
                            ("stepId", Json::str(step.step_id.clone())),
                            ("goal", Json::str(step.goal.clone())),
                            (
                                "capability",
                                Json::str(format!(
                                    "{}@{}",
                                    step.requirement.capability, step.requirement.major
                                )),
                            ),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "notes",
            Json::arr(
                plan.notes
                    .iter()
                    .map(|note| Json::str(note.clone()))
                    .collect(),
            ),
        ),
    ])
}

/// 供场景代码判断：某个实现是否把模型放在本机。
pub fn implementation_is_local_model(implementation: &Implementation) -> bool {
    implementation
        .model
        .as_ref()
        .map(|model| model.location == ModelLocation::Local)
        .unwrap_or(false)
}
