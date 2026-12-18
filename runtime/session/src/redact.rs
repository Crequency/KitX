//! 敏感字段处理（redaction hook）。
//!
//! 写入会话时间线 payload 与长期记忆内容之前，存储层调用注入的 RedactionHook：
//! - 成功：返回 RedactionReport（被替换的字段路径，默认 JSON pointer 风格），然后落盘；
//! - 失败：中止写入（fail-closed，SessionError::RedactionRejected），磁盘不留任何改动。
//!
//! 默认策略 RedactionPolicy 按“字段名”保守替换：字段名归一化（只保留 ASCII 字母数字、小写）
//! 后包含敏感片段（password / token / secret / apikey ...）即整体替换为 "[REDACTED]"。
//! 它不看字段值，不做文本模式识别；需要按值识别 token 等场景请注入自定义 hook。

use kitx_standard::json::JsonValue;

/// 默认替换文本。
pub const REDACTED: &str = "[REDACTED]";

/// 写入面：hook 可据此区分时间线 payload 与长期记忆内容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedactionSurface {
    /// 会话时间线一条记录的 payload。
    Transcript,
    /// 长期记忆内容（偏好为 {<preference-key>: value}；草稿为 {title,workflow}）。
    Memory,
}

/// 本次 redaction 的摘要：被替换字段的路径（不包含原值）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RedactionReport {
    /// JSON pointer 风格路径，例如 /headers/authorization 或 /value。
    pub fields: Vec<String>,
}

impl RedactionReport {
    /// 是否没有替换任何字段。
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }
}

/// 可注入的脱敏钩子。
///
/// 实现必须可重入且线程安全；返回 Err(String) 会让本次写入失败（fail-closed）。
pub trait RedactionHook: Send + Sync {
    /// 原地修改 value 并报告被替换字段的路径。
    fn redact(
        &self,
        surface: RedactionSurface,
        value: &mut JsonValue,
    ) -> Result<RedactionReport, String>;
}

/// 默认敏感片段集合（已归一化为小写字母数字）。
pub const DEFAULT_SENSITIVE_FRAGMENTS: [&str; 14] = [
    "password",
    "passwd",
    "passcode",
    "secret",
    "token",
    "authorization",
    "cookie",
    "credential",
    "apikey",
    "accesskey",
    "secretkey",
    "privatekey",
    "bearer",
    "sessionkey",
];

/// 默认按字段名脱敏的策略。
///
/// 归一化后包含任一片段即命中，例如 Authorization、set-cookie、apiKey、
/// dbPassword、refreshToken 都会命中；maxTokens（不含 token 片段）不会被命中，
/// tokenCount 会命中（宁可多脱敏，文档已注明）。
#[derive(Debug, Clone)]
pub struct RedactionPolicy {
    fragments: Vec<String>,
    replacement: String,
}

impl Default for RedactionPolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl RedactionPolicy {
    /// 使用默认片段与 "[REDACTED]" 替换文本。
    pub fn new() -> Self {
        Self {
            fragments: DEFAULT_SENSITIVE_FRAGMENTS
                .iter()
                .map(|fragment| (*fragment).to_string())
                .collect(),
            replacement: REDACTED.to_string(),
        }
    }

    /// 追加一个敏感片段（会先归一化；空片段忽略）。
    pub fn with_fragment(mut self, fragment: impl AsRef<str>) -> Self {
        let normalized = normalize_key(fragment.as_ref());
        if !normalized.is_empty() && !self.fragments.contains(&normalized) {
            self.fragments.push(normalized);
        }
        self
    }

    /// 自定义替换文本（默认 "[REDACTED]"）。
    pub fn with_replacement(mut self, replacement: impl Into<String>) -> Self {
        self.replacement = replacement.into();
        self
    }

    /// 当前替换文本。
    pub fn replacement(&self) -> &str {
        &self.replacement
    }

    /// 字段名是否会被默认策略视为敏感。
    pub fn is_sensitive_key(&self, key: &str) -> bool {
        let normalized = normalize_key(key);
        if normalized.is_empty() {
            return false;
        }
        self.fragments.iter().any(|fragment| {
            // “token” 只在开头/结尾命中：refreshToken、access_token 脱敏，maxTokens 不脱敏；
            // 其余片段仍按包含判断（password/secret/apiKey…）。
            if fragment == "token" {
                normalized.starts_with("token") || normalized.ends_with("token")
            } else {
                normalized.contains(fragment.as_str())
            }
        })
    }

