//! 动态工具发现：确定性词法检索（capability id / 标签 / 摘要 / 描述 / 字段 / 权限），
//! 以及找不到能力时的 missing capability gap。
//!
//! 这里不调用模型、不依赖向量服务。模型可以按需先看 CapabilityCard，再取完整 schema；
//! 返回前按可用性、testOnly/deprecated、设备与平台过滤。授权/信任由 select_device 负责。

use std::collections::{BTreeMap, BTreeSet};

use kitx_kernel::ContractStatus;

use crate::index::CapabilityIndex;
use crate::model::{derive_tags, CapabilityCard, CapabilityKey, CapabilityOffer, ContractRecord};

pub const DEFAULT_SEARCH_LIMIT: usize = 8;
const MAX_SUGGESTIONS: usize = 3;

/// 对能力索引的查询；默认只看可用的、非 testOnly、非 deprecated 的能力。
#[derive(Clone, Debug)]
pub struct CapabilityQuery {
    pub intent: String,
    /// 0 会被当作 DEFAULT_SEARCH_LIMIT。
    pub limit: usize,
    pub include_unavailable: bool,
    pub include_test_only: bool,
    pub include_deprecated: bool,
    /// 只看某设备上的 offers（deviceId）；None 不限。
    pub device_id: Option<String>,
    /// 只看某 OS 可行的 offers；与 DeviceInfo.os 或 manifest platform.os 比对。
    pub platform: Option<String>,
}

impl Default for CapabilityQuery {
    fn default() -> Self {
        Self {
            intent: String::new(),
            limit: DEFAULT_SEARCH_LIMIT,
            include_unavailable: false,
            include_test_only: false,
            include_deprecated: false,
            device_id: None,
            platform: None,
        }
    }
}

impl CapabilityQuery {
    pub fn new(intent: impl Into<String>) -> Self {
        Self {
            intent: intent.into(),
            ..Self::default()
        }
    }
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }
    pub fn with_include_unavailable(mut self, include: bool) -> Self {
        self.include_unavailable = include;
        self
    }
    pub fn with_include_test_only(mut self, include: bool) -> Self {
        self.include_test_only = include;
        self
    }
    pub fn with_include_deprecated(mut self, include: bool) -> Self {
        self.include_deprecated = include;
        self
    }
    pub fn with_device_id(mut self, device_id: impl Into<String>) -> Self {
        self.device_id = Some(device_id.into());
        self
    }
    pub fn with_platform(mut self, platform: impl Into<String>) -> Self {
        self.platform = Some(platform.into());
        self
    }
}

/// 一个已评分的能力候选（短卡片，不含完整 schema；按需再 get_capability_schema）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityMatch {
    pub card: CapabilityCard,
    pub score: u32,
    pub matched_terms: Vec<String>,
}

/// 为什么不能直接使用所需能力。区分“找不到任何相关能力”与“契约在但没有可用实现”。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GapReason {
    /// 查询没有命中索引中的任何能力：所需能力未定义/未实现。
    NoMatchingCapability,
    /// 指定了 capability@major，但索引没有它的契约（manifest/广告不算契约）。
    ContractMissing,
    /// 契约存在，但当前范围内没有可用实现 offer（未安装/未启动/离线/被过滤）。
    NoAvailableOffer,
}

impl GapReason {
    pub fn as_str(self) -> &'static str {
        match self {
            GapReason::NoMatchingCapability => "no_matching_capability",
            GapReason::ContractMissing => "contract_missing",
            GapReason::NoAvailableOffer => "no_available_offer",
        }
    }
}

/// missing capability gap：描述用户所需但索引中未实现的能力，不是错误信封。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityGap {
    pub intent: String,
    pub capability: Option<String>,
    pub reason: GapReason,
    pub description: String,
    pub needed_inputs: Vec<String>,
    pub needed_outputs: Vec<String>,
    /// 已有且可用的相关能力 id，供 AI 提出替代方案；为空就不编造。
    pub suggestions: Vec<String>,
}

/// search 的结果：matches 与 gaps 互补（可用候选用 matches，不可用的已命中契约用 gaps 说明）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchResult {
    pub query: String,
    pub matches: Vec<CapabilityMatch>,
    pub gaps: Vec<CapabilityGap>,
    /// 过滤（deprecated/status）之前按文本打分命中的契约数量。
    pub total_scored: usize,
}

impl SearchResult {
    pub fn is_empty(&self) -> bool {
        self.matches.is_empty()
    }
}

