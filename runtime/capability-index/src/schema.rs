//! Capability Contract 的 KTM 类型 → AI tool JSON Schema。
//!
//! 映射策略（对应 08 §4“从同一来源生成 AI Tool Schema”）：
//! - 输出 JSON Schema 2020-12 的可用子集；不引入第二个 schema 事实源，纯由契约生成；
//! - 不输出 null：KitX 的可选性表示“可缺席”，用 JSON Schema 的非 required 字段表达；
//! - closed record → additionalProperties:false；open record → true（同时 closed_world=false）；
//! - 命名类型无递归时内联；递归（KTM 允许经 optional/ResourceRef 的自引用）放 $defs/$ref；
//! - union 是判别联合的平铺 record，用 oneOf + tag 字段的 enum 表达；
//! - Int64/UInt64/Decimal/Duration/DateTime 等保留 KitX 线形状（字符串/对象），不向 LLM
//!   伪装成任意 JSON number/string；约束尽量映射为标准关键字，无法精确映射的放在 description。
//!
//! 这是“给模型看的参数 schema”，不是服务端校验器：真正输入校验仍走 KTM validate_value。

use std::collections::{BTreeMap, BTreeSet};

use kitx_standard::json::{JsonValue, Number};

use crate::error::SchemaError;
use crate::model::FieldBrief;

const MAX_SCHEMA_DEPTH: usize = 48;

/// 输入/输出两份 schema 与 closed_world（仅针对输入 schema 的工具参数含义）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SchemaBundle {
    pub input_schema: JsonValue,
    pub output_schema: JsonValue,
    pub closed_world: bool,
}

/// 为一份 **已经 validate_contract_document 通过** 的契约生成输入/输出 schema。
pub(crate) fn build_schema_bundle(doc: &JsonValue) -> Result<SchemaBundle, SchemaError> {
    let mut named: BTreeMap<String, JsonValue> = BTreeMap::new();
    if let Some(types) = doc.lookup("types").and_then(JsonValue::as_array) {
        for item in types {
            let name = item
                .lookup("name")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| {
                    SchemaError::MalformedType("types[] entry lacks name".to_string())
                })?;
            let ty = item.lookup("type").cloned().ok_or_else(|| {
                SchemaError::MalformedType(format!("types[] entry {} lacks type", name))
            })?;
            named.insert(name.to_string(), ty);
        }
    }
    let recursive = find_recursive_types(&named);

    let request = doc
        .lookup("request")
        .cloned()
        .ok_or_else(|| SchemaError::MalformedType("contract lacks request".to_string()))?;
    let response = doc
        .lookup("response")
        .cloned()
        .ok_or_else(|| SchemaError::MalformedType("contract lacks response".to_string()))?;

    let mut input_gen = SchemaGenerator::new(&named, &recursive);
    let (input_schema, closed_world) = input_gen.generate_root(&request)?;
    let mut output_gen = SchemaGenerator::new(&named, &recursive);
    let (output_schema, _) = output_gen.generate_root(&response)?;

    Ok(SchemaBundle {
        input_schema,
        output_schema,
        closed_world,
    })
}

/// 顶层 request/response record 的简短字段摘要（不展开完整 schema）。
pub(crate) fn brief_fields(root: &JsonValue) -> Vec<FieldBrief> {
    let mut out = Vec::new();
    let Some(fields) = root.lookup("fields").and_then(JsonValue::as_array) else {
        return out;
    };
    for field in fields {
        let Some(name) = field.lookup("name").and_then(JsonValue::as_str) else {
            continue;
        };
        let Some(ty) = field.lookup("type") else {
            continue;
        };
        let required_attr = field
            .lookup("required")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let optional_type = ty.lookup("kind").and_then(JsonValue::as_str) == Some("optional");
        out.push(FieldBrief {
            name: name.to_string(),
            type_summary: summarize_type(ty, 0),
            required: required_attr && !optional_type,
            description: field
                .lookup("description")
                .and_then(JsonValue::as_str)
                .map(|value| value.to_string()),
        });
    }
    out
}

