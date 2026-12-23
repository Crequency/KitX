//! FFI ABI v1 的 config JSON 解析（`kitx_node_create` 的 config_json）。
//!
//! config JSON 是开放信封：未知字段忽略，已知字段类型不对 → `lifecycle.invalid_config`。
//! 默认配置（空对象/空串）注册内嵌的 `kitx.example.greet@1` 与 `kitx.system.info@1`；
//! `testSupport=true` 才启用 test-only 的模拟 provider（慢调用用于取消/关闭，模拟相机用于 M3 场景）。

use kitx_standard::json::JsonValue;

/// 内嵌 provider 开关（`config.providers`）。缺省：greet/systemInfo 为 true；test-* 只在 testSupport 为 true 时开启。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderSelection {
    pub greet: bool,
    pub system_info: bool,
    pub test_slow: bool,
    pub test_camera: bool,
}

/// `kitx_node_create` 解析后的配置。
#[derive(Clone, Debug)]
pub struct FfiConfig {
    /// 可选 `instanceId`；缺省 `node-<ULID>`（NodeConfig::default 生成）。
    pub instance_id: Option<String>,
    /// 可选 `nodeVersion`；缺省本 crate 版本。
    pub node_version: Option<String>,
    /// 可选 `principal`（spec/06 wire 形状）；缺省本机 `local_user` `u-local`。
    pub principal: Option<JsonValue>,
    /// `isolatedTestIdentity` 标志（只影响 Node ready 帧/观测，不是认证）。
    pub isolated_test_identity: bool,
    /// 测试支持开关：true 时启用 test-only provider + AllowAllAuthorizer（**仅测试，不得生产开启**）。
    pub test_support: bool,
    /// `kitx.test.ffi.slow@1` 的等待毫秒数（testSupport=true 时生效；0..=60000，缺省 3000）。
    pub test_slow_ms: u64,
    /// test-only：为 true 时 slow provider 忽略取消（用于 shutdown(timeout) 超时用例，缺省 false）。
    pub test_slow_ignore_cancel: bool,
    /// 启用的内嵌 provider 集合。
    pub providers: ProviderSelection,
}

impl Default for FfiConfig {
    fn default() -> Self {
        Self {
            instance_id: None,
            node_version: None,
            principal: None,
            isolated_test_identity: false,
            test_support: false,
            test_slow_ms: 3000,
            test_slow_ignore_cancel: false,
            providers: ProviderSelection {
                greet: true,
                system_info: true,
                test_slow: false,
                test_camera: false,
            },
        }
    }
}

fn optional_bool(value: &JsonValue, key: &str) -> Result<Option<bool>, String> {
    match value.lookup(key) {
        None => Ok(None),
        Some(found) => found
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("config.{key} must be a boolean")),
    }
}

fn optional_string(value: &JsonValue, key: &str) -> Result<Option<String>, String> {
    match value.lookup(key) {
        None => Ok(None),
        Some(found) => found
            .as_str()
            .map(|text| Some(text.to_string()))
            .ok_or_else(|| format!("config.{key} must be a string")),
    }
}

fn child_bool(parent: &JsonValue, key: &str, full_key: &str) -> Result<Option<bool>, String> {
    match parent.lookup(key) {
        None => Ok(None),
        Some(found) => found
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("config.{full_key} must be a boolean")),
    }
}

