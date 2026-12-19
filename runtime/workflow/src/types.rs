//! 端口值类型：复用 M1 KTM 类型表达式，并补一个 Workflow 扩展 `unit`。
//!
//! 为什么不用第二套类型系统：能力契约的 request/response 已经是 KTM 类型表达式
//! （pandecta/08 §4 的机器可读 Standard），Workflow 连线的类型检查必须与契约同源，
//! 否则会出现「契约说 UInt32、图说 Int32」这类无法归责的偏差。
//!
//! 与 KTM 的唯一差异：workflow 的端口可以是 `{"kind":"unit"}`（无数据）。KTM 没有
//! Unit 关键字（record 至少 1 个字段），而 branch / approval 这类节点确实不产出数据。
//! unit 只在 workflow IR 内部使用：映射到能力输入输出时不得出现 unit。

use kitx_standard::json::JsonValue;
use kitx_standard::types;

use crate::error::IrError;
use crate::json_util::{get_str, Obj};

/// KTM 允许的原始类型名（与 sdk/rust/src/types.rs 的 PRIMITIVES 一致）。
pub const PRIMITIVES: &[&str] = &[
    "Bool", "Int32", "Int64", "UInt32", "UInt64", "Float32", "Float64", "Decimal", "String",
    "Bytes", "DateTime", "Duration", "Uuid", "Url", "FsPath", "Json",
];

/// 端口类型 = KTM 类型表达式（或 workflow 的 unit）。
#[derive(Debug, Clone, PartialEq)]
pub struct PortType {
    ktm: JsonValue,
}

/// record 的一个字段。required=false 的字段其类型必须是 optional（KTM 约束）。
#[derive(Debug, Clone, PartialEq)]
pub struct RecordField {
    pub name: String,
    pub ty: PortType,
    pub required: bool,
}

impl RecordField {
    pub fn new(name: impl Into<String>, ty: PortType) -> Self {
        RecordField {
            name: name.into(),
            ty,
            required: true,
        }
    }

    pub fn optional(name: impl Into<String>, ty: PortType) -> Self {
        RecordField {
            name: name.into(),
            ty: PortType::optional(ty),
            required: false,
        }
    }
}

fn primitive_ktm(name: &str) -> JsonValue {
    Obj::new()
        .str("kind", "primitive")
        .str("name", name)
        .build()
}

fn validate_ktm(ktm: &JsonValue) -> Result<(), IrError> {
    if ktm.as_object().is_none() {
        return Err(IrError::new(
            "type.invalid",
            "type expression must be an object",
        ));
    }
    if get_str(ktm, "kind").as_deref() == Some("unit") {
        if let Some(pairs) = ktm.as_object() {
            for (key, _) in pairs.iter() {
                if key != "kind" && key != "description" {
                    return Err(IrError::new(
                        "type.invalid",
                        format!("unit type does not allow field {}", key),
                    ));
                }
            }
        }
        return Ok(());
    }
    types::validate_type_expr(ktm).map_err(|e| IrError::new("type.invalid", e.to_string()))
}

impl PortType {
    pub fn from_ktm(ktm: JsonValue) -> Result<Self, IrError> {
        validate_ktm(&ktm)?;
        Ok(PortType { ktm })
    }

    /// 已由本模块保证合法的表达式（构造内建签名时使用）。
    pub(crate) fn trusted(ktm: JsonValue) -> Self {
        PortType { ktm }
    }

    pub fn unit() -> Self {
        PortType {
            ktm: Obj::new().str("kind", "unit").build(),
        }
    }

    pub fn json() -> Self {
        PortType {
            ktm: Obj::new().str("kind", "json").build(),
        }
    }

    pub fn primitive(name: &str) -> Result<Self, IrError> {
        if !PRIMITIVES.contains(&name) {
            return Err(IrError::new(
                "type.invalid",
                format!("unknown primitive type {}", name),
            ));
        }
        Ok(PortType::trusted(primitive_ktm(name)))
    }

    pub fn string() -> Self {
        PortType::trusted(primitive_ktm("String"))
    }
    pub fn bool_() -> Self {
        PortType::trusted(primitive_ktm("Bool"))
    }
    pub fn i64_() -> Self {
        PortType::trusted(primitive_ktm("Int64"))
    }
    pub fn u32_() -> Self {
        PortType::trusted(primitive_ktm("UInt32"))
    }
    pub fn u64_() -> Self {
        PortType::trusted(primitive_ktm("UInt64"))
    }
    pub fn f64_() -> Self {
        PortType::trusted(primitive_ktm("Float64"))
    }
    pub fn bytes_() -> Self {
        PortType::trusted(primitive_ktm("Bytes"))
    }
    pub fn datetime() -> Self {
        PortType::trusted(primitive_ktm("DateTime"))
    }
    pub fn duration() -> Self {
        PortType::trusted(primitive_ktm("Duration"))
    }
    pub fn uuid_() -> Self {
        PortType::trusted(primitive_ktm("Uuid"))
    }
    pub fn fs_path() -> Self {
        PortType::trusted(primitive_ktm("FsPath"))
    }
    pub fn url() -> Self {
        PortType::trusted(primitive_ktm("Url"))
    }