/// 做 gap 诊断的“所需能力”描述：可以给明确 capability 键，也可以只给自然语言 + 期望的 I/O 描述。
#[derive(Clone, Debug, Default)]
pub struct CapabilityNeed {
    pub intent: String,
    pub capability: Option<CapabilityKey>,
    /// 例如 "image: ResourceRef<image/*>（手机最新照片）"；只做描述，不参与类型校验。
    pub needed_inputs: Vec<String>,
    pub needed_outputs: Vec<String>,
}

impl CapabilityNeed {
    pub fn new(intent: impl Into<String>) -> Self {
        Self {
            intent: intent.into(),
            ..Self::default()
        }
    }
    pub fn with_capability(mut self, capability: CapabilityKey) -> Self {
        self.capability = Some(capability);
        self
    }
    pub fn with_needed_input(mut self, input: impl Into<String>) -> Self {
        self.needed_inputs.push(input.into());
        self
    }
    pub fn with_needed_output(mut self, output: impl Into<String>) -> Self {
        self.needed_outputs.push(output.into());
        self
    }
}

impl CapabilityIndex {
    /// 按用户意图检索候选能力。确定性排序：score 降序，再按 capability@major 升序。
    /// 可用性/摘要匹配/设备/平台过滤均在返回前完成；未命中时给出 missing capability gap。
    pub fn search_capabilities(&self, query: &CapabilityQuery) -> SearchResult {
        let limit = if query.limit == 0 {
            DEFAULT_SEARCH_LIMIT
        } else {
            query.limit
        };
        let intent_lower = query.intent.trim().to_lowercase();
        let want_all = intent_lower.is_empty();
        let query_tokens = tokenize(&intent_lower);

        // (score, matched terms, key, record)
        let mut scored: Vec<(u32, Vec<String>, CapabilityKey, ContractRecord)> = Vec::new();
        for (key, record) in &self.contracts {
            if !query.include_deprecated
                && matches!(
                    record.status,
                    ContractStatus::Deprecated | ContractStatus::Removed
                )
            {
                continue;
            }
            let (score, matched) = if want_all {
                (0u32, Vec::new())
            } else {
                score_record(record, &intent_lower, &query_tokens)
            };
            if !want_all && score == 0 {
                continue;
            }
            scored.push((score, matched, key.clone(), record.clone()));
        }
        scored.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.2.cmp(&right.2)));
        let total_scored = scored.len();

        let mut matches: Vec<CapabilityMatch> = Vec::new();
        let mut gaps: Vec<CapabilityGap> = Vec::new();

        for (score, matched_terms, key, record) in scored {
            if matches.len() >= limit {
                break;
            }
            let mut accepted: Vec<CapabilityOffer> = Vec::new();
            for offer in self.offers_for(&key) {
                if offer.contract_digest != record.digest {
                    continue;
                }
                if let Some(device_id) = &query.device_id {
                    if &offer.device_id != device_id {
                        continue;
                    }
                }
                if let Some(platform) = &query.platform {
                    if !offer_matches_platform(self, &offer, platform) {
                        continue;
                    }
                }
                if !query.include_test_only && offer.test_only {
                    continue;
                }
                if !query.include_unavailable && !offer.available {
                    continue;
                }
                accepted.push(offer);
            }
            if accepted.is_empty() && !query.include_unavailable {
                // 契约在，但在当前查询条件下没有可用 offer：这说明“未实现/不可用”，不是没有命中。
                if gaps.len() < limit {
                    gaps.push(make_unavailable_gap(&record, &query.intent));
                }
                continue;
            }
            let card = CapabilityCard::from_parts(&record, &accepted);
            matches.push(CapabilityMatch {
                card,
                score,
                matched_terms,
            });
        }

        if matches.is_empty() && gaps.is_empty() && !want_all {
            gaps.push(make_no_match_gap(&query.intent));
        }

        SearchResult {
            query: query.intent.clone(),
            matches,
            gaps,
            total_scored,
        }
    }

    /// 对“所需能力”做 gap 诊断：能用则 None；不能用则返回描述所需但缺失/未实现/不可用的 gap。
    /// 显式给出 CapabilityKey 时，会区分 ContractMissing 与 NoAvailableOffer；
    /// 否则调用 search_capabilities。不会授予权限、不会自动安装。
    pub fn explain_gap(&self, need: &CapabilityNeed) -> Option<CapabilityGap> {
        if let Some(key) = &need.capability {
            let Some(record) = self.contracts.get(key) else {
                let orphans = self.offers_for(key).len();
                let mut gap = make_contract_missing_gap(need, &key.as_string(), orphans);
                gap.suggestions = self.suggestions_for(need, Some(key));
                return Some(gap);
            };
            let has_available = self.offers_for(key).iter().any(|offer| {
                offer.available
                    && offer.contract_digest == record.digest
                    && !offer.test_only
                    && record.status != ContractStatus::Removed
            });
            if has_available {
                return None;
            }
            let mut gap = make_unavailable_gap(record, &need.intent);
            gap.needed_inputs = need.needed_inputs.clone();
            gap.needed_outputs = need.needed_outputs.clone();
            gap.suggestions = self.suggestions_for(need, Some(key));
            return Some(gap);
        }

        let mut result = self.search_capabilities(&CapabilityQuery::new(need.intent.clone()));
        if !result.matches.is_empty() {
            return None;
        }
        let mut gap = result
            .gaps
            .drain(..)
            .next()
            .unwrap_or_else(|| make_no_match_gap(&need.intent));
        gap.needed_inputs = need.needed_inputs.clone();
        gap.needed_outputs = need.needed_outputs.clone();
        Some(gap)
    }

    fn suggestions_for(
        &self,
        need: &CapabilityNeed,
        excluded: Option<&CapabilityKey>,
    ) -> Vec<String> {
        let query_text = if need.intent.trim().is_empty() {
            need.capability
                .as_ref()
                .map(|key| key.capability.clone())
                .unwrap_or_default()
        } else {
            need.intent.clone()
        };
        if query_text.trim().is_empty() {
            return Vec::new();
        }
        let query = CapabilityQuery {
            intent: query_text,
            limit: MAX_SUGGESTIONS + 1,
            ..CapabilityQuery::default()
        };
        self.search_capabilities(&query)
            .matches
            .into_iter()
            .filter(|item| {
                excluded
                    .map(|key| item.card.capability_id != key.as_string())
                    .unwrap_or(true)
            })
            .take(MAX_SUGGESTIONS)
            .map(|item| item.card.capability_id)
            .collect()
    }
}

