//! Workflow IR：类型化数据流图的类型定义与构造器。
//!
//! 图模型（pandecta/capability-and-workflow.md §3.1）：
//! - 节点 = 能力实例（capability + 参数绑定）或少量内建控制节点；
//! - 连线 = 输出字段到输入字段的数据边，编译期按契约 schema 做类型检查；
//! - Workflow IR 是唯一真相：蓝图、文本 DSL、AI 生成的都必须是同一种 IR。
//!
//! 序列化与反序列化在 codec.rs；图校验在 validate.rs；执行在 engine.rs。

use kitx_standard::json::JsonValue;

use crate::error::IrError;
use crate::ports::{Budget, CapabilityCatalog};
use crate::types::{PortType, RecordField};

/// Workflow IR 的 schema 标识。
pub const WORKFLOW_SCHEMA: &str = "kitx.workflow/1";

/// 单张图允许的最大节点数（防止 AI 生成巨型图拖垮编辑器与校验）。
pub const MAX_NODES: usize = 256;

/// 单张图允许的最大数据边数。
pub const MAX_EDGES: usize = 1024;

/// 节点 id 的长度上限。
pub const MAX_NODE_ID: usize = 64;

/// 条件激活（when）在数据边里的伪端口名。
///
/// when 引用别的节点输出时，图的顺序必须保证被引用节点先执行；把它表达成一条
/// 「控制依赖边」（to_port = __when）可以让 normalize 与拓扑排序自动处理，
/// 而引擎不会把它当成能力输入端口。
pub const WHEN_PORT: &str = "__when";

/// 模板占位符隐含的依赖在数据边里的伪端口名。
///
/// 模板 {{nodeId.port}} 引用上游输出时，同样要求上游先执行；这类依赖只表达顺序，
/// 不参与能力输入，因此和 `__when` 一样是伪端口。
pub const DEP_PORT: &str = "__dep";

// ---------------------------------------------------------------------------
// 枚举
// ---------------------------------------------------------------------------

/// 绑定策略（pandecta/08 §5）：保存的是选择策略，每次运行记录的是实际绑定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingPolicy {
    /// 严格锁定契约修订、设备、Provider、版本与包摘要。
    Pinned,
    /// 允许在已批准的契约与升级范围内替换。
    Compatible,
    /// 每次运行按已批准约束重新选取候选。
    Dynamic,
}

impl BindingPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            BindingPolicy::Pinned => "pinned",
            BindingPolicy::Compatible => "compatible",
            BindingPolicy::Dynamic => "dynamic",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "pinned" => Some(BindingPolicy::Pinned),
            "compatible" => Some(BindingPolicy::Compatible),
            "dynamic" => Some(BindingPolicy::Dynamic),
            _ => None,
        }
    }
}

impl Default for BindingPolicy {
    fn default() -> Self {
        BindingPolicy::Compatible
    }
}

/// 节点出错时整张图怎么办。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnError {
    /// 默认：整次运行失败（fail fast）。
    Fail,
    /// 失败后继续；该节点不产出数据，因此不允许有下游数据依赖。
    Continue,
}

impl OnError {
    pub fn as_str(self) -> &'static str {
        match self {
            OnError::Fail => "fail",
            OnError::Continue => "continue",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "fail" => Some(OnError::Fail),
            "continue" => Some(OnError::Continue),
            _ => None,
        }
    }
}

impl Default for OnError {
    fn default() -> Self {
        OnError::Fail
    }
}

/// 比较节点的最小谓词集合（条件/分支的组合来源，避免引入整套表达式语言）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareOp {
    Equals,
    NotEquals,
    IsNull,
    IsNotNull,
    GreaterThan,
    LessThan,
    Contains,
    StartsWith,
    IsEmpty,
    IsNotEmpty,
    /// 「该工作流输入是否被显式提供」（不含引擎补的默认值）。
    ///
    /// 左操作数必须是 `Source::Input`；用于给"默认选择器 + 可覆盖输入"这类图提供
    /// 一个可静态检查的条件来源（Lead 2026-12-18 裁决：显式原语，不做引擎内建跳过）。
    IsProvided,
}

