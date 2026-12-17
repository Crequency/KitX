//! 能力模式（spec/09 §3.1）与资源模式（§3.2）的校验和匹配。
//!
//! 路径按目标 OS 语义：调用方传入 case_insensitive（Authorizer 默认取编译目标 OS）。
//! 通配只支持整段（能力）与 glob 的 * / ** / ?（路径的末段）；不跟随符号链接。

use crate::error::GovernanceError;

fn segment_valid(segment: &str, allow_wildcard: bool) -> bool {
    if segment == "*" {
        return allow_wildcard;
    }
    let bytes = segment.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_lowercase() {
        return false;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    {
        return false;
    }
    bytes[bytes.len() - 1] != b'-'
}

/// 请求侧的能力名（spec 04：kitx 命名空间，至少两段，段内允许连字符）。
pub fn validate_capability_name(capability: &str) -> Result<(), GovernanceError> {
    let mut segments = capability.split('.');
    let first = segments.next().unwrap_or("");
    if first != "kitx" || segments.next().is_none() {
        return Err(GovernanceError::invalid_argument(
            "capability must be a dotted kitx.<name> identifier",
        )
        .with_reason("constraint_violation")
        .with_parameter("capability"));
    }
    for segment in capability.split('.') {
        if !segment_valid(segment, false) {
            return Err(GovernanceError::invalid_argument(
                "capability contains an invalid segment",
            )
            .with_reason("constraint_violation")
            .with_parameter("capability"));
        }
    }
    Ok(())
}

/// Grant 能力模式：* | seg(.seg)* (@major|@*)；缺省 @ 等价 @*。
pub fn validate_capability_pattern(pattern: &str) -> Result<(), GovernanceError> {
    if pattern.is_empty() {
        return Err(
            GovernanceError::invalid_argument("capability pattern must not be empty")
                .with_reason("constraint_violation")
                .with_parameter("capabilities"),
        );
    }
    let (name, major) = match pattern.rsplit_once('@') {
        Some((name, major)) => {
            if major.is_empty() {
                return Err(GovernanceError::invalid_argument(
                    "capability pattern major must be a positive integer or *",
                )
                .with_reason("constraint_violation")
                .with_parameter("capabilities"));
            }
            (name, Some(major))
        }
        None => (pattern, None),
    };
    if name == "*" {
        // *@1 合法
    } else {
        for segment in name.split('.') {
            if !segment_valid(segment, true) {
                return Err(GovernanceError::invalid_argument(
                    "capability pattern contains an invalid segment",
                )
                .with_reason("constraint_violation")
                .with_parameter("capabilities"));
            }
        }
    }
    if let Some(major) = major {
        if major != "*" {
            let valid = !major.starts_with('0')
                && !major.is_empty()
                && major.bytes().all(|b| b.is_ascii_digit())
                && major.parse::<u64>().map(|n| n >= 1).unwrap_or(false);
            if !valid {
                return Err(GovernanceError::invalid_argument(
                    "capability pattern major must be a positive integer or *",
                )
                .with_reason("constraint_violation")
                .with_parameter("capabilities"));
            }
        }
    }
    Ok(())
}

/// spec/09 §3.1：调用侧必须显式 major，授权侧缺省 @major 等价 @*。
pub fn capability_pattern_matches(pattern: &str, capability: &str, major: u32) -> bool {
    if validate_capability_pattern(pattern).is_err() {
        return false;
    }
    let (name_pattern, major_pattern) = match pattern.rsplit_once('@') {
        Some((name, major_text)) => (name, Some(major_text)),
        None => (pattern, None),
    };
    if let Some(major_text) = major_pattern {
        if major_text != "*" {
            match major_text.parse::<u32>() {
                Ok(value) if value == major => {}
                _ => return false,
            }
        }
    }
    if name_pattern == "*" {
        return true;
    }
    let pattern_segments: Vec<&str> = name_pattern.split('.').collect();
    let capability_segments: Vec<&str> = capability.split('.').collect();
    if pattern_segments.len() != capability_segments.len() {
        return false;
    }
    pattern_segments.iter().zip(capability_segments.iter()).all(
        |(pattern_segment, capability_segment)| {
            *pattern_segment == "*" || pattern_segment == capability_segment
        },
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    Path,
    Display,
    Media,
    Device,
    Resource,
    Network,
}

impl ResourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ResourceKind::Path => "path",
            ResourceKind::Display => "display",
            ResourceKind::Media => "media",
            ResourceKind::Device => "device",
            ResourceKind::Resource => "resource",
            ResourceKind::Network => "network",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "path" => Some(ResourceKind::Path),
            "display" => Some(ResourceKind::Display),
            "media" => Some(ResourceKind::Media),
            "device" => Some(ResourceKind::Device),
            "resource" => Some(ResourceKind::Resource),
            "network" => Some(ResourceKind::Network),
            _ => None,
        }
    }
}