impl FfiConfig {
    /// 解析 config JSON 根（必须 object）。错误消息是稳定的英文诊断，不带用户数据。
    pub fn from_json(value: &JsonValue) -> Result<Self, String> {
        if value.as_object().is_none() {
            return Err("config must be a JSON object".to_string());
        }
        let mut config = FfiConfig::default();

        config.instance_id = optional_string(value, "instanceId")?;
        if let Some(instance_id) = &config.instance_id {
            if instance_id.is_empty() {
                return Err("config.instanceId must not be empty".to_string());
            }
        }
        config.node_version = optional_string(value, "nodeVersion")?;
        if let Some(node_version) = &config.node_version {
            if node_version.is_empty() {
                return Err("config.nodeVersion must not be empty".to_string());
            }
        }

        if let Some(principal) = value.lookup("principal") {
            if principal.as_object().is_none() {
                return Err("config.principal must be a JSON object".to_string());
            }
            config.principal = Some(principal.clone());
        }
        config.isolated_test_identity =
            optional_bool(value, "isolatedTestIdentity")?.unwrap_or(false);
        let test_support = optional_bool(value, "testSupport")?.unwrap_or(false);

        if let Some(slow_ms) = value.lookup("testSlowMs") {
            let integer = slow_ms
                .as_integer()
                .ok_or_else(|| "config.testSlowMs must be an integer in 0..=60000".to_string())?;
            if !(0..=60_000).contains(&integer) {
                return Err("config.testSlowMs must be an integer in 0..=60000".to_string());
            }
            config.test_slow_ms = integer as u64;
        }

        let test_slow_ignore = optional_bool(value, "testSlowIgnoreCancel")?.unwrap_or(false);

        let providers = value.lookup("providers");
        if let Some(providers) = providers {
            if providers.as_object().is_none() {
                return Err("config.providers must be a JSON object".to_string());
            }
        }
        let empty_providers = JsonValue::Null;
        let providers_ref: &JsonValue = providers.unwrap_or(&empty_providers);
        let greet = child_bool(providers_ref, "greet", "providers.greet")?.unwrap_or(true);
        let system_info =
            child_bool(providers_ref, "systemInfo", "providers.systemInfo")?.unwrap_or(true);
        let slow_flag = child_bool(providers_ref, "testSlow", "providers.testSlow")?;
        let camera_flag = child_bool(providers_ref, "testCamera", "providers.testCamera")?;

        if !cfg!(feature = "test-support") {
            if test_support {
                return Err("config.testSupport is unavailable: this build was compiled without the 'test-support' Cargo feature".to_string());
            }
            if slow_flag == Some(true) || camera_flag == Some(true) || test_slow_ignore {
                return Err("config.providers.testSlow/testCamera and testSlowIgnoreCancel are unavailable: this build was compiled without the 'test-support' Cargo feature".to_string());
            }
        }
        if !test_support {
            if slow_flag == Some(true) || camera_flag == Some(true) {
                return Err(
                    "config.providers.testSlow/testCamera require config.testSupport=true"
                        .to_string(),
                );
            }
            if test_slow_ignore {
                return Err(
                    "config.testSlowIgnoreCancel requires config.testSupport=true".to_string(),
                );
            }
        }
        config.test_support = test_support;
        config.test_slow_ignore_cancel = test_slow_ignore;
        config.providers = ProviderSelection {
            greet,
            system_info,
            test_slow: test_support && slow_flag.unwrap_or(true),
            test_camera: test_support && camera_flag.unwrap_or(true),
        };

        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_standard::json::parse_json;

    #[test]
    fn empty_config_uses_default_providers() {
        let value = parse_json("{}").expect("valid json");
        let config = FfiConfig::from_json(&value).expect("empty config is valid");
        assert_eq!(config.instance_id, None);
        assert!(!config.test_support);
        assert!(config.providers.greet);
        assert!(config.providers.system_info);
        assert!(!config.providers.test_slow);
        assert!(!config.providers.test_camera);
        assert_eq!(config.test_slow_ms, 3000);
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn test_support_enables_both_test_providers_by_default() {
        let value = parse_json("{\"testSupport\":true,\"testSlowMs\":40}").expect("valid json");
        let config = FfiConfig::from_json(&value).expect("config is valid");
        assert!(config.providers.test_slow);
        assert!(config.providers.test_camera);
        assert_eq!(config.test_slow_ms, 40);
    }

    #[test]
    fn wrong_known_field_type_is_invalid_config() {
        let value = parse_json("{\"testSupport\":\"yes\"}").expect("valid json");
        assert!(FfiConfig::from_json(&value).is_err());
        let value = parse_json("{\"testSlowMs\":-1}").expect("valid json");
        assert!(FfiConfig::from_json(&value).is_err());
        let value = parse_json("{\"testSupport\":false,\"providers\":{\"testSlow\":true}}")
            .expect("valid json");
        assert!(FfiConfig::from_json(&value).is_err());
    }

    #[cfg(not(feature = "test-support"))]
    #[test]
    fn test_support_is_rejected_without_the_cargo_feature() {
        let value = parse_json("{\"testSupport\":true}").expect("valid json");
        let error = FfiConfig::from_json(&value).unwrap_err();
        assert!(error.contains("test-support"), "unexpected error: {error}");

        let value = parse_json("{\"providers\":{\"testSlow\":true}}").expect("valid json");
        let error = FfiConfig::from_json(&value).unwrap_err();
        assert!(error.contains("test-support"), "unexpected error: {error}");
    }

    #[test]
    fn unknown_fields_are_ignored_for_forward_compatibility() {
        let value = parse_json("{\"futureField\":{\"a\":1}}").expect("valid json");
        assert!(FfiConfig::from_json(&value).is_ok());
    }
}