fn summarize_type(ty: &JsonValue, depth: usize) -> String {
    if depth > 12 {
        return "…".to_string();
    }
    let kind = ty.lookup("kind").and_then(JsonValue::as_str).unwrap_or("?");
    match kind {
        "primitive" => ty
            .lookup("name")
            .and_then(JsonValue::as_str)
            .unwrap_or("?")
            .to_string(),
        "optional" => format!(
            "{}?",
            ty.lookup("inner")
                .map(|inner| summarize_type(inner, depth + 1))
                .unwrap_or_else(|| "?".to_string())
        ),
        "list" => format!(
            "[{}]",
            ty.lookup("items")
                .map(|inner| summarize_type(inner, depth + 1))
                .unwrap_or_else(|| "?".to_string())
        ),
        "map" => format!(
            "{{String: {}}}",
            ty.lookup("values")
                .map(|inner| summarize_type(inner, depth + 1))
                .unwrap_or_else(|| "?".to_string())
        ),
        "enum" => "enum".to_string(),
        "record" => "record".to_string(),
        "union" => {
            let tag = ty
                .lookup("tag")
                .and_then(JsonValue::as_str)
                .unwrap_or("kind");
            let variants = ty
                .lookup("variants")
                .and_then(JsonValue::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.lookup("tag").and_then(JsonValue::as_str))
                        .collect::<Vec<_>>()
                        .join("|")
                })
                .unwrap_or_default();
            format!("union({}: {})", tag, variants)
        }
        "ref" => ty
            .lookup("name")
            .and_then(JsonValue::as_str)
            .and_then(|name| name.rsplit('.').next())
            .unwrap_or("?")
            .to_string(),
        "resourceRef" => match ty
            .lookup("constraints")
            .and_then(|c| c.lookup("mediaType"))
            .and_then(JsonValue::as_str)
        {
            Some(media) => format!("ResourceRef<{}>", media),
            None => "ResourceRef".to_string(),
        },
        "json" => "Json".to_string(),
        other => other.to_string(),
    }
}

// ----------------------------------------------------------------------------
// JSON Schema generation
// ----------------------------------------------------------------------------

struct SchemaGenerator<'a> {
    named: &'a BTreeMap<String, JsonValue>,
    recursive: &'a BTreeSet<String>,
    defs: BTreeMap<String, JsonValue>,
    building_defs: BTreeSet<String>,
    closed_world: bool,
}

impl<'a> SchemaGenerator<'a> {
    fn new(named: &'a BTreeMap<String, JsonValue>, recursive: &'a BTreeSet<String>) -> Self {
        Self {
            named,
            recursive,
            defs: BTreeMap::new(),
            building_defs: BTreeSet::new(),
            closed_world: true,
        }
    }

    fn generate_root(mut self, root: &JsonValue) -> Result<(JsonValue, bool), SchemaError> {
        let mut schema = self.gen_type(root, 0)?;
        if !self.defs.is_empty() {
            let defs_obj = JsonValue::Object(
                self.defs
                    .iter()
                    .map(|(name, schema)| (name.clone(), schema.clone()))
                    .collect(),
            );
            if let JsonValue::Object(ref mut pairs) = schema {
                pairs.push(("$defs".to_string(), defs_obj));
            } else {
                return Err(SchemaError::MalformedType(
                    "schema root must be a record object".to_string(),
                ));
            }
        }
        Ok((schema, self.closed_world))
    }