/// 资源模式：{kind, pattern}。也支持契约权限里的 "kind:pattern" 文本。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ResourcePattern {
    pub kind: ResourceKind,
    pub pattern: String,
}

fn invalid_pattern(message: impl Into<String>) -> GovernanceError {
    GovernanceError::invalid_argument(message)
        .with_reason("constraint_violation")
        .with_parameter("resources")
}

impl ResourcePattern {
    pub fn new(kind: ResourceKind, pattern: impl Into<String>) -> Result<Self, GovernanceError> {
        let pattern = pattern.into();
        validate_resource_pattern(kind, &pattern)?;
        Ok(Self { kind, pattern })
    }

    /// 解析 "path:~/Documents/**" 形式的资源模式。
    pub fn parse(spec: &str) -> Result<Self, GovernanceError> {
        let (kind_text, pattern) = spec
            .split_once(':')
            .ok_or_else(|| invalid_pattern("resource pattern must have the form kind:pattern"))?;
        let kind = ResourceKind::from_str(kind_text)
            .ok_or_else(|| invalid_pattern("resource pattern has an unknown kind"))?;
        Self::new(kind, pattern)
    }

    pub fn path(pattern: impl Into<String>) -> Result<Self, GovernanceError> {
        Self::new(ResourceKind::Path, pattern)
    }

    pub fn wildcard(kind: ResourceKind) -> Self {
        Self {
            kind,
            pattern: "*".to_string(),
        }
    }

    /// "kind:pattern"，用于 details.missing 与审计（模式，不是实际路径）。
    pub fn as_spec(&self) -> String {
        format!("{}:{}", self.kind.as_str(), self.pattern)
    }

    /// Grant 的资源模式是否覆盖请求要求的资源模式（§3.2 + §5 第 4 步）。
    pub fn covers(&self, required: &ResourcePattern, path_case_insensitive: bool) -> bool {
        if self.kind != required.kind {
            return false;
        }
        match self.kind {
            ResourceKind::Path => {
                path_pattern_covers(&self.pattern, &required.pattern, path_case_insensitive)
            }
            ResourceKind::Media => media_covers(&self.pattern, &required.pattern),
            ResourceKind::Network => network_covers(&self.pattern, &required.pattern),
            ResourceKind::Display | ResourceKind::Device | ResourceKind::Resource => {
                self.pattern == "*" || self.pattern == required.pattern
            }
        }
    }
}

pub fn validate_resource_pattern(kind: ResourceKind, pattern: &str) -> Result<(), GovernanceError> {
    let len = pattern.chars().count();
    if len == 0 || len > 512 {
        return Err(invalid_pattern(
            "resource pattern length must be in 1..=512",
        ));
    }
    if pattern
        .chars()
        .any(|ch| ch.is_control() || ch == '\n' || ch == '\r')
    {
        return Err(invalid_pattern(
            "resource pattern must not contain control characters",
        ));
    }
    match kind {
        ResourceKind::Path => {
            if pattern.trim() != pattern || pattern.is_empty() {
                return Err(invalid_pattern("path pattern must not be blank or padded"));
            }
            if pattern == "*" || pattern == "**" {
                return Err(invalid_pattern("path patterns must not be a bare wildcard"));
            }
            Ok(())
        }
        ResourceKind::Media => {
            if pattern == "*" {
                return Ok(());
            }
            if !is_media_pattern(pattern) {
                return Err(invalid_pattern(
                    "media pattern must be * or type/* or type/subtype",
                ));
            }
            Ok(())
        }
        ResourceKind::Network => {
            if pattern.trim().is_empty() || pattern.contains(char::is_whitespace) {
                return Err(invalid_pattern(
                    "network pattern must not be blank or padded",
                ));
            }
            validate_network_pattern(pattern)
        }
        ResourceKind::Display | ResourceKind::Device | ResourceKind::Resource => {
            if pattern != "*" && pattern.contains('*') {
                return Err(invalid_pattern(
                    "this resource kind only allows * or an exact id",
                ));
            }
            Ok(())
        }
    }
}