fn make_no_match_gap(intent: &str) -> CapabilityGap {
    CapabilityGap {
        intent: intent.to_string(),
        capability: None,
        reason: GapReason::NoMatchingCapability,
        description: format!(
            "能力索引中没有与意图「{}」匹配的能力契约。所需能力尚未实现或未注册（missing capability gap）：需要新增 capability contract，并至少提供一个可用的 Provider 实现；索引不会虚构能力或自动安装。",
            intent
        ),
        needed_inputs: Vec::new(),
        needed_outputs: Vec::new(),
        suggestions: Vec::new(),
    }
}

fn make_unavailable_gap(record: &ContractRecord, intent: &str) -> CapabilityGap {
    CapabilityGap {
        intent: intent.to_string(),
        capability: Some(record.capability_id()),
        reason: GapReason::NoAvailableOffer,
        description: format!(
            "能力 {} 的契约已索引（summary: {}；contract digest: {}），但当前查询范围内没有可用实现 offer（可能未安装、未注册 Provider、离线，或被 testOnly/设备/平台过滤）。需要安装或启动实现，或调整 Provider/可用性；这不是权限判定。",
            record.capability_id(),
            record.summary,
            record.digest
        ),
        needed_inputs: Vec::new(),
        needed_outputs: Vec::new(),
        suggestions: Vec::new(),
    }
}

fn make_contract_missing_gap(
    need: &CapabilityNeed,
    capability_id: &str,
    orphan_offers: usize,
) -> CapabilityGap {
    let claimed = if orphan_offers > 0 {
        format!("索引里有 {} 个关于它的 Provider 声明/广告，但没有 capability contract，不能生成 schema，也不能调用。", orphan_offers)
    } else {
        String::from("索引里既没有它的契约，也没有 Provider 实现。")
    };
    CapabilityGap {
        intent: need.intent.clone(),
        capability: Some(capability_id.to_string()),
        reason: GapReason::ContractMissing,
        description: format!(
            "没有找到 {} 的能力契约。{} 该能力尚未定义/实现（missing capability gap）：需要新增 capability contract 与 Provider 实现。",
            capability_id, claimed
        ),
        needed_inputs: need.needed_inputs.clone(),
        needed_outputs: need.needed_outputs.clone(),
        suggestions: Vec::new(),
    }
}

