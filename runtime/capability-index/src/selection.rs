//! 设备选择：在合格候选之间按明确规则择优，并返回可解释理由。
//!
//! 输入依据（都是可追溯事实层）：
//! - 位置：offer.location（本机/远端），可设 preferred_location；
//! - 可用性：offer.available（来自本机 catalogue 或对端目录广告），可要求广告新鲜度；
//! - 信任：offer.trust_level（manifest trust.level），可按 allowlist 过滤或并列时偏好更低特权；
//! - 授权：对 (principal, capability@major, 契约资源需求) 调 kitx_governance::Authorizer::preview，
//!   只读、不占额度；真正执行前仍必须由 Kernel 的 authorize 再判定。
//!
//! 不依据：价格/延迟/负载（索引当前不持有这些实测数据）、不代表权限授予、不替代目标节点复核。

use kitx_governance::{
    AuthorizeRequest, Authorizer, Effects as GovernanceEffects, PreviewDecision, Principal,
    ResourcePattern, TimeContext,
};
use kitx_kernel::ContractStatus;

use crate::index::CapabilityIndex;
use crate::model::{
    CapabilityKey, CapabilityOffer, ContractRecord, DeviceInfo, DeviceKind, Location, TrustLevel,
};

/// 授权预检结果（governance preview 的原样归纳；不是 Authorization 凭证）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthorizationView {
    Allowed,
    ApprovalRequired,
    Denied {
        code: String,
        reason: Option<String>,
        missing: Vec<String>,
        message: String,
    },
    NotEvaluated {
        note: String,
    },
}

impl AuthorizationView {
    pub fn as_str(&self) -> &'static str {
        match self {
            AuthorizationView::Allowed => "allowed",
            AuthorizationView::ApprovalRequired => "approval_required",
            AuthorizationView::Denied { .. } => "denied",
            AuthorizationView::NotEvaluated { .. } => "not_evaluated",
        }
    }

    pub fn is_denied(&self) -> bool {
        matches!(self, AuthorizationView::Denied { .. })
    }
}

/// 设备选择请求（偏好优先，不是硬性安全策略；需要硬过滤的用 allowed_* 字段）。
#[derive(Clone, Debug)]
pub struct SelectionRequest {
    /// 精确的首选 deviceId。
    pub preferred_device: Option<String>,
    /// 首选设备类别（如 Desktop + Laptop 一起表达“电脑”）；按类别匹配优先。
    pub preferred_kinds: Vec<DeviceKind>,
    pub preferred_location: Option<Location>,
    /// 非空时仅允许这些 deviceId。
    pub allowed_devices: Vec<String>,
    /// 非空时仅允许这些设备类别（Unknown 不满足）。
    pub allowed_kinds: Vec<DeviceKind>,
    /// 非空时只用这些 manifest 信任等级；该 offer 没有 manifest trust 会被排除（trust_unverified）。
    pub allowed_trust_levels: Vec<TrustLevel>,
    /// 只考虑能在此 OS 运行/部署的候选（windows/linux/macos/android/ios）。
    pub platform: Option<String>,
    pub allow_local: bool,
    pub allow_remote: bool,
    pub allow_approval_required: bool,
    pub allow_test_only: bool,
    /// 并列时更低执行特权优先（Restricted < Isolated < Trusted < 未知）。
    pub prefer_lower_privilege: bool,
    /// 若设置，则 last_seen_unix_ms 超过该年龄的远端广告被排除。
    pub max_advertisement_age_ms: Option<u64>,
    /// 与 Authorizer 一起提供时做 preview；缺任一项 → AuthorizationView::NotEvaluated。
    pub principal: Option<Principal>,
    pub now_ms: i64,
    pub time_context: Option<TimeContext>,
    /// 预估本次传输字节/计费单位（传给 preview 的配额检查；0 表示未估算）。
    pub bytes: u64,
    pub cost_units: u64,
}

impl Default for SelectionRequest {
    fn default() -> Self {
        Self {
            preferred_device: None,
            preferred_kinds: Vec::new(),
            preferred_location: None,
            allowed_devices: Vec::new(),
            allowed_kinds: Vec::new(),
            allowed_trust_levels: Vec::new(),
            platform: None,
            allow_local: true,
            allow_remote: true,
            allow_approval_required: true,
            allow_test_only: false,
            prefer_lower_privilege: true,
            max_advertisement_age_ms: None,
            principal: None,
            now_ms: 0,
            time_context: None,
            bytes: 0,
            cost_units: 0,
        }
    }
}

