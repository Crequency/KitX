//! 最小 SemVer 2.0.0 解析/比较，只服务于标准版本兼容判断（spec/10 §4）。
//! 不支持范围表达式；M2 的 manifest 只声明一个最低 standardVersion 与 protocol。

use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<String>,
}

fn numeric(text: &str) -> Option<u64> {
    if text.is_empty() {
        return None;
    }
    if text.len() > 1 && text.starts_with('0') {
        return None;
    }
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok()
}

fn valid_identifier(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// 解析 SemVer 2.0.0；构建元数据被接受但不参与比较。
pub fn parse(text: &str) -> Option<SemVer> {
    let without_build = match text.find('+') {
        Some(index) => {
            let build = &text[index + 1..];
            if build.is_empty() {
                return None;
            }
            if !build.split('.').all(|part| {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }) {
                return None;
            }
            &text[..index]
        }
        None => text,
    };
    let (core, pre_text, has_pre) = match without_build.find('-') {
        Some(index) => (&without_build[..index], &without_build[index + 1..], true),
        None => (without_build, "", false),
    };
    if has_pre && pre_text.is_empty() {
        return None;
    }
    let mut parts = core.split('.');
    let major = numeric(parts.next()?)?;
    let minor = numeric(parts.next()?)?;
    let patch = numeric(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    let mut pre: Vec<String> = Vec::new();
    if !pre_text.is_empty() {
        for part in pre_text.split('.') {
            if !valid_identifier(part) {
                return None;
            }
            if part.bytes().all(|b| b.is_ascii_digit()) && part.len() > 1 && part.starts_with('0') {
                return None;
            }
            pre.push(part.to_string());
        }
    }
    Some(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

pub fn is_valid(text: &str) -> bool {
    parse(text).is_some()
}

fn compare_numeric_text(a: &str, b: &str) -> Ordering {
    if a.len() != b.len() {
        return a.len().cmp(&b.len());
    }
    a.cmp(b)
}

fn compare_prerelease(a: &[String], b: &[String]) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        _ => {}
    }
    let common = a.len().min(b.len());
    for index in 0..common {
        let x = &a[index];
        let y = &b[index];
        if x == y {
            continue;
        }
        let x_num = x.bytes().all(|c| c.is_ascii_digit());
        let y_num = y.bytes().all(|c| c.is_ascii_digit());
        return match (x_num, y_num) {
            (true, true) => compare_numeric_text(x, y),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => x.cmp(y),
        };
    }
    a.len().cmp(&b.len())
}

pub fn compare(a: &SemVer, b: &SemVer) -> Ordering {
    a.major
        .cmp(&b.major)
        .then(a.minor.cmp(&b.minor))
        .then(a.patch.cmp(&b.patch))
        .then_with(|| compare_prerelease(&a.pre, &b.pre))
}

/// spec/10 §4：宿主比契约旧 → 拒绝；宿主更新但同 major → 正常加载。
/// required 是包声明的最低 standardVersion；host 是当前 Node 实施的标准版本。
pub fn host_satisfies_standard(required: &str, host: &str) -> bool {
    match (parse(required), parse(host)) {
        (Some(required), Some(host)) => {
            host.major == required.major && compare(&host, &required) != Ordering::Less
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn semver_basic_order() {
        let a = parse("1.0.0-draft.1").unwrap();
        let b = parse("1.0.0").unwrap();
        assert_eq!(compare(&a, &b), Ordering::Less);
        assert_eq!(compare(&b, &a), Ordering::Greater);
        assert_eq!(
            compare(&a, &parse("1.0.0-draft.1").unwrap()),
            Ordering::Equal
        );
        assert_eq!(
            compare(&parse("1.2.0").unwrap(), &parse("1.10.0").unwrap()),
            Ordering::Less
        );
        assert!(parse("01.0.0").is_none());
        assert!(parse("1.0.0-").is_none());
        assert!(parse("1.0").is_none());
    }

    #[test]
    fn standard_compatibility() {
        assert!(host_satisfies_standard("1.0.0-draft.1", "1.0.0-draft.1"));
        assert!(host_satisfies_standard("1.0.0-draft.1", "1.1.0"));
        assert!(!host_satisfies_standard("1.0.0-draft.1", "0.9.0"));
        assert!(!host_satisfies_standard("1.0.0-draft.1", "2.0.0"));
        assert!(!host_satisfies_standard("1.0.0-draft.2", "1.0.0-draft.1"));
    }
}