impl CompareOp {
    pub fn as_str(self) -> &'static str {
        match self {
            CompareOp::Equals => "equals",
            CompareOp::NotEquals => "not_equals",
            CompareOp::IsNull => "is_null",
            CompareOp::IsNotNull => "is_not_null",
            CompareOp::GreaterThan => "greater_than",
            CompareOp::LessThan => "less_than",
            CompareOp::Contains => "contains",
            CompareOp::StartsWith => "starts_with",
            CompareOp::IsEmpty => "is_empty",
            CompareOp::IsNotEmpty => "is_not_empty",
            CompareOp::IsProvided => "is_provided",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "equals" => Some(CompareOp::Equals),
            "not_equals" => Some(CompareOp::NotEquals),
            "is_null" => Some(CompareOp::IsNull),
            "is_not_null" => Some(CompareOp::IsNotNull),
            "greater_than" => Some(CompareOp::GreaterThan),
            "less_than" => Some(CompareOp::LessThan),
            "contains" => Some(CompareOp::Contains),
            "starts_with" => Some(CompareOp::StartsWith),
            "is_empty" => Some(CompareOp::IsEmpty),
            "is_not_empty" => Some(CompareOp::IsNotEmpty),
            "is_provided" => Some(CompareOp::IsProvided),
            _ => None,
        }
    }

    /// 该谓词是否需要 right 操作数。
    pub fn needs_right(self) -> bool {
        matches!(
            self,
            CompareOp::Equals
                | CompareOp::NotEquals
                | CompareOp::GreaterThan
                | CompareOp::LessThan
                | CompareOp::Contains
                | CompareOp::StartsWith
        )
    }

    /// 左操作数必须是 `Source::Input` 的谓词。
    pub fn needs_input_operand(self) -> bool {
        matches!(self, CompareOp::IsProvided)
    }
}

// ---------------------------------------------------------------------------
// 能力引用
// ---------------------------------------------------------------------------

/// 对能力契约的引用：命名空间 + 名称 + 主版本（pandecta 01 §2.1）。
/// IR 只引用契约，不引用 Provider 或设备。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityRef {
    pub capability: String,
    pub major: u32,
}

impl CapabilityRef {
    pub fn new(capability: impl Into<String>, major: u32) -> Self {
        CapabilityRef {
            capability: capability.into(),
            major,
        }
    }

    /// 解析 kitx.system.info@1 形式。
    pub fn parse(text: &str) -> Result<Self, IrError> {
        let (name, major_text) = match text.rsplit_once('@') {
            Some(pair) => pair,
            None => {
                return Err(IrError::new(
                    "capability.invalid_ref",
                    format!("capability reference requires @major: {}", text),
                ))
            }
        };
        if name.trim().is_empty() {
            return Err(IrError::new(
                "capability.invalid_ref",
                "capability reference has an empty name",
            ));
        }
        let major: u32 = match major_text.parse() {
            Ok(value) => value,
            Err(_) => {
                return Err(IrError::new(
                    "capability.invalid_ref",
                    format!("capability major is not a number: {}", text),
                ))
            }
        };
        if major == 0 {
            return Err(IrError::new(
                "capability.invalid_ref",
                "capability major must be at least 1",
            ));
        }
        Ok(CapabilityRef {
            capability: name.to_string(),
            major,
        })
    }

    pub fn key(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }
}

// ---------------------------------------------------------------------------
// 值来源
// ---------------------------------------------------------------------------

/// 端口取值的来源：字面量 / 上游输出引用 / 变量 / 工作流输入 / 文本模板。
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// 常量。
    Literal(JsonValue),
    /// 引用某个节点的输出端口（数据边由 normalize 从它派生）。
    Ref { node: String, port: String },
    /// 工作流变量（M4 为只读初值，写回留给后续里程碑）。
    Var { name: String },
    /// 工作流输入。
    Input { name: String },
    /// 文本模板，占位符写作双花括号：{{input.name}} / {{var.name}} / {{nodeId.port}}。
    Template { template: String },
    /// 使用端口类型的缺省（可选端口未接线时）。
    Default,
}

impl Source {
    pub fn literal(value: JsonValue) -> Self {
        Source::Literal(value)
    }

    pub fn reference(node: impl Into<String>, port: impl Into<String>) -> Self {
        Source::Ref {
            node: node.into(),
            port: port.into(),
        }
    }

    pub fn variable(name: impl Into<String>) -> Self {
        Source::Var { name: name.into() }
    }

    pub fn input(name: impl Into<String>) -> Self {
        Source::Input { name: name.into() }
    }

    pub fn template(template: impl Into<String>) -> Self {
        Source::Template {
            template: template.into(),
        }
    }

    pub fn default_source() -> Self {
        Source::Default
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Source::Literal(_) => "literal",
            Source::Ref { .. } => "ref",
            Source::Var { .. } => "var",
            Source::Input { .. } => "input",
            Source::Template { .. } => "template",
            Source::Default => "default",
        }
    }

    /// 引用了哪个节点的哪个端口（模板里出现引用时返回 None：模板不建立静态边）。
    pub fn referenced_port(&self) -> Option<(&str, &str)> {
        match self {
            Source::Ref { node, port } => Some((node.as_str(), port.as_str())),
            _ => None,
        }
    }
}

/// 一个输入端口上的绑定。
#[derive(Debug, Clone, PartialEq)]
pub struct PortBinding {
    pub port: String,
    pub source: Source,
}

impl PortBinding {
    pub fn new(port: impl Into<String>, source: Source) -> Self {
        PortBinding {
            port: port.into(),
            source,
        }
    }
}

/// 节点重试策略。本引擎不拥有定时器，backoff 只作为声明，由 Node 排期兑现。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub backoff_ms: u64,
}