fn is_media_pattern(pattern: &str) -> bool {
    let base = pattern.split(';').next().unwrap_or("").trim();
    let Some((type_part, subtype_part)) = base.split_once('/') else {
        return false;
    };
    if type_part.is_empty() || subtype_part.is_empty() {
        return false;
    }
    let token_ok = |part: &str, wildcard: bool| {
        part == "*" && wildcard
            || (!part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.'))
    };
    if !token_ok(type_part, true) {
        return false;
    }
    if subtype_part != "*" {
        if subtype_part.contains('*') || !token_ok(subtype_part, false) {
            return false;
        }
    }
    true
}

/// 供 ResourceStore 判定具体 mediaType 是否被资源模式覆盖。
pub fn media_type_matches(pattern: &str, media_type: &str) -> bool {
    media_covers(pattern, media_type)
}

fn media_covers(grant: &str, required: &str) -> bool {
    let grant = grant.trim().to_ascii_lowercase();
    let required = required.trim().to_ascii_lowercase();
    if grant == "*" || grant == "*/*" {
        return true;
    }
    let required_base = required.split(';').next().unwrap_or("").trim();
    let grant_base = grant.split(';').next().unwrap_or("").trim();
    if grant_base == required_base {
        return true;
    }
    if let Some(prefix) = grant_base.strip_suffix("/*") {
        if prefix == "*" {
            return true;
        }
        let required_type = required_base.split('/').next().unwrap_or("");
        return prefix == required_type;
    }
    false
}

fn validate_network_pattern(pattern: &str) -> Result<(), GovernanceError> {
    if pattern == "*" {
        return Ok(());
    }
    let (host, port) = split_host_port(pattern)
        .ok_or_else(|| invalid_pattern("network pattern must be host:port or *.domain[:port]"))?;
    if host.is_empty() || host.contains('*') && !host.starts_with("*.") {
        return Err(invalid_pattern(
            "network pattern host wildcard must be a leading *.",
        ));
    }
    if host.starts_with("*.") && host.len() <= 2 {
        return Err(invalid_pattern("network pattern wildcard host is empty"));
    }
    if let Some(port) = port {
        if port.parse::<u16>().map(|value| value == 0).unwrap_or(true) {
            return Err(invalid_pattern("network pattern port must be in 1..=65535"));
        }
    }
    Ok(())
}

fn split_host_port(pattern: &str) -> Option<(&str, Option<&str>)> {
    match pattern.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && !port.is_empty() => {
            if port.bytes().all(|b| b.is_ascii_digit()) {
                Some((host, Some(port)))
            } else {
                None
            }
        }
        Some(_) => None,
        None => {
            if pattern.is_empty() {
                None
            } else {
                Some((pattern, None))
            }
        }
    }
}

fn host_suffix_matches(host: &str, suffix: &str) -> bool {
    host.len() > suffix.len() + 1
        && host.ends_with(suffix)
        && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
}

fn network_covers(grant: &str, required: &str) -> bool {
    let grant = grant.trim().to_ascii_lowercase();
    let required = required.trim().to_ascii_lowercase();
    if grant == "*" || grant == required {
        return true;
    }
    let Some((grant_host, grant_port)) = split_host_port(&grant) else {
        return false;
    };
    let Some((required_host, required_port)) = split_host_port(&required) else {
        return false;
    };
    if grant_port.is_some() && required_port.is_none() {
        // 仅授权了特定端口，不能覆盖“任意端口”的整机要求。
        return false;
    }
    if let (Some(gp), Some(rp)) = (grant_port, required_port) {
        if gp != rp {
            return false;
        }
    }
    if let Some(suffix) = grant_host.strip_prefix("*.") {
        if let Some(required_suffix) = required_host.strip_prefix("*.") {
            return required_suffix == suffix || host_suffix_matches(required_suffix, suffix);
        }
        return host_suffix_matches(required_host, suffix);
    }
    if required_host.starts_with("*.") {
        return false;
    }
    grant_host == required_host
}