    fn gen_type(&mut self, ty: &JsonValue, depth: usize) -> Result<JsonValue, SchemaError> {
        if depth > MAX_SCHEMA_DEPTH {
            return Err(SchemaError::DepthExceeded);
        }
        let kind = ty
            .lookup("kind")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| SchemaError::MalformedType("type expression lacks kind".to_string()))?;
        let raw = match kind {
            "primitive" => self.gen_primitive(ty)?,
            "list" => self.gen_list(ty, depth)?,
            "map" => self.gen_map(ty, depth)?,
            "optional" => self.gen_optional(ty, depth)?,
            "record" => self.gen_record(ty, depth)?,
            "enum" => gen_enum(ty)?,
            "union" => self.gen_union(ty, depth)?,
            "ref" => self.gen_ref(ty, depth)?,
            "resourceRef" => gen_resource_ref(ty),
            "json" => {
                self.closed_world = false;
                obj(Vec::new())
            }
            "stream" | "handle" | "result" => {
                return Err(SchemaError::UnsupportedReserved(kind.to_string()));
            }
            other => return Err(SchemaError::UnknownKind(other.to_string())),
        };
        Ok(merge_description(
            raw,
            ty.lookup("description").and_then(JsonValue::as_str),
        ))
    }

    fn gen_primitive(&mut self, ty: &JsonValue) -> Result<JsonValue, SchemaError> {
        let name = ty
            .lookup("name")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| SchemaError::MalformedType("primitive lacks name".to_string()))?;
        let constraints = ty.lookup("constraints");
        let schema = match name {
            "Bool" => obj(vec![("type", jstr("boolean"))]),
            "Int32" | "UInt32" => {
                let mut pairs: Vec<(String, JsonValue)> =
                    vec![("type".to_string(), jstr("integer"))];
                if name == "UInt32" {
                    pairs.push(("minimum".to_string(), jint(0)));
                }
                if let Some(value) = constraints
                    .and_then(|c| c.lookup("minimum"))
                    .and_then(JsonValue::as_integer)
                {
                    set_prop(&mut pairs, "minimum", jint(value));
                }
                if let Some(value) = constraints
                    .and_then(|c| c.lookup("maximum"))
                    .and_then(JsonValue::as_integer)
                {
                    set_prop(&mut pairs, "maximum", jint(value));
                }
                JsonValue::Object(pairs)
            }
            "Int64" => obj(vec![
                ("type", jstr("string")),
                ("pattern", jstr(r"^-?(0|[1-9][0-9]*)$")),
                (
                    "description",
                    jstr("KitX Int64：规范十进制 JSON 字符串（不是 JSON number）。"),
                ),
            ]),
            "UInt64" => obj(vec![
                ("type", jstr("string")),
                ("pattern", jstr(r"^(0|[1-9][0-9]*)$")),
                (
                    "description",
                    jstr("KitX UInt64：规范十进制 JSON 字符串（不是 JSON number）。"),
                ),
            ]),
            "Float32" | "Float64" => obj(vec![("type", jstr("number"))]),
            "Decimal" => obj(vec![
                ("type", jstr("string")),
                ("pattern", jstr(r"^-?(0|[1-9][0-9]*)(\.[0-9]+)?$")),
                (
                    "description",
                    jstr("KitX Decimal：定点十进制 JSON 字符串（不是 JSON number）。"),
                ),
            ]),
            "String" => {
                let mut pairs: Vec<(String, JsonValue)> =
                    vec![("type".to_string(), jstr("string"))];
                if let Some(v) = constraints
                    .and_then(|c| c.lookup("minLength"))
                    .and_then(JsonValue::as_integer)
                {
                    set_prop(&mut pairs, "minLength", jint(v));
                }
                if let Some(v) = constraints
                    .and_then(|c| c.lookup("maxLength"))
                    .and_then(JsonValue::as_integer)
                {
                    set_prop(&mut pairs, "maxLength", jint(v));
                }
                if let Some(v) = constraints
                    .and_then(|c| c.lookup("pattern"))
                    .and_then(JsonValue::as_str)
                {
                    set_prop(&mut pairs, "pattern", jstr(v));
                }
                JsonValue::Object(pairs)
            }
            "Bytes" => {
                let mut extra = String::from("KitX Bytes：标准 base64 JSON 字符串");
                if let Some(v) = constraints
                    .and_then(|c| c.lookup("minSize"))
                    .and_then(JsonValue::as_integer)
                {
                    extra.push_str(&format!("；解码后最小 {} 字节", v));
                }
                if let Some(v) = constraints
                    .and_then(|c| c.lookup("maxSize"))
                    .and_then(JsonValue::as_integer)
                {
                    extra.push_str(&format!("；解码后最大 {} 字节", v));
                }
                extra.push('。');
                obj(vec![
                    ("type", jstr("string")),
                    ("contentEncoding", jstr("base64")),
                    ("description", jstr(&extra)),
                ])
            }
            "DateTime" => obj(vec![
                ("type", jstr("string")),
                ("format", jstr("date-time")),
                (
                    "pattern",
                    jstr(
                        r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{1,9})?Z$",
                    ),
                ),
                (
                    "description",
                    jstr("KitX DateTime：RFC 3339 UTC，必须以 Z 结尾（不接受偏移）。"),
                ),
            ]),
            "Duration" => obj(vec![
                ("type", jstr("object")),
                (
                    "properties",
                    obj(vec![
                        (
                            "seconds",
                            obj(vec![
                                ("type", jstr("string")),
                                ("pattern", jstr(r"^-?(0|[1-9][0-9]*)$")),
                                ("description", jstr("Int64 秒（JSON 字符串）")),
                            ]),
                        ),
                        (
                            "nanos",
                            obj(vec![
                                ("type", jstr("integer")),
                                ("minimum", jint(-999_999_999)),
                                ("maximum", jint(999_999_999)),
                                (
                                    "description",
                                    jstr("有符号 Int32 纳秒；非零时必须与 seconds 同号"),
                                ),
                            ]),
                        ),
                    ]),
                ),
                (
                    "required",
                    JsonValue::Array(vec![jstr("seconds"), jstr("nanos")]),
                ),
                ("additionalProperties", JsonValue::Bool(false)),
                (
                    "description",
                    jstr("KitX Duration：{seconds, nanos}，不是 ISO 8601 文本。"),
                ),
            ]),
            "Uuid" => obj(vec![
                ("type", jstr("string")),
                ("format", jstr("uuid")),
                (
                    "pattern",
                    jstr(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"),
                ),
            ]),
            "Url" => obj(vec![
                ("type", jstr("string")),
                ("format", jstr("uri")),
                (
                    "description",
                    jstr("KitX Url：绝对 URI；schemes 约束未在此精确表达，校验时按契约。"),
                ),
            ]),
            "FsPath" => obj(vec![
                ("type", jstr("string")),
                (
                    "description",
                    jstr("KitX FsPath：kitx-fs:// 路径（默认）或 host 绝对路径；按契约 scope。"),
                ),
            ]),
            "Json" => {
                self.closed_world = false;
                obj(Vec::new())
            }
            other => return Err(SchemaError::UnknownPrimitive(other.to_string())),
        };
        Ok(schema)
    }

    fn gen_list(&mut self, ty: &JsonValue, depth: usize) -> Result<JsonValue, SchemaError> {
        let items = ty
            .lookup("items")
            .ok_or_else(|| SchemaError::MalformedType("list lacks items".to_string()))?;
        let items_schema = self.gen_type(items, depth + 1)?;
        let mut pairs: Vec<(String, JsonValue)> = vec![
            ("type".to_string(), jstr("array")),
            ("items".to_string(), items_schema),
        ];
        let constraints = ty.lookup("constraints");
        if let Some(v) = constraints
            .and_then(|c| c.lookup("minItems"))
            .and_then(JsonValue::as_integer)
        {
            set_prop(&mut pairs, "minItems", jint(v));
        }
        if let Some(v) = constraints
            .and_then(|c| c.lookup("maxItems"))
            .and_then(JsonValue::as_integer)
        {
            set_prop(&mut pairs, "maxItems", jint(v));
        }
        Ok(JsonValue::Object(pairs))
    }

    fn gen_map(&mut self, ty: &JsonValue, depth: usize) -> Result<JsonValue, SchemaError> {
        let values = ty
            .lookup("values")
            .ok_or_else(|| SchemaError::MalformedType("map lacks values".to_string()))?;
        let values_schema = self.gen_type(values, depth + 1)?;
        let mut pairs: Vec<(String, JsonValue)> = vec![
            ("type".to_string(), jstr("object")),
            (
                "propertyNames".to_string(),
                obj(vec![("pattern", jstr("^[A-Za-z0-9_.:@-]{1,128}$"))]),
            ),
            ("additionalProperties".to_string(), values_schema),
        ];
        let max_entries = ty
            .lookup("constraints")
            .and_then(|c| c.lookup("maxEntries"))
            .and_then(JsonValue::as_integer);
        if let Some(v) = max_entries {
            set_prop(&mut pairs, "maxProperties", jint(v));
        }
        Ok(JsonValue::Object(pairs))
    }

    fn gen_optional(&mut self, ty: &JsonValue, depth: usize) -> Result<JsonValue, SchemaError> {
        let inner = ty
            .lookup("inner")
            .ok_or_else(|| SchemaError::MalformedType("optional lacks inner".to_string()))?;
        // 可选 = 可缺席，不是 null：不在 JSON Schema 里生成 null。
        self.gen_type(inner, depth + 1)
    }

    fn gen_record(&mut self, ty: &JsonValue, depth: usize) -> Result<JsonValue, SchemaError> {
        let fields = ty
            .lookup("fields")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| SchemaError::MalformedType("record lacks fields".to_string()))?;
        let closed = ty
            .lookup("closed")
            .and_then(JsonValue::as_bool)
            .unwrap_or(true);
        let mut properties: Vec<(String, JsonValue)> = Vec::new();
        let mut required: Vec<JsonValue> = Vec::new();
        for field in fields {
            let name = field
                .lookup("name")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| SchemaError::MalformedType("record field lacks name".to_string()))?;
            let field_type = field.lookup("type").ok_or_else(|| {
                SchemaError::MalformedType(format!("record field {} lacks type", name))
            })?;
            let field_schema = self.gen_type(field_type, depth + 1)?;
            let field_schema = merge_description(
                field_schema,
                field.lookup("description").and_then(JsonValue::as_str),
            );
            let required_attr = field
                .lookup("required")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            let optional_type =
                field_type.lookup("kind").and_then(JsonValue::as_str) == Some("optional");
            if required_attr && !optional_type {
                required.push(jstr(name));
            }
            properties.push((name.to_string(), field_schema));
        }
        if !closed {
            self.closed_world = false;
        }
        let mut pairs: Vec<(String, JsonValue)> = vec![
            ("type".to_string(), jstr("object")),
            ("properties".to_string(), JsonValue::Object(properties)),
        ];
        if !required.is_empty() {
            pairs.push(("required".to_string(), JsonValue::Array(required)));
        }
        // 契约的 closed=true 表示封闭记录；JSON Schema 的 additionalProperties:false 才对应封闭。
        pairs.push(("additionalProperties".to_string(), JsonValue::Bool(!closed)));
        Ok(JsonValue::Object(pairs))
    }

    fn gen_union(&mut self, ty: &JsonValue, depth: usize) -> Result<JsonValue, SchemaError> {
        let tag = ty
            .lookup("tag")
            .and_then(JsonValue::as_str)
            .unwrap_or("kind");
        let variants = ty
            .lookup("variants")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| SchemaError::MalformedType("union lacks variants".to_string()))?;
        let mut branches: Vec<JsonValue> = Vec::new();
        for variant in variants {
            let tag_value = variant
                .lookup("tag")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| SchemaError::MalformedType("union variant lacks tag".to_string()))?;
            let variant_type = variant.lookup("type").ok_or_else(|| {
                SchemaError::MalformedType("union variant lacks type".to_string())
            })?;
            // 规范允许 variant type 为 record 或 optional(record)。平铺的分支始终按 record 展开。
            let record_type =
                if variant_type.lookup("kind").and_then(JsonValue::as_str) == Some("optional") {
                    variant_type.lookup("inner").ok_or_else(|| {
                        SchemaError::MalformedType("union optional variant lacks inner".to_string())
                    })?
                } else {
                    variant_type
                };
            let mut branch = self.gen_type(record_type, depth + 1)?;
            add_union_tag(&mut branch, tag, tag_value)?;
            branches.push(branch);
        }
        Ok(obj(vec![("oneOf", JsonValue::Array(branches))]))
    }

    fn gen_ref(&mut self, ty: &JsonValue, depth: usize) -> Result<JsonValue, SchemaError> {
        let name = ty
            .lookup("name")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| SchemaError::MalformedType("ref lacks name".to_string()))?;
        if let Some(core) = core_ref_schema(name) {
            return Ok(core);
        }
        let Some(named_type) = self.named.get(name).cloned() else {
            return Err(SchemaError::UnknownRef(name.to_string()));
        };
        if self.recursive.contains(name) {
            self.ensure_def(name)?;
            return Ok(obj(vec![("$ref", jstr(&format!("#/$defs/{}", name)))]));
        }
        self.gen_type(&named_type, depth + 1)
    }

    fn ensure_def(&mut self, name: &str) -> Result<(), SchemaError> {
        if self.defs.contains_key(name) || self.building_defs.contains(name) {
            return Ok(());
        }
        let Some(ty) = self.named.get(name).cloned() else {
            return Err(SchemaError::UnknownRef(name.to_string()));
        };
        self.building_defs.insert(name.to_string());
        let schema_result = self.gen_type(&ty, 0);
        self.building_defs.remove(name);
        let schema = schema_result?;
        self.defs.insert(name.to_string(), schema);
        Ok(())
    }
}