impl RetryPolicy {
    pub fn new(max_attempts: u32, backoff_ms: u64) -> Self {
        RetryPolicy {
            max_attempts,
            backoff_ms,
        }
    }
}

// ---------------------------------------------------------------------------
// 节点
// ---------------------------------------------------------------------------

/// 节点的输入输出签名（端口名 → 类型）。capability 节点来自契约，控制节点是内建的。
#[derive(Debug, Clone, PartialEq)]
pub struct NodeSignature {
    pub request: PortType,
    pub response: PortType,
}

impl NodeSignature {
    pub fn new(request: PortType, response: PortType) -> Self {
        NodeSignature { request, response }
    }

    pub fn request_fields(&self) -> Vec<RecordField> {
        self.request.record_fields()
    }

    pub fn response_fields(&self) -> Vec<RecordField> {
        self.response.record_fields()
    }

    pub fn request_port(&self, name: &str) -> Option<PortType> {
        self.request.record_field(name).map(|f| f.ty)
    }

    pub fn response_port(&self, name: &str) -> Option<PortType> {
        self.response.record_field(name).map(|f| f.ty)
    }
}

/// 节点种类。控制节点保持最小语义：
/// - Branch：把布尔条件展开成互斥的 then / else 两个布尔端口，下游用 when 引用；
/// - Compare：谓词，产出 Bool；
/// - Map：对一个列表逐项调用同一个能力（循环的最小语义；图内环一律不允许）；
/// - Approval：人工确认点，产出 Bool；
/// - Constant：常量注入（便于接线与草稿编辑）。
#[derive(Debug, Clone, PartialEq)]
pub enum NodeKind {
    Capability {
        capability: CapabilityRef,
        /// 离线草稿（目录尚无该契约）时由作者声明的签名；在线校验以目录为准。
        signature: Option<NodeSignature>,
        bindings: Vec<PortBinding>,
        binding_policy: BindingPolicy,
    },
    Branch {
        condition: Source,
    },
    Compare {
        op: CompareOp,
        left: Source,
        right: Option<Source>,
    },
    Map {
        over: Source,
        /// 列表元素喂给 body 能力的哪个输入端口。
        item_port: String,
        body_capability: CapabilityRef,
        body_signature: Option<NodeSignature>,
        body_bindings: Vec<PortBinding>,
        max_items: u32,
        concurrency: u32,
    },
    /// 纯汇合节点：按条件在两个来源之间选一个，输出 value。
    ///
    /// 用于「默认取最新照片，但输入显式给了照片就直接用」这类图：
    /// condition 一般来自 `CompareOp::IsProvided` 的 result，两个分支各自是一个来源，
    /// 汇合是显式的、可类型检查的，而不是让引擎偷偷跳过某个节点。
    Select {
        condition: Source,
        if_true: Source,
        if_false: Source,
        /// 输出端口类型；缺省为 Json（下游需要具体类型时应显式声明）。
        ty: Option<PortType>,
    },
    Constant {
        value: JsonValue,
        /// 显式类型；缺省时按字面量保守推断。
        ty: Option<PortType>,
    },
    Approval {
        prompt: String,
        /// 需要确认的目标能力（用于审批卡展示）。
        capability: Option<CapabilityRef>,
    },
}

impl NodeKind {
    pub fn kind_str(&self) -> &'static str {
        match self {
            NodeKind::Capability { .. } => "capability",
            NodeKind::Branch { .. } => "branch",
            NodeKind::Compare { .. } => "compare",
            NodeKind::Map { .. } => "map",
            NodeKind::Select { .. } => "select",
            NodeKind::Constant { .. } => "constant",
            NodeKind::Approval { .. } => "approval",
        }
    }
}

/// 图里的一个节点。
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: String,
    pub label: Option<String>,
    pub kind: NodeKind,
    /// 条件激活：只有求值为 true 才执行。
    pub when_: Option<Source>,
    pub timeout_ms: Option<u64>,
    pub retry: Option<RetryPolicy>,
    pub on_error: OnError,
    /// 蓝图 Lens 用的坐标（IR 的可选装饰，不参与执行语义）。
    pub position: Option<(i32, i32)>,
}

impl Node {
    fn base(id: impl Into<String>, kind: NodeKind) -> Self {
        Node {
            id: id.into(),
            label: None,
            kind,
            when_: None,
            timeout_ms: None,
            retry: None,
            on_error: OnError::Fail,
            position: None,
        }
    }

    pub fn capability(id: impl Into<String>, capability: CapabilityRef) -> Self {
        Node::base(
            id,
            NodeKind::Capability {
                capability,
                signature: None,
                bindings: Vec::new(),
                binding_policy: BindingPolicy::Compatible,
            },
        )
    }

    pub fn branch(id: impl Into<String>, condition: Source) -> Self {
        Node::base(id, NodeKind::Branch { condition })
    }

    pub fn compare(
        id: impl Into<String>,
        op: CompareOp,
        left: Source,
        right: Option<Source>,
    ) -> Self {
        Node::base(id, NodeKind::Compare { op, left, right })
    }