/// 路径规范化：统一分隔符、折叠 ./ 与 ..、去尾斜杠；不解析符号链接。
pub fn normalize_path(raw: &str) -> String {
    let unified = raw.replace('\\', "/");
    let (prefix, rest): (&str, &str) = if let Some(rest) = unified.strip_prefix("//") {
        ("//", rest)
    } else if let Some(rest) = unified.strip_prefix('/') {
        ("/", rest)
    } else {
        ("", unified.as_str())
    };
    let mut stack: Vec<&str> = Vec::new();
    for segment in rest.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                let can_pop = stack
                    .last()
                    .map(|last| *last != ".." && *last != "~" && !last.ends_with(':'))
                    .unwrap_or(false);
                if can_pop {
                    stack.pop();
                } else if prefix.is_empty() && !stack.last().map(|s| *s == "..").unwrap_or(false) {
                    stack.push("..");
                }
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        if prefix.is_empty() {
            ".".to_string()
        } else {
            prefix.to_string()
        }
    } else {
        format!("{}{}", prefix, stack.join("/"))
    }
}

fn lower_if(path: &str, case_insensitive: bool) -> String {
    if case_insensitive {
        path.to_lowercase()
    } else {
        path.to_string()
    }
}

fn segment_glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    // dp[j] = pattern 前缀是否匹配 name 的前 j 个字符
    let mut dp = vec![false; n.len() + 1];
    dp[0] = true;
    for pc in p.iter() {
        let mut next = vec![false; n.len() + 1];
        match pc {
            '*' => {
                next[0] = dp[0];
                for j in 1..=n.len() {
                    next[j] = dp[j] || next[j - 1];
                }
            }
            '?' => {
                for j in 1..=n.len() {
                    next[j] = dp[j - 1];
                }
            }
            literal => {
                for j in 1..=n.len() {
                    next[j] = dp[j - 1] && n[j - 1] == *literal;
                }
            }
        }
        dp = next;
    }
    dp[n.len()]
}

/// 路径 glob 匹配（已规范化的 path 与 pattern）。** 只作为整段时跨段。
pub fn path_glob_matches(pattern: &str, path: &str, case_insensitive: bool) -> bool {
    let pattern = lower_if(&normalize_path(pattern), case_insensitive);
    let path = lower_if(&normalize_path(path), case_insensitive);
    let pattern_segments: Vec<&str> = if pattern == "." {
        Vec::new()
    } else {
        pattern.split('/').collect()
    };
    let path_segments: Vec<&str> = if path == "." {
        Vec::new()
    } else {
        path.split('/').collect()
    };
    glob_segments_match(&pattern_segments, &path_segments)
}

fn glob_segments_match(pattern: &[&str], path: &[&str]) -> bool {
    if pattern.is_empty() {
        return path.is_empty();
    }
    if pattern[0] == "**" {
        if glob_segments_match(&pattern[1..], path) {
            return true;
        }
        return !path.is_empty() && glob_segments_match(pattern, &path[1..]);
    }
    if path.is_empty() {
        return false;
    }
    segment_glob_match(pattern[0], path[0]) && glob_segments_match(&pattern[1..], &path[1..])
}

fn has_glob(text: &str) -> bool {
    text.contains('*') || text.contains('?')
}

/// grant 的路径模式是否覆盖 required 的路径模式（保守算法，宁可拒绝）。
pub fn path_pattern_covers(grant: &str, required: &str, case_insensitive: bool) -> bool {
    let grant_norm = lower_if(&normalize_path(grant), case_insensitive);
    let required_norm = lower_if(&normalize_path(required), case_insensitive);
    if grant_norm == required_norm {
        return true;
    }
    if required_norm == "**" {
        return grant_norm == "**";
    }
    // 需求是一个确定的文件/目录（无通配）
    if !has_glob(&required_norm) {
        return path_glob_matches(&grant_norm, &required_norm, false);
    }
    // 需求的子树：只有 grant 以 /** 结尾且其模式已匹配子树根才覆盖整个子树。
    if let Some(base) = required_norm.strip_suffix("/**") {
        if base.contains('*') || base.contains('?') {
            // 需求的子树根自身带通配：仅接受字面相同的递归模式（上面已处理）。
            return false;
        }
        if grant_norm.ends_with("/**") || grant_norm == "**" {
            return path_glob_matches(&grant_norm, base, false);
        }
        return false;
    }
    // 需求末段带通配且不含递归：grant 必须以 /** 结尾，且匹配需求的无通配前缀。
    if !grant_norm.ends_with("/**") && grant_norm != "**" {
        return false;
    }
    let required_segments: Vec<&str> = required_norm.split('/').collect();
    let mut fixed = Vec::new();
    for segment in &required_segments {
        if has_glob(segment) {
            break;
        }
        fixed.push(*segment);
    }
    if fixed.is_empty() {
        return false;
    }
    let fixed_path = fixed.join("/");
    path_glob_matches(&grant_norm, &fixed_path, false)
}
