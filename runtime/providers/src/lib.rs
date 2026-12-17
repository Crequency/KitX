//! KitX M2 内建 Provider 集合。
//!
//! - `kitx.system.info@1`：内建只读系统信息，Provider `kitx.builtin.system` `0.1.0-m2`。
//! - `kitx.example.greet@1`：M1 契约培养的 hello-kitx 示例实现；Provider id/version 以安装包里的
//!   manifest 为准（示例 KXP 为 `kitx.example.hello-kitx` `0.2.0-m2`）。它**不**随内建预注册：
//!   宿主从 KXP 安装回执的 manifestPath 读出文档，再调用 [`bind_installed_provider`] 绑定。

#![forbid(unsafe_code)]

mod hello_kitx;
mod system_info;

pub use hello_kitx::{
    bind_installed_provider, hello_kitx_provider, HelloKitxProvider, GREET_CAPABILITY, GREET_MAJOR,
    HELLO_KITX_ENTRY, HELLO_KITX_PROVIDER_ID,
};
pub use system_info::{
    system_info_provider, SystemInfoProvider, SYSTEM_INFO_CAPABILITY, SYSTEM_INFO_MAJOR,
};

use kitx_provider_runtime::{ProviderError, ProviderRuntime};

/// 注册内建 Provider（M2 只有 `kitx.system.info@1`；示例 greet 不在此预注册，等 KXP 安装后绑定）。
pub fn register_builtins(runtime: &ProviderRuntime) -> Result<(), ProviderError> {
    runtime.register(system_info_provider())?;
    Ok(())
}

/// 后续系统能力的占位清单（仅规划；**未实现、未注册、不可调用**）。
/// 实体实现前不得加入目录或 manifest 的 provides。
pub const PLANNED_SYSTEM_CAPABILITIES: &[(&str, &str)] = &[
    (
        "kitx.screen.capture@1",
        "需桌面会话；输出 image ResourceRef；permission screen.capture；未实现",
    ),
    (
        "kitx.clipboard.read@1",
        "文本/图片剪贴板读取；permission clipboard.read；未实现",
    ),
    (
        "kitx.clipboard.write@1",
        "文本/图片剪贴板写入；permission clipboard.write；未实现",
    ),
    (
        "kitx.fs.read@1",
        "受 Grant 路径约束的文件读取；permission fs.read；未实现",
    ),
    (
        "kitx.fs.write@1",
        "受 Grant 路径约束的文件写入；permission fs.write；未实现",
    ),
    (
        "kitx.image.resize@1",
        "标准已有 draft 契约样例但本 crate 未实现；依赖 resource 层",
    ),
];

/// 构造一个已注册全部内建 Provider 的运行时（标准根由调用方给出）。
pub fn builtin_runtime(
    standard: &kitx_standard::contract::Standard,
) -> Result<ProviderRuntime, ProviderError> {
    let runtime = ProviderRuntime::new(standard)?;
    register_builtins(&runtime)?;
    Ok(runtime)
}