    fn visit(&self, value: &mut JsonValue, path: &str, report: &mut RedactionReport) {
        match value {
            JsonValue::Object(pairs) => {
                for (key, child) in pairs.iter_mut() {
                    let child_path = format!("{path}/{key}");
                    if self.is_sensitive_key(key) {
                        *child = JsonValue::String(self.replacement.clone());
                        report.fields.push(child_path);
                    } else {
                        self.visit(child, &child_path, report);
                    }
                }
            }
            JsonValue::Array(items) => {
                for (index, child) in items.iter_mut().enumerate() {
                    let child_path = format!("{path}/{index}");
                    self.visit(child, &child_path, report);
                }
            }
            _ => {}
        }
    }
}

impl RedactionHook for RedactionPolicy {
    fn redact(
        &self,
        _surface: RedactionSurface,
        value: &mut JsonValue,
    ) -> Result<RedactionReport, String> {
        let mut report = RedactionReport::default();
        self.visit(value, "", &mut report);
        Ok(report)
    }
}

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_standard::json::parse_json;

    #[test]
    fn default_policy_redacts_sensitive_keys_recursively() {
        let mut value = parse_json(
            r#"{"headers":{"Authorization":"Bearer top-secret","X-Trace":"ok"},"apiKey":"sk-1","maxTokens":320,"style":"watercolor","nested":[{"refreshToken":"abc"},{"note":"keep"}]}"#,
        )
        .expect("valid fixture");
        let policy = RedactionPolicy::new();
        let report = policy
            .redact(RedactionSurface::Transcript, &mut value)
            .expect("default policy is infallible");
        assert_eq!(
            value.lookup("apiKey").and_then(|v| v.as_str()),
            Some(REDACTED)
        );
        assert_eq!(
            value.lookup("maxTokens").and_then(|v| v.as_integer()),
            Some(320)
        );
        assert_eq!(
            value.lookup("style").and_then(|v| v.as_str()),
            Some("watercolor")
        );
        let headers = value.lookup("headers").expect("headers preserved");
        assert_eq!(
            headers.lookup("Authorization").and_then(|v| v.as_str()),
            Some(REDACTED)
        );
        assert_eq!(
            headers.lookup("X-Trace").and_then(|v| v.as_str()),
            Some("ok")
        );
        let array = value
            .lookup("nested")
            .and_then(|v| v.as_array())
            .expect("array");
        assert_eq!(
            array[0].lookup("refreshToken").and_then(|v| v.as_str()),
            Some(REDACTED)
        );
        assert_eq!(
            array[1].lookup("note").and_then(|v| v.as_str()),
            Some("keep")
        );
        assert!(report
            .fields
            .contains(&"/headers/Authorization".to_string()));
        assert!(report.fields.contains(&"/apiKey".to_string()));
        assert!(report
            .fields
            .contains(&"/nested/0/refreshToken".to_string()));
        assert!(!report.fields.iter().any(|p| p.contains("maxTokens")));
    }

    #[test]
    fn custom_fragment_is_normalized() {
        let policy = RedactionPolicy::new().with_fragment("Photo-Pin");
        assert!(policy.is_sensitive_key("my_photoPIN_value"));
        assert!(!policy.is_sensitive_key("photo"));
        let mut value = parse_json(r#"{"userPhotoPin":"1234"}"#).expect("valid fixture");
        let report = policy
            .redact(RedactionSurface::Memory, &mut value)
            .expect("policy is infallible");
        assert_eq!(
            value.lookup("userPhotoPin").and_then(|v| v.as_str()),
            Some(REDACTED)
        );
        assert_eq!(report.fields, vec!["/userPhotoPin".to_string()]);
    }

    #[test]
    fn key_with_separators_still_matches() {
        let policy = RedactionPolicy::new();
        for key in [
            "set-cookie",
            "API_KEY",
            "client_secret",
            "dbPassword",
            "access_token",
        ] {
            assert!(
                policy.is_sensitive_key(key),
                "expected {key} to be sensitive"
            );
        }
        for key in ["style", "maxTokens", "traceId", "source"] {
            assert!(
                !policy.is_sensitive_key(key),
                "did not expect {key} to be sensitive"
            );
        }
    }
}