    pub fn list(items: PortType) -> Self {
        PortType::trusted(
            Obj::new()
                .str("kind", "list")
                .value("items", items.into_ktm())
                .build(),
        )
    }

    /// 包一层 optional；已是 optional 时原样返回（KTM 不允许嵌套 optional）。
    pub fn optional(inner: PortType) -> Self {
        if inner.is_optional() {
            return inner;
        }
        PortType::trusted(
            Obj::new()
                .str("kind", "optional")
                .value("inner", inner.into_ktm())
                .build(),
        )
    }

    pub fn record(fields: Vec<RecordField>) -> Result<Self, IrError> {
        let ty = Self::record_unchecked(fields);
        validate_ktm(&ty.ktm)?;
        Ok(ty)
    }

    pub(crate) fn record_unchecked(fields: Vec<RecordField>) -> Self {
        let items: Vec<JsonValue> = fields
            .iter()
            .map(|f| {
                Obj::new()
                    .str("name", f.name.clone())
                    .bool("required", f.required)
                    .value("type", f.ty.as_ktm().clone())
                    .build()
            })
            .collect();
        PortType::trusted(
            Obj::new()
                .str("kind", "record")
                .bool("closed", true)
                .value("fields", JsonValue::Array(items))
                .build(),
        )
    }

    pub fn enum_of(values: &[&str]) -> Result<Self, IrError> {
        if values.is_empty() {
            return Err(IrError::new(
                "type.invalid",
                "enum requires at least one value",
            ));
        }
        let ty = PortType::trusted(
            Obj::new()
                .str("kind", "enum")
                .value(
                    "values",
                    JsonValue::Array(
                        values
                            .iter()
                            .map(|v| JsonValue::String((*v).to_string()))
                            .collect(),
                    ),
                )
                .build(),
        );
        validate_ktm(&ty.ktm)?;
        Ok(ty)
    }

    pub fn resource_ref(media_type: Option<&str>) -> Self {
        let constraints = media_type.map(|m| Obj::new().str("mediaType", m).build());
        PortType::trusted(
            Obj::new()
                .str("kind", "resourceRef")
                .opt_value("constraints", constraints)
                .build(),
        )
    }

    pub fn as_ktm(&self) -> &JsonValue {
        &self.ktm
    }

    pub fn into_ktm(self) -> JsonValue {
        self.ktm
    }

    pub fn to_json(&self) -> JsonValue {
        self.ktm.clone()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        PortType::from_ktm(value.clone())
    }

    pub fn kind(&self) -> String {
        get_str(&self.ktm, "kind").unwrap_or_default()
    }

    pub fn is_unit(&self) -> bool {
        self.kind() == "unit"
    }

    pub fn is_json(&self) -> bool {
        self.kind() == "json"
    }

    pub fn is_optional(&self) -> bool {
        self.kind() == "optional"
    }

    pub fn is_record(&self) -> bool {
        self.kind() == "record"
    }

    pub fn optional_inner(&self) -> Option<PortType> {
        if !self.is_optional() {
            return None;
        }
        self.ktm
            .lookup("inner")
            .map(|v| PortType::trusted(v.clone()))
    }

    pub fn list_items(&self) -> Option<PortType> {
        if self.kind() != "list" {
            return None;
        }
        self.ktm
            .lookup("items")
            .map(|v| PortType::trusted(v.clone()))
    }

    pub fn map_values(&self) -> Option<PortType> {
        if self.kind() != "map" {
            return None;
        }
        self.ktm
            .lookup("values")
            .map(|v| PortType::trusted(v.clone()))
    }

    /// record 的字段列表（非 record 返回空）。
    pub fn record_fields(&self) -> Vec<RecordField> {
        let mut out = Vec::new();
        if !self.is_record() {
            return out;
        }
        if let Some(items) = self.ktm.lookup("fields").and_then(|v| v.as_array()) {
            for field in items.iter() {
                let name = get_str(field, "name").unwrap_or_default();
                let required = field
                    .lookup("required")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                if let Some(ty) = field.lookup("type") {
                    out.push(RecordField {
                        name,
                        ty: PortType::trusted(ty.clone()),
                        required,
                    });
                }
            }
        }
        out
    }