fn find_recursive_types(named: &BTreeMap<String, JsonValue>) -> BTreeSet<String> {
    let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (name, ty) in named {
        let mut refs = BTreeSet::new();
        collect_refs(ty, &mut refs);
        graph.insert(name.clone(), refs);
    }
    let mut out = BTreeSet::new();
    for name in named.keys() {
        let Some(deps) = graph.get(name) else {
            continue;
        };
        let mut seen = BTreeSet::new();
        let reaches_self = deps
            .iter()
            .any(|dep| dep == name || references(&graph, dep, name, &mut seen));
        if reaches_self {
            out.insert(name.clone());
        }
    }
    out
}

fn references(
    graph: &BTreeMap<String, BTreeSet<String>>,
    from: &str,
    target: &str,
    seen: &mut BTreeSet<String>,
) -> bool {
    if from == target {
        return true;
    }
    if !seen.insert(from.to_string()) {
        return false;
    }
    graph
        .get(from)
        .map(|deps| deps.iter().any(|dep| references(graph, dep, target, seen)))
        .unwrap_or(false)
}

fn collect_refs(ty: &JsonValue, out: &mut BTreeSet<String>) {
    if ty.lookup("kind").and_then(JsonValue::as_str) == Some("ref") {
        if let Some(name) = ty.lookup("name").and_then(JsonValue::as_str) {
            out.insert(name.to_string());
        }
    }
    match ty {
        JsonValue::Object(pairs) => {
            for (_, value) in pairs {
                collect_refs(value, out);
            }
        }
        JsonValue::Array(items) => {
            for value in items {
                collect_refs(value, out);
            }
        }
        _ => {}
    }
}

