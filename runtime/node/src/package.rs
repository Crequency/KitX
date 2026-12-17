//! 可选的包管理宿主接口（由组合根注入；Node 本身不依赖 KXP 安装 crate）。
//!
//! Lead 的 M2 方向：Node/CLI 暴露 `package.list` / `package.install` / `package.remove`，
//! 具体由 `kitx_packages::PackageStore` 实现（见 `records/m2-kxp-install.md`）。

use std::sync::Arc;

use kitx_standard::json::JsonValue;

use crate::wire::WireError;

/// Node 包管理方法的宿主接口。
///
/// `method` ∈ `package.list` / `package.install` / `package.remove`；`params` 为 wire 对象。
/// 成功返回 ControlResult 的 `result` 字段；失败返回标准错误对象（`lifecycle.*` 层）。
pub trait PackageHost: Send + Sync {
    fn call(&self, method: &str, params: Option<&JsonValue>) -> Result<JsonValue, WireError>;
}

/// 未注入包管理宿主时的行为：明确 lifecycle.unsupported_operation，不伪造空列表。
#[derive(Clone, Debug, Default)]
pub struct NoPackageHost;

impl PackageHost for NoPackageHost {
    fn call(&self, _method: &str, _params: Option<&JsonValue>) -> Result<JsonValue, WireError> {
        Err(WireError::lifecycle(
            "lifecycle.unsupported_operation",
            "package management is not available on this node",
        ))
    }
}