// ----------------------------------------------------------------------------
// deterministic lexical scoring
// ----------------------------------------------------------------------------

fn offer_matches_platform(
    index: &CapabilityIndex,
    offer: &CapabilityOffer,
    platform: &str,
) -> bool {
    // 设备 OS 已知时以设备为准（不能因为 provider 声称支持别的 OS 就误配）；
    // 设备 OS 未知时，才用 provider manifest 的平台声明作为“可能可行”的依据。
    if let Some(device) = index.device_info(&offer.device_id) {
        if let Some(os) = &device.os {
            return os.eq_ignore_ascii_case(platform);
        }
    }
    offer
        .platform_os
        .iter()
        .any(|os| os.eq_ignore_ascii_case(platform))
}

fn score_record(
    record: &ContractRecord,
    intent_lower: &str,
    query_tokens: &[String],
) -> (u32, Vec<String>) {
    let mut weights: BTreeMap<String, u32> = BTreeMap::new();
    for segment in record.key.capability.split('.') {
        if segment != "kitx" && !segment.is_empty() {
            add_weighted_tokens(&mut weights, segment, 8);
        }
    }
    for tag in derive_tags(record) {
        add_weighted_tokens(&mut weights, &tag, 6);
    }
    add_weighted_tokens(&mut weights, &record.summary, 5);
    add_weighted_tokens(&mut weights, &record.description, 2);
    for field in record
        .input_fields
        .iter()
        .chain(record.output_fields.iter())
    {
        add_weighted_tokens(&mut weights, &field.name, 4);
        if let Some(description) = &field.description {
            add_weighted_tokens(&mut weights, description, 2);
        }
    }
    for permission in &record.permissions {
        add_weighted_tokens(&mut weights, &permission.scope, 3);
        if let Some(resource) = &permission.resource {
            add_weighted_tokens(&mut weights, resource, 2);
        }
    }
    for resource in &record.resources {
        add_weighted_tokens(&mut weights, &resource.kind, 2);
    }

    let mut score: u32 = 0;
    let mut matched: BTreeSet<String> = BTreeSet::new();
    for token in query_tokens {
        if let Some(weight) = weights.get(token) {
            score = score.saturating_add(*weight);
            matched.insert(token.clone());
        }
    }

    let capability_lower = record.key.capability.to_lowercase();
    let id_lower = record.key.as_string().to_lowercase();
    if intent_lower.contains(id_lower.as_str()) || intent_lower.contains(capability_lower.as_str())
    {
        score = score.saturating_add(1000);
        matched.insert(record.key.as_string());
    }
    let trimmed = intent_lower.trim();
    if !trimmed.is_empty() {
        if record.summary.to_lowercase().contains(trimmed) {
            score = score.saturating_add(30);
        } else if record.description.to_lowercase().contains(trimmed) {
            score = score.saturating_add(10);
        }
    }

    (score, matched.into_iter().collect())
}

fn add_weighted_tokens(weights: &mut BTreeMap<String, u32>, text: &str, weight: u32) {
    for token in tokenize(&text.to_lowercase()) {
        let slot = weights.entry(token).or_insert(0);
        if *slot < weight {
            *slot = weight;
        }
    }
}

/// ASCII 词（长度≥2；按非字母数字切分，去掉 kitx 在打分处的分量）+ CJK 二元组（单字时保留单字）。
fn tokenize(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut ascii = String::new();
    let mut cjk: Vec<char> = Vec::new();

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            flush_cjk(&mut cjk, &mut out);
            ascii.push(ch.to_ascii_lowercase());
        } else if is_cjk(ch) {
            flush_ascii(&mut ascii, &mut out);
            cjk.push(ch);
        } else {
            flush_ascii(&mut ascii, &mut out);
            flush_cjk(&mut cjk, &mut out);
        }
    }
    flush_ascii(&mut ascii, &mut out);
    flush_cjk(&mut cjk, &mut out);
    out.sort();
    out.dedup();
    out
}

fn flush_ascii(buffer: &mut String, out: &mut Vec<String>) {
    if buffer.chars().count() >= 2 {
        out.push(buffer.clone());
    }
    buffer.clear();
}

fn flush_cjk(buffer: &mut Vec<char>, out: &mut Vec<String>) {
    if buffer.len() >= 2 {
        for pair in buffer.windows(2) {
            out.push(pair.iter().copied().collect());
        }
    } else if buffer.len() == 1 {
        out.push(buffer[0].to_string());
    }
    buffer.clear();
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}