    pub fn record_field(&self, name: &str) -> Option<RecordField> {
        self.record_fields().into_iter().find(|f| f.name == name)
    }

    /// 人类可读的类型名，用于校验报告与 UI。
    pub fn describe(&self) -> String {
        match self.kind().as_str() {
            "unit" => "Unit".to_string(),
            "json" => "Json".to_string(),
            "primitive" => get_str(&self.ktm, "name").unwrap_or_else(|| "Primitive".to_string()),
            "list" => match self.list_items() {
                Some(inner) => format!("List<{}>", inner.describe()),
                None => "List<?>".to_string(),
            },
            "map" => match self.map_values() {
                Some(inner) => format!("Map<String, {}>", inner.describe()),
                None => "Map<String, ?>".to_string(),
            },
            "optional" => match self.optional_inner() {
                Some(inner) => format!("Optional<{}>", inner.describe()),
                None => "Optional<?>".to_string(),
            },
            "record" => {
                let fields = self.record_fields();
                let names: Vec<String> = fields
                    .iter()
                    .map(|f| format!("{}: {}", f.name, f.ty.describe()))
                    .collect();
                format!("Record{{ {} }}", names.join(", "))
            }
            "enum" => {
                let values: Vec<String> = match self.ktm.lookup("values").and_then(|v| v.as_array())
                {
                    Some(items) => items
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect(),
                    None => Vec::new(),
                };
                format!("Enum[{}]", values.join("|"))
            }
            "resourceRef" => "ResourceRef".to_string(),
            "ref" => get_str(&self.ktm, "name").unwrap_or_else(|| "Ref".to_string()),
            other => other.to_string(),
        }
    }

    /// 值是否符合本类型。Unit 只接受 JSON null；Json 接受任意值；其余委托 KTM 校验。
    pub fn check_value(&self, value: &JsonValue) -> Result<(), String> {
        if self.is_json() {
            return Ok(());
        }
        if self.is_unit() {
            return if value.is_null() {
                Ok(())
            } else {
                Err(format!("expected Unit (null), got {}", value.type_name()))
            };
        }
        types::validate_value_root(&self.ktm, value).map_err(|e| e.to_string())
    }

    /// self 能否接收 from 的值（赋值兼容）。
    ///
    /// 允许的放宽：
    /// - Json 接受一切（用于尚未收敛类型的接线与 agent 节点）。
    /// - T 可赋给 Optional<T>。
    /// - List<Json> / Map<String, Json> 接受任意元素类型的同形状容器。
    ///
    /// 不允许隐式数值/字符串转换：类型不匹配必须显式插入转换能力节点（pandecta 01 §3.1）。
    pub fn accepts(&self, from: &PortType) -> bool {
        if self.is_json() {
            return true;
        }
        if self.ktm == from.ktm {
            return true;
        }
        // 同一原始类型：声明端不带约束时，可接收来源端带更窄约束的值。
        // 例：导入的真实 RunRecord 输出 schema 保留契约束（UInt32 minimum/maximum）；
        // harness draft pin 只能记 "UInt32"，导出为无约束 primitive。两者仍是同一类型，
        // 这不是隐式数值转换；反向（声明端更窄、来源端无约束）仍拒绝。
        if self.ktm.lookup("kind").and_then(JsonValue::as_str) == Some("primitive")
            && from.ktm.lookup("kind").and_then(JsonValue::as_str) == Some("primitive")
            && self.ktm.lookup("name") == from.ktm.lookup("name")
            && self.ktm.lookup("constraints").is_none()
        {
            return true;
        }
        if self.is_unit() {
            return from.is_unit();
        }
        if let Some(inner) = self.optional_inner() {
            return inner.accepts(from);
        }
        if let (Some(mine), Some(theirs)) = (self.list_items(), from.list_items()) {
            return mine.accepts(&theirs);
        }
        if let (Some(mine), Some(theirs)) = (self.map_values(), from.map_values()) {
            return mine.accepts(&theirs);
        }
        false
    }

    /// 从 JSON 字面量保守推断类型（Constant 节点与草稿提取使用）。
    pub fn infer(value: &JsonValue) -> Self {
        match value {
            JsonValue::Null => PortType::unit(),
            JsonValue::Bool(_) => PortType::bool_(),
            JsonValue::Number(n) => {
                if n.is_integer_form() {
                    PortType::i64_()
                } else {
                    PortType::f64_()
                }
            }
            JsonValue::String(_) => PortType::string(),
            JsonValue::Array(items) => match items.first() {
                Some(first) => PortType::list(PortType::infer(first)),
                None => PortType::list(PortType::json()),
            },
            JsonValue::Object(_) => PortType::json(),
        }
    }
}