fn gen_enum(ty: &JsonValue) -> Result<JsonValue, SchemaError> {
    let values = ty
        .lookup("values")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| SchemaError::MalformedType("enum lacks values".to_string()))?;
    let values_json: Vec<JsonValue> = values.iter().cloned().collect();
    Ok(obj(vec![
        ("type", jstr("string")),
        ("enum", JsonValue::Array(values_json)),
    ]))
}

fn add_union_tag(schema: &mut JsonValue, tag: &str, tag_value: &str) -> Result<(), SchemaError> {
    let JsonValue::Object(pairs) = schema else {
        return Err(SchemaError::MalformedType(
            "union variant record must generate a JSON object schema".to_string(),
        ));
    };
    let tag_schema = obj(vec![
        ("type", jstr("string")),
        ("enum", JsonValue::Array(vec![jstr(tag_value)])),
    ]);
    let mut bumped_into_properties = false;
    for (key, value) in pairs.iter_mut() {
        if key == "properties" {
            if let JsonValue::Object(properties) = value {
                properties.push((tag.to_string(), tag_schema.clone()));
                bumped_into_properties = true;
            }
        }
    }
    if !bumped_into_properties {
        // 理论上 record 一定有 properties；防御式生成，而不是忽略 tag。
        pairs.push((
            "properties".to_string(),
            JsonValue::Object(vec![(tag.to_string(), tag_schema)]),
        ));
    }
    let mut has_required = false;
    for (key, value) in pairs.iter_mut() {
        if key == "required" {
            if let JsonValue::Array(required) = value {
                required.push(jstr(tag));
                has_required = true;
            }
        }
    }
    if !has_required {
        pairs.push(("required".to_string(), JsonValue::Array(vec![jstr(tag)])));
    }
    Ok(())
}