impl SelectionRequest {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_preferred_device(mut self, device_id: impl Into<String>) -> Self {
        self.preferred_device = Some(device_id.into());
        self
    }
    pub fn with_preferred_kind(mut self, kind: DeviceKind) -> Self {
        if !self.preferred_kinds.contains(&kind) {
            self.preferred_kinds.push(kind);
        }
        self
    }
    pub fn with_preferred_kinds(mut self, kinds: Vec<DeviceKind>) -> Self {
        self.preferred_kinds = kinds;
        self
    }
    pub fn with_preferred_location(mut self, location: Location) -> Self {
        self.preferred_location = Some(location);
        self
    }
    pub fn with_allowed_devices(mut self, device_ids: Vec<String>) -> Self {
        self.allowed_devices = device_ids;
        self
    }
    pub fn with_allowed_kinds(mut self, kinds: Vec<DeviceKind>) -> Self {
        self.allowed_kinds = kinds;
        self
    }
    pub fn with_allowed_trust_levels(mut self, levels: Vec<TrustLevel>) -> Self {
        self.allowed_trust_levels = levels;
        self
    }
    pub fn with_platform(mut self, platform: impl Into<String>) -> Self {
        self.platform = Some(platform.into());
        self
    }
    pub fn with_allow_local(mut self, allow: bool) -> Self {
        self.allow_local = allow;
        self
    }
    pub fn with_allow_remote(mut self, allow: bool) -> Self {
        self.allow_remote = allow;
        self
    }
    pub fn with_allow_approval_required(mut self, allow: bool) -> Self {
        self.allow_approval_required = allow;
        self
    }
    pub fn with_allow_test_only(mut self, allow: bool) -> Self {
        self.allow_test_only = allow;
        self
    }
    pub fn with_prefer_lower_privilege(mut self, prefer: bool) -> Self {
        self.prefer_lower_privilege = prefer;
        self
    }
    pub fn with_max_advertisement_age_ms(mut self, max_age_ms: u64) -> Self {
        self.max_advertisement_age_ms = Some(max_age_ms);
        self
    }
    pub fn with_principal(mut self, principal: Principal) -> Self {
        self.principal = Some(principal);
        self
    }
    pub fn with_now_ms(mut self, now_ms: i64) -> Self {
        self.now_ms = now_ms;
        self
    }
    pub fn with_time_context(mut self, context: TimeContext) -> Self {
        self.time_context = Some(context);
        self
    }
    pub fn with_bytes(mut self, bytes: u64) -> Self {
        self.bytes = bytes;
        self
    }
    pub fn with_cost_units(mut self, cost_units: u64) -> Self {
        self.cost_units = cost_units;
        self
    }
}

/// 一个 offer 的评估：合格（eligible，带 1-based rank）或被排除（带原因）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferAssessment {
    pub offer: CapabilityOffer,
    pub device: DeviceInfo,
    pub authorization: AuthorizationView,
    pub eligible: bool,
    pub rank: Option<usize>,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionOutcome {
    pub capability_id: String,
    /// 等于 candidates.first() 的克隆（无合格候选则为 None）。
    pub chosen: Option<OfferAssessment>,
    /// 已按确定性顺序排序的合格候选（rank 1..=n）。
    pub candidates: Vec<OfferAssessment>,
    /// 被硬过滤排除的 offers（不参与排序）。
    pub rejected: Vec<OfferAssessment>,
    /// 选择/排除的一句话解释（含 failed 原因摘要）。
    pub explanation: String,
}

