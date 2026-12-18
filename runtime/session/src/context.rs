//! 上下文窗口裁剪（确定性、保守、无 tokenizer 依赖）。
//!
//! - 每条记录的 token 成本：优先使用调用方在 append 时给出的 tokenEstimate；
//!   否则用 estimate_tokens(payload) 的粗略估算（序列化 JSON 的字符数 / 4，至少 1）。
//!   这不是模型 tokenizer 的精确计数，调用方需要精确预算时应自行提供 tokenEstimate。
//! - 连续且相同 group 的相邻记录是一个原子组：整组被选入或整组被丢弃。
//! - 组内任一记录 pinned，则整组视为 pinned：pinned 组无论预算都保留，并计入已用 token。
//! - 非 pinned 组从最新向最旧按组纳入，直到放不下；一旦某组放不下就停止纳入更旧的组
//!   （即保留“最近可容纳后缀”，不跳过新组去取更旧的小组）。
//! - 若 pinned 组本身超过预算，结果仍包含它们并置 over_budget=true。
//!   没有 pinned 且首个组即放不下时，结果为空。

use kitx_standard::json::{to_json_string, JsonValue};

use crate::transcript::TranscriptEntry;

/// 粗略 token 估算：payload 的紧凑 JSON 文本字符数 ceil(/4)，至少 1。
/// 对 CJK 或代码可能严重低估；只作为无 tokenizer 时的下限启发。
pub fn estimate_tokens(value: &JsonValue) -> u32 {
    let text = to_json_string(value);
    let chars = text.chars().count() as u64;
    let tokens = (chars + 3) / 4;
    tokens.clamp(1, u32::MAX as u64) as u32
}

/// 一条记录用于上下文预算的 token 成本：显式 token_estimate 优先。
pub fn entry_token_cost(entry: &TranscriptEntry) -> u32 {
    match entry.token_estimate {
        Some(estimate) => estimate,
        None => estimate_tokens(&entry.payload),
    }
}

/// 上下文窗口策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextWindowPolicy {
    /// 模型可用的总上下文 token 预算。
    pub max_tokens: u32,
    /// 为模型输出预留的 token（没有输出预留时填 0）。
    pub reserve_output_tokens: u32,
}

impl ContextWindowPolicy {
    /// 只给总预算（无输出预留）。
    pub fn new(max_tokens: u32) -> Self {
        Self {
            max_tokens,
            reserve_output_tokens: 0,
        }
    }

    /// 设置输出预留；实际可用预算 = max_tokens.saturating_sub(reserve_output_tokens)。
    pub fn with_reserve(mut self, reserve_output_tokens: u32) -> Self {
        self.reserve_output_tokens = reserve_output_tokens;
        self
    }

    /// 用于历史记录的预算。
    pub fn budget_tokens(&self) -> u64 {
        self.max_tokens.saturating_sub(self.reserve_output_tokens) as u64
    }
}

/// 裁剪结果：保留下来的记录（原时间顺序）与省略信息。
#[derive(Debug, Clone, PartialEq)]
pub struct ContextWindow {
    /// 保留下来的记录，按原时间线顺序（seq 升序）。
    pub entries: Vec<TranscriptEntry>,
    /// 被省略记录的 seq（升序）。
    pub omitted_seqs: Vec<u64>,
    /// 被省略记录条数（= omitted_seqs.len()）。
    pub omitted_count: usize,
    /// 选中记录的成本总和（按 token 估算）。
    pub used_tokens: u64,
    /// 实际可用预算（max_tokens - reserve_output_tokens）。
    pub budget_tokens: u64,
    /// 已用是否超过预算（只在 pinned 组导致时可能为 true）。
    pub over_budget: bool,
}

impl ContextWindow {
    /// 保留记录的 seq 列表。
    pub fn included_seqs(&self) -> Vec<u64> {
        self.entries.iter().map(|entry| entry.seq).collect()
    }
}

#[derive(Debug, Clone, Copy)]
struct Group {
    start: usize,
    end: usize,
    cost: u64,
    pinned: bool,
}

fn build_groups(entries: &[TranscriptEntry]) -> Vec<Group> {
    let mut groups = Vec::new();
    let mut index = 0usize;
    while index < entries.len() {
        let start = index;
        let group_key = entries[start].group.clone();
        let mut end = start;
        let mut cost: u64 = 0;
        let mut pinned = false;
        while end < entries.len() {
            if end != start {
                match (&group_key, &entries[end].group) {
                    (Some(left), Some(right)) if left == right => {}
                    _ => break,
                }
            }
            cost = cost.saturating_add(entry_token_cost(&entries[end]) as u64);
            pinned |= entries[end].pinned;
            end += 1;
        }
        groups.push(Group {
            start,
            end,
            cost,
            pinned,
        });
        index = end;
    }
    groups
}