/// 赋值兼容的便捷形式：from 的值能否进入 to 端口。
pub fn assignable(from: &PortType, to: &PortType) -> bool {
    to.accepts(from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_is_only_assignable_to_unit() {
        let unit = PortType::unit();
        let string = PortType::string();
        assert!(unit.accepts(&unit));
        assert!(!unit.accepts(&string));
        assert!(!string.accepts(&unit));
        assert!(unit.check_value(&JsonValue::Null).is_ok());
        assert!(unit.check_value(&JsonValue::Bool(true)).is_err());
    }

    #[test]
    fn optional_widens_but_does_not_narrow() {
        let optional = PortType::optional(PortType::string());
        let string = PortType::string();
        assert!(optional.accepts(&string));
        assert!(!string.accepts(&optional));
        // 双层 optional 会被折叠
        let twice = PortType::optional(optional.clone());
        assert_eq!(twice, optional);
    }

    #[test]
    fn list_of_json_accepts_any_element_type() {
        let any_list = PortType::list(PortType::json());
        let string_list = PortType::list(PortType::string());
        assert!(any_list.accepts(&string_list));
        assert!(!string_list.accepts(&any_list));
    }

    #[test]
    fn record_types_compare_structurally() {
        let ty = PortType::record(vec![
            RecordField::new("width", PortType::u32_()),
            RecordField::optional("height", PortType::u32_()),
        ])
        .expect("valid record");
        let again = PortType::from_ktm(ty.to_json()).expect("round trip");
        assert_eq!(ty, again);
        assert_eq!(ty.record_fields().len(), 2);
        assert!(!ty.record_fields()[1].required);
    }

    #[test]
    fn rejects_reserved_ktm_kinds() {
        let stream = JsonValue::Object(vec![(
            "kind".to_string(),
            JsonValue::String("stream".to_string()),
        )]);
        assert!(PortType::from_ktm(stream).is_err());
    }

    /// 带数值约束的 UInt32（minimum..=maximum）——KTM primitive + constraints。
    fn constrained_u32(minimum: u64, maximum: u64) -> PortType {
        PortType::from_ktm(
            Obj::new()
                .str("kind", "primitive")
                .str("name", "UInt32")
                .value(
                    "constraints",
                    Obj::new()
                        .u64("minimum", minimum)
                        .u64("maximum", maximum)
                        .build(),
                )
                .build(),
        )
        .expect("带约束的 UInt32 是合法 KTM")
    }

    #[test]
    fn unconstrained_primitive_target_accepts_constrained_source() {
        // 正向：目标端无 constraints 的 primitive，可接同 name 的带约束来源（KTM 子类型放宽）。
        let target = PortType::u32_();
        let source = constrained_u32(1, 65535);
        assert!(target.accepts(&source));
        assert!(assignable(&source, &target));
        // 更窄的约束同样接受（规则只比 primitive 名，不计算区间包含）。
        assert!(target.accepts(&constrained_u32(7, 9)));

        // 反向：目标带约束、来源无约束 → 拒绝。
        assert!(!source.accepts(&target));
        // 目标带更宽约束、来源带更窄约束 → 也**不**放宽（有约束就按 KTM 全等比较）。
        assert!(!source.accepts(&constrained_u32(7, 9)));
        // 同约束（KTM 全等）本来就有 → 接受。
        assert!(source.accepts(&constrained_u32(1, 65535)));
    }

    #[test]
    fn unconstrained_primitive_target_accepts_constrained_string_source() {
        let constrained_string = PortType::from_ktm(
            Obj::new()
                .str("kind", "primitive")
                .str("name", "String")
                .value(
                    "constraints",
                    Obj::new().u64("minLength", 3).u64("maxLength", 32).build(),
                )
                .build(),
        )
        .expect("带长度约束的 String 是合法 KTM");
        assert!(PortType::string().accepts(&constrained_string));
        assert!(!constrained_string.accepts(&PortType::string()));
    }

    #[test]
    fn primitive_relaxation_does_not_leak_across_names_or_optional() {
        // 不同 primitive 名：不放宽（不做数值/字符串转换）。
        assert!(!PortType::string().accepts(&constrained_u32(1, 10)));
        assert!(!PortType::u64_().accepts(&constrained_u32(1, 10)));
        // 无约束 primitive 不接受 optional 来源（null 不该混进来）。
        assert!(!PortType::u32_().accepts(&PortType::optional(constrained_u32(1, 10))));
        // 目标 optional<无约束> 仍按 inner 判定 → 接受窄来源；
        assert!(PortType::optional(PortType::u32_()).accepts(&constrained_u32(1, 10)));
        // 目标 optional<带约束> 反而拒绝无约束来源。
        assert!(!PortType::optional(constrained_u32(1, 10)).accepts(&PortType::u32_()));
    }
}