fn gen_resource_ref(ty: &JsonValue) -> JsonValue {
    let mut schema = resource_ref_base();
    if let Some(constraints) = ty.lookup("constraints") {
        let mut notes: Vec<String> = Vec::new();
        if let Some(media) = constraints.lookup("mediaType").and_then(JsonValue::as_str) {
            notes.push(format!("mediaType 需匹配 {}", media));
        }
        if let Some(immutable) = constraints.lookup("immutable").and_then(JsonValue::as_bool) {
            notes.push(format!("immutable={}", immutable));
        }
        if let Some(digest_required) = constraints
            .lookup("digestRequired")
            .and_then(JsonValue::as_bool)
        {
            notes.push(format!("digestRequired={}", digest_required));
        }
        if !notes.is_empty() {
            schema = merge_description(
                schema,
                Some(&format!("KitX ResourceRef 约束：{}", notes.join("；"))),
            );
        }
    }
    schema
}

fn core_ref_schema(name: &str) -> Option<JsonValue> {
    if name == "kitx.core.ResourceRef" {
        return Some(resource_ref_base());
    }
    if name == "kitx.core.Lease" {
        return Some(obj(vec![
            ("type", jstr("object")),
            (
                "properties",
                obj(vec![
                    ("leaseId", obj(vec![("type", jstr("string"))])),
                    ("resource", resource_ref_base()),
                    (
                        "expiresAt",
                        obj(vec![
                            ("type", jstr("string")),
                            ("format", jstr("date-time")),
                        ]),
                    ),
                    ("renewable", obj(vec![("type", jstr("boolean"))])),
                ]),
            ),
            (
                "required",
                JsonValue::Array(vec![
                    jstr("leaseId"),
                    jstr("resource"),
                    jstr("expiresAt"),
                    jstr("renewable"),
                ]),
            ),
            ("additionalProperties", JsonValue::Bool(false)),
        ]));
    }
    None
}

