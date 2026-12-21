#![cfg(feature = "cli")]
//! 7 个核心 MCP 工具（cad_inspect..cad_annotate）的 outputSchema 契约，以及 CLI 实际输出对它的符合性 ——
//! 进程内 API + CLI 黑盒测试。
//! 契约：只有核心工具有 outputSchema；根为 type:object、required 只含 ok、不写 additionalProperties；
//! 全部 type 取 JSON Schema 类型名或其非空无重复数组（可空写 ["T","null"]），不写 $schema 与 nullable；
//! 每个工具都声明 agent 字段（doc_id、degraded、degraded_reasons、degraded_hints、executed、output_truncated、
//! omitted、result_bytes、limit_bytes），properties 覆盖该命令的 json_output_keys；带 outputSchema 的
//! tools/list 与原 tools/list 工具与顺序相同、只多出 outputSchema，原 tools/list 条目逐字节等于 to_mcp_tool_json。
//! 符合性：在临时目录内运行各动词的代表性 CLI 调用（inspect 取输出的 inspect 子对象），用最小校验器
//! （type、properties、required、items）逐条校验 --json 输出，失败信息只打印 JSON 路径与类型名。
//! 放置理由：outputSchema 由兄弟 crate cad_plugin_api 的 command_spec 生成，但要与本包 CLI 的真实输出对照，
//! 且文档化的快速循环只运行本包（workspace default-members = ["."]）。两个生成函数已有生产调用点：
//! 协商版本不低于 2025-06-18 且未设 CADPEEK_MCP_STRUCTURED=0 时，MCP 的 tools/list 调用
//! generate_mcp_tools_list_with_output_schema，后者经 core_output_schema 为核心工具附加 outputSchema。
//! rust/crates/cad-plugin-api/tests/plugin_api_suite.rs 只覆盖 tools/list 的工具集合与 inputSchema，不覆盖 outputSchema。
//! 样本：公开样本 title_block-iso.dwg、lineweights.dwg、map-of-uae.dwg、sample_AC1014.dwg、sample_AC1015.dwg 与
//! 仓库示例 examples/apartment.json，都复制进临时目录后以绝对路径调用；临时目录根建空 .git 边界，
//! 子进程清除所有 CADPEEK_* / MAIYULAO_* 变量，不使用 --context / --save-context。
use cad_plugin_api::command_spec::{
    core_output_schema, find_command_spec, generate_mcp_tools_list,
    generate_mcp_tools_list_with_output_schema, McpProfile, COMMAND_SPECS,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// JSON Schema 的类型名（type 关键字的合法取值）
const JSON_TYPES: [&str; 7] = ["object", "array", "string", "integer", "number", "boolean", "null"];

/// 最小校验器支持的关键字（description 只作说明）；outputSchema 只用这些关键字，校验才不会漏项
const SUPPORTED_KEYWORDS: [&str; 5] = ["type", "properties", "required", "items", "description"];

/// 每个核心工具的 outputSchema 都必须声明的 agent 字段
const AGENT_FIELDS: [&str; 9] = [
    "doc_id",
    "degraded",
    "degraded_reasons",
    "degraded_hints",
    "executed",
    "output_truncated",
    "omitted",
    "result_bytes",
    "limit_bytes",
];

/// tools/list 的五个 MCP profile
const PROFILES: [McpProfile; 6] = [
    McpProfile::Compiler,
    McpProfile::Core,
    McpProfile::Full,
    McpProfile::Aec,
    McpProfile::Mcad,
    McpProfile::Extended,
];

/// 在 json_output_keys 中紧跟 ok 登记 doc_id 的六个读动词（CLI 子命令名）
const READ_VERBS: [&str; 6] = ["inspect", "query", "measure", "render", "audit", "diff"];

/// query 的 json_output_keys 必须登记的计数、降级、文本检索与多布局键
const QUERY_EXTRA_KEYS: [&str; 13] = [
    "missing_shx_fonts",
    "depth_truncated_count",
    "cycle_refs_count",
    "invalid_entities_skipped",
    "occluded_entities_count",
    "degraded",
    "degraded_reasons",
    "query",
    "hit_count",
    "returned_hits",
    "dynamic_blocks",
    "multi_layout",
    "layout_count",
];

/// 复制进临时目录的公开样本
const SAMPLES: [&str; 5] = [
    "title_block-iso.dwg",
    "lineweights.dwg",
    "map-of-uae.dwg",
    "sample_AC1014.dwg",
    "sample_AC1015.dwg",
];

/// 7 个核心工具名（COMMAND_SPECS 的 mcp_tool_name，按注册顺序）
fn core_tools() -> Vec<&'static str> {
    COMMAND_SPECS.iter().map(|spec| spec.mcp_tool_name).collect()
}

