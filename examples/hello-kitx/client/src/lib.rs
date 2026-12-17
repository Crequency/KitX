//! hello-kitx 示例调用端（M0 C）。
//!
//! 职责边界：把命令行参数组装成参数表 → 交给宿主路由执行 → 呈现结构化结果。
//! 这里**不生成**任何问候语文本：成功输出只能是响应里的 `message` 字段。
//!
//! M2 由 `clients/cli` 的正式 CLI 与 Kernel 的 Invocation 执行替换；
//! 届时 `cli::run` 的退出码与记录格式应当保持不变，避免 CI 与脚本返工。

#![forbid(unsafe_code)]

pub mod cli;

pub use hello_kitx_contract as contract;
pub use hello_kitx_provider as provider;

use std::sync::Arc;

use hello_kitx_contract::{
    CapabilityDescriptor, Host, Invocation, InvocationResult, Params, Provider, ProviderDescriptor,
    WorkControl,
};

/// 调用端：持有宿主与调用 ID 序列。
///
/// 调用 ID 只在进程内递增；进程退出后重新从 `call-0001` 开始 ——
/// 这是 M0 的临时行为，M2 的 Kernel 会用全局唯一的调用 ID 替换。
pub struct Client {
    host: Host,
    next_call: u64,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    /// 空宿主：没有任何 Provider，用于验证「能力不可用」。
    pub fn new() -> Self {
        Self {
            host: Host::new(),
            next_call: 1,
        }
    }

    /// 注册 hello-kitx 样例 Provider。
    pub fn with_example_provider() -> Self {
        let mut client = Self::new();
        client.register(hello_kitx_provider::GreetProvider::shared());
        client
    }

    pub fn register(&mut self, provider: Arc<dyn Provider>) -> ProviderDescriptor {
        self.host.register(provider)
    }

    /// 移除 Provider；返回是否真的移除了。
    pub fn remove(&mut self, provider_id: &str) -> bool {
        self.host.remove(provider_id)
    }

    pub fn provider_ids(&self) -> Vec<String> {
        self.host.provider_ids()
    }

    pub fn catalogue(&self) -> Vec<CapabilityDescriptor> {
        self.host.catalogue()
    }

    pub fn next_call_id(&mut self) -> String {
        let id = format!("call-{:04}", self.next_call);
        self.next_call += 1;
        id
    }

    /// 发起一次调用（使用默认取消句柄，不取消）。
    pub fn invoke(&mut self, capability: &str, major: u32, params: Params) -> InvocationResult {
        let control = WorkControl::new();
        self.invoke_with_control(capability, major, params, &control)
    }

    /// 发起一次带控制句柄的调用；调用 ID 由本端分配。
    pub fn invoke_with_control(
        &mut self,
        capability: &str,
        major: u32,
        params: Params,
        control: &WorkControl,
    ) -> InvocationResult {
        let id = self.next_call_id();
        let invocation = Invocation::new(id, capability, major, params);
        self.invoke_invocation(&invocation, control)
    }

    /// 执行一个已组装好的调用（调用 ID 由调用方提供）。
    pub fn invoke_invocation(
        &mut self,
        invocation: &Invocation,
        control: &WorkControl,
    ) -> InvocationResult {
        self.host.invoke(invocation, control)
    }
}
