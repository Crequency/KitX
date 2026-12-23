//! 隔离测试身份（M2 验收用）：稳定、不可解析、与真实 OS 用户无关的 local_user Principal。
//!
//! 只有显式构造或在环境变量 KITX_TEST_IDENTITY 存在时才会产生；生产路径不得静默使用。

use crate::principal::Principal;

pub const TEST_IDENTITY_ENV: &str = "KITX_TEST_IDENTITY";
pub const TEST_IDENTITY_PREFIX: &str = "u-kitx-test-";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsolatedIdentity {
    pub label: String,
    pub principal: Principal,
}

impl IsolatedIdentity {
    /// 由 label 派生稳定 id：label 小写，非法字符替换为 '-'，截断到 48 字符，空则 "default"。
    pub fn new(label: &str) -> Self {
        let normalized = normalize_label(label);
        let principal = Principal::local_user(format!("{}{}", TEST_IDENTITY_PREFIX, normalized));
        Self {
            label: normalized,
            principal,
        }
    }

    pub fn default_test() -> Self {
        Self::new("default")
    }

    /// 仅在 KITX_TEST_IDENTITY 非空时返回 Some；未设置返回 None（调用方决定是否报错）。
    pub fn from_env() -> Option<Self> {
        let value = std::env::var(TEST_IDENTITY_ENV).ok()?;
        if value.trim().is_empty() {
            None
        } else {
            Some(Self::new(&value))
        }
    }

    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    pub fn principal_id(&self) -> &str {
        &self.principal.id
    }

    pub fn label(&self) -> &str {
        &self.label
    }
}

fn normalize_label(label: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in label.chars() {
        let mapped = if ch.is_ascii_alphanumeric() {
            last_dash = false;
            ch.to_ascii_lowercase()
        } else if ch == '_' || ch == '.' {
            last_dash = false;
            ch
        } else {
            if last_dash {
                continue;
            }
            last_dash = true;
            '-'
        };
        if out.chars().count() >= 48 {
            break;
        }
        out.push(mapped);
    }
    let trimmed = out.trim_matches(|ch| ch == '-' || ch == '.').to_string();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed
    }
}