fn resource_ref_base() -> JsonValue {
    obj(vec![
        ("type", jstr("object")),
        (
            "properties",
            obj(vec![
                (
                    "owner",
                    obj(vec![
                        ("type", jstr("object")),
                        (
                            "properties",
                            obj(vec![
                                ("account", obj(vec![("type", jstr("string"))])),
                                ("device", obj(vec![("type", jstr("string"))])),
                            ]),
                        ),
                        ("required", JsonValue::Array(vec![jstr("account"), jstr("device")])),
                        ("additionalProperties", JsonValue::Bool(false)),
                    ]),
                ),
                ("fileId", obj(vec![("type", jstr("string")), ("format", jstr("uuid"))])),
                (
                    "revision",
                    obj(vec![
                        ("type", jstr("string")),
                        ("pattern", jstr(r"^(0|[1-9][0-9]{0,19})$")),
                        ("description", jstr("ResourceRef 版本号，从 1 起（0 不合法）")),
                    ]),
                ),
                (
                    "digest",
                    obj(vec![
                        ("type", jstr("string")),
                        ("pattern", jstr("^sha256:[0-9a-f]{64}$")),
                    ]),
                ),
                (
                    "size",
                    obj(vec![
                        ("type", jstr("string")),
                        ("pattern", jstr(r"^(0|[1-9][0-9]*)$")),
                    ]),
                ),
                ("mediaType", obj(vec![("type", jstr("string"))])),
                ("immutable", obj(vec![("type", jstr("boolean"))])),
                ("uploadedAt", obj(vec![("type", jstr("string")), ("format", jstr("date-time"))])),
                ("expiresAt", obj(vec![("type", jstr("string")), ("format", jstr("date-time"))])),
                (
                    "storage",
                    obj(vec![
                        ("type", jstr("object")),
                        (
                            "properties",
                            obj(vec![
                                (
                                    "kind",
                                    obj(vec![
                                        ("type", jstr("string")),
                                        ("enum", JsonValue::Array(vec![jstr("node"), jstr("object"), jstr("disk")])),
                                    ]),
                                ),
                                ("id", obj(vec![("type", jstr("string"))])),
                            ]),
                        ),
                    ]),
                ),
            ]),
        ),
        (
            "required",
            JsonValue::Array(vec![
                jstr("owner"),
                jstr("fileId"),
                jstr("revision"),
                jstr("digest"),
                jstr("size"),
                jstr("mediaType"),
                jstr("immutable"),
                jstr("uploadedAt"),
            ]),
        ),
        ("additionalProperties", JsonValue::Bool(false)),
        (
            "description",
            jstr("KitX ResourceRef：不可变资源版本引用（不是内联字节）；owner 的 account 形如 acct-*，device 形如 dev-*。"),
        ),
    ])
}

// ----------------------------------------------------------------------------
// small JSON helpers
// ----------------------------------------------------------------------------

fn jstr(value: &str) -> JsonValue {
    JsonValue::String(value.to_string())
}

fn jint(value: i128) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn obj(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn set_prop(pairs: &mut Vec<(String, JsonValue)>, key: &str, value: JsonValue) {
    if let Some(slot) = pairs.iter_mut().find(|(name, _)| name == key) {
        slot.1 = value;
    } else {
        pairs.push((key.to_string(), value));
    }
}

fn merge_description(schema: JsonValue, extra: Option<&str>) -> JsonValue {
    let Some(text) = extra.map(str::trim).filter(|text| !text.is_empty()) else {
        return schema;
    };
    let JsonValue::Object(mut pairs) = schema else {
        return schema;
    };
    match pairs.iter_mut().find(|(key, _)| key == "description") {
        Some((_, JsonValue::String(existing))) => {
            if existing != text {
                *existing = format!("{}\n\n{}", text, existing);
            }
        }
        Some((_, slot)) => *slot = jstr(text),
        None => pairs.push(("description".to_string(), jstr(text))),
    }
    JsonValue::Object(pairs)
}