fn schema_of(tool: &str) -> Value {
    core_output_schema(tool).unwrap_or_else(|| panic!("{tool}: core tool has no outputSchema"))
}

fn properties(schema: &Value) -> &Map<String, Value> {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .expect("outputSchema.properties is an object")
}

fn tool_names(list: &Value) -> Vec<&str> {
    list.as_array()
        .expect("tools/list is an array")
        .iter()
        .map(|tool| tool.get("name").and_then(Value::as_str).expect("tool name"))
        .collect()
}

fn to_text(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).expect("serialize JSON")
}

/// type 关键字：合法类型名，或由合法类型名组成的非空、无重复数组
fn check_type_keyword(ty: &Value, path: &str) {
    match ty {
        Value::String(name) => {
            assert!(JSON_TYPES.contains(&name.as_str()), "{path}: unknown type {name}");
        }
        Value::Array(names) => {
            assert!(!names.is_empty(), "{path}: empty type union");
            let mut seen = BTreeSet::new();
            for name in names {
                let name = name
                    .as_str()
                    .unwrap_or_else(|| panic!("{path}: type union entry is not a string"));
                assert!(JSON_TYPES.contains(&name), "{path}: unknown type {name}");
                assert!(seen.insert(name), "{path}: duplicate type {name}");
            }
        }
        other => panic!("{path}: type must be a name or an array of names, got {other}"),
    }
}

/// 按 schema 结构递归检查每个节点：只用 SUPPORTED_KEYWORDS；遍历到的每个 type 都合法；
/// properties 的每个值与 items 都是 schema 节点；required 中的键都在 properties 中声明
fn check_schema_node(node: &Value, path: &str) {
    let obj = node
        .as_object()
        .unwrap_or_else(|| panic!("{path}: schema node is not an object"));
    for keyword in obj.keys() {
        assert!(
            SUPPORTED_KEYWORDS.contains(&keyword.as_str()),
            "{path}: unsupported keyword {keyword}"
        );
    }
    if let Some(ty) = obj.get("type") {
        check_type_keyword(ty, path);
    }
    if let Some(description) = obj.get("description") {
        assert!(description.is_string(), "{path}: description is not a string");
    }
    if let Some(props) = obj.get("properties") {
        let props = props
            .as_object()
            .unwrap_or_else(|| panic!("{path}: properties is not an object"));
        for (key, sub) in props {
            check_schema_node(sub, &format!("{path}.properties.{key}"));
        }
    }
    if let Some(items) = obj.get("items") {
        check_schema_node(items, &format!("{path}.items"));
    }
    if let Some(required) = obj.get("required") {
        let required = required
            .as_array()
            .unwrap_or_else(|| panic!("{path}: required is not an array"));
        let props = obj
            .get("properties")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{path}: required without properties"));
        for key in required {
            let key = key
                .as_str()
                .unwrap_or_else(|| panic!("{path}: required entry is not a string"));
            assert!(props.contains_key(key), "{path}: required key {key} is not declared");
        }
    }
}