    pub fn select(
        id: impl Into<String>,
        condition: Source,
        if_true: Source,
        if_false: Source,
    ) -> Self {
        Node::base(
            id,
            NodeKind::Select {
                condition,
                if_true,
                if_false,
                ty: None,
            },
        )
    }

    pub fn constant(id: impl Into<String>, value: JsonValue) -> Self {
        Node::base(id, NodeKind::Constant { value, ty: None })
    }

    pub fn approval(id: impl Into<String>, prompt: impl Into<String>) -> Self {
        Node::base(
            id,
            NodeKind::Approval {
                prompt: prompt.into(),
                capability: None,
            },
        )
    }

    pub fn map(
        id: impl Into<String>,
        over: Source,
        item_port: impl Into<String>,
        body_capability: CapabilityRef,
    ) -> Self {
        Node::base(
            id,
            NodeKind::Map {
                over,
                item_port: item_port.into(),
                body_capability,
                body_signature: None,
                body_bindings: Vec::new(),
                max_items: 64,
                concurrency: 1,
            },
        )
    }

    // -- 链式构造器 --------------------------------------------------------

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn with_when(mut self, condition: Source) -> Self {
        self.when_ = Some(condition);
        self
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }

    pub fn with_retry(mut self, max_attempts: u32, backoff_ms: u64) -> Self {
        self.retry = Some(RetryPolicy::new(max_attempts, backoff_ms));
        self
    }

    pub fn with_on_error(mut self, on_error: OnError) -> Self {
        self.on_error = on_error;
        self
    }

    pub fn with_position(mut self, x: i32, y: i32) -> Self {
        self.position = Some((x, y));
        self
    }

    /// 给 capability 节点加一条输入绑定；对其它节点种类是空操作。
    pub fn with_binding(mut self, port: impl Into<String>, source: Source) -> Self {
        if let NodeKind::Capability { bindings, .. } = &mut self.kind {
            bindings.push(PortBinding::new(port, source));
        }
        self
    }

    /// 给 map 节点的 body 能力加一条输入绑定；对其它节点种类是空操作。
    pub fn with_map_binding(mut self, port: impl Into<String>, source: Source) -> Self {
        if let NodeKind::Map { body_bindings, .. } = &mut self.kind {
            body_bindings.push(PortBinding::new(port, source));
        }
        self
    }

    /// 给 approval 节点声明"它审批的是哪个能力"（IR 的 approvalCapability）；
    /// 对其它节点种类是空操作。
    ///
    /// 声明之后，该校验要求它声明的 capability@major 与它实际门禁的 effectful 节点一致；
    /// 不声明 = 通用审批（对任意需要审批的节点有效）。
    pub fn with_approval_target(mut self, capability: CapabilityRef) -> Self {
        if let NodeKind::Approval {
            capability: slot, ..
        } = &mut self.kind
        {
            *slot = Some(capability);
        }
        self
    }

    /// 给 select 节点声明输出类型；对其它节点种类是空操作。
    pub fn with_select_type(mut self, ty: PortType) -> Self {
        if let NodeKind::Select { ty: slot, .. } = &mut self.kind {
            *slot = Some(ty);
        }
        self
    }

    pub fn with_binding_policy(mut self, policy: BindingPolicy) -> Self {
        if let NodeKind::Capability { binding_policy, .. } = &mut self.kind {
            *binding_policy = policy;
        }
        self
    }

    pub fn with_signature(mut self, signature: NodeSignature) -> Self {
        match &mut self.kind {
            NodeKind::Capability {
                signature: slot, ..
            } => *slot = Some(signature),
            NodeKind::Map {
                body_signature: slot,
                ..
            } => *slot = Some(signature),
            _ => {}
        }
        self
    }

    pub fn with_map_limit(mut self, max_items: u32, concurrency: u32) -> Self {
        if let NodeKind::Map {
            max_items: limit,
            concurrency: workers,
            ..
        } = &mut self.kind
        {
            *limit = max_items;
            *workers = concurrency;
        }
        self
    }

    // -- 解析 --------------------------------------------------------------

    /// 节点引用的能力契约（map 取 body 能力，approval 取目标能力）。
    pub fn capability_ref(&self) -> Option<&CapabilityRef> {
        match &self.kind {
            NodeKind::Capability { capability, .. } => Some(capability),
            NodeKind::Map {
                body_capability, ..
            } => Some(body_capability),
            NodeKind::Approval { capability, .. } => capability.as_ref(),
            _ => None,
        }
    }

    /// 作者声明的签名（未在线解析时使用）。
    pub fn declared_signature(&self) -> Option<&NodeSignature> {
        match &self.kind {
            NodeKind::Capability { signature, .. } => signature.as_ref(),
            NodeKind::Map { body_signature, .. } => body_signature.as_ref(),
            _ => None,
        }
    }