/// 按策略计算上下文窗口。纯函数、确定性，不修改时间线。
pub fn context_window(entries: &[TranscriptEntry], policy: &ContextWindowPolicy) -> ContextWindow {
    let budget_tokens = policy.budget_tokens();
    let groups = build_groups(entries);
    let mut selected = vec![false; entries.len()];
    let mut used_tokens: u64 = 0;

    // 1) pinned 组总是保留（预算不够也保留，最终 over_budget=true）。
    for group in &groups {
        if group.pinned {
            for flag in &mut selected[group.start..group.end] {
                *flag = true;
            }
            used_tokens = used_tokens.saturating_add(group.cost);
        }
    }

    // 2) 非 pinned 组从最新往回填充；第一个放不下的组即停止，更旧的组全部省略。
    for group in groups.iter().rev() {
        if group.pinned {
            continue;
        }
        if used_tokens.saturating_add(group.cost) <= budget_tokens {
            for flag in &mut selected[group.start..group.end] {
                *flag = true;
            }
            used_tokens = used_tokens.saturating_add(group.cost);
        } else {
            break;
        }
    }

    let mut included: Vec<TranscriptEntry> = Vec::new();
    let mut omitted_seqs: Vec<u64> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if selected[index] {
            included.push(entry.clone());
        } else {
            omitted_seqs.push(entry.seq);
        }
    }

    ContextWindow {
        entries: included,
        omitted_count: omitted_seqs.len(),
        omitted_seqs,
        used_tokens,
        budget_tokens,
        over_budget: used_tokens > budget_tokens,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_standard::json::JsonValue;

    fn entry(seq: u64, group: Option<&str>, pinned: bool, tokens: u32) -> TranscriptEntry {
        TranscriptEntry {
            seq,
            entry_id: format!("e_{seq}"),
            kind: "note".to_string(),
            at_unix_ms: 1_000 + seq as i64,
            payload: JsonValue::String(format!("payload-{seq}")),
            group: group.map(str::to_string),
            pinned,
            token_estimate: Some(tokens),
        }
    }

    #[test]
    fn group_is_atomic_and_recent_suffix_wins() {
        let entries = vec![
            entry(1, None, false, 10),
            entry(2, Some("turn-1"), false, 20),
            entry(3, Some("turn-1"), false, 30),
            entry(4, None, false, 15),
        ];
        let window = context_window(&entries, &ContextWindowPolicy::new(65));
        assert_eq!(window.included_seqs(), vec![2, 3, 4]);
        assert_eq!(window.omitted_seqs, vec![1]);
        assert_eq!(window.used_tokens, 65);
        assert_eq!(window.budget_tokens, 65);
        assert!(!window.over_budget);

        // 预算差 1：新组 4 可以留，但 turn-1 整组（50）放不下，就会连同更旧的 1 一起省略。
        let tight = context_window(&entries, &ContextWindowPolicy::new(64));
        assert_eq!(tight.included_seqs(), vec![4]);
        assert_eq!(tight.omitted_count, 3);
        assert!(!tight.over_budget);
    }

    #[test]
    fn reserve_reduces_budget() {
        let entries = vec![entry(1, None, false, 12), entry(2, None, false, 10)];
        let policy = ContextWindowPolicy::new(20).with_reserve(4);
        let window = context_window(&entries, &policy);
        assert_eq!(window.budget_tokens, 16);
        // 最新 10 可放；再加 12=22>16 则省略最旧。
        assert_eq!(window.included_seqs(), vec![2]);
        assert_eq!(window.used_tokens, 10);
    }

    #[test]
    fn pinned_entries_are_kept_over_budget() {
        let entries = vec![
            entry(1, None, true, 100),
            entry(2, None, false, 10),
            entry(3, None, false, 10),
        ];
        let window = context_window(&entries, &ContextWindowPolicy::new(0));
        assert_eq!(window.included_seqs(), vec![1]);
        assert_eq!(window.used_tokens, 100);
        assert!(window.over_budget);
        assert_eq!(window.omitted_seqs, vec![2, 3]);
    }

    #[test]
    fn pinned_entry_pins_its_whole_group() {
        let entries = vec![
            entry(1, Some("g"), false, 8),
            entry(2, Some("g"), true, 12),
            entry(3, None, false, 4),
        ];
        let window = context_window(&entries, &ContextWindowPolicy::new(5));
        assert_eq!(window.included_seqs(), vec![1, 2]);
        assert_eq!(window.used_tokens, 20);
        assert!(window.over_budget);
        assert_eq!(window.omitted_count, 1);
    }

    #[test]
    fn oversized_newest_group_stops_older_selection() {
        let entries = vec![entry(1, None, false, 5), entry(2, None, false, 50)];
        let window = context_window(&entries, &ContextWindowPolicy::new(40));
        assert!(window.entries.is_empty());
        assert_eq!(window.omitted_seqs, vec![1, 2]);
        assert_eq!(window.used_tokens, 0);
        assert!(!window.over_budget);
    }

    #[test]
    fn missing_token_estimate_falls_back_to_payload_heuristic() {
        let mut item = entry(1, None, false, 0);
        item.token_estimate = None;
        item.payload = JsonValue::String("abcd".to_string());
        // 序列化后是 6 个字符（引号+abcd）-> ceil(6/4) = 2。
        assert_eq!(entry_token_cost(&item), 2);
        assert_eq!(estimate_tokens(&JsonValue::Null), 1);
    }
}