fn type_matches(name: &str, value: &Value) -> bool {
    match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// 最小 JSON Schema 校验器：type（类型名或数组）、properties（递归）、required、items（递归）；
/// 失败时返回出错位置的 JSON 路径与类型名，不含取值
fn conforms(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    if let Some(ty) = schema.get("type") {
        let names: Vec<&str> = match ty {
            Value::String(name) => vec![name.as_str()],
            Value::Array(names) => names
                .iter()
                .map(|name| name.as_str().ok_or(format!("{path}: malformed type union {ty}")))
                .collect::<Result<_, _>>()?,
            other => return Err(format!("{path}: malformed type keyword {other}")),
        };
        if !names.iter().any(|name| type_matches(name, value)) {
            return Err(format!("{path}: expected {ty}, got {}", type_name(value)));
        }
    }
    if let (Some(props), Some(obj)) = (
        schema.get("properties").and_then(Value::as_object),
        value.as_object(),
    ) {
        for (key, sub) in props {
            if let Some(field) = obj.get(key) {
                conforms(sub, field, &format!("{path}.{key}"))?;
            }
        }
    }
    if let (Some(required), Some(obj)) = (
        schema.get("required").and_then(Value::as_array),
        value.as_object(),
    ) {
        for key in required.iter().filter_map(Value::as_str) {
            if !obj.contains_key(key) {
                return Err(format!("{path}: missing required key {key}"));
            }
        }
    }
    if let (Some(items), Some(arr)) = (schema.get("items"), value.as_array()) {
        for (i, item) in arr.iter().enumerate() {
            conforms(items, item, &format!("{path}[{i}]"))?;
        }
    }
    Ok(())
}

/// 环境封闭：清除所有 CADPEEK_* / MAIYULAO_* 变量
fn hermetic_cmd() -> Command {
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    cmd
}

/// 测试临时目录：根部放一个空的 .git 目录。CLI 会从图纸所在目录逐级向上查找 .maiyulao-context.toml，
/// 遇到含 .git 的目录即停止；没有这个边界时，系统临时目录祖先目录里的规则包会改写测试结果。
fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

fn repo_file(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
}

fn public_fixture(name: &str) -> PathBuf {
    repo_file("tests/fixtures/public_dwgs").join(name)
}

/// 复制样本到临时目录（写文件的命令只接触副本）
fn stage(src: &Path, dst: &Path) {
    std::fs::copy(src, dst).unwrap_or_else(|e| {
        let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        panic!("stage {name}: {e}")
    });
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

/// 把文本中嵌入的临时目录绝对路径替换为 <tmp>（同时处理原样与 JSON 转义两种形式）
fn mask_tmp(text: &str, tmp: &Path) -> String {
    let raw = path_str(tmp);
    let quoted = serde_json::to_string(raw).expect("serialize tmp path");
    text.replace(&quoted[1..quoted.len() - 1], "<tmp>").replace(raw, "<tmp>")
}

/// 运行 CLI，断言成功退出并把 stdout 解析为 JSON；失败信息中的临时路径以 <tmp> 占位
fn cli_json(args: &[String], tmp: &Path) -> Value {
    let out = hermetic_cmd().args(args).output().expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "{} failed with {:?}: {}",
        mask_tmp(&format!("{args:?}"), tmp),
        out.status.code(),
        mask_tmp(&String::from_utf8_lossy(&out.stderr), tmp)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!("{}: stdout is not JSON: {e}", mask_tmp(&format!("{args:?}"), tmp))
    })
}

/// 一条代表性 CLI 调用：tool 为对应的 MCP 工具；inner 为 Some(k) 时校验输出的 k 子对象；
/// witness 是该调用模式必有、且 outputSchema 为其声明了 type 的键，保证校验不会落空
struct Case {
    label: &'static str,
    tool: &'static str,
    args: Vec<String>,
    inner: Option<&'static str>,
    witness: &'static str,
}

fn case(
    label: &'static str,
    tool: &'static str,
    args: &[&str],
    inner: Option<&'static str>,
    witness: &'static str,
) -> Case {
    Case {
        label,
        tool,
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        inner,
        witness,
    }
}