    /// 解析后的输入输出签名：作者声明优先，其次目录，最后内建控制节点签名。
    pub fn resolved_signature(&self, catalog: &dyn CapabilityCatalog) -> Option<NodeSignature> {
        match &self.kind {
            NodeKind::Capability {
                capability,
                signature,
                ..
            } => {
                if let Some(declared) = signature {
                    return Some(declared.clone());
                }
                catalog
                    .resolve(&capability.capability, capability.major)
                    .map(|sig| NodeSignature::new(sig.request, sig.response))
            }
            NodeKind::Branch { .. } => Some(NodeSignature::new(
                PortType::record_unchecked(vec![RecordField::new("condition", PortType::bool_())]),
                PortType::record_unchecked(vec![
                    RecordField::new("then", PortType::bool_()),
                    RecordField::new("else", PortType::bool_()),
                ]),
            )),
            NodeKind::Compare { .. } => Some(NodeSignature::new(
                PortType::record_unchecked(vec![
                    RecordField::new("left", PortType::json()),
                    RecordField::optional("right", PortType::json()),
                ]),
                PortType::record_unchecked(vec![RecordField::new("result", PortType::bool_())]),
            )),
            NodeKind::Map {
                body_capability,
                body_signature,
                ..
            } => {
                let item_type = match body_signature {
                    Some(declared) => declared.response.clone(),
                    None => catalog
                        .resolve(&body_capability.capability, body_capability.major)
                        .map(|sig| sig.response)
                        .unwrap_or_else(PortType::json),
                };
                Some(NodeSignature::new(
                    PortType::record_unchecked(vec![RecordField::new(
                        "over",
                        PortType::list(PortType::json()),
                    )]),
                    PortType::record_unchecked(vec![
                        RecordField::new("items", PortType::list(item_type)),
                        RecordField::new("count", PortType::u64_()),
                    ]),
                ))
            }
            NodeKind::Select { ty, .. } => {
                let value_type = match ty {
                    Some(explicit) => explicit.clone(),
                    None => PortType::json(),
                };
                Some(NodeSignature::new(
                    PortType::record_unchecked(vec![
                        RecordField::new("condition", PortType::bool_()),
                        RecordField::new("if_true", PortType::json()),
                        RecordField::new("if_false", PortType::json()),
                    ]),
                    PortType::record_unchecked(vec![RecordField::new("value", value_type)]),
                ))
            }
            NodeKind::Constant { value, ty } => {
                let value_type = match ty {
                    Some(explicit) => explicit.clone(),
                    None => PortType::infer(value),
                };
                Some(NodeSignature::new(
                    PortType::unit(),
                    PortType::record_unchecked(vec![RecordField::new("value", value_type)]),
                ))
            }
            NodeKind::Approval { .. } => Some(NodeSignature::new(
                PortType::unit(),
                PortType::record_unchecked(vec![RecordField::new("approved", PortType::bool_())]),
            )),
        }
    }

    /// 展平成统一的「端口绑定」视图：控制节点的内联字段在这里变成固定端口名的绑定。
    /// 引擎与校验只依赖这个视图，不必为每种节点写一套取值逻辑。
    pub fn flattened_bindings(&self) -> Vec<PortBinding> {
        match &self.kind {
            NodeKind::Capability { bindings, .. } => bindings.clone(),
            NodeKind::Branch { condition } => {
                vec![PortBinding::new("condition", condition.clone())]
            }
            NodeKind::Compare { left, right, .. } => {
                let mut out = vec![PortBinding::new("left", left.clone())];
                if let Some(right) = right {
                    out.push(PortBinding::new("right", right.clone()));
                }
                out
            }
            NodeKind::Map { over, .. } => vec![PortBinding::new("over", over.clone())],
            NodeKind::Select {
                condition,
                if_true,
                if_false,
                ..
            } => vec![
                PortBinding::new("condition", condition.clone()),
                PortBinding::new("if_true", if_true.clone()),
                PortBinding::new("if_false", if_false.clone()),
            ],
            NodeKind::Constant { .. } => Vec::new(),
            NodeKind::Approval { .. } => Vec::new(),
        }
    }

    /// 条件激活带来的控制依赖（when 里的静态引用）。
    pub fn control_refs(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        if let Some(Source::Ref { node, port }) = &self.when_ {
            out.push((node.clone(), port.clone()));
        }
        out
    }

    /// 文本模板里对上游端口的引用（隐含的先后依赖）。
    pub fn template_refs(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for binding in self.flattened_bindings() {
            if let Source::Template { template } = &binding.source {
                for placeholder in crate::text::template_placeholders(template) {
                    let trimmed = placeholder.trim();
                    if trimmed.starts_with("input.") || trimmed.starts_with("var.") {
                        continue;
                    }
                    if let Some((node, port)) = trimmed.split_once('.') {
                        if node.is_empty() || port.is_empty() {
                            continue;
                        }
                        let key = (node.to_string(), port.to_string());
                        if !out.contains(&key) {
                            out.push(key);
                        }
                    }
                }
            }
        }
        out
    }

    pub fn input_type(&self, port: &str, catalog: &dyn CapabilityCatalog) -> Option<PortType> {
        self.resolved_signature(catalog)
            .and_then(|signature| signature.request_port(port))
    }