impl SelectionOutcome {
    pub fn chosen_offer(&self) -> Option<&CapabilityOffer> {
        self.chosen.as_ref().map(|assessment| &assessment.offer)
    }
    pub fn chosen_device_id(&self) -> Option<&str> {
        self.chosen_offer().map(|offer| offer.device_id.as_str())
    }
    pub fn is_empty(&self) -> bool {
        self.candidates.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RankKey {
    preferred_device: u8,
    preferred_kind: u8,
    preferred_location: u8,
    authorization: u8,
    privilege: u8,
    device_id: String,
    provider_id: Option<String>,
    provider_version: Option<String>,
}

impl CapabilityIndex {
    /// 在某个 capability@major 的 offers 之间选择设备/实现。无候选时 chosen=None，并在 explanation
    /// 中说明是“能力未索引”“没有 offer 观察”还是列出的排除原因。
    pub fn select_device(
        &self,
        key: &CapabilityKey,
        request: &SelectionRequest,
        authorizer: Option<&Authorizer>,
    ) -> SelectionOutcome {
        let capability_id = key.as_string();
        let Some(record) = self.contracts.get(key) else {
            return SelectionOutcome {
                capability_id: capability_id.clone(),
                chosen: None,
                candidates: Vec::new(),
                rejected: Vec::new(),
                explanation: format!(
                    "没有索引能力 {}：先 search/explain_gap 确认能力缺口；无法选择设备。",
                    capability_id
                ),
            };
        };
        let authorization = preflight_authorization(record, request, authorizer);
        let offers = self.offers_for(key);
        if offers.is_empty() {
            return SelectionOutcome {
                capability_id: capability_id.clone(),
                chosen: None,
                candidates: Vec::new(),
                rejected: Vec::new(),
                explanation: format!(
                    "能力 {} 已索引，但没有任何 offer（没有本机 catalogue 或远端目录的可用性观察）；需要安装/启动 Provider 或等待目录同步。",
                    capability_id
                ),
            };
        }

        let mut ranked: Vec<(RankKey, OfferAssessment)> = Vec::new();
        let mut rejected: Vec<OfferAssessment> = Vec::new();
        for offer in offers {
            let device = self.device_or_unknown(&offer.device_id);
            let base = OfferAssessment {
                offer: offer.clone(),
                device: device.clone(),
                authorization: authorization.clone(),
                eligible: false,
                rank: None,
                reasons: Vec::new(),
            };
            match check_offer(&offer, &device, record, request, &authorization) {
                Err(reason) => {
                    let mut assessment = base;
                    assessment.reasons = vec![reason];
                    rejected.push(assessment);
                }
                Ok(()) => {
                    let mut reasons =
                        eligibility_reasons(&offer, record, &device, request, &authorization);
                    let rank_key = rank_key_for(&offer, &device, request, &authorization);
                    // 消去未使用：reasons 为最终解释，不参与排序。
                    if reasons.is_empty() {
                        reasons.push("通过硬过滤且可排序".to_string());
                    }
                    let mut assessment = base;
                    assessment.eligible = true;
                    assessment.reasons = reasons;
                    ranked.push((rank_key, assessment));
                }
            }
        }

        ranked.sort_by(|left, right| left.0.cmp(&right.0));
        let mut candidates: Vec<OfferAssessment> = Vec::with_capacity(ranked.len());
        for (index, (_, mut assessment)) in ranked.into_iter().enumerate() {
            assessment.rank = Some(index + 1);
            candidates.push(assessment);
        }
        let chosen = candidates.first().cloned();
        let explanation = if let Some(first) = &chosen {
            format!(
                "选择 {} 上的 {}：{}。共 {} 个合格候选、{} 个排除。排序：首选设备/类别/位置优先 → 授权预检 allowed 优先于 approval_required → 更低执行特权优先（{}）→ deviceId/providerId/providerVersion 字典序。",
                first.device.node_id,
                first.offer.provider_label(),
                first.reasons.join("；"),
                candidates.len(),
                rejected.len(),
                if request.prefer_lower_privilege { "开启" } else { "关闭" }
            )
        } else {
            let rejected_summary: Vec<String> = rejected
                .iter()
                .take(6)
                .map(|item| {
                    format!(
                        "{}@{}: {}",
                        item.offer.device_id,
                        item.offer.provider_label(),
                        item.reasons.join("；")
                    )
                })
                .collect();
            format!(
                "没有合格候选：{} 个 offer 被排除。{}",
                rejected.len(),
                rejected_summary.join(" | ")
            )
        };

        SelectionOutcome {
            capability_id,
            chosen,
            candidates,
            rejected,
            explanation,
        }
    }
}

fn preflight_authorization(
    record: &ContractRecord,
    request: &SelectionRequest,
    authorizer: Option<&Authorizer>,
) -> AuthorizationView {
    let Some(authorizer) = authorizer else {
        return AuthorizationView::NotEvaluated {
            note: "未提供 Authorizer，未进行授权预检".to_string(),
        };
    };
    let Some(principal) = request.principal.clone() else {
        return AuthorizationView::NotEvaluated {
            note: "未提供 principal，未进行授权预检".to_string(),
        };
    };

    // 契约权限的 resource 是 "kind:pattern" 文本；没有 resource 只表达 scope 语义，不进入资源模式检查。
    let mut resources: Vec<ResourcePattern> = Vec::new();
    for permission in &record.permissions {
        if let Some(text) = &permission.resource {
            match ResourcePattern::parse(text) {
                Ok(pattern) => resources.push(pattern),
                Err(error) => {
                    return AuthorizationView::Denied {
                        code: "invalid_argument".to_string(),
                        reason: Some("invalid_permission_resource".to_string()),
                        missing: vec![text.clone()],
                        message: format!(
                            "contract permission resource '{}' cannot be parsed: {}",
                            text,
                            error.code_str()
                        ),
                    };
                }
            }
        }
    }

    let effects = GovernanceEffects::from_str(record.semantics.effects.as_str())
        .unwrap_or(GovernanceEffects::Pure);
    let mut authorize_request =
        AuthorizeRequest::new(principal, record.key.capability.clone(), record.key.major)
            .with_resources(resources)
            .with_effects(effects)
            .with_contract_requires_approval(record.requires_approval())
            .with_bytes(request.bytes)
            .with_cost_units(request.cost_units);
    if let Some(time_context) = &request.time_context {
        authorize_request = authorize_request.with_local_time(time_context.clone());
    }

    let decision = authorizer.preview(&authorize_request, request.now_ms);
    match decision {
        Ok(PreviewDecision::Allowed) => AuthorizationView::Allowed,
        Ok(PreviewDecision::ApprovalRequired) => AuthorizationView::ApprovalRequired,
        Err(error) => AuthorizationView::Denied {
            code: error.code_str().to_string(),
            reason: error.details().reason.map(|value| value.to_string()),
            missing: error.details().missing.clone(),
            message: error.message().to_string(),
        },
    }
}

/// 硬过滤（返回 Err 时是一句可展示的排除原因）。通过后只留下排序问题。
fn check_offer(
    offer: &CapabilityOffer,
    device: &DeviceInfo,
    record: &ContractRecord,
    request: &SelectionRequest,
    authorization: &AuthorizationView,
) -> Result<(), String> {
    if record.status == ContractStatus::Removed {
        return Err("contract_removed: 契约已标记 removed".to_string());
    }
    if offer.contract_digest != record.digest {
        return Err(format!(
            "contract_digest_mismatch: offer digest {} != contract digest {}",
            offer.contract_digest, record.digest
        ));
    }
    if !request.allowed_devices.is_empty()
        && !request
            .allowed_devices
            .iter()
            .any(|id| id == &offer.device_id)
    {
        return Err(format!(
            "device_not_allowed: {} 不在 allowed_devices",
            offer.device_id
        ));
    }
    if !request.allowed_kinds.is_empty() && !request.allowed_kinds.contains(&device.kind) {
        return Err(format!(
            "device_kind_not_allowed: {} 的类别 {} 不在允许集合",
            offer.device_id,
            device.kind.as_str()
        ));
    }
    match offer.location {
        Location::Local if !request.allow_local => {
            return Err("local_not_allowed: 本次请求不允许本机实现".to_string());
        }
        Location::Remote if !request.allow_remote => {
            return Err("remote_not_allowed: 本次请求不允许远端实现".to_string());
        }
        _ => {}
    }
    if !request.allow_test_only && offer.test_only {
        return Err("test_only: testOnly 实现默认不用于生产发现/选择".to_string());
    }
    if !offer.available {
        return Err(format!(
            "offer_unavailable: available=false{}",
            offer
                .unavailable_reason
                .as_ref()
                .map(|reason| format!("（{}）", reason))
                .unwrap_or_default()
        ));
    }
    if let Some(platform) = &request.platform {
        match &device.os {
            Some(os) if os.eq_ignore_ascii_case(platform) => {}
            Some(os) => {
                return Err(format!(
                    "platform_mismatch: 设备 {} 的 os 是 {}，要求 {}",
                    offer.device_id, os, platform
                ));
            }
            None => {
                if !offer
                    .platform_os
                    .iter()
                    .any(|os| os.eq_ignore_ascii_case(platform))
                {
                    return Err(format!(
                        "platform_unverified: 设备 {} 的 os 未知，且 provider 声明不支持 {}",
                        offer.device_id, platform
                    ));
                }
            }
        }
    }
    if !request.allowed_trust_levels.is_empty() {
        match offer.trust_level {
            None => {
                return Err(
                    "trust_unverified: 未提供 manifest trust.level，而请求要求信任等级过滤"
                        .to_string(),
                );
            }
            Some(level) if !request.allowed_trust_levels.contains(&level) => {
                return Err(format!(
                    "trust_not_allowed: offer trust={} 不在允许集合",
                    level.as_str()
                ));
            }
            Some(_) => {}
        }
    }
    if let Some(max_age) = request.max_advertisement_age_ms {
        if let Some(seen) = offer.last_seen_unix_ms {
            let age = request.now_ms.saturating_sub(seen);
            if age > max_age as i64 {
                return Err(format!(
                    "stale_advertisement: lastSeenUnixMs={} 距今 {} ms，超过 {} ms",
                    seen, age, max_age
                ));
            }
        }
    }
    match authorization {
        AuthorizationView::Denied {
            code,
            reason,
            message,
            ..
        } => {
            return Err(format!(
                "authorization_denied: {} ({}){}",
                code,
                reason.clone().unwrap_or_else(|| "no_reason".to_string()),
                if message.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", message)
                }
            ));
        }
        AuthorizationView::ApprovalRequired if !request.allow_approval_required => {
            return Err(
                "approval_required_not_allowed: 授权预检需要用户审批，而本次请求拒绝待审批候选"
                    .to_string(),
            );
        }
        _ => {}
    }
    Ok(())
}

fn eligibility_reasons(
    offer: &CapabilityOffer,
    record: &ContractRecord,
    device: &DeviceInfo,
    request: &SelectionRequest,
    authorization: &AuthorizationView,
) -> Vec<String> {
    let mut reasons: Vec<String> = Vec::new();
    if request.preferred_device.as_deref() == Some(offer.device_id.as_str()) {
        reasons.push(format!("命中首选设备 {}", offer.device_id));
    }
    if !request.preferred_kinds.is_empty() && request.preferred_kinds.contains(&device.kind) {
        reasons.push(format!("命中首选设备类别 {}", device.kind.as_str()));
    }
    if request.preferred_location == Some(offer.location) {
        reasons.push(format!("命中首选位置 {}", offer.location.as_str()));
    }
    reasons.push(format!(
        "可用（{}）",
        if offer.location == Location::Local {
            "本机 catalogue"
        } else {
            "远端目录广告"
        }
    ));
    if offer.test_only {
        reasons.push("testOnly 实现（请求显式允许）".to_string());
    }
    if record.status == ContractStatus::Deprecated {
        reasons.push("契约已标记 deprecated".to_string());
    }
    if offer.location == Location::Remote {
        reasons.push("远端可用性来自对端广告，调用前目标 Node 仍会复核".to_string());
    }
    match authorization {
        AuthorizationView::Allowed => {
            reasons.push("授权预检通过（governance preview: allowed）".to_string())
        }
        AuthorizationView::ApprovalRequired => {
            reasons.push("授权预检需审批（governance preview: approval_required）".to_string());
        }
        AuthorizationView::Denied { .. } => {}
        AuthorizationView::NotEvaluated { note } => reasons.push(format!("授权未预检：{}", note)),
    }
    if let Some(level) = offer.trust_level {
        reasons.push(format!("执行信任等级 {}", level.as_str()));
    }
    reasons
}

fn rank_key_for(
    offer: &CapabilityOffer,
    device: &DeviceInfo,
    request: &SelectionRequest,
    authorization: &AuthorizationView,
) -> RankKey {
    let preferred_device = match &request.preferred_device {
        Some(id) if id == &offer.device_id => 0,
        Some(_) => 1,
        None => 0,
    };
    let preferred_kind = if request.preferred_kinds.is_empty() {
        0
    } else if request.preferred_kinds.contains(&device.kind) {
        0
    } else {
        1
    };
    let preferred_location = match request.preferred_location {
        Some(place) if place == offer.location => 0,
        Some(_) => 1,
        None => 0,
    };
    let authorization_rank = match authorization {
        AuthorizationView::Allowed => 0,
        AuthorizationView::NotEvaluated { .. } => 1,
        AuthorizationView::ApprovalRequired => 2,
        AuthorizationView::Denied { .. } => 3,
    };
    let privilege = if !request.prefer_lower_privilege {
        0
    } else {
        match offer.trust_level {
            Some(TrustLevel::Restricted) => 0,
            Some(TrustLevel::Isolated) => 1,
            Some(TrustLevel::Trusted) => 2,
            None => 3,
        }
    };
    RankKey {
        preferred_device,
        preferred_kind,
        preferred_location,
        authorization: authorization_rank,
        privilege,
        device_id: offer.device_id.clone(),
        provider_id: offer.provider_id.clone(),
        provider_version: offer.provider_version.clone(),
    }
}