#[test]
fn core_output_schema_only_for_core_tools() {
    let core: BTreeSet<&str> = core_tools().into_iter().collect();
    assert_eq!(core.len(), 7, "COMMAND_SPECS lists 7 distinct core tools");
    let extended = generate_mcp_tools_list(McpProfile::Extended);
    let names = tool_names(&extended);
    assert!(
        core.iter().all(|tool| names.contains(tool)),
        "extended tools/list contains every core tool"
    );
    assert!(
        names.iter().any(|name| !core.contains(name)),
        "extended tools/list also contains non-core tools"
    );
    for name in &names {
        assert_eq!(
            core_output_schema(name).is_some(),
            core.contains(name),
            "{name}: outputSchema exists exactly for core tools"
        );
    }
    // CLI 子命令名、空名与未知名都不是核心 MCP 工具名
    for name in ["", "inspect", "doctor", "cad_unknown"] {
        assert!(core_output_schema(name).is_none(), "{name:?} has no outputSchema");
    }
}

#[test]
fn output_schema_root_contract() {
    for tool in core_tools() {
        let schema = schema_of(tool);
        let root = schema.as_object().expect("outputSchema is an object");
        assert!(root.contains_key("type"), "{tool}: root type");
        assert_eq!(root.get("type"), Some(&json!("object")), "{tool}: root type");
        assert!(root.contains_key("required"), "{tool}: root required");
        assert_eq!(root.get("required"), Some(&json!(["ok"])), "{tool}: root required");
        assert!(
            !root.contains_key("additionalProperties"),
            "{tool}: root stays open to additional keys"
        );
        check_schema_node(&schema, tool);
        let text = to_text(&schema);
        assert!(!text.contains("$schema"), "{tool}: no $schema keyword");
        assert!(!text.contains("nullable"), "{tool}: null is expressed as a type union");
    }
}

#[test]
fn output_schema_declares_agent_fields() {
    for tool in core_tools() {
        let schema = schema_of(tool);
        let props = properties(&schema);
        for field in AGENT_FIELDS {
            assert!(props.contains_key(field), "{tool}: missing agent field {field}");
        }
        let doc_id = &props["doc_id"];
        assert_eq!(doc_id.get("type"), Some(&json!(["string", "null"])), "{tool}: doc_id type");
        let description = doc_id
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{tool}: doc_id has a description"));
        assert_eq!(
            description.contains("file_b"),
            tool == "cad_diff",
            "{tool}: only cad_diff reports the identity of file_b"
        );
        if matches!(tool, "cad_inspect" | "cad_audit") {
            assert!(
                description.contains("carries its own doc_id"),
                "{tool}: project graph members are documented with their own doc_id"
            );
        }
        let hint_item = props["degraded_hints"]
            .get("items")
            .unwrap_or_else(|| panic!("{tool}: degraded_hints.items"));
        assert_eq!(
            hint_item.get("required"),
            Some(&json!(["reason_code", "message", "suggested_call"])),
            "{tool}: degraded_hints item required keys"
        );
        let suggested_call = hint_item
            .pointer("/properties/suggested_call")
            .unwrap_or_else(|| panic!("{tool}: degraded_hints item declares suggested_call"));
        assert_eq!(
            suggested_call.get("type"),
            Some(&json!(["object", "null"])),
            "{tool}: suggested_call type"
        );
    }
}