    pub fn output_type(&self, port: &str, catalog: &dyn CapabilityCatalog) -> Option<PortType> {
        self.resolved_signature(catalog)
            .and_then(|signature| signature.response_port(port))
    }

    /// 节点产出数据的端口名列表。
    pub fn output_ports(&self, catalog: &dyn CapabilityCatalog) -> Vec<String> {
        self.resolved_signature(catalog)
            .map(|signature| {
                signature
                    .response_fields()
                    .iter()
                    .map(|field| field.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// 图
// ---------------------------------------------------------------------------

/// 数据边：from 节点的 from_port 输出流入 to 节点的 to_port 输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    pub id: String,
    pub from_node: String,
    pub from_port: String,
    pub to_node: String,
    pub to_port: String,
}

impl Edge {
    pub fn new(
        id: impl Into<String>,
        from_node: impl Into<String>,
        from_port: impl Into<String>,
        to_node: impl Into<String>,
        to_port: impl Into<String>,
    ) -> Self {
        Edge {
            id: id.into(),
            from_node: from_node.into(),
            from_port: from_port.into(),
            to_node: to_node.into(),
            to_port: to_port.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct InputDecl {
    pub name: String,
    pub ty: PortType,
    pub required: bool,
    pub default: Option<JsonValue>,
    pub description: Option<String>,
}

impl InputDecl {
    pub fn new(name: impl Into<String>, ty: PortType) -> Self {
        InputDecl {
            name: name.into(),
            ty,
            required: true,
            default: None,
            description: None,
        }
    }

    pub fn optional(name: impl Into<String>, ty: PortType) -> Self {
        let mut decl = InputDecl::new(name, ty);
        decl.required = false;
        decl
    }

    pub fn with_default(mut self, value: JsonValue) -> Self {
        self.default = Some(value);
        self
    }

    /// 标记为非必填（有默认值的输入通常这样用）。
    pub fn into_optional(mut self) -> Self {
        self.required = false;
        self
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VariableDecl {
    pub name: String,
    pub ty: PortType,
    pub initial: JsonValue,
    pub description: Option<String>,
}

impl VariableDecl {
    pub fn new(name: impl Into<String>, ty: PortType, initial: JsonValue) -> Self {
        VariableDecl {
            name: name.into(),
            ty,
            initial,
            description: None,
        }
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputDecl {
    pub name: String,
    pub ty: PortType,
    pub from_node: String,
    pub from_port: String,
    pub description: Option<String>,
}

impl OutputDecl {
    pub fn new(
        name: impl Into<String>,
        ty: PortType,
        from_node: impl Into<String>,
        from_port: impl Into<String>,
    ) -> Self {
        OutputDecl {
            name: name.into(),
            ty,
            from_node: from_node.into(),
            from_port: from_port.into(),
            description: None,
        }
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// 保存的选择策略（pandecta/08 §5）。实际绑定在每次运行的记录里。
#[derive(Debug, Clone, PartialEq)]
pub struct BindingDecl {
    pub capability: CapabilityRef,
    pub policy: BindingPolicy,
    pub provider_id: Option<String>,
    pub provider_version: Option<String>,
    pub device_id: Option<String>,
    /// 绑定时核验过的契约摘要。
    pub contract_digest: Option<String>,
    /// 草稿被用户确认后冻结：此后不允许自动重绑。
    pub frozen: bool,
}

impl BindingDecl {
    pub fn new(capability: CapabilityRef, policy: BindingPolicy) -> Self {
        BindingDecl {
            capability,
            policy,
            provider_id: None,
            provider_version: None,
            device_id: None,
            contract_digest: None,
            frozen: false,
        }
    }

    pub fn pinned(capability: CapabilityRef) -> Self {
        BindingDecl::new(capability, BindingPolicy::Pinned)
    }

    pub fn with_provider(
        mut self,
        provider_id: impl Into<String>,
        version: impl Into<String>,
    ) -> Self {
        self.provider_id = Some(provider_id.into());
        self.provider_version = Some(version.into());
        self
    }

    pub fn with_device(mut self, device_id: impl Into<String>) -> Self {
        self.device_id = Some(device_id.into());
        self
    }

    pub fn with_contract_digest(mut self, digest: impl Into<String>) -> Self {
        self.contract_digest = Some(digest.into());
        self
    }
}

/// 运行策略（整图级）。节点级 timeout / retry / onError 覆盖不到的部分放这里。
#[derive(Debug, Clone, PartialEq)]
pub struct RunPolicy {
    pub max_duration_ms: Option<u64>,
    /// 声明的并行度上限。当前引擎是确定性串行执行器（不拥有线程与定时器），
    /// 该值供 Node 排期与蓝图展示使用，也在校验里检查合法性。
    pub max_concurrency: u32,
    pub on_node_error: OnError,
    pub budget: Budget,
}

impl Default for RunPolicy {
    fn default() -> Self {
        RunPolicy {
            max_duration_ms: None,
            max_concurrency: 1,
            on_node_error: OnError::Fail,
            budget: Budget::unlimited(),
        }
    }
}

/// 图的来源：谁/什么生成了它（Trace 提取、Agent 撰写、人工绘制）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    pub origin: String,
    pub trace_id: Option<String>,
    pub run_id: Option<String>,
    pub session_id: Option<String>,
    pub created_at: Option<String>,
}

impl Provenance {
    pub fn new(origin: impl Into<String>) -> Self {
        Provenance {
            origin: origin.into(),
            trace_id: None,
            run_id: None,
            session_id: None,
            created_at: None,
        }
    }

    pub fn from_trace(trace_id: impl Into<String>, run_id: impl Into<String>) -> Self {
        Provenance {
            origin: "trace".to_string(),
            trace_id: Some(trace_id.into()),
            run_id: Some(run_id.into()),
            session_id: None,
            created_at: None,
        }
    }
}

/// Workflow IR。
#[derive(Debug, Clone, PartialEq)]
pub struct Workflow {
    pub schema: String,
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub revision: u32,
    pub inputs: Vec<InputDecl>,
    pub variables: Vec<VariableDecl>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub outputs: Vec<OutputDecl>,
    pub policy: RunPolicy,
    pub bindings: Vec<BindingDecl>,
    pub provenance: Option<Provenance>,
}

impl Workflow {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Workflow {
            schema: WORKFLOW_SCHEMA.to_string(),
            id: id.into(),
            title: title.into(),
            description: None,
            revision: 1,
            inputs: Vec::new(),
            variables: Vec::new(),
            nodes: Vec::new(),
            edges: Vec::new(),
            outputs: Vec::new(),
            policy: RunPolicy::default(),
            bindings: Vec::new(),
            provenance: None,
        }
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn with_input(mut self, input: InputDecl) -> Self {
        self.inputs.push(input);
        self
    }

    pub fn with_variable(mut self, variable: VariableDecl) -> Self {
        self.variables.push(variable);
        self
    }

    pub fn with_node(mut self, node: Node) -> Self {
        self.nodes.push(node);
        self
    }

    pub fn with_edge(mut self, edge: Edge) -> Self {
        self.edges.push(edge);
        self
    }

    pub fn with_output(mut self, output: OutputDecl) -> Self {
        self.outputs.push(output);
        self
    }

    pub fn with_policy(mut self, policy: RunPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_binding(mut self, binding: BindingDecl) -> Self {
        self.bindings.push(binding);
        self
    }

    pub fn with_provenance(mut self, provenance: Provenance) -> Self {
        self.provenance = Some(provenance);
        self
    }

    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|node| node.id == id)
    }

    pub fn input(&self, name: &str) -> Option<&InputDecl> {
        self.inputs.iter().find(|input| input.name == name)
    }

    pub fn variable(&self, name: &str) -> Option<&VariableDecl> {
        self.variables.iter().find(|variable| variable.name == name)
    }

    pub fn binding(&self, capability: &CapabilityRef) -> Option<&BindingDecl> {
        self.bindings
            .iter()
            .find(|binding| &binding.capability == capability)
    }

    pub fn incoming_edges(&self, node_id: &str) -> Vec<&Edge> {
        self.edges
            .iter()
            .filter(|edge| edge.to_node == node_id)
            .collect()
    }

    pub fn outgoing_edges(&self, node_id: &str) -> Vec<&Edge> {
        self.edges
            .iter()
            .filter(|edge| edge.from_node == node_id)
            .collect()
    }

    /// 补全并规范化数据边，返回新增条数。
    ///
    /// 规则（幂等，可反复调用）：
    /// 1. 去掉完全重复的边；
    /// 2. 为每个 Source::Ref 绑定补一条边（to_port = 绑定端口）；
    /// 3. 同一个输入端口只保留一条边（先到先得，与声明顺序一致）；
    /// 4. 补齐缺失的边 id。
    pub fn normalize(&mut self) -> usize {
        let mut edges: Vec<Edge> = Vec::new();
        let mut seen: Vec<(String, String, String, String)> = Vec::new();
        for edge in self.edges.drain(..) {
            let key = (
                edge.from_node.clone(),
                edge.from_port.clone(),
                edge.to_node.clone(),
                edge.to_port.clone(),
            );
            if seen.iter().any(|existing| existing == &key) {
                continue;
            }
            seen.push(key);
            edges.push(edge);
        }

        let mut added = 0usize;
        for node in self.nodes.iter() {
            for binding in node.flattened_bindings() {
                if let Source::Ref {
                    node: from_node,
                    port: from_port,
                } = &binding.source
                {
                    let key = (
                        from_node.clone(),
                        from_port.clone(),
                        node.id.clone(),
                        binding.port.clone(),
                    );
                    if seen.iter().any(|existing| existing == &key) {
                        continue;
                    }
                    seen.push(key);
                    edges.push(Edge::new(
                        String::new(),
                        from_node.clone(),
                        from_port.clone(),
                        node.id.clone(),
                        binding.port.clone(),
                    ));
                    added += 1;
                }
            }
        }

        for node in self.nodes.iter() {
            for (from_node, from_port) in node.control_refs() {
                if !self.nodes.iter().any(|existing| existing.id == from_node) {
                    continue;
                }
                let key = (
                    from_node.clone(),
                    from_port.clone(),
                    node.id.clone(),
                    WHEN_PORT.to_string(),
                );
                if seen.iter().any(|existing| existing == &key) {
                    continue;
                }
                seen.push(key);
                edges.push(Edge::new(
                    String::new(),
                    from_node,
                    from_port,
                    node.id.clone(),
                    WHEN_PORT,
                ));
                added += 1;
            }
        }

        for node in self.nodes.iter() {
            for (from_node, from_port) in node.template_refs() {
                if !self.nodes.iter().any(|existing| existing.id == from_node) {
                    continue;
                }
                let key = (
                    from_node.clone(),
                    from_port.clone(),
                    node.id.clone(),
                    DEP_PORT.to_string(),
                );
                if seen.iter().any(|existing| existing == &key) {
                    continue;
                }
                seen.push(key);
                edges.push(Edge::new(
                    String::new(),
                    from_node,
                    from_port,
                    node.id.clone(),
                    DEP_PORT,
                ));
                added += 1;
            }
        }

        let mut used_inputs: Vec<(String, String)> = Vec::new();
        let mut used_control: Vec<(String, String, String, String)> = Vec::new();
        let mut deduped: Vec<Edge> = Vec::new();
        for edge in edges {
            if edge.to_port == WHEN_PORT || edge.to_port == DEP_PORT {
                let key = (
                    edge.from_node.clone(),
                    edge.from_port.clone(),
                    edge.to_node.clone(),
                    edge.to_port.clone(),
                );
                if used_control.iter().any(|existing| existing == &key) {
                    continue;
                }
                used_control.push(key);
                deduped.push(edge);
                continue;
            }
            let key = (edge.to_node.clone(), edge.to_port.clone());
            if used_inputs.iter().any(|existing| existing == &key) {
                continue;
            }
            used_inputs.push(key);
            deduped.push(edge);
        }

        for (index, edge) in deduped.iter_mut().enumerate() {
            if edge.id.trim().is_empty() {
                edge.id = format!("e{}", index + 1);
            }
        }

        self.edges = deduped;
        added
    }

    /// 图的输出端口类型（供上游/下游类型检查使用）。
    pub fn output_type(
        &self,
        node_id: &str,
        port: &str,
        catalog: &dyn CapabilityCatalog,
    ) -> Option<PortType> {
        self.node(node_id)
            .and_then(|node| node.output_type(port, catalog))
    }

    /// 引用到的全部能力契约（去重，保持出现顺序）。
    pub fn capability_refs(&self) -> Vec<CapabilityRef> {
        let mut out: Vec<CapabilityRef> = Vec::new();
        for node in self.nodes.iter() {
            if let Some(capability) = node.capability_ref() {
                if !out.iter().any(|existing| existing == capability) {
                    out.push(capability.clone());
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_ref_parses_major() {
        let parsed = CapabilityRef::parse("kitx.system.info@1").expect("valid");
        assert_eq!(parsed.capability, "kitx.system.info");
        assert_eq!(parsed.major, 1);
        assert_eq!(parsed.key(), "kitx.system.info@1");
        assert!(CapabilityRef::parse("kitx.system.info").is_err());
        assert!(CapabilityRef::parse("kitx.system.info@0").is_err());
        assert!(CapabilityRef::parse("@1").is_err());
    }

    #[test]
    fn normalize_derives_edges_from_refs_and_is_idempotent() {
        let mut workflow = Workflow::new("wf-demo", "demo")
            .with_node(Node::capability(
                "n1",
                CapabilityRef::new("kitx.system.info", 1),
            ))
            .with_node(
                Node::capability("n2", CapabilityRef::new("kitx.example.greet", 1))
                    .with_binding("name", Source::reference("n1", "os")),
            );
        assert_eq!(workflow.normalize(), 1);
        assert_eq!(workflow.edges.len(), 1);
        assert_eq!(workflow.edges[0].to_port, "name");
        assert_eq!(workflow.normalize(), 0);
        assert_eq!(workflow.edges.len(), 1);
    }

    #[test]
    fn branch_exposes_exclusive_boolean_ports() {
        let node = Node::branch("b1", Source::reference("c1", "result"));
        let signature = node
            .resolved_signature(&crate::ports::StaticCatalog::new())
            .expect("builtin signature");
        assert_eq!(signature.response_fields().len(), 2);
        assert_eq!(node.flattened_bindings().len(), 1);
        assert_eq!(node.flattened_bindings()[0].port, "condition");
    }
}

impl Default for Workflow {
    fn default() -> Self {
        Workflow::new("workflow", "untitled")
    }
}