#[test]
fn project_graph_and_consistency_descriptions_state_the_contract() {
    let description = |tool: &str, key: &str| -> String {
        let schema = schema_of(tool);
        properties(&schema)
            .get(key)
            .and_then(|p| p.get("description"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{tool}: {key} has a description"))
            .to_owned()
    };
    for tool in ["cad_inspect", "cad_audit"] {
        let graph = description(tool, "project_graph");
        assert!(graph.contains("automatic layout"), "{tool}: project_graph names the automatic layout");
        assert!(
            graph.contains("agree between inspect and audit"),
            "{tool}: project_graph states that inspect and audit agree"
        );
    }
    let consistency = description("cad_audit", "project_consistency");
    for level in ["E1", "E2", "E3"] {
        assert!(consistency.contains(level), "cad_audit: project_consistency explains {level}");
    }
}

#[test]
fn output_schema_covers_json_output_keys() {
    for spec in COMMAND_SPECS {
        let schema = schema_of(spec.mcp_tool_name);
        let props = properties(&schema);
        let undeclared: Vec<&str> = spec
            .json_output_keys
            .iter()
            .copied()
            .filter(|key| !props.contains_key(*key))
            .collect();
        assert!(
            undeclared.is_empty(),
            "{}: json_output_keys missing from outputSchema: {undeclared:?}",
            spec.mcp_tool_name
        );
    }
    for verb in READ_VERBS {
        let spec = COMMAND_SPECS
            .iter()
            .find(|spec| spec.name == verb)
            .unwrap_or_else(|| panic!("{verb}: core verb is registered"));
        assert_eq!(
            spec.json_output_keys.get(..2),
            Some(&["ok", "doc_id"][..]),
            "{verb}: json_output_keys list doc_id right after ok"
        );
    }
    let query = COMMAND_SPECS
        .iter()
        .find(|spec| spec.name == "query")
        .expect("query is registered");
    for key in QUERY_EXTRA_KEYS {
        assert!(
            query.json_output_keys.contains(&key),
            "query json_output_keys missing {key}"
        );
    }
}

#[test]
fn tools_list_with_output_schema_only_adds_output_schema() {
    let core: BTreeSet<&str> = core_tools().into_iter().collect();
    for profile in PROFILES {
        let plain = generate_mcp_tools_list(profile);
        let with_schema = generate_mcp_tools_list_with_output_schema(profile);
        let plain = plain.as_array().expect("tools/list is an array");
        let with_schema = with_schema.as_array().expect("tools/list is an array");
        assert_eq!(with_schema.len(), plain.len(), "{profile:?}: same tool count");
        for (tool, base) in with_schema.iter().zip(plain) {
            let name = base
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_else(|| panic!("{profile:?}: tool name"));
            let spec = find_command_spec(name)
                .unwrap_or_else(|| panic!("{profile:?} {name}: spec is registered"));
            assert_eq!(
                to_text(base),
                to_text(&spec.to_mcp_tool_json()),
                "{profile:?} {name}: the plain entry is exactly to_mcp_tool_json"
            );
            let obj = tool
                .as_object()
                .unwrap_or_else(|| panic!("{profile:?} {name}: tool is an object"));
            let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
            let mut base_keys: Vec<&str> = base
                .as_object()
                .unwrap_or_else(|| panic!("{profile:?} {name}: plain tool is an object"))
                .keys()
                .map(String::as_str)
                .collect();
            if core.contains(name) {
                base_keys.push("outputSchema");
                assert_eq!(
                    keys, base_keys,
                    "{profile:?} {name}: outputSchema is appended after the plain keys"
                );
                assert_eq!(
                    obj.get("outputSchema"),
                    core_output_schema(name).as_ref(),
                    "{profile:?} {name}: outputSchema is core_output_schema"
                );
            } else {
                assert_eq!(
                    keys, base_keys,
                    "{profile:?} {name}: non-core tools carry no outputSchema"
                );
            }
            // 过滤重建（不用 Map::remove，避免 preserve_order 下 swap_remove 打乱键序）后逐字节比较
            let stripped: Map<String, Value> = obj
                .iter()
                .filter(|(key, _)| key.as_str() != "outputSchema")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            assert_eq!(
                to_text(&stripped),
                to_text(base),
                "{profile:?} {name}: only outputSchema is added"
            );
        }
    }
}

#[test]
fn cli_outputs_conform_to_output_schema() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    for name in SAMPLES {
        stage(&public_fixture(name), &dir.join(name));
    }
    let project = dir.join("project");
    std::fs::create_dir(&project).expect("create project directory");
    for name in ["lineweights.dwg", "title_block-iso.dwg"] {
        stage(&public_fixture(name), &project.join(name));
    }
    stage(&repo_file("examples/apartment.json"), &dir.join("apartment.json"));

    let at = |name: &str| path_str(&dir.join(name)).to_owned();
    let (title, weights, map) = (at("title_block-iso.dwg"), at("lineweights.dwg"), at("map-of-uae.dwg"));
    let (rev_a, rev_b) = (at("sample_AC1014.dwg"), at("sample_AC1015.dwg"));
    let (jpg, svg, pdf) = (at("r.jpg"), at("r.svg"), at("r.pdf"));
    let (rev_dxf, apt_dxf, apartment) = (at("rev.dxf"), at("apt.dxf"), at("apartment.json"));
    let project = path_str(&project).to_owned();

    let cases = [
        case("inspect", "cad_inspect", &["inspect", &title, "--json"], Some("inspect"), "texts"),
        case(
            "inspect --layout all",
            "cad_inspect",
            &["inspect", &title, "--layout", "all", "--json"],
            Some("inspect"),
            "layouts_inspected",
        ),
        case("query", "cad_query", &["query", &title, "--json"], None, "entities"),
        case("query --text", "cad_query", &["query", &title, "--text", "A", "--json"], None, "hits"),
        case(
            "query --instances",
            "cad_query",
            &["query", &title, "--instances", "--json"],
            None,
            "instances",
        ),
        case("measure", "cad_measure", &["measure", &weights, "--json"], None, "by_layer"),
        case(
            "measure --loops",
            "cad_measure",
            &["measure", &weights, "--loops", "--json"],
            None,
            "loops",
        ),
        case(
            "measure --layout all",
            "cad_measure",
            &["measure", &weights, "--layout", "all", "--json"],
            None,
            "total_net_area",
        ),
        case("render jpg", "cad_render", &["render", &title, "-o", &jpg, "--json"], None, "width"),
        case(
            "render svg",
            "cad_render",
            &["render", &title, "-o", &svg, "--json"],
            None,
            "elements_written",
        ),
        case(
            "render pdf",
            "cad_render",
            &["render", &title, "-o", &pdf, "--json"],
            None,
            "total_pages",
        ),
        case("audit", "cad_audit", &["audit", &map, "--json"], None, "dim_anomalies"),
        case(
            "audit --layout all",
            "cad_audit",
            &["audit", &map, "--layout", "all", "--json"],
            None,
            "layouts_data",
        ),
        case("audit directory", "cad_audit", &["audit", &project, "--json"], None, "project_graph"),
        case("diff", "cad_diff", &["diff", &rev_a, &rev_b, "--json"], None, "changes"),
        case(
            "annotate --note",
            "cad_annotate",
            &["annotate", &title, "-o", &rev_dxf, "--note", "0,0,check", "--json"],
            None,
            "annotations_added",
        ),
        case(
            "annotate --create",
            "cad_annotate",
            &["annotate", "--create", &apartment, "-o", &apt_dxf, "--json"],
            None,
            "entities_created",
        ),
    ];

    let mut violations = Vec::new();
    for c in &cases {
        let out = cli_json(&c.args, dir);
        let value = match c.inner {
            Some(key) => {
                assert!(
                    out.as_object().is_some_and(|obj| obj.contains_key(key)),
                    "{}: output has an {key} object",
                    c.label
                );
                &out[key]
            }
            None => &out,
        };
        let schema = schema_of(c.tool);
        assert!(
            value.as_object().is_some_and(|obj| obj.contains_key(c.witness)),
            "{}: output has {}",
            c.label,
            c.witness
        );
        assert!(
            properties(&schema)
                .get(c.witness)
                .is_some_and(|sub| sub.get("type").is_some()),
            "{}: {} declares a type for {}",
            c.label,
            c.tool,
            c.witness
        );
        if let Err(e) = conforms(&schema, value, "$") {
            violations.push(format!("{} ({}): {e}", c.label, c.tool));
        }
    }
    assert!(
        violations.is_empty(),
        "CLI outputs violate outputSchema:\n{}",
        violations.join("\n")
    );
}
