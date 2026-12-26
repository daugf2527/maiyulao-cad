//! B4: Single Declarative `CommandSpec` Registry (`command_spec.rs`).
//!
//! Declares all 7 orthogonal core verbs (`inspect`, `query`, `measure`, `render`,
//! `audit`, `diff`, `annotate`), CLI meta-commands (`doctor`, `schema`, `mcp`),
//! and domain/legacy profile extensions in ONE declarative registry. Both
//! [`generate_cli_schema_json`] and [`generate_mcp_tools_list`] project directly
//! from `CommandSpec`, guaranteeing 100% zero flag drift between CLI schema
//! introspection and MCP `inputSchema`.

use crate::elicitation::VerbKind;
use crate::reason_codes::{ALL, REASON_CODES_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

/// Crate & CLI schema version reported by [`generate_cli_schema_json`].
pub const SPEC_VERSION: &str = env!("CARGO_PKG_VERSION");

/// All 16 legacy CLI subcommand aliases preserved for backward compatibility.
pub const LEGACY_CLI_ALIASES: &[&str] = &[
    "crop",
    "pdf",
    "svg",
    "tile",
    "search",
    "loops",
    "stats",
    "frames",
    "health",
    "batch",
    "catalog-search",
    "match-symbol",
    "axes",
    "cross-check",
    "overlay-check",
    "pmi",
];

/// Canonical AI-Agent invariants reported in top-level CLI schema introspection.
pub const AGENT_INVARIANTS: &[&str] = &[
    "Always pass --json on commands for pure machine-readable JSON on stdout (failures emit {ok:false,error_code,message,hint}).",
    "inspect --json defaults to context-safe summary_mode: entity_rows omitted, texts/dims/callout_clusters capped at 80; pass a directory to inspect to build a searchable catalog.",
    "query supports spatial RTree filters, --text <pattern> (file or catalog directory), and --instances; measure handles BOM stats and --loops; render routes by -o extension (.pdf/.svg/.jpg) or --tiles.",
    "--norm expects [0..1] fractions (u0,v0,u1,v1), NOT 0..1000; --bbox xmin,ymin,xmax,ymax accepts negative coordinates directly.",
    "Keep VLM crops <=100KB (--max-kb 100 --max-px 1200) and always check needs_oda_fallback and elicitation in inspect/measure/audit output.",
];

/// MCP server tool exposure profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpProfile {
    /// Embedded CAD JS/TS compiler profile exposing only the single `cad_eval` tool (default).
    #[default]
    Compiler,
    /// Legacy/test profile: 7 orthogonal core tools (`cad_inspect`..`cad_annotate`).
    Core,
    /// Legacy/test profile: 7 core tools + AEC domain tools (`cad_axes`, `cad_cross_check`, `cad_overlay_check`).
    Aec,
    /// Legacy/test profile: 7 core tools + MCAD domain tools (`cad_pmi`).
    Mcad,
    /// Legacy/test profile: 7 core tools + 10 legacy alias tools (17 tools total, matching `mcp_stdio.rs` `full` profile).
    Full,
    /// Legacy/test profile: 7 core tools + 10 legacy alias tools + AEC & MCAD domain tools (21 tools).
    Extended,
}

impl McpProfile {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "core" => Self::Core,
            "aec" => Self::Aec,
            "mcad" => Self::Mcad,
            "full" => Self::Full,
            "extended" | "domains" | "all" => Self::Extended,
            "compiler" | "code" => Self::Compiler,
            _ => Self::Compiler,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Aec => "aec",
            Self::Mcad => "mcad",
            Self::Full => "full",
            Self::Extended => "extended",
            Self::Compiler => "compiler",
        }
    }
}

/// Abstract parameter type mapped deterministically into CLI schema and MCP JSON Schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArgType {
    String,
    Path,
    PathArray,
    Integer,
    Number,
    Boolean,
    Csv,
    StringArray,
    Bbox,
    JsonOrPath,
    ObjectArray,
}

impl ArgType {
    pub fn cli_type_name(&self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Path => "path",
            Self::PathArray => "path[]",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "bool",
            Self::Csv => "csv",
            Self::StringArray => "string[]",
            Self::Bbox => "string",
            Self::JsonOrPath => "json|path",
            Self::ObjectArray => "object[]",
        }
    }

    pub fn mcp_schema_type(&self) -> Value {
        match self {
            Self::String | Self::Path => json!("string"),
            Self::Integer => json!("integer"),
            Self::Number => json!("number"),
            Self::Boolean => json!("boolean"),
            Self::Csv => json!(["array", "string"]),
            Self::StringArray | Self::PathArray | Self::ObjectArray => json!("array"),
            Self::Bbox => json!(["string", "array"]),
            Self::JsonOrPath => json!(["string", "object"]),
        }
    }
}

/// Declarative specification for a single positional argument or named CLI/MCP flag.
#[derive(Debug, Clone, Copy)]
pub struct ArgSpec {
    /// Canonical snake_case parameter name.
    pub name: &'static str,
    /// Optional distinct MCP property key in `inputSchema.properties` (defaults to `name`).
    pub mcp_name: Option<&'static str>,
    /// CLI flag spelling (e.g. `Some("--gap-tol")`), or `None` for positional arguments.
    pub cli_flag: Option<&'static str>,
    /// Optional single-letter CLI short flag (e.g. `Some("-o")`).
    pub short: Option<&'static str>,
    /// Parameter data type.
    pub arg_type: ArgType,
    /// Whether this argument is required.
    pub required: bool,
    /// Optional JSON literal representing the default value (e.g. `"\"auto\""`, `"false"`, `"80"`).
    pub default_json: Option<&'static str>,
    /// Allowed enum values, if restricted.
    pub enum_values: &'static [&'static str],
    /// Human & AI-Agent description.
    pub description: &'static str,
    /// If `true`, emitted in CLI schema only (e.g. `--json`, `--note`, `--no-vertices`).
    pub cli_only: bool,
    /// If `true`, emitted in MCP `inputSchema.properties` only (e.g. `notes`, `return_base64`, `max_anomalies`, `include_vertices`).
    pub mcp_only: bool,
    /// Optional custom JSON Schema literal for structured MCP properties (such as object-array `notes`).
    pub mcp_schema_json: Option<&'static str>,
}

impl ArgSpec {
    /// Effective MCP property name (`self.mcp_name.unwrap_or(self.name)`).
    pub const fn effective_mcp_name(&self) -> &'static str {
        match self.mcp_name {
            Some(alias) => alias,
            None => self.name,
        }
    }

    pub fn parsed_default(&self) -> Option<Value> {
        self.default_json
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
    }

    pub fn to_cli_schema_value(&self) -> Value {
        let mut obj = Map::new();
        if let Some(flag) = self.cli_flag {
            obj.insert("name".into(), json!(flag));
            obj.insert("canonical_key".into(), json!(self.name));
        } else {
            obj.insert("name".into(), json!(self.name));
        }
        if let Some(mcp_alias) = self.mcp_name {
            obj.insert("mcp_key".into(), json!(mcp_alias));
        }
        if let Some(short) = self.short {
            obj.insert("short".into(), json!(short));
        }
        obj.insert("type".into(), json!(self.arg_type.cli_type_name()));
        obj.insert("required".into(), json!(self.required));
        if let Some(default_val) = self.parsed_default() {
            obj.insert("default".into(), default_val);
        }
        if !self.enum_values.is_empty() {
            obj.insert("enum".into(), json!(self.enum_values));
        }
        obj.insert("description".into(), json!(self.description));
        if self.cli_only {
            obj.insert("cli_only".into(), json!(true));
        }
        Value::Object(obj)
    }

    pub fn to_mcp_property_schema(&self) -> Value {
        if let Some(raw_override) = self.mcp_schema_json {
            if let Ok(mut custom) = serde_json::from_str::<Value>(raw_override) {
                if let Some(obj) = custom.as_object_mut() {
                    if !obj.contains_key("description") && !self.description.is_empty() {
                        obj.insert("description".into(), json!(self.description));
                    }
                    if !obj.contains_key("default") {
                        if let Some(def) = self.parsed_default() {
                            obj.insert("default".into(), def);
                        }
                    }
                }
                return custom;
            }
        }

        let mut obj = Map::new();
        obj.insert("type".into(), self.arg_type.mcp_schema_type());
        match self.arg_type {
            ArgType::Csv | ArgType::StringArray | ArgType::PathArray => {
                obj.insert("items".into(), json!({ "type": "string" }));
            }
            ArgType::ObjectArray => {
                obj.insert("items".into(), json!({ "type": "object" }));
            }
            ArgType::Bbox => {
                // Array bounds follow parse_bbox_value; these keywords do not constrain CSV.
                // Two-coordinate points such as axes.locate have an explicit schema override.
                obj.insert("items".into(), json!({ "type": "number" }));
                obj.insert("minItems".into(), json!(4));
                obj.insert("maxItems".into(), json!(4));
            }
            _ => {}
        }
        if let Some(default_val) = self.parsed_default() {
            obj.insert("default".into(), default_val);
        }
        if !self.enum_values.is_empty() {
            obj.insert("enum".into(), json!(self.enum_values));
        }
        obj.insert("description".into(), json!(self.description));
        Value::Object(obj)
    }
}

/// Declarative specification for a single CLI subcommand / MCP tool.
#[derive(Debug, Clone, Copy)]
pub struct CommandSpec {
    /// CLI subcommand name (e.g. `"inspect"`, `"measure"`).
    pub name: &'static str,
    /// MCP tool name (e.g. `"cad_inspect"`, `"cad_measure"`), or `""` for CLI-only meta/alias commands.
    pub mcp_tool_name: &'static str,
    /// Associated core [`VerbKind`] (for elicitation verb gating).
    pub verb: VerbKind,
    /// Concise summary shared across CLI schema and MCP tool description.
    pub summary: &'static str,
    /// Output format family descriptor.
    pub output_kind: &'static str,
    /// Complete ordered list of positional args, CLI flags, and MCP-only properties.
    pub args: &'static [ArgSpec],
    /// Top-level JSON keys emitted by this command.
    pub json_output_keys: &'static [&'static str],
    /// Example CLI invocations.
    pub examples: &'static [&'static str],
}

impl CommandSpec {
    fn key_flags_list(&self) -> Vec<String> {
        let mut out = Vec::new();
        for arg in self.args {
            if arg.mcp_only {
                continue;
            }
            if let Some(flag) = arg.cli_flag {
                if let Some(short) = arg.short {
                    out.push(format!("{short}/{flag}"));
                } else {
                    out.push(flag.to_string());
                }
            } else if !arg.required {
                out.push(format!("[{}]", arg.name));
            }
        }
        out
    }

    /// Project this `CommandSpec` into a top-level summary entry for `generate_cli_schema_json()`.
    pub fn to_cli_summary_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("name".into(), json!(self.name));
        obj.insert("command".into(), json!(self.name));
        if !self.mcp_tool_name.is_empty() {
            obj.insert("mcp_tool".into(), json!(self.mcp_tool_name));
        }
        obj.insert("summary".into(), json!(self.summary));
        obj.insert("key_flags".into(), json!(self.key_flags_list()));
        obj.insert("output_kind".into(), json!(self.output_kind));
        Value::Object(obj)
    }

    /// Project this `CommandSpec` into a CLI command detail schema JSON object.
    pub fn to_cli_detail_json(&self) -> Value {
        let positional: Vec<Value> = self
            .args
            .iter()
            .filter(|a| !a.mcp_only && a.cli_flag.is_none())
            .map(ArgSpec::to_cli_schema_value)
            .collect();
        let flags: Vec<Value> = self
            .args
            .iter()
            .filter(|a| !a.mcp_only && a.cli_flag.is_some())
            .map(ArgSpec::to_cli_schema_value)
            .collect();
        let mut obj = Map::new();
        obj.insert("ok".into(), json!(true));
        obj.insert("tool".into(), json!("maiyulao-cad"));
        obj.insert("version".into(), json!(SPEC_VERSION));
        obj.insert("name".into(), json!(self.name));
        obj.insert("command".into(), json!(self.name));
        if !self.mcp_tool_name.is_empty() {
            obj.insert("mcp_tool".into(), json!(self.mcp_tool_name));
        }
        obj.insert("verb".into(), json!(self.verb));
        obj.insert("summary".into(), json!(self.summary));
        obj.insert("output_kind".into(), json!(self.output_kind));
        obj.insert("key_flags".into(), json!(self.key_flags_list()));
        obj.insert("args".into(), Value::Array(positional));
        obj.insert("flags".into(), Value::Array(flags));
        if let Some(create) = self.args.iter().find(|a| a.name == "create") {
            obj.insert("drawing_schema".into(), create.to_mcp_property_schema());
        }
        if let Some(edit) = self.args.iter().find(|a| a.name == "edit") {
            obj.insert("edit_schema".into(), edit.to_mcp_property_schema());
        }
        obj.insert("json_output_keys".into(), json!(self.json_output_keys));
        obj.insert("examples".into(), json!(self.examples));
        Value::Object(obj)
    }

    /// Project this `CommandSpec` into an MCP tool definition (`{name, description, inputSchema}`).
    pub fn to_mcp_tool_json(&self) -> Value {
        let mut properties = Map::new();
        let mut required = Vec::new();
        for arg in self.args {
            if arg.cli_only {
                continue;
            }
            let mcp_key = arg.effective_mcp_name();
            properties.insert(mcp_key.to_string(), arg.to_mcp_property_schema());
            if arg.required {
                required.push(mcp_key);
            }
        }
        // MCP tool annotations (2025-03-26 spec): truthful hints for client
        // approval UX and MCP directory quality scoring. Every tool runs
        // locally on local files -- no network access, no upload -- so
        // `openWorldHint` is always false. The write set below creates or
        // exports files; `cad_annotate` is the only tool that edits drawing
        // content, hence the only destructive one. Read tools can still
        // write when an explicit optional export argument (e.g. `csv_dir`,
        // `export_pdf`) is supplied. Repeating any tool with the same
        // arguments yields the same result, so all are idempotent.
        let read_only = !matches!(
            self.mcp_tool_name,
            "cad_render"
                | "cad_annotate"
                | "cad_crop"
                | "cad_svg"
                | "cad_pdf"
                | "cad_tile"
                | "cad_batch"
        );
        let destructive = self.mcp_tool_name == "cad_annotate";
        json!({
            "name": self.mcp_tool_name,
            "description": self.summary,
            "inputSchema": {
                "type": "object",
                "properties": Value::Object(properties),
                "required": required,
            },
            "annotations": {
                "readOnlyHint": read_only,
                "destructiveHint": destructive,
                "idempotentHint": true,
                "openWorldHint": false
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Shared Reusable ArgSpec Constructors (const fn)
// ---------------------------------------------------------------------------

const fn pos(
    name: &'static str,
    arg_type: ArgType,
    required: bool,
    description: &'static str,
) -> ArgSpec {
    ArgSpec {
        name,
        mcp_name: None,
        cli_flag: None,
        short: None,
        arg_type,
        required,
        default_json: None,
        enum_values: &[],
        description,
        cli_only: false,
        mcp_only: false,
        mcp_schema_json: None,
    }
}

#[allow(clippy::too_many_arguments)]
const fn flg(
    name: &'static str,
    cli_flag: &'static str,
    short: Option<&'static str>,
    arg_type: ArgType,
    required: bool,
    default_json: Option<&'static str>,
    enum_values: &'static [&'static str],
    description: &'static str,
) -> ArgSpec {
    ArgSpec {
        name,
        mcp_name: None,
        cli_flag: Some(cli_flag),
        short,
        arg_type,
        required,
        default_json,
        enum_values,
        description,
        cli_only: false,
        mcp_only: false,
        mcp_schema_json: None,
    }
}

#[allow(clippy::too_many_arguments)]
const fn flg_mapped(
    name: &'static str,
    mcp_name: &'static str,
    cli_flag: &'static str,
    short: Option<&'static str>,
    arg_type: ArgType,
    required: bool,
    default_json: Option<&'static str>,
    enum_values: &'static [&'static str],
    description: &'static str,
) -> ArgSpec {
    ArgSpec {
        name,
        mcp_name: Some(mcp_name),
        cli_flag: Some(cli_flag),
        short,
        arg_type,
        required,
        default_json,
        enum_values,
        description,
        cli_only: false,
        mcp_only: false,
        mcp_schema_json: None,
    }
}

#[allow(clippy::too_many_arguments)]
const fn flg_cli_only(
    name: &'static str,
    cli_flag: &'static str,
    short: Option<&'static str>,
    arg_type: ArgType,
    required: bool,
    default_json: Option<&'static str>,
    enum_values: &'static [&'static str],
    description: &'static str,
) -> ArgSpec {
    ArgSpec {
        name,
        mcp_name: None,
        cli_flag: Some(cli_flag),
        short,
        arg_type,
        required,
        default_json,
        enum_values,
        description,
        cli_only: true,
        mcp_only: false,
        mcp_schema_json: None,
    }
}

const fn mcp_prop(
    name: &'static str,
    arg_type: ArgType,
    required: bool,
    default_json: Option<&'static str>,
    enum_values: &'static [&'static str],
    description: &'static str,
    mcp_schema_json: Option<&'static str>,
) -> ArgSpec {
    ArgSpec {
        name,
        mcp_name: None,
        cli_flag: None,
        short: None,
        arg_type,
        required,
        default_json,
        enum_values,
        description,
        cli_only: false,
        mcp_only: true,
        mcp_schema_json,
    }
}

const ARG_JSON_CLI_ONLY: ArgSpec = flg_cli_only(
    "json",
    "--json",
    None,
    ArgType::Boolean,
    false,
    Some("false"),
    &[],
    "Output machine-readable JSON on stdout (recommended for AI Agents)",
);

const ARG_LAYOUT: ArgSpec = flg(
    "layout",
    "--layout",
    None,
    ArgType::String,
    false,
    Some("\"auto\""),
    &[],
    "Layout name ('auto' picks richest layout, 'all' for multi-page PDF, 'Model', or PaperSpace name)",
);

const ARG_NO_ROTATE: ArgSpec = flg(
    "no_rotate",
    "--no-rotate",
    None,
    ArgType::Boolean,
    false,
    Some("false"),
    &[],
    "Disable automatic UCS rotation normalization",
);

const ARG_BBOX: ArgSpec = flg(
    "bbox",
    "--bbox",
    None,
    ArgType::Bbox,
    false,
    None,
    &[],
    "Optional CAD world bbox 'xmin,ymin,xmax,ymax' or [xmin,ymin,xmax,ymax] (negative coordinates supported)",
);

const ARG_NORM: ArgSpec = flg(
    "norm",
    "--norm",
    None,
    ArgType::Bbox,
    false,
    None,
    &[],
    "Optional normalized bbox in [0..1]: u0,v0,u1,v1",
);

const ARG_LAYERS_MAPPED: ArgSpec = flg_mapped(
    "layer",
    "layers",
    "--layer",
    None,
    ArgType::Csv,
    false,
    None,
    &[],
    "Optional layer filter list or comma-separated string (e.g. A-WALL,A-DOOR)",
);

const ARG_INCLUDE_OCCLUDED: ArgSpec = flg(
    "include_occluded",
    "--include-occluded",
    None,
    ArgType::Boolean,
    false,
    Some("false"),
    &[],
    "Include entities/texts occluded behind higher-draw-order WIPEOUT masks",
);

const ARG_ALLOW_EXTERNAL_XREFS: ArgSpec = flg(
    "allow_external_xrefs",
    "--allow-external-xrefs",
    None,
    ArgType::Boolean,
    false,
    Some("false"),
    &[],
    "Allow resolving external XREFs outside the drawing's directory tree",
);

const ARG_CONTEXT: ArgSpec = flg(
    "context",
    "--context",
    None,
    ArgType::JsonOrPath,
    false,
    None,
    &[],
    "Inline ProjectContext JSON or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)",
);

const ARG_SAVE_CONTEXT: ArgSpec = flg(
    "save_context",
    "--save-context",
    None,
    ArgType::Boolean,
    false,
    Some("false"),
    &[],
    "Atomically merge and persist answered --context fields into <drawing_dir>/.maiyulao-context.toml",
);

const ARG_STANDARDS: ArgSpec = flg(
    "standards",
    "--standards",
    None,
    ArgType::Path,
    false,
    None,
    &[],
    "External engineering standards pack (.dws, .dwt, .toml, or .json) for compliance checking",
);

const ARG_LAYER_STATE: ArgSpec = flg(
    "layer_state",
    "--layer-state",
    None,
    ArgType::Path,
    false,
    None,
    &[],
    "External AutoCAD .las layer-state file to validate drawing layer properties against",
);

const ARG_LISP: ArgSpec = flg(
    "lisp",
    "--lisp",
    None,
    ArgType::String,
    false,
    None,
    &[],
    "Read-only step-budgeted AutoLISP probe expression (e.g. '(sslength (ssget \"X\"))')",
);

const ARG_SHEET_SET: ArgSpec = flg(
    "sheet_set",
    "--sheet-set",
    None,
    ArgType::Path,
    false,
    None,
    &[],
    "Optional AutoCAD .dst Sheet Set file for resolving AcSm dynamic fields (auto-discovers unambiguous sibling .dst when omitted)",
);

const ARG_ACCORE_PLUGIN: ArgSpec = flg(
    "accore_plugin",
    "--accore-plugin",
    None,
    ArgType::Path,
    false,
    None,
    &[],
    "Optional AutoCAD/ZWCAD plugin (.arx/.dbx/.dll/.vlx/.fas/.lsp) to stage or execute headlessly via MAIYULAO_ACCORE_BIN",
);

const ARG_THEME: ArgSpec = flg(
    "theme",
    "--theme",
    None,
    ArgType::String,
    false,
    Some("\"color\""),
    &["color", "dark", "bw"],
    "Color rendering theme (color | dark | bw)",
);

const ARG_WITH_AXES: ArgSpec = flg(
    "with_axes",
    "--with-axes",
    None,
    ArgType::Boolean,
    false,
    Some("false"),
    &[],
    "Attach structural axis grid coordinates (e.g. '2-3轴交B-C轴') to results",
);

const NOTES_MCP_SCHEMA_JSON: &str = r#"{
    "type": "array",
    "description": "Review annotations [{x, y, message, radius?, severity?}]",
    "items": {
        "type": "object",
        "properties": {
            "x": { "type": "number", "description": "CAD world X coordinate" },
            "y": { "type": "number", "description": "CAD world Y coordinate" },
            "message": { "type": "string", "description": "Review callout text" },
            "radius": { "type": "number", "description": "Optional revcloud radius in CAD units" },
            "severity": { "type": "string", "description": "Optional severity level (info, warning, critical)" }
        },
        "required": ["x", "y", "message"]
    }
}"#;

const OVERLAY_FILES_MCP_SCHEMA_JSON: &str = r#"{
    "type": "array",
    "items": { "type": "string" },
    "minItems": 2,
    "description": "List of >=2 .dwg/.dxf files (first is master reference)"
}"#;

// ---------------------------------------------------------------------------
// Per-Command Declarative Arg Tables (7 Orthogonal Core Verbs)
// ---------------------------------------------------------------------------

const INSPECT_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg/.dxf file or directory of drawings"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg_cli_only("preview", "--preview", None, ArgType::Path, false, None, &[], "Optional path to render an overview JPEG alongside inspect"),
    flg_cli_only("theme", "--theme", None, ArgType::String, false, Some("\"color\""), &["color", "dark", "bw"], "Color theme for --preview"),
    flg_cli_only("ctb", "--ctb", None, ArgType::Path, false, None, &[], "Optional AutoCAD .ctb plot-style file for --preview"),
    flg_cli_only("grid", "--grid", None, ArgType::Boolean, false, Some("false"), &[], "Overlay CAD world coordinate ruler grid on --preview"),
    flg_cli_only("max_px", "--max-px", None, ArgType::Integer, false, Some("980"), &[], "Max image edge in pixels for --preview"),
    flg_cli_only("max_kb", "--max-kb", None, ArgType::Integer, false, Some("98"), &[], "Target max JPEG file size in KB for --preview"),
    flg("fields", "--fields", None, ArgType::String, false, None, &[], "Optional comma-separated top-level inspect fields to retain (always preserves ok and *_truncated/*_total safety flags)"),
    flg("full", "--full", None, ArgType::Boolean, false, Some("false"), &[], "Return full untruncated texts, dims, and callout_clusters while preserving isomorphic schema metadata (entity_rows requires include_entities=true)"),
    flg("include_entities", "--include-entities", None, ArgType::Boolean, false, Some("false"), &[], "Include raw entity_rows (false by default even when full=true; use cad_query instead)"),
    ARG_INCLUDE_OCCLUDED,
    flg("max_texts", "--max-texts", None, ArgType::Integer, false, Some("80"), &[], "Max items for texts, dims, and callout_clusters arrays in summary mode"),
    flg("budget_tokens", "--budget-tokens", None, ArgType::Integer, false, None, &[], "Optional approximate token budget for inspect JSON (prunes lower-priority arrays with retrieval_hints; doc_id and degraded_hints are added after pruning and are not counted)"),
    flg("out", "--out", Some("-o"), ArgType::Path, false, None, &[], "Optional catalog output directory when file is a directory (default: <file>/.cadpeek_catalog)"),
    flg("recursive", "--recursive", None, ArgType::Boolean, false, Some("true"), &[], "Recursively scan subdirectories when file is a directory"),
    flg_cli_only("no_recursive", "--no-recursive", None, ArgType::Boolean, false, Some("false"), &[], "Disable recursive subdirectory scanning in directory mode"),
    flg("max_files", "--max-files", None, ArgType::Integer, false, None, &[], "Optional max files to process when file is a directory"),
    ARG_SHEET_SET,
    ARG_ALLOW_EXTERNAL_XREFS,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

const ARG_SOURCE: ArgSpec = flg(
    "source", "--source", None, ArgType::String, false, None, &[],
    "Use a live 32-digit lineage ID for a unique host entity, or a source_ref from query with the same layout. Hex handles discover native instances. Use instance:ID to resolve one exact host Model placement from the PDF origin index. Paper queries also return viewport paths. Resolve one to read model_entity. Measure reports native XY/3D lengths or the projected paper path only. Render isolates the path in PNG.",
);

const QUERY_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg/.dxf file (or catalog/drawing directory when text is set)"),
    flg_cli_only("origin_index", "--origin-index", None, ArgType::Boolean, false, Some("false"), &[], "Index Model PDF placements, optionally select one instance ID with --source"),
    flg_cli_only("returned", "--returned", None, ArgType::Path, false, None, &[], "Compare a returned drawing to --origin-index by instance and part"),
    ARG_SOURCE,
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    ARG_BBOX,
    ARG_NORM,
    ARG_LAYERS_MAPPED,
    flg_mapped(
        "entity_type",
        "types",
        "--type",
        None,
        ArgType::Csv,
        false,
        None,
        &[],
        "Optional type filter (LINE,ARC or ANY_TEXT for physical text; STITCHED_TOKEN or ATTDEF explicitly for synthetic/template items). INSERT alone returns instances, not expanded entities.",
    ),
    flg_mapped(
        "block",
        "block_name",
        "--block",
        None,
        ArgType::String,
        false,
        None,
        &[],
        "Filter entities or block instances by block name",
    ),
    flg("include_points", "--include-points", None, ArgType::Boolean, false, Some("false"), &[], "Include geometry vertex points on each returned entity"),
    ARG_INCLUDE_OCCLUDED,
    flg("include_hidden", "--include-hidden", None, ArgType::Boolean, false, Some("false"), &[], "Include entities on frozen, turned-off, or viewport-frozen layers (marks rows with layer_hidden/layer_frozen)"),
    flg("text", "--text", None, ArgType::String, false, None, &[], "Optional substring or regex pattern to search texts, tables & notes (or catalog directory)"),
    flg("regex", "--regex", None, ArgType::Boolean, false, Some("false"), &[], "Treat text pattern as case-insensitive regular expression"),
    flg("instances", "--instances", None, ArgType::Boolean, false, Some("false"), &[], "Expand INSERT/MINSERT block instances with coordinates, rotation, scale & ATTRIBs"),
    flg("include_blocks", "--include-blocks", None, ArgType::Boolean, false, Some("false"), &[], "With --instances: include referenced block definitions (base_point, attdefs, local entities) for lossless block-level rebuild"),
    flg("include_properties", "--include-properties", None, ArgType::Boolean, false, Some("false"), &[], "Add own {color, linetype, lineweight} to each row: the values stored on the object (ByLayer, ByBlock, ACI number, hundredths of mm). RGB as [r,g,b] and color book colors (with color_name) cannot be set by annotate edit. Also drawing_properties {linetypes, lineweight_display}. One layout, rows only."),
    flg("count_only", "--count-only", None, ArgType::Boolean, false, Some("false"), &[], "Count matches in one layout before pagination, without rows"),
    flg("group_by", "--group-by", None, ArgType::String, false, None, &["layer","type","block_name"], "Group counts by layer, type or block_name (instances). No offset, source, text or like_bbox."),
    flg("suggest_links","--suggest-links",None,ArgType::String,false,None,&[],"Read-only: give a Model linear DIMENSION handle to preview a width binding. No filters. Review evidence and submit proposal separately to annotate edit."),
    flg("dependencies","--dependencies",None,ArgType::String,false,None,&[],"Direct incoming/outgoing native references and transform restrictions for a top-level entity handle of Model or a sheet. No filters. Use edit.dry_run to verify a specific operation."),
    flg("like_bbox", "--like-bbox", None, ArgType::Bbox, false, None, &[], "Match-by-example template bbox 'xmin,ymin,xmax,ymax' to find all rotated/mirrored/scaled copies of an exploded symbol"),
    flg("min_score", "--min-score", None, ArgType::Number, false, Some("0.85"), &[], "Minimum geometric similarity score [0..1] for like_bbox matching"),
    flg("allow_scale", "--allow-scale", None, ArgType::Boolean, false, Some("false"), &[], "Allow scaled copies (0.5x..2.0x) when matching like_bbox"),
    flg("allow_mirror", "--allow-mirror", None, ArgType::Boolean, false, Some("false"), &[], "Allow mirrored copies when matching like_bbox"),
    ARG_WITH_AXES,
    flg("offset", "--offset", None, ArgType::Integer, false, Some("0"), &[], "Zero-based cursor offset for pagination"),
    flg("limit", "--limit", None, ArgType::Integer, false, Some("200"), &[], "Maximum items to return (0 = unlimited for geometry/instances)"),
    flg("snapshot_version", "--snapshot-version", None, ArgType::String, false, None, &[], "Optional snapshot_version token from a previous page; fails with INPUT_CHANGED if the drawing changed between pages"),
    ARG_ALLOW_EXTERNAL_XREFS,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

const MEASURE_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_SOURCE,
    ARG_LAYOUT,
    ARG_BBOX,
    ARG_NORM,
    ARG_LAYERS_MAPPED,
    ARG_NO_ROTATE,
    flg("block", "--block", None, ArgType::String, false, None, &[], "Optional block name substring filter when instances=true"),
    flg("loops", "--loops", None, ArgType::Boolean, false, Some("false"), &[], "Extract individual closed planar polygon loops with area_m2 and contained_texts"),
    flg("rooms", "--rooms", None, ArgType::Boolean, false, Some("false"), &[], "Extract semantic enclosed rooms (excluding Axes/grid seams, bridging open doorways, subtracting columns) with room-area and seat-capacity schedule reconciliation"),
    flg("symbols", "--symbols", None, ArgType::Boolean, false, Some("false"), &[], "Count exploded vector symbols via structural legend-table matching and 0-layer unsupervised clustering (rotation/mirror/scale invariant with legend exclusion)"),
    flg("line_faces", "--line-faces", None, ArgType::Boolean, false, Some("false"), &[], "Single-layout LINE faces in scene XY before gap repair, hole deduction and area filters. Use loops for edge sources. CLI requires JSON."),
    flg("only", "--only", None, ArgType::String, false, None, &["blocks", "lengths"], "Skip area solving and return grouped blocks or Model lengths in drawing units with separate meter conversion evidence",),
    flg("mixed_faces", "--mixed-faces", None, ArgType::Boolean, false, Some("false"), &[], "Compare current and source-curve faces in bounded single-layout partitions before gap repair and area rules. CLI requires JSON."),
    flg("min_area", "--min-area", None, ArgType::Number, false, Some("0.0"), &[], "Minimum polygon area in CAD squared units when loops=true"),
    flg_cli_only("no_vertices", "--no-vertices", None, ArgType::Boolean, false, Some("false"), &[], "Omit polygon vertex coordinates from --loops output"),
    mcp_prop("include_vertices", ArgType::Boolean, false, Some("true"), &[], "Include polygon vertices on each loop when loops=true", None),
    flg("instances", "--instances", None, ArgType::Boolean, false, Some("false"), &[], "Emit per-INSERT/MINSERT coordinates, rotation, scale, handle & attributes"),
    flg("unit", "--unit", None, ArgType::String, false, Some("\"auto\""), &["auto", "mm", "cm", "m", "in", "ft"], "Explicit drawing length unit override"),
    flg("scale", "--scale", None, ArgType::Number, false, None, &[], "Optional linear scale multiplier (e.g. 20 for 1:20 detail view)"),
    flg("include_nonplot_layers", "--include-nonplot-layers", None, ArgType::Boolean, false, Some("false"), &[], "Include non-plotting layers (Defpoints / Layer.plot=false) in area/loop calculations"),
    ARG_INCLUDE_OCCLUDED,
    flg("gap_tol", "--gap-tol", None, ArgType::Number, false, None, &[], "Optional endpoint snapping tolerance in CAD world units to close small open-segment drafting gaps"),
    flg("csv_dir", "--csv-dir", None, ArgType::Path, false, None, &[], "Optional directory to write blocks.csv & layers.csv"),
    flg("offset", "--offset", None, ArgType::Integer, false, Some("0"), &[], "Zero-based offset for instances or LINE face details (does not page ordinary loops)"),
    flg("limit", "--limit", None, ArgType::Integer, false, Some("200"), &[], "Max loops, LINE faces or instances to return (0 = unlimited)"),
    ARG_ALLOW_EXTERNAL_XREFS,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

const RENDER_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_SOURCE,
    flg("out", "--out", Some("-o"), ArgType::Path, true, None, &[], "Output path (.jpg/.png/.pdf/.svg/.glb, or directory when split_frames=true or tiles=true)"),
    flg("preview", "--preview", None, ArgType::Boolean, false, Some("false"), &[], "Extract embedded native DWG preview thumbnail (0ms, zero rendering) directly to --out"),
    flg("chord_tol", "--chord-tol", None, ArgType::Number, false, None, &[], "Chord tolerance in drawing units when exporting 3D .glb (default: 0.05)"),
    ARG_LAYOUT,
    ARG_BBOX,
    ARG_NORM,
    ARG_LAYERS_MAPPED,
    ARG_NO_ROTATE,
    ARG_THEME,
    flg("max_px", "--max-px", None, ArgType::Integer, false, Some("1200"), &[], "Max output edge in pixels (8..4096)"),
    flg("max_kb", "--max-kb", None, ArgType::Integer, false, Some("100"), &[], "Target max JPEG size in KB (use <=100 for VLM context windows)"),
    flg("ctb", "--ctb", None, ArgType::Path, false, None, &[], "Optional .ctb plot-style table or .stb for named PDF plot styles"),
    flg("plot", "--plot",None,ArgType::Boolean,false,Some("false"),&[],"Physical vector PDF: named 1:1 full-bleed millimeter layout or all paper sheets. No crop, frames or grid."),
    flg("stb_layers","--stb-layers",None,ArgType::String,false,None,&[],"PDF plot only: inline JSON object mapping CAD layers to named STB styles."),
    flg("grid", "--grid", None, ArgType::Boolean, false, Some("false"), &[], "Overlay CAD world coordinate ruler grid"),
    flg("font", "--font", None, ArgType::Path, false, None, &[], "Optional explicit TTF/TTC/OTF CJK font file path"),
    flg("shx_dir", "--shx-dir", None, ArgType::Path, false, None, &[], "Optional directory containing AutoCAD .shx fonts"),
    flg("labels_json", "--labels-json", None, ArgType::Path, false, None, &[], "Optional revcloud JSON string/file OR output path to export grounded pixel_bbox/norm_bbox labels JSON"),
    mcp_prop("return_base64", ArgType::Boolean, false, Some("false"), &[], "Include native MCP JPEG image content block in tool response", None),
    flg("split_frames", "--split-frames", None, ArgType::Boolean, false, Some("false"), &[], "Auto-detect all drawing frames and export per-sheet JPEG, PDF, or CAD sheet"),
    flg("export_cad_dir", "--export-cad-dir", None, ArgType::Path, false, None, &[], "Optional directory to physically split detected frames into standalone .dwg or .dxf files"),
    flg("cad_format", "--cad-format", None, ArgType::String, false, Some("\"dwg\""), &["dwg", "dxf"], "Format for export_cad_dir (dwg or dxf)"),
    flg("tiles", "--tiles", None, ArgType::Boolean, false, Some("false"), &[], "Generate multi-zoom Slippy XYZ or Deep-Zoom tile pyramid into out dir"),
    flg("min_zoom", "--min-zoom", None, ArgType::Integer, false, Some("0"), &[], "Minimum zoom level (when tiles=true)"),
    flg("max_zoom", "--max-zoom", None, ArgType::Integer, false, Some("4"), &[], "Maximum zoom level (when tiles=true)"),
    flg("tile_size", "--tile-size", None, ArgType::Integer, false, Some("256"), &[], "Tile width/height in pixels (when tiles=true)"),
    flg("format", "--format", None, ArgType::String, false, None, &["png", "jpg", "jpeg", "pdf", "geojson"], "Raster output format png|jpg|jpeg (out extension is adjusted to match the encoded bytes; omitted = extension decides), split_frames output format jpg|jpeg|pdf (default jpg; pdf also writes <out>/frames_all.pdf), or tile output format png|jpg|geojson when tiles=true (default png)"),
    flg("epsg", "--epsg", None, ArgType::Integer, false, None, &[], "Optional EPSG CRS override (e.g. 4490, 4326, 3857, 3301)"),
    flg("gcp", "--gcp", None, ArgType::StringArray, false, None, &[], "Optional >=2 Ground Control Points ['cad_x,cad_y,lon,lat', ...] for 4-param satellite overlay"),
    flg("renderer", "--renderer", None, ArgType::String, false, Some("\"tiny-skia\""), &["tiny-skia", "vello", "auto"], "Raster rendering backend (tiny-skia | vello | auto)"),
    ARG_ALLOW_EXTERNAL_XREFS,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

const AUDIT_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_BBOX,
    ARG_NORM,
    ARG_LAYERS_MAPPED,
    ARG_NO_ROTATE,
    flg("domain", "--domain", None, ArgType::String, false, Some("\"core\""), &["core", "aec", "mcad", "auto"], "Audit rule domain profile"),
    ARG_STANDARDS,
    ARG_LAYER_STATE,
    ARG_LISP,
    ARG_ACCORE_PLUGIN,
    ARG_WITH_AXES,
    flg("gap_tol", "--gap-tol", None, ArgType::Number, false, None, &[], "Optional endpoint snapping tolerance in CAD world units to close small open-segment drafting gaps"),
    flg("line_faces", "--line-faces", None, ArgType::Boolean, false, Some("false"), &[], "Single-layout LINE face summary before gap repair, hole deduction and area filters. CLI requires JSON."),
    mcp_prop("max_anomalies", ArgType::Integer, false, Some("150"), &[], "Maximum rows per dimension, anchor, or chain anomaly array per layout. Use 0 for totals without anomaly rows.", None),
    flg("recursive", "--recursive", None, ArgType::Boolean, false, Some("true"), &[], "Recursively scan subdirectories when file is a directory (ignored for .dst sheet sets)"),
    flg_cli_only("no_recursive", "--no-recursive", None, ArgType::Boolean, false, Some("false"), &[], "Disable recursive subdirectory scanning when file is a directory"),
    flg("max_files", "--max-files", None, ArgType::Integer, false, None, &[], "Optional max drawings to check when file is a directory or .dst sheet set"),
    ARG_ALLOW_EXTERNAL_XREFS,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

const DIFF_ARGS: &[ArgSpec] = &[
    pos("file_a", ArgType::Path, true, "Baseline (old) .dwg or .dxf file"),
    pos("file_b", ArgType::Path, true, "Revised (new) .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg("tol", "--tol", None, ArgType::Number, false, None, &[], "Spatial matching tolerance in CAD world units (default: adaptive from drawing scale)"),
    flg("auto_align", "--auto-align", None, ArgType::Boolean, false, Some("false"), &[], "Auto-align shifted, rotated, or rescaled drawings via 2D similarity RANSAC before diffing"),
    ARG_WITH_AXES,
    flg("out", "--out", Some("-o"), ArgType::Path, false, None, &[], "Optional redline output path (auto-routed by .pdf or .jpg/.jpeg extension)"),
    flg("pdf", "--pdf", None, ArgType::Path, false, None, &[], "Optional redline vector PDF output path"),
    flg("jpg", "--jpg", None, ArgType::Path, false, None, &[], "Optional redline JPEG output path"),
    ARG_THEME,
    ARG_ALLOW_EXTERNAL_XREFS,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

macro_rules! dimension_styles_schema {
    () => { r#"{"type":"array","maxItems":128,"items":{"type":"object","required":["name","text_height"],"properties":{"name":{"type":"string"},"text_height":{"type":"number","exclusiveMinimum":0},"arrow_size":{"type":"number","exclusiveMinimum":0},"arrow_type":{"enum":["architectural_tick","closed_filled"]},"extension_length":{"type":"number","minimum":0},"extension_offset":{"type":"number","minimum":0},"text_gap":{"type":"number","minimum":0},"decimals":{"type":"integer","minimum":0,"maximum":8}}}}"# };
}

macro_rules! linetypes_schema {
    () => { r#"{"type":"array","items":{"type":"object","required":["name","pattern"],"description":"pattern: up to 12 signed lengths (dash +, gap -, dot 0)"}}"# };
}

macro_rules! operations_schema {
    () => { r#"{"type":"array","minItems":1,"maxItems":500000,"items":{
        "type":"object","required":["op"],
        "description":"Ordered XY commands on Model or a sheet. One operation uses objects of one layout. For edits use lineage_id or handle_hex, and lineage_ids or handles for groups. Use ref for an earlier id in this transaction. add takes entity fields; set takes layer/color/lineweight/linetype, TEXT value, LINE from/to or linear dimension text_override/offset/from/to; set expected_old guards the values it replaces. add and set also accept start/end for from/to and text for value. LINE/ARC/CIRCLE/LWPOLYLINE: offset distance/side, trim against and pick, extend open ends to a finite boundary, join ordered open paths. Use id to name results (id.0/id.1 after a split). Transforms require etype and exact block for INSERT. Snap point: {snap,of,end?,near?,index?,base?,offset?,parameter?}; endpoint start/end, midpoint, center, vertex/quadrant index, parameter 0..1 with segment index, perpendicular, tangent, nearest, intersection of two curve refs. Use near to select among solutions.",
        "properties":{
            "op":{"enum":["add","set","offset","trim","extend","join","break","fillet","chamfer","mirror","array","bind_parameter","set_parameter","move_insert","move","copy","rotate","scale","delete","draw_order"]},
            "targets":{"type":"array","minItems":1,"maxItems":32,"items":{"type":"object","required":["of","field"],"properties":{"of":{"type":"string"},"field":{"enum":["from","to","translate","radius","attribute"]},"direction":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"number"}},"tag":{"type":"string"}}},"description":"Explicit dependents of a linear dimension. LINE fields require direction per unit change; attribute requires tag. Radius or attribute must equal the driving value."},
            "attributes":{"type":"object","additionalProperties":{"type":"string"},"description":"INSERT tag values by ATTDEF name. Use set with attributes only for an existing instance."},
            "expected_old":{"type":"object","additionalProperties":false,"minProperties":1,"properties":{"value":{"type":"string"},"text_override":{"type":"string"},"attributes":{"type":"object","additionalProperties":{"type":"string"}}},"description":"set only: current values this set replaces: TEXT value as stored or as query returns it (decoded %%c/%%d/%%p), DIMENSION text_override (\"\" and \"<>\" both mean no override), INSERT attribute tags. Declare only fields this set changes; a mismatch refuses the whole batch."},
            "keep_source":{"type":"boolean","default":true},
            "rows":{"type":"integer","minimum":1},"cols":{"type":"integer","minimum":1},
            "spacing":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"number"},"description":"Signed [dx,dy] in Model XY. Counts include original, id.0; results are row-major."},
            "radius":{"type":"number","minimum":0,"description":"FILLET on two lines; 0 makes a sharp corner."},
            "distance2":{"type":"number","exclusiveMinimum":0,"description":"Second chamfer setback; defaults to distance."},
            "picks":{"type":"array","minItems":2,"maxItems":2,"description":"One point on each retained side of crossing lines."},
            "id":{"type":"string"},"ref":{"type":"string"},"handle_hex":{"type":"string","pattern":"^[a-fA-F0-9]{1,16}$"},
            "lineage_id":{"type":"string","pattern":"^[a-fA-F0-9]{32}$","description":"Live top-level object in the input snapshot. Edits only."},
            "lineage_ids":{"type":"array","minItems":1,"items":{"type":"string","pattern":"^[a-fA-F0-9]{32}$"}},
            "type":{"type":"string"},"etype":{"type":"string"},"block":{"type":"string"},
            "layout":{"type":"string","description":"add in an edit only: name of an existing sheet for the new object. Default Model. Other operations stay on the layout of their source."},
            "layer":{"type":"string"},"color":{"type":["integer","string"],"description":"1..255, ByLayer or ByBlock"},"linetype":{"type":"string"},
            "lineweight":{"type":["integer","string"],"description":"50, 0.50mm, ByLayer, ByBlock or Default"},"text_override":{"type":"string"},"offset":{"type":"number"},
            "distance":{"type":"number","exclusiveMinimum":0},"side":{"enum":["left","right","inside","outside"]},
            "against":{"type":"array","items":{"type":"string"}},"end":{"anyOf":[{"enum":["start","end"]},{"type":["array","object"]}],"description":"extend: the end to move. add/set: alias of to."},
            "handles":{"type":"array","items":{"type":"string"}},"refs":{"type":"array","items":{"type":"string"}},
            "tolerance":{"type":"number","minimum":0},"delta":{"type":"array","items":{"type":"number"},"minItems":2,"maxItems":2},
            "angle_deg":{"type":"number"},"factor":{"type":"number","exclusiveMinimum":0}
        },
        "oneOf":[
            {"properties":{"op":{"const":"add"}},"required":["type"]},
            {"properties":{"op":{"const":"draw_order"},"handles":{"minItems":1},"refs":{"minItems":1},"to":{"enum":["back","front"]},"below":{"type":"array","minItems":1,"items":{"type":"string"},"description":"draw_order: place the objects just behind the lowest of these."}},
             "allOf":[{"oneOf":[{"required":["handles"]},{"required":["refs"]},{"required":["lineage_ids"]}]},{"oneOf":[{"required":["to"]},{"required":["below"]}]}]},
            {"properties":{"op":{"enum":["join","mirror","fillet","chamfer"]}},"oneOf":[{"required":["handles"]},{"required":["refs"]},{"required":["lineage_ids"]}],
             "anyOf":[
                {"properties":{"op":{"const":"join"}}},
                {"properties":{"op":{"const":"mirror"},"axis":{"type":"array","minItems":2,"maxItems":2,"description":"Two distinct XY points."}},"required":["axis"]},
                {"properties":{"op":{"const":"fillet"}},"required":["radius"]},
                {"properties":{"op":{"const":"chamfer"}},"required":["distance"]}
             ]},
            {"properties":{"op":{"enum":["move_insert","move","copy","rotate","scale","delete","offset","set","trim","extend","array","break","bind_parameter","set_parameter"]}},
             "oneOf":[{"required":["ref"]},{"required":["handle_hex"]},{"required":["lineage_id"]}],
             "anyOf":[
                {"properties":{"op":{"const":"move_insert"}},"required":["block","delta"]},
                {"properties":{"op":{"enum":["move","copy"]}},"required":["etype","delta"]},
                {"properties":{"op":{"const":"rotate"}},"required":["etype","center","angle_deg"]},
                {"properties":{"op":{"const":"scale"}},"required":["etype","center","factor"]},
                {"properties":{"op":{"const":"delete"}},"required":["etype"]},
                {"properties":{"op":{"const":"set"}}},
                {"properties":{"op":{"const":"trim"}},"required":["against","pick"]},
                {"properties":{"op":{"const":"extend"}},"required":["to"]},
                {"properties":{"op":{"const":"array"}},"required":["rows","cols","spacing"]},
                {"properties":{"op":{"const":"break"}},"description":"Project at (alias from) and optional to onto a curve. Closed paths require both points and remove the forward interval.","oneOf":[{"required":["at"]},{"required":["from"]}]},
                {"properties":{"op":{"const":"bind_parameter"},"parameter":{"type":"string"}},"required":["parameter","targets"]},
                {"properties":{"op":{"const":"set_parameter"},"parameter":{"type":"string"},"value":{"type":"number","exclusiveMinimum":0}},"required":["parameter","value"]},
                {"properties":{"op":{"const":"offset"}},"required":["distance","side"]}
             ]}
        ]
    }}"# };
}

const DRAWING_SCHEMA: &str = concat!(r#"{
    "type":"object","additionalProperties":false,"required":["units"],
    "anyOf":[{"required":["entities"]},{"required":["operations"]}],
    "properties":{
        "units":{"enum":["mm","cm","m","in","ft"]},
        "dimension_height":{"type":"number","exclusiveMinimum":0},
        "point_display_mode":{"enum":[0,1,2,3,4,32,33,34,35,36,64,65,66,67,68,96,97,98,99,100],"default":0,"description":"Drawing-wide $PDMODE marker shape for native POINT entities."},
        "point_display_size":{"type":"number","default":0,"description":"Drawing-wide $PDSIZE: positive = drawing units, zero = default, negative = viewport percentage in viewers that support it."},
        "wipeout_frame":{"enum":[0,1,2],"description":"Drawing-wide WIPEOUT frame: 0 hidden, 1 shown and plotted, 2 shown but not plotted."},
        "dimension_styles":"#,dimension_styles_schema!(),r#",
        "layouts":{"type":"array","maxItems":64,"items":{"type":"object","required":["name","paper_mm","viewports"],"properties":{
            "name":{"type":"string"},"paper_mm":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"number","exclusiveMinimum":0}},
            "plot_style":{"type":"string","description":"CTB/STB filename; supply the matching file explicitly at plot time."},
            "plot_scale":{"const":"1:1"},"plot_lineweights":{"type":"boolean","default":true},"plot_offset_mm":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"number"}},
            "viewports":{"type":"array","minItems":1,"items":{"type":"object","required":["center","size","view_center"],"oneOf":[{"required":["view_height"]},{"required":["scale"]}],
                "properties":{"locked":{"type":"boolean"},"scale":{"type":"number","exclusiveMinimum":0},"view_height":{"type":"number","exclusiveMinimum":0}},
                "description":"center and size in paper mm; view_center and view_height in model units, or scale denominator (50 = 1:50)."}}}}},
        "operations":"#,operations_schema!(),r#",
        "linetypes":"#,linetypes_schema!(),r#",
        "layers":{"type":"array","items":{"type":"object","required":["name"],"properties":{"name":{"type":"string"},"color":{"type":"integer","minimum":1,"maximum":255,"default":7},"lineweight":{"type":["integer","string"],"description":"50 or 0.50mm"},"linetype":{"type":"string"},"plot":{"type":"boolean"}}}},
        "blocks":{"type":"array","items":{"type":"object","required":["name","entities"],"properties":{"name":{"type":"string"},"entities":{"type":"array","minItems":1,"items":{"type":"object"},"description":"Local primitives relative to [0,0], dimensions, inserts of earlier static definitions and attdef: tag,at,height,default?,prompt?,rotation_deg?,invisible?."}}}},
        "entities":{"type":"array","minItems":1,"items":{
            "type":"object","required":["type"],
            "properties":{"type":{"enum":["point","line","rect","polyline","circle","arc","text","insert","dimension","ellipse","spline","mtext","hatch","wipeout","leader","multileader","table"]},"layer":{"type":"string","default":"0"},"attributes":{"type":"object","additionalProperties":{"type":"string"},"description":"INSERT only: values keyed by declared ATTDEF tags."},
                "mode":{"enum":["linear","aligned","radius","diameter","angular"],"description":"angular: vertex, from, to, offset (positive minor-sector radius)"},
                "rotation_deg":{"type":"number","description":"Rotation in degrees. For linear dimensions, supplies the measurement direction instead of axis."},
                "dim_line_point":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"number"},"description":"Explicit Model XY point on a linear or aligned dimension line, used instead of offset."},
                "text_middle_point":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"number"},"description":"Explicit Model XY center of dimension text."},
                "ext_line_rotation_deg":{"type":"number","description":"Extension-line rotation in degrees for a linear dimension."},
                "baseline_from":{"type":"integer","minimum":0,"description":"Earlier linear dimension index; reuse first witness and set a new offset."},
                "points":{"type":"array","description":"leader: ordered vertices, arrow first; multileader: 1..32 tips sharing one at, height and value; wipeout: 3..4096 boundary vertices."},
                "arrow":{"type":"boolean"},"arrow_size":{"type":"number","exclusiveMinimum":0},
                "cells":{"type":"array","items":{"type":"array","items":{"type":"string"}},"description":"Table at top left. Rectangular, up to 4096 cells."},
                "row_height":{"type":"number","exclusiveMinimum":0},"column_width":{"type":"number","exclusiveMinimum":0}},
            "if":{"properties":{"type":{"const":"point"}}},"then":{"required":["at"]},
            "allOf":[{"if":{"properties":{"type":{"const":"wipeout"}}},"then":{"required":["points"],"properties":{
                "points":{"type":"array","minItems":3,"maxItems":4097,"items":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"number"}},"description":"Polygon boundary in Model XY, 3 to 4096 vertices. The first point may be repeated at the end."},
                "show_frame":{"type":"boolean","description":"Sets the drawing-wide WIPEOUT frame mode to 1 (true) or 0 (false). Prefer top-level wipeout_frame for one setting per drawing."}
            }}}],
            "description":"Optional id, layer, color (1..255, ByLayer, ByBlock), lineweight (50, 0.50mm, ByLayer, ByBlock, Default), linetype. Model points [x,y] or {snap,of,...} referencing earlier ids. point: at (native POINT at Z=0). line/rect: from,to. polyline: points,closed?,bulges?. circle: center,radius. arc: center,radius,start_deg,end_deg (CCW). text: at,value,height,rotation_deg?,justify? (MC etc). insert: at,block,scale?,rotation_deg?. dimension: from,to,axis (x or y) or rotation_deg,offset or dim_line_point,text_middle_point?,ext_line_rotation_deg?,style?,text_override?; chain:true or continue_from index. Alternatively mode aligned with offset/dim_line_point and from/to or of; radius/diameter with of, parameter 0..1 and optional leader offset. ellipse: center,major_axis,ratio. spline: degree,control_points. mtext: at,value,height,width,rotation_deg?. hatch: points,holes?,pattern (SOLID or ANSI31),pattern_scale?,pattern_angle?,origin?. wipeout: points,show_frame?. Aliases: start,end for from,to (line, rect, dimension); text for value (text, mtext, multileader)."
        }}
    }
}"#);

const EDIT_SCHEMA: &str = concat!(r#"{
    "type":"object","additionalProperties":false,"required":["snapshot_version","operations"],
    "properties":{
        "snapshot_version":{"type":"string","minLength":1,"description":"From create, edit or query for this input file"},
        "dry_run":{"type":"boolean","default":false,"description":"Stage and verify the actual file without publishing. Supply a new same-format out path."},
        "max_operations":{"type":"integer","minimum":1,"maximum":500000,"default":10000,"description":"Per-request operation budget. Defaults to 10000; use a smaller value to fail fast. The hard limit is 500000."},
        "assertions":{"type":"array","maxItems":1024,"description":"Verify staged Model and sheet entities before publication. Native drawing coordinates, absolute tolerance. Handles may be batch IDs.",
            "items":{"oneOf":[
                {"type":"object","additionalProperties":false,"required":["type","handles"],"properties":{
                    "type":{"const":"changed_handles"},"handles":{"type":"array","uniqueItems":true,"items":{"type":"string"},"description":"Exact union of added, removed and modified top-level handles of Model and the sheets."}}},
                {"type":"object","additionalProperties":false,"required":["type","handle_hex","expected","tolerance"],"properties":{
                    "type":{"enum":["length","radius"]},"handle_hex":{"type":"string"},"expected":{"type":"number"},"tolerance":{"type":"number","minimum":0}}},
                {"type":"object","additionalProperties":false,"required":["type","handle_hex","expected","tolerance"],"properties":{
                    "type":{"const":"position"},"handle_hex":{"type":"string"},"point":{"enum":["origin","start","end"],"default":"origin","description":"XY insertion point or circle/arc center (origin), or LINE start/end."},"expected":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"number"}},"tolerance":{"type":"number","minimum":0}}}
            ]}},
        "expected_changes":{"type":"object","additionalProperties":false,"properties":{"modified":{"type":"array","uniqueItems":true,"items":{"type":"string"}},"added":{"type":"array","uniqueItems":true,"items":{"type":"string"}},"removed":{"type":"array","uniqueItems":true,"items":{"type":"string"}}},"description":"Closed-world check: after staging, added and removed must equal the staged-minus-source and source-minus-staged top-level handle sets of Model and the sheets, and modified must equal the handles both the readback and diff report as modified (handles or batch IDs); otherwise nothing is published (EXPECTED_CHANGES_MISMATCH). Edits diff cannot confirm (draw_order, invisible-layer entities, moves within tolerance, unresolved curves, more than 500 modified entities) are refused with CLOSED_WORLD_UNVERIFIED; omit expected_changes for them."},
        "dimension_styles":"#,dimension_styles_schema!(),r#",
        "linetypes":"#,linetypes_schema!(),r#",
        "operations":"#,operations_schema!(),r#"
    }
}"#);

const ANNOTATE_ARGS: &[ArgSpec] = &[
    ArgSpec {
        mcp_schema_json: Some(EDIT_SCHEMA),
        ..flg("edit", "--edit", None, ArgType::Path, false, None, &[], "Edit Model or sheet entities with optional dry_run and readback assertions. Supply file, edit and a new same-format out. CLI takes JSON path or -; MCP takes an object. Only explicit supported links propagate.")
    },
    pos("file", ArgType::Path, false, "Source .dwg or .dxf file for edits or review. Omit for create."),
    ArgSpec {
        mcp_schema_json: Some(DRAWING_SCHEMA),
        ..flg("create", "--create", None, ArgType::Path, false, None, &[], "Create a new Model drawing. CLI takes a JSON file or - for stdin. MCP takes the inline drawing object. Supply only create and out.")
    },
    flg("out", "--out", Some("-o"), ArgType::Path, true, None, &[], "Output .dxf or .dwg file path (must differ from input file)"),
    flg_cli_only("note", "--note", None, ArgType::StringArray, false, None, &[], "Repeatable review callout: \"x,y,message\" (commas allowed in message)"),
    mcp_prop(
        "notes",
        ArgType::ObjectArray,
        false,
        None,
        &[],
        "Review annotations [{x, y, message, radius?, severity?}]",
        Some(NOTES_MCP_SCHEMA_JSON),
    ),
    flg("notes_json", "--notes-json", None, ArgType::Path, false, None, &[], "Optional JSON file path or JSON string containing [{x,y,message,radius?,severity?}]"),
    flg("include_audit", "--include-audit", None, ArgType::Boolean, false, Some("false"), &[], "Automatically include overridden dimension anomalies from audit"),
    flg("layer", "--layer", None, ArgType::String, false, Some("\"AI_REVIEW_NOTES\""), &[], "Target DXF/DWG layer for AI review annotations"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg("allow_lossy_dwg", "--allow-lossy-dwg", None, ArgType::Boolean, false, Some("false"), &[], "Explicitly allow lossy DWG/DXF writeback (version upgrade or omitting/substituting unsupported custom/proxy records; CLI alias: --allow-lossy)"),
    flg("strict_lossless", "--strict-lossless", None, ArgType::Boolean, false, Some("false"), &[], "Refuse publishing output (.dxf or .dwg) with LOSSY_WRITE_REFUSED if readback detects any metadata, XDATA, handle, custom-record, or version loss"),
    flg("overlay", "--overlay", None, ArgType::Boolean, false, Some("false"), &[], "Emit a lightweight non-destructive XREF Overlay drawing referencing the untouched source file (CLI alias: --xref-overlay)"),
    ARG_ALLOW_EXTERNAL_XREFS,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

/// Single declarative source of truth for all 7 orthogonal core verbs.
pub static COMMAND_SPECS: &[CommandSpec] = &[
    CommandSpec {
        name: "inspect",
        mcp_tool_name: "cad_inspect",
        verb: VerbKind::Inspect,
        summary: "Inspect CAD file (title_block, design_notes, tables, frames, dims, geodata, xrefs) or batch-index a directory into a searchable catalog",
        output_kind: "json+optional-jpeg-or-catalog",
        args: INSPECT_ARGS,
        json_output_keys: &[
            "ok", "doc_id", "active_layout", "bbox", "sheet_bbox", "visible_entities",
            "title_block", "design_notes", "native_tables", "grid_tables", "frames", "texts", "dims",
            "geodata",
            "xref_status", "needs_oda_fallback", "elicitation", "degraded_hints",
        ],
        examples: &[
            "maiyulao-cad inspect drawing.dwg --json",
            "maiyulao-cad inspect drawing.dwg --preview overview.jpg --grid --max-kb 98 --json",
            "maiyulao-cad inspect ./drawings -o ./catalog --json",
        ],
    },
    CommandSpec {
        name: "query",
        mcp_tool_name: "cad_query",
        verb: VerbKind::Query,
        summary: "Unified search & spatial R*-Tree query: text/regex search (file or catalog dir), geometry filtering, block instance/ATTRIB expansion, or match-by-example (--like-bbox). Native 2D polyline widths use source-entity units; use --source for vertex widths.",
        output_kind: "json",
        args: QUERY_ARGS,
        json_output_keys: &[
            "ok", "doc_id", "active_layout", "units", "total", "offset", "returned",
            "truncated", "next_offset", "snapshot_version", "entities", "hits", "instances", "matches", "elicitation",
            "missing_shx_fonts", "depth_truncated_count", "cycle_refs_count", "invalid_entities_skipped",
            "occluded_entities_count", "degraded", "degraded_reasons", "degraded_hints", "query", "hit_count", "returned_hits",
            "dynamic_blocks", "blocks", "multi_layout", "layout_count",
            "count_only", "scope", "groups", "group_by", "const_width", "has_varying_width",
            "width_space", "width_unavailable_reason", "status", "proposal", "evidence", "reason",
            "handle_hex", "value", "optional_attributes", "attributes_truncated", "witnesses", "tolerance",
            "sector", "own", "drawing_properties",
        ],
        examples: &[
            "maiyulao-cad query drawing.dwg --layer A-WALL --type LINE,ARC --json",
            "maiyulao-cad query drawing.dwg --text \"M10|DN100\" --regex --json",
            "maiyulao-cad query drawing.dwg --instances --layer A-DOOR --json",
        ],
    },
    CommandSpec {
        name: "measure",
        mcp_tool_name: "cad_measure",
        verb: VerbKind::Measure,
        summary: "Unified engineering takeoff: block BOM counts, per-layer lengths & closed areas (--csv-dir), block instances (--instances), or closed polygon loops (--loops)",
        output_kind: "json+optional-csv",
        args: MEASURE_ARGS,
        json_output_keys: &[
            "ok", "doc_id", "active_layout", "ucs_deg", "total_visible_entities", "total_inserts",
            "total_linear_length", "total_closed_area", "by_block", "by_layer",
            "total_net_area", "total_net_area_m2", "loops", "instances", "elicitation",
            "rooms", "rooms_count", "rooms_total_area_m2", "rooms_meta", "door_openings",
            "room_reconciliation",
            "symbols", "legend_tables_found", "legend_templates_count", "unlabeled_clusters_count",
            "total_symbol_groups", "total_field_instances", "total_legend_excluded",
            "degraded_hints",
            "units", "units_source", "meters_per_scaled_unit", "scale_source", "length_unit_unavailable_reason", "degraded",
            "degraded_reasons",
        ],
        examples: &[
            "maiyulao-cad measure drawing.dwg --csv-dir ./bom_csv --json",
            "maiyulao-cad measure drawing.dwg --loops --layer A-AREA --gap-tol 1.5 --json",
        ],
    },
    CommandSpec {
        name: "render",
        mcp_tool_name: "cad_render",
        verb: VerbKind::Render,
        summary: "Unified output-polymorphic CAD renderer: JPEG/PNG crops, OCG-layered vector .pdf, layer-grouped .svg, split frames (--split-frames), or GIS tiles (--tiles)",
        output_kind: "jpeg|pdf|svg|tiles|dwg+json",
        args: RENDER_ARGS,
        json_output_keys: &[
            "ok", "doc_id", "out_path", "width", "height", "size_kb", "layout", "bbox",
            "total_pages", "skipped_layouts", "elements_written", "tile_count", "labels_json", "elicitation",
            "degraded_hints",
        ],
        examples: &[
            "maiyulao-cad render drawing.dwg -o overview.jpg --grid --max-px 1200 --max-kb 100 --json",
            "maiyulao-cad render drawing.dwg -o drawing.pdf --layout all --json",
            "maiyulao-cad render map.dwg -o ./tiles --tiles --min-zoom 0 --max-zoom 4 --json",
        ],
    },
    CommandSpec {
        name: "audit",
        mcp_tool_name: "cad_audit",
        verb: VerbKind::Audit,
        summary: "Unified engineering QA audit with objective hygiene findings, dimension override, anchor-snap & chain-closure anomalies, leader binding, closed-loop area checks, external --standards (.dws/.dwt/.toml) & domain profiles",
        output_kind: "json",
        args: AUDIT_ARGS,
        json_output_keys: &[
            "ok", "doc_id", "domain", "active_layout", "total_dims", "dim_anomalies",
            "dim_anchor_anomalies", "dim_chain_anomalies",
            "leader_bindings", "total_net_area_cad", "area_checks", "health",
            "standards_violations", "elicitation", "degraded_hints",
        ],
        examples: &[
            "maiyulao-cad audit drawing.dwg --domain aec --with-axes --json",
            "maiyulao-cad audit drawing.dwg --standards institute.dws --json",
        ],
    },
    CommandSpec {
        name: "diff",
        mcp_tool_name: "cad_diff",
        verb: VerbKind::Diff,
        summary: "3-tier spatial/semantic revision diff between two CAD files with optional RANSAC --auto-align, --with-axes & redline PDF/JPG",
        output_kind: "json+optional-redline",
        args: DIFF_ARGS,
        json_output_keys: &[
            "ok", "doc_id", "layout", "total_a", "total_b", "unchanged", "added",
            "removed", "modified", "changes", "redline_pdf", "redline_jpg",
            "alignment", "elicitation", "degraded_hints",
        ],
        examples: &[
            "maiyulao-cad diff v1.dwg v2.dwg -o redline.jpg --auto-align --json",
        ],
    },
    CommandSpec {
        name: "annotate",
        mcp_tool_name: "cad_annotate",
        verb: VerbKind::Annotate,
        summary: "Create a .dxf or .dwg (create + out), edit Model or sheet entities (file + edit + out) or annotate a copy (file + out)",
        output_kind: "dxf|dwg+json",
        args: ANNOTATE_ARGS,
        json_output_keys: &[
            "ok", "input_path", "out_dxf_path", "layer",
            "annotations_added", "audit_anomalies_added", "elicitation",
            "input_snapshot_version", "snapshot_version", "entities", "changes", "scope", "associations_updated",
            "mode", "out_path", "format", "units", "entities_created", "blocks_created", "layers_created", "dimension_styles_created", "layouts_created", "viewports_created", "readback_verified",
            "published", "impact", "assertions_checked", "closed_world",
            "overlay_mode", "xref_base_path", "xref_type", "xref_block_name",
            "executed",
        ],
        examples: &[
            "maiyulao-cad annotate --create plan.json -o plan.dwg --json",
            "maiyulao-cad annotate plan.dwg --edit moves.json -o moved.dwg --json",
            "maiyulao-cad annotate drawing.dwg -o reviewed.dxf --note \"1200,850,Verify clearance\" --include-audit --json",
            "maiyulao-cad annotate drawing.dwg -o review_overlay.dwg --overlay --note \"1200,850,Verify clearance\" --json",
        ],
    },
];

// ---------------------------------------------------------------------------
// 3 Top-Level CLI Meta-Commands (`doctor`, `schema`, `mcp`) -> Total 10 Top-Level
// ---------------------------------------------------------------------------

const DOCTOR_ARGS: &[ArgSpec] = &[
    flg_cli_only("replay", "--replay", None, ArgType::Path, false, None, &[], "Read an existing MAIYULAO_TRACE_JSONL log without executing actions"),
    flg_cli_only("trace_id", "--trace-id", None, ArgType::String, false, None, &[], "Select one request in --replay"),
    flg_cli_only("source", "--source", None, ArgType::String, false, None, &[], "Select one recorded entity in --replay"),
    flg_cli_only("offset", "--offset", None, ArgType::Integer, false, None, &[], "First matching event in --replay, default 0"),
    flg_cli_only("limit", "--limit", None, ArgType::Integer, false, None, &[], "Maximum events in --replay, default 200, maximum 1000"),
    ARG_JSON_CLI_ONLY,
];

const SCHEMA_ARGS: &[ArgSpec] = &[
    pos("command", ArgType::String, false, "Optional subcommand name (core primitive or legacy alias)"),
    ARG_JSON_CLI_ONLY,
];

const MCP_CMD_ARGS: &[ArgSpec] = &[flg_cli_only(
    "profile",
    "--profile",
    None,
    ArgType::String,
    false,
    Some("\"compiler\""),
    &["compiler", "core", "full", "aec", "mcad", "extended"],
    "Hidden test/legacy MCP tool exposure profile (default: compiler=cad_eval; legacy test profiles: core=7, aec=10, mcad=8, full=17, extended=21)",
)];

const EVAL_CLI_ARGS: &[ArgSpec] = &[
    pos("input", ArgType::String, false, "Optional '-' to read JavaScript/TypeScript code from stdin"),
    flg_cli_only("code", "--code", None, ArgType::String, false, None, &[], "Inline JavaScript/TypeScript source to execute in the embedded CAD compiler VM"),
    flg_cli_only("file", "--file", None, ArgType::Path, false, None, &[], "Path to a .js/.ts script file to execute in the embedded CAD compiler VM"),
    flg_cli_only("dts", "--dts", None, ArgType::Boolean, false, Some("false"), &[], "Print the built-in compiler.d.ts API declaration to stdout and exit 0"),
    flg_cli_only("workspace", "--workspace", None, ArgType::Path, false, None, &[], "Base directory for resolving relative drawing paths"),
    flg_cli_only("max_instructions", "--max-instructions", None, ArgType::Integer, false, Some("5000000"), &[], "Deterministic VM instruction budget"),
    flg_cli_only("max_open_bytes", "--max-open-bytes", None, ArgType::Integer, false, Some("134217728"), &[], "Open DrawingDoc total byte budget (default: 128 MiB, max: 1 GiB)"),
    ARG_JSON_CLI_ONLY,
];

const CAD_EVAL_MCP_ARGS: &[ArgSpec] = &[
    mcp_prop(
        "code",
        ArgType::String,
        true,
        None,
        &[],
        "JavaScript/TypeScript program using global `cad` (or `import * as cad from \"cad\"`). Return a value or use console.log().",
        None,
    ),
    mcp_prop(
        "timeout_ms",
        ArgType::Integer,
        false,
        None,
        &[],
        "Optional execution time/instruction budget hint in milliseconds (default 30000)",
        None,
    ),
];

const CAD_EVAL_MCP_DESCRIPTION: &str = "\
Execute JavaScript/TypeScript in-process against the pure-Rust CAD kernel via global `cad` (zero external Node.js, zero Python/ODA). Return any JSON value or use `console.log()`. Call `cad.dts()` or `cad.help()` at runtime for the full TypeScript declaration. Returning a raster render result (`out_path` ending in `.jpg`/`.jpeg`/`.png`) automatically attaches the rendered image inline for visual inspection.

API CONTRACT (`globalThis.cad`):
- Open & cache drawing: `const doc = cad.open(path, { layout?, auto_rotate?, include_hidden?, max_file_bytes? })` -> `DrawingDoc`:
  - `doc.summary({ include_frames? })` -> `{ path, layout, units, insunits_code, bbox, bbox_unavailable_reason, visible_entity_count, hidden_layer_entity_count, hidden_by_layer, raw_top_level_entity_count, raw_top_level_hidden_count, layers: [{ name, frozen, off, hidden, color, visible_count, hidden_count, raw_top_level_count }], blocks: [{ name, count }], frame_count, frames_computed }` (fast direct metadata walk; set `include_frames: true` only when you need sheet-frame/titleblock detection)
  - `doc.hiddenLayers()` -> `{ hidden_layer_entity_count, hidden_by_layer }`
  - `doc.snapshotVersion()` -> string
  - `doc.entities({ type?, layer?, block?, bbox?, text?, regex?, include_hidden?, expand_blocks?, limit? })` -> `EntityInfo[]` (`handle, type, layer, layer_hidden, layer_frozen, color, bbox, center?, start?, end?, radius?, length, area, closed, vertices?, text?, height?, rotation?, block_name?, scale?, measurement?`)
  - `doc.rawEntities({ type?, layer?, block?, include_hidden?, offset?, limit?, lineage? })` -> unexploded top-level space entities (counts each INSERT as 1)
  - With lineage:true each row includes a stable ID and direct parents. doc.lineage({id}) or doc.lineage({handle}) returns the birth operation, parents, children and retirement. Use id for retired entities. Unknown IDs return null. Pass a live lineage.id to beginEdit().move(id, dx, dy) or as source for query, measure or render.
  - `doc.texts({ layer?, regex?, include_hidden? })` -> `{ handle, type, layer, layer_hidden, layer_frozen, text, x, y, height, rotation, bbox }[]`
  - `doc.dimensions({ layer?, include_hidden? })` -> `{ handle, type, layer, display_text, numeric_text, actual_measurement, is_overridden, mismatch_delta, bbox }[]`
  - `doc.inserts({ block?, layer?, include_hidden? })` -> `{ handle, block, layer, x, y, scale, rotation, bbox, attrs }[]`
  - `doc.loops({ layer?, bbox? })` -> `{ index, layer, area, area_m2, perimeter, bbox, centroid, vertices }[]`
  - `doc.pointInLoop(x, y, { layer? })` -> `{ inside, loop_index, area }`
  - `doc.segments({ layer?, include_hidden? })` / `doc.duplicateSegments({ layer?, tol? })`
  - `doc.decompile({ include_hidden? })` -> `{ snapshot_version, units, layers, blocks, entities, code }`
  - `doc.decompileIR({ include_hidden? })` -> `ConstructionIR` dependency graph lifted from doc entities
  - `doc.beginEdit()` -> `EditTransaction`: `.move(targets, dx, dy)`, `.rotate(targets, cx, cy, angleDeg)`, `.scale(targets, cx, cy, factor)`, `.delete(targets)`, `.set(target, patch)`, `.protect({ layers?, handles?, tol? })`, `.commit(outPath)`
  - `doc.inspect(opts?)`, `doc.query(opts?)`, `doc.measure(opts?)`, `doc.audit(opts?)`, `doc.render(out, opts?)`, `doc.note(out, notes, opts?)`
- Parametric creation: `const d = new cad.Drawing({ units?: 'mm'|'m'|'in' })`:
  - `.layer(name, { color?, linetype?, plot? })`, `.line(x1,y1,x2,y2,opts?)`, `.circle(cx,cy,r,opts?)`, `.arc(cx,cy,r,startDeg,endDeg,opts?)`
  - `.rect(x,y,w,h,opts?)`, `.centeredRect(cx,cy,w,h,opts?)`, `.offsetRect(x,y,w,h,delta,opts?)`, `.polyline(pts,{closed?,bulges?,layer?})`, `.offsetPolyline(pts,delta,opts?)`
  - `.text(x,y,val,opts?)`, `.mtext(x,y,val,opts?)`, `.linearDim(p1,p2,{offset?,layer?,text?,axis?})`, `.block(name, builderFn, {base_point?})`, `.insert(block,x,y,{layer?,scale?,rotation?,attrs?})`
  - `.polarArray(n, r, (i,x,y,deg)=>..., {center?,startDeg?,stepDeg?})`, `.axisGrid({xSpans,ySpans,origin?,overhang?})`, `.raw(specEntity)`, `.toSpec()`, `.save(outPath, opts?)`
- 2D constraint sketch solver: `cad.sketch(opts?)` / `cad.solveSketch(spec)` -> fluent `.point/.line/.circle/.arc` + constraints (`.fixed/.coincident/.distance/.horizontal/.vertical/.parallel/.perpendicular/.angle/.tangent/.radius/...`) -> `.solve()` (with DOF diagnostics) -> `.emitTo(doc, opts?)`
- Parametric dependency IR: `cad.ir(opts?)` / `cad.loadIR(json)` -> `.param/.params/.primitive/.sketch/.polarPattern/.linearPattern/.assert/.evaluate()/.patchParams(updates,{allow_protected?})/.patchNode(id,spec)/.inspect()/.toJSON()/.flatten()/.compileTo(outPath)`
- Top-level helpers: `cad.inspect(fileOrDir, opts?)`, `cad.query(path, opts?)`, `cad.measure(path, opts?)`, `cad.audit(fileOrProjectDir, opts?)` (pass dir for multi-sheet index/callout audit), `cad.diff(a, b, opts?)`, `cad.render(path, out, opts?)`, `cad.schema(verb?)`, `cad.create(spec, out)`, `cad.edit(path, tx, out)`, `cad.note(path, out, notes)`, `cad.assert(cond, msg, detail?)`, `cad.checkAll(fns)`, `cad.assertProtected(before, after, {layers?,handles?,tol?})`, `cad.polarPoints(...)`, `cad.axisGrid(...)`, `cad.dts()`, `cad.help()`.

EXAMPLES:
1. Inspect & hidden layers: `const d = cad.open('plan.dxf'); return { s: d.summary(), hidden: d.texts({ include_hidden: true }).filter(t => t.layer_hidden) };`
2. Audit fake dims & duplicates: `const d = cad.open('plan.dxf'); return { fake: d.dimensions().filter(x => x.is_overridden && Math.abs(x.mismatch_delta) > 1), dup: d.duplicateSegments() };`
3. Parametric create: `const w = new cad.Drawing({ units: 'mm' }); w.circle(0,0,100,{layer:'OUTER'}); w.polarArray(8,80,(i,x,y)=>w.circle(x,y,9,{layer:'HOLES'})); return w.save('flange.dxf');`
4. Safe edit + visual check: `const d = cad.open('a.dxf'); const ms = d.inserts({ block: 'DOOR' }).filter(x => x.y > 1000); d.beginEdit().move(ms, 600, 0).protect({ layers: ['WALL'] }).commit('b.dxf'); return cad.render('b.dxf', 'b.jpg', { max_px: 1200, max_kb: 100 });`";

static COMPILER_MCP_SPECS: &[CommandSpec] = &[CommandSpec {
    name: "eval",
    mcp_tool_name: "cad_eval",
    verb: VerbKind::Inspect,
    summary: CAD_EVAL_MCP_DESCRIPTION,
    output_kind: "json",
    args: CAD_EVAL_MCP_ARGS,
    json_output_keys: &["ok", "result", "logs", "stats"],
    examples: &["maiyulao-cad eval --code 'return cad.open(\"a.dxf\").summary()' --json"],
}];

static CLI_META_SPECS: &[CommandSpec] = &[
    CommandSpec {
        name: "doctor",
        mcp_tool_name: "",
        verb: VerbKind::Inspect,
        summary: "Environment & built-in pure-Rust engine self-check",
        output_kind: "json",
        args: DOCTOR_ARGS,
        json_output_keys: &[
            "ok", "version", "build_id", "git_head", "src_hash", "runtime", "rayon_threads",
            "allocator", "python_required", "oda_required", "engines", "cjk_font_detected",
            "identity_fastpath", "cache_budgets", "xref_policy", "mcp", "ablation", "fonts",
        ],
        examples: &["maiyulao-cad doctor --json", "maiyulao-cad doctor --replay run.jsonl --json"],
    },
    CommandSpec {
        name: "schema",
        mcp_tool_name: "",
        verb: VerbKind::Inspect,
        summary: "Machine-readable command & parameter schema introspection for AI Agents",
        output_kind: "json",
        args: SCHEMA_ARGS,
        json_output_keys: &[
            "ok", "tool", "version", "commands", "legacy_aliases",
            "agent_invariants", "reason_codes", "exit_codes",
        ],
        examples: &[
            "maiyulao-cad schema",
            "maiyulao-cad schema render",
            "maiyulao-cad schema measure",
        ],
    },
    CommandSpec {
        name: "mcp",
        mcp_tool_name: "",
        verb: VerbKind::Inspect,
        summary: "Start native pure-Rust JSON-RPC 2.0 stdio MCP Server (exposes the embedded JS/TS compiler tool `cad_eval` by default)",
        output_kind: "jsonrpc-stdio",
        args: MCP_CMD_ARGS,
        json_output_keys: &["jsonrpc", "id", "result"],
        examples: &[
            "maiyulao-cad mcp",
            "maiyulao-cad mcp --workspace ./drawings",
        ],
    },
    CommandSpec {
        name: "eval",
        mcp_tool_name: "",
        verb: VerbKind::Inspect,
        summary: "Execute JavaScript/TypeScript in-process against the pure-Rust CAD compiler & geometry coach (`--code`, `--file`, `-`, or `--dts`)",
        output_kind: "json",
        args: EVAL_CLI_ARGS,
        json_output_keys: &["ok", "result", "logs", "stats"],
        examples: &[
            "maiyulao-cad eval --dts",
            "maiyulao-cad eval --file script.js --json",
            "maiyulao-cad eval --code 'return cad.open(\"plan.dxf\").summary()' --json",
        ],
    },
];

// ---------------------------------------------------------------------------
// 10 Legacy MCP Alias Specs (`McpProfile::Full` = 7 Core + 10 Legacy = 17 Tools)
// ---------------------------------------------------------------------------

const LEGACY_SEARCH_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    pos("pattern", ArgType::String, true, "Substring or regex pattern to match"),
    flg("regex", "--regex", None, ArgType::Boolean, false, Some("false"), &[], "Treat pattern as case-insensitive regular expression"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg("limit", "--limit", None, ArgType::Integer, false, Some("100"), &[], "Maximum number of hits to return"),
    ARG_JSON_CLI_ONLY,
];

const LEGACY_STATS_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg("layer", "--layer", None, ArgType::String, false, None, &[], "Optional layer filter"),
    ARG_BBOX,
    flg("instances", "--instances", None, ArgType::Boolean, false, Some("false"), &[], "Emit per-INSERT/MINSERT coordinates, rotation, scale, handle & attributes"),
    flg_mapped("block", "block_filter", "--block", None, ArgType::String, false, None, &[], "Filter block instances by name substring when instances=true"),
    mcp_prop("include_nonplot_layers", ArgType::Boolean, false, Some("false"), &[], "Include non-plotting layers (Defpoints / Layer.plot=false) in area calculations", None),
    mcp_prop("include_occluded", ArgType::Boolean, false, Some("false"), &[], "Include entities occluded behind higher-draw-order WIPEOUT masks in area calculations", None),
    mcp_prop("gap_tol", ArgType::Number, false, None, &[], "Optional endpoint snapping tolerance in CAD world units to close small open-segment drafting gaps", None),
    mcp_prop("offset", ArgType::Integer, false, Some("0"), &[], "Zero-based cursor offset for pagination when instances=true", None),
    flg("limit", "--limit", None, ArgType::Integer, false, Some("500"), &[], "Max block instances to return when instances=true (0 = unlimited)"),
    flg("csv_dir", "--csv-dir", None, ArgType::Path, false, None, &[], "Optional directory to write blocks.csv & layers.csv"),
    ARG_JSON_CLI_ONLY,
];

const LEGACY_LOOPS_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    ARG_LAYERS_MAPPED,
    ARG_BBOX,
    flg("min_area", "--min-area", None, ArgType::Number, false, Some("0.0"), &[], "Minimum polygon area in CAD squared units"),
    flg_cli_only("no_vertices", "--no-vertices", None, ArgType::Boolean, false, Some("false"), &[], "Omit polygon vertex coordinates from output"),
    mcp_prop("include_vertices", ArgType::Boolean, false, Some("true"), &[], "Include polygon vertices on each loop", None),
    mcp_prop("include_nonplot_layers", ArgType::Boolean, false, Some("false"), &[], "Include non-plotting layers (Defpoints / Layer.plot=false) in loop calculations", None),
    mcp_prop("include_occluded", ArgType::Boolean, false, Some("false"), &[], "Include entities occluded behind higher-draw-order WIPEOUT masks in loop calculations", None),
    flg("gap_tol", "--gap-tol", None, ArgType::Number, false, None, &[], "Optional endpoint snapping tolerance in CAD world units to close small open-segment drafting gaps"),
    flg("limit", "--limit", None, ArgType::Integer, false, Some("200"), &[], "Max loops to return (0 = unlimited)"),
    ARG_JSON_CLI_ONLY,
];

const LEGACY_CROP_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    flg("out", "--out", Some("-o"), ArgType::Path, true, None, &[], "Output JPEG file path (or output directory when split_frames=true)"),
    ARG_BBOX,
    ARG_NORM,
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    ARG_THEME,
    flg("max_px", "--max-px", None, ArgType::Integer, false, Some("1200"), &[], "Max output edge in pixels (8..4096)"),
    flg("max_kb", "--max-kb", None, ArgType::Integer, false, Some("100"), &[], "Target max JPEG size in KB"),
    flg("ctb", "--ctb", None, ArgType::Path, false, None, &[], "Optional AutoCAD .ctb plot-style file path"),
    flg("grid", "--grid", None, ArgType::Boolean, false, Some("false"), &[], "Overlay CAD world coordinate ruler grid"),
    flg("font", "--font", None, ArgType::Path, false, None, &[], "Optional explicit CJK TTF/TTC/OTF font path"),
    flg("split_frames", "--split-frames", None, ArgType::Boolean, false, Some("false"), &[], "Auto-detect frames and export one JPEG per sheet into out dir"),
    flg("shx_dir", "--shx-dir", None, ArgType::Path, false, None, &[], "Optional directory containing AutoCAD .shx fonts"),
    flg("labels_json", "--labels-json", None, ArgType::Path, false, None, &[], "Optional revcloud JSON string/file OR output path to export grounded pixel_bbox/norm_bbox labels JSON"),
    mcp_prop("return_base64", ArgType::Boolean, false, Some("false"), &[], "Include native MCP JPEG image content block in tool response", None),
    ARG_JSON_CLI_ONLY,
];

const LEGACY_SVG_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    flg("out", "--out", Some("-o"), ArgType::Path, true, None, &[], "Output SVG file path"),
    ARG_BBOX,
    ARG_NORM,
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    ARG_THEME,
    flg("max_px", "--max-px", None, ArgType::Integer, false, Some("1600"), &[], "Max output viewport edge in SVG pixels (8..4096)"),
    flg("ctb", "--ctb", None, ArgType::Path, false, None, &[], "Optional AutoCAD .ctb plot-style file path"),
    ARG_JSON_CLI_ONLY,
];

const LEGACY_PDF_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    flg("out", "--out", Some("-o"), ArgType::Path, true, None, &[], "Output PDF path (or directory when split_frames=true)"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    ARG_THEME,
    ARG_BBOX,
    flg("ctb", "--ctb", None, ArgType::Path, false, None, &[], "Optional AutoCAD .ctb plot-style file path"),
    flg("grid", "--grid", None, ArgType::Boolean, false, Some("false"), &[], "Overlay CAD world coordinate ruler grid"),
    flg("font", "--font", None, ArgType::Path, false, None, &[], "Optional explicit CJK TTF/TTC/OTF font path"),
    flg("split_frames", "--split-frames", None, ArgType::Boolean, false, Some("false"), &[], "Auto-detect frames and export per-frame PDFs into out dir"),
    ARG_JSON_CLI_ONLY,
];

const LEGACY_FRAMES_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg("export_dir", "--export-dir", None, ArgType::Path, false, None, &[], "Optional directory to export per-frame JPEGs"),
    flg("export_pdf", "--export-pdf", None, ArgType::Path, false, None, &[], "Optional multi-page vector PDF output path"),
    flg_cli_only("export_cad_dir", "--export-cad-dir", None, ArgType::Path, false, None, &[], "Optional directory to split detected frames into standalone .dwg or .dxf files"),
    flg_cli_only("cad_format", "--cad-format", None, ArgType::String, false, Some("\"dwg\""), &["dwg", "dxf"], "Format for --export-cad-dir (dwg or dxf)"),
    ARG_THEME,
    flg("max_px", "--max-px", None, ArgType::Integer, false, Some("980"), &[], "Max edge in pixels for exported frame JPEGs"),
    flg("max_kb", "--max-kb", None, ArgType::Integer, false, Some("98"), &[], "Target max KB for exported frame JPEGs"),
    ARG_JSON_CLI_ONLY,
];

const LEGACY_HEALTH_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    ARG_JSON_CLI_ONLY,
];

const LEGACY_TILE_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    flg_mapped("out", "out_dir", "--out", Some("-o"), ArgType::Path, true, None, &[], "Output directory for tile pyramid, tilemap.json & Leaflet viewer"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    ARG_THEME,
    flg("min_zoom", "--min-zoom", None, ArgType::Integer, false, Some("0"), &[], "Minimum zoom level (inclusive)"),
    flg("max_zoom", "--max-zoom", None, ArgType::Integer, false, Some("4"), &[], "Maximum zoom level (inclusive)"),
    flg("tile_size", "--tile-size", None, ArgType::Integer, false, Some("256"), &[], "Tile width/height in pixels (128..1024)"),
    flg("format", "--format", None, ArgType::String, false, Some("\"png\""), &["png", "jpg", "geojson"], "Tile output format"),
    flg("epsg", "--epsg", None, ArgType::Integer, false, None, &[], "Optional EPSG CRS override (e.g. 4490, 4326, 3857, 3301)"),
    flg("gcp", "--gcp", None, ArgType::StringArray, false, None, &[], "Optional >=2 Ground Control Points ['cad_x,cad_y,lon,lat', ...] for 4-param satellite overlay"),
    flg("ctb", "--ctb", None, ArgType::Path, false, None, &[], "Optional AutoCAD .ctb plot-style file"),
    flg("font", "--font", None, ArgType::Path, false, None, &[], "Optional explicit TTF/TTC/OTF CJK font file path"),
    flg("shx_dir", "--shx-dir", None, ArgType::Path, false, None, &[], "Directory containing AutoCAD .shx fonts"),
    ARG_JSON_CLI_ONLY,
];

const LEGACY_BATCH_ARGS: &[ArgSpec] = &[
    pos("input_dir", ArgType::Path, true, "Input directory containing .dwg/.dxf drawings"),
    flg_mapped("out", "out_dir", "--out", Some("-o"), ArgType::Path, true, None, &[], "Output catalog directory"),
    flg("recursive", "--recursive", None, ArgType::Boolean, false, Some("true"), &[], "Recursively scan subdirectories"),
    flg_cli_only("no_recursive", "--no-recursive", None, ArgType::Boolean, false, Some("false"), &[], "Disable recursive subdirectory scanning"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg("max_files", "--max-files", None, ArgType::Integer, false, None, &[], "Optional cap on number of files processed"),
    mcp_prop("query", ArgType::String, false, None, &[], "Optional search query to immediately search the generated catalog", None),
    mcp_prop("regex", ArgType::Boolean, false, Some("false"), &[], "Interpret query as regex", None),
    mcp_prop("limit", ArgType::Integer, false, Some("50"), &[], "Max matching drawings when query is provided", None),
    ARG_JSON_CLI_ONLY,
];

static FULL_LEGACY_EXTRA_SPECS: &[CommandSpec] = &[
    CommandSpec {
        name: "search",
        mcp_tool_name: "cad_search",
        verb: VerbKind::Query,
        summary: "Search CAD texts, vertical labels, dimensions, every matching row of native/grid tables, and design notes via case-insensitive substring or regex.",
        output_kind: "json",
        args: LEGACY_SEARCH_ARGS,
        json_output_keys: &["ok", "query", "active_layout", "hit_count", "returned_hits", "truncated", "hits"],
        examples: &["maiyulao-cad search drawing.dwg \"M10|DN100|DOOR\" --regex --json"],
    },
    CommandSpec {
        name: "stats",
        mcp_tool_name: "cad_stats",
        verb: VerbKind::Measure,
        summary: "Compute block BOM counts, per-layer lengths & closed areas (with optional CSV export), OR set instances=true to emit full per-INSERT/MINSERT coordinates & attributes.",
        output_kind: "json+optional-csv",
        args: LEGACY_STATS_ARGS,
        json_output_keys: &[
            "probe", "active_layout", "ucs_deg", "total_visible_entities", "total_inserts",
            "total_linear_length", "total_closed_area", "by_block", "by_layer",
            "ok", "units", "total", "returned", "truncated", "instances",
        ],
        examples: &["maiyulao-cad stats drawing.dwg --csv-dir ./bom_csv --json"],
    },
    CommandSpec {
        name: "loops",
        mcp_tool_name: "cad_loops",
        verb: VerbKind::Measure,
        summary: "Extract closed planar polygon loops (i_overlay + noded open segments) with exact area, $INSUNITS m2 conversion, contained text labels, and optional vertices.",
        output_kind: "json",
        args: LEGACY_LOOPS_ARGS,
        json_output_keys: &["ok", "active_layout", "units", "total", "returned", "truncated", "total_net_area", "total_net_area_m2", "loops"],
        examples: &["maiyulao-cad loops drawing.dwg --layer A-WALL --min-area 10 --json"],
    },
    CommandSpec {
        name: "crop",
        mcp_tool_name: "cad_crop",
        verb: VerbKind::Render,
        summary: "Render full drawing, cropped region (--bbox/--norm), or split frames (--split-frames) to VLM-optimized JPEG.",
        output_kind: "jpeg+json",
        args: LEGACY_CROP_ARGS,
        json_output_keys: &["ok", "out_path", "width", "height", "size_kb", "layout", "bbox", "drawn_primitives", "text_drawn", "labels_json"],
        examples: &[
            "maiyulao-cad crop drawing.dwg -o full.jpg --grid --max-px 1200 --max-kb 100 --json",
            "maiyulao-cad crop drawing.dwg -o detail.jpg --bbox -1660,-560,-460,-100 --labels-json labels.json --max-kb 100 --json",
        ],
    },
    CommandSpec {
        name: "svg",
        mcp_tool_name: "cad_svg",
        verb: VerbKind::Render,
        summary: "Export pure-Rust layer-grouped vector SVG (<g data-layer=...>) with optional bbox/norm crop, themes, and .ctb plot styles.",
        output_kind: "svg+json",
        args: LEGACY_SVG_ARGS,
        json_output_keys: &["ok", "out_path", "layout", "width", "height", "size_kb", "elements_written", "text_elements", "bbox"],
        examples: &["maiyulao-cad svg drawing.dwg -o drawing.svg --json"],
    },
    CommandSpec {
        name: "pdf",
        mcp_tool_name: "cad_pdf",
        verb: VerbKind::Render,
        summary: "Export pure-Rust searchable vector PDF (supports layout='all', split_frames=true, CJK font subsetting, and .ctb plot styles).",
        output_kind: "pdf+json",
        args: LEGACY_PDF_ARGS,
        json_output_keys: &["ok", "out_path", "total_pages", "skipped_layouts", "size_kb", "pages"],
        examples: &["maiyulao-cad pdf drawing.dwg -o drawing.pdf --layout all --json"],
    },
    CommandSpec {
        name: "frames",
        mcp_tool_name: "cad_frames",
        verb: VerbKind::Inspect,
        summary: "Detect multi-frame drawing sheets inside a CAD file and optionally export per-frame JPEGs or a multi-page vector PDF.",
        output_kind: "json",
        args: LEGACY_FRAMES_ARGS,
        json_output_keys: &[
            "ok", "file", "active_layout", "ucs_deg", "frame_count",
            "total_frames_detected", "frames_truncated", "frames",
            "out_dir", "frames_json_path", "combined_pdf_path", "items",
        ],
        examples: &["maiyulao-cad frames drawing.dwg --json"],
    },
    CommandSpec {
        name: "health",
        mcp_tool_name: "cad_health",
        verb: VerbKind::Audit,
        summary: "Report objective CAD drawing engineering hygiene findings and advisories.",
        output_kind: "json",
        args: LEGACY_HEALTH_ARGS,
        json_output_keys: &[
            "ok", "file", "layout", "status", "finding_count", "critical_count",
            "warning_count", "info_count", "visible_entities", "text_count",
            "table_count", "needs_oda_fallback", "findings", "summary",
        ],
        examples: &["maiyulao-cad health drawing.dwg --json"],
    },
    CommandSpec {
        name: "tile",
        mcp_tool_name: "cad_tile",
        verb: VerbKind::Render,
        summary: "Generate multi-zoom Slippy XYZ or Deep-Zoom tile pyramid ({z}/{x}/{y}.{png|jpg}), tilemap.json, and self-contained Leaflet HTML viewer.",
        output_kind: "tiles+json",
        args: LEGACY_TILE_ARGS,
        json_output_keys: &[
            "ok", "out_dir", "tilemap_path", "index_html_path", "mode", "tile_count",
            "skipped_empty_tiles", "bounds", "cad_bbox", "wgs84_bbox", "epsg",
            "indexed_entities", "indexed_labels", "elapsed_ms", "gcp_fit",
            "geojson_path", "feature_count",
        ],
        examples: &["maiyulao-cad tile map.dwg -o ./tiles --min-zoom 0 --max-zoom 4 --format png --json"],
    },
    CommandSpec {
        name: "batch",
        mcp_tool_name: "cad_batch",
        verb: VerbKind::Inspect,
        summary: "Index a folder of DWG/DXF drawings in parallel (rayon) into catalog.json, catalog_summary.csv, and catalog_search.jsonl.",
        output_kind: "catalog+json",
        args: LEGACY_BATCH_ARGS,
        json_output_keys: &[
            "ok", "out_dir", "total_files", "succeeded", "failed",
            "catalog_json_path", "catalog_csv_path", "catalog_jsonl_path", "elapsed_ms",
        ],
        examples: &["maiyulao-cad batch ./drawings -o ./catalog --recursive --json"],
    },
];

// ---------------------------------------------------------------------------
// CLI-Only Legacy Subcommands (`catalog-search`, `match-symbol`)
// ---------------------------------------------------------------------------

const LEGACY_CATALOG_SEARCH_ARGS: &[ArgSpec] = &[
    pos("catalog_dir", ArgType::Path, true, "Catalog directory previously generated by batch"),
    pos("query", ArgType::String, true, "Substring (case-insensitive) or regex pattern"),
    flg_cli_only("regex", "--regex", None, ArgType::Boolean, false, Some("false"), &[], "Interpret QUERY as a regular expression"),
    flg_cli_only("limit", "--limit", None, ArgType::Integer, false, Some("50"), &[], "Maximum number of matching drawings to return"),
    ARG_JSON_CLI_ONLY,
];

const LEGACY_MATCH_SYMBOL_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    flg_cli_only("sample_bbox", "--sample-bbox", None, ArgType::Bbox, true, None, &[], "Example symbol bbox: xmin,ymin,xmax,ymax"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg_cli_only("layer", "--layer", None, ArgType::Csv, false, None, &[], "Comma-separated layer filter"),
    flg_cli_only("min_score", "--min-score", None, ArgType::Number, false, Some("0.85"), &[], "Minimum geometric similarity score [0..1]"),
    flg_cli_only("allow_scale", "--allow-scale", None, ArgType::Boolean, false, Some("false"), &[], "Allow scaled copies (0.5x..2.0x)"),
    flg_cli_only("allow_mirror", "--allow-mirror", None, ArgType::Boolean, false, Some("false"), &[], "Allow mirrored copies"),
    flg_cli_only("limit", "--limit", None, ArgType::Integer, false, Some("200"), &[], "Maximum matches to return (0 = unlimited)"),
    ARG_JSON_CLI_ONLY,
];

static CLI_ONLY_LEGACY_SPECS: &[CommandSpec] = &[
    CommandSpec {
        name: "catalog-search",
        mcp_tool_name: "",
        verb: VerbKind::Query,
        summary: "Search across a batch-indexed CAD catalog directory (title blocks, tables, notes, texts)",
        output_kind: "json",
        args: LEGACY_CATALOG_SEARCH_ARGS,
        json_output_keys: &["ok", "query", "total_hits", "matched_drawings", "total_drawings_searched", "results"],
        examples: &["maiyulao-cad catalog-search ./catalog \"TITLE\" --json"],
    },
    CommandSpec {
        name: "match-symbol",
        mcp_tool_name: "",
        verb: VerbKind::Query,
        summary: "Legacy alias for `query --like-bbox`: find all rotated/mirrored/scaled copies of an exploded geometric symbol",
        output_kind: "json",
        args: LEGACY_MATCH_SYMBOL_ARGS,
        json_output_keys: &["ok", "layout", "template", "min_score", "allow_scale", "allow_mirror", "total_matches", "returned", "truncated", "matches"],
        examples: &["maiyulao-cad query drawing.dwg --like-bbox 40,40,65,65 --allow-scale --allow-mirror --json"],
    },
];

// ---------------------------------------------------------------------------
// Domain Profile Extensions (`McpProfile::Aec`, `McpProfile::Mcad`, `McpProfile::Extended`)
// ---------------------------------------------------------------------------

const AXES_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    ArgSpec {
        mcp_schema_json: Some(r#"{
            "type": ["string", "array"],
            "items": { "type": "number" },
            "minItems": 2,
            "maxItems": 2
        }"#),
        ..flg("locate", "--locate", None, ArgType::Bbox, false, None, &[], "Optional CAD point 'x,y' or [x,y] to resolve into grid coordinates")
    },
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

const CROSS_CHECK_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

const OVERLAY_CHECK_ARGS: &[ArgSpec] = &[
    ArgSpec {
        name: "files",
        mcp_name: None,
        cli_flag: None,
        short: None,
        arg_type: ArgType::PathArray,
        required: true,
        default_json: None,
        enum_values: &[],
        description: "List of >=2 .dwg/.dxf files (first is master reference)",
        cli_only: false,
        mcp_only: false,
        mcp_schema_json: Some(OVERLAY_FILES_MCP_SCHEMA_JSON),
    },
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg_mapped(
        "base_layer",
        "base_layers",
        "--base-layer",
        None,
        ArgType::Csv,
        false,
        None,
        &[],
        "Layer filter for base/master drawing",
    ),
    flg_mapped(
        "other_layer",
        "other_layers",
        "--other-layer",
        None,
        ArgType::Csv,
        false,
        None,
        &[],
        "Layer filter for secondary/overlay drawings",
    ),
    flg("clash_tol", "--clash-tol", None, ArgType::Number, false, Some("0.0"), &[], "Spatial clash detection tolerance in base CAD units"),
    flg("limit", "--limit", None, ArgType::Integer, false, Some("200"), &[], "Maximum clashes to return"),
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

const PMI_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

static AEC_EXTRA_SPECS: &[CommandSpec] = &[
    CommandSpec {
        name: "axes",
        mcp_tool_name: "cad_axes",
        verb: VerbKind::Audit,
        summary: "[AEC Domain] Extract structural/architectural axis grid (1..N, A..Z) and optionally locate a CAD point (x,y) on the grid.",
        output_kind: "json",
        args: AXES_ARGS,
        json_output_keys: &["ok", "layout", "x_axes", "y_axes", "intersections", "span_bbox", "located"],
        examples: &["maiyulao-cad axes plan.dwg --locate 7200,4600 --json"],
    },
    CommandSpec {
        name: "cross-check",
        mcp_tool_name: "cad_cross_check",
        verb: VerbKind::Audit,
        summary: "[AEC Domain] Reconcile Door/Window/Equipment schedule tables against plan occurrences outside schedule bboxes.",
        output_kind: "json",
        args: CROSS_CHECK_ARGS,
        json_output_keys: &[
            "ok", "file", "layout", "schedule_tables_found", "items_checked",
            "matched", "plan_missing", "plan_extra", "items",
        ],
        examples: &["maiyulao-cad cross-check plan.dwg --json"],
    },
    CommandSpec {
        name: "overlay-check",
        mcp_tool_name: "cad_overlay_check",
        verb: VerbKind::Diff,
        summary: "[AEC Domain] Align 2..N discipline drawings (Arch + Struct + MEP) via shared axis intersections and detect spatial clashes.",
        output_kind: "json",
        args: OVERLAY_CHECK_ARGS,
        json_output_keys: &[
            "ok", "base_file", "base_axes", "alignments",
            "total_clashes", "clashes_truncated", "clashes",
        ],
        examples: &[
            "maiyulao-cad overlay-check arch.dwg mep.dwg --base-layer S-BEAM --other-layer M-DUCT --json",
        ],
    },
];

static MCAD_EXTRA_SPECS: &[CommandSpec] = &[
    CommandSpec {
        name: "pmi",
        mcp_tool_name: "cad_pmi",
        verb: VerbKind::Audit,
        summary: "[MCAD Domain] Extract structured Mechanical PMI: GD&T feature control frames with leader binding, GB/T 1800 / ISO 286 fits, threads, chamfers & roughness.",
        output_kind: "json",
        args: PMI_ARGS,
        json_output_keys: &[
            "ok", "file", "layout", "gdt_count", "iso286_count", "thread_count",
            "chamfer_count", "roughness_count", "gdt_frames", "iso286_fits",
            "threads", "chamfers", "roughness",
        ],
        examples: &["maiyulao-cad pmi shaft.dwg --json"],
    },
];

fn all_command_spec_tables() -> [&'static [CommandSpec]; 7] {
    [
        COMMAND_SPECS,
        CLI_META_SPECS,
        COMPILER_MCP_SPECS,
        FULL_LEGACY_EXTRA_SPECS,
        CLI_ONLY_LEGACY_SPECS,
        AEC_EXTRA_SPECS,
        MCAD_EXTRA_SPECS,
    ]
}

/// Look up any primary, meta, domain, or legacy [`CommandSpec`] by CLI name or MCP tool name.
pub fn find_command_spec(name: &str) -> Option<&'static CommandSpec> {
    let key = name.trim().to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    for table in all_command_spec_tables() {
        if let Some(spec) = table.iter().find(|spec| {
            spec.name == key || (!spec.mcp_tool_name.is_empty() && spec.mcp_tool_name == key)
        }) {
            return Some(spec);
        }
    }
    None
}

/// Generate the complete CLI introspection schema JSON (`10` primary commands + `16` legacy aliases).
pub fn generate_cli_schema_json() -> Value {
    let commands: Vec<Value> = COMMAND_SPECS
        .iter()
        .chain(CLI_META_SPECS.iter())
        .map(CommandSpec::to_cli_summary_json)
        .collect();
    // Every `degraded_hints[].reason_code`, in registry order.
    let codes: Vec<Value> = ALL
        .iter()
        .map(|code| {
            json!({
                "code": code.as_str(),
                "family": code.family().as_str(),
                "message": code.message(),
            })
        })
        .collect();
    json!({
        "ok": true,
        "tool": "maiyulao-cad",
        "version": SPEC_VERSION,
        "runtime": "pure-rust-standalone",
        "single_source_of_truth": "cad_plugin_api::command_spec::COMMAND_SPECS",
        "global_flags": ["--allow-external-xrefs"],
        "commands": commands,
        "legacy_aliases": LEGACY_CLI_ALIASES,
        "agent_invariants": AGENT_INVARIANTS,
        "reason_codes": {
            "version": REASON_CODES_VERSION,
            "codes": codes,
        },
        "exit_codes": {
            "0": "Success",
            "1": "Runtime, I/O, format, or parse error",
            "2": "CLI argument / usage error"
        }
    })
}

/// Generate the CLI schema JSON for any of the 10 primary commands or 16 legacy subcommands.
pub fn generate_command_cli_schema_json(command_name: &str) -> Result<Value, String> {
    find_command_spec(command_name)
        .map(CommandSpec::to_cli_detail_json)
        .ok_or_else(|| {
            format!(
                "InvalidArgs: unknown command '{command_name}' for schema. Run `maiyulao-cad schema` to list all commands."
            )
        })
}

/// Generate the MCP `tools/list` JSON array directly from [`CommandSpec`] for the given [`McpProfile`].
///
/// - [`McpProfile::Compiler`] (default): **1** embedded JS/TS CAD compiler tool (`cad_eval`).
/// - [`McpProfile::Core`]: **7** legacy core orthogonal tools (`cad_inspect`..`cad_annotate`).
/// - [`McpProfile::Aec`]: **10** tools (7 core + `cad_axes`, `cad_cross_check`, `cad_overlay_check`).
/// - [`McpProfile::Mcad`]: **8** tools (7 core + `cad_pmi`).
/// - [`McpProfile::Full`]: **17** tools (7 core + 10 legacy aliases expected by `mcp_stdio.rs`).
/// - [`McpProfile::Extended`]: **21** tools (7 core + 10 legacy + 4 AEC/MCAD domain tools).
pub fn generate_mcp_tools_list(profile: McpProfile) -> Value {
    mcp_tools_list(profile, false)
}

/// Generate the same MCP `tools/list` array as [`generate_mcp_tools_list`] (same tools, same
/// order), with each core tool's [`core_output_schema`] appended after its `inputSchema` as
/// `outputSchema`. Only for clients that negotiated MCP 2025-06-18 or later.
pub fn generate_mcp_tools_list_with_output_schema(profile: McpProfile) -> Value {
    mcp_tools_list(profile, true)
}

fn mcp_tools_list(profile: McpProfile, output_schema: bool) -> Value {
    let mut tools: Vec<Value> = Vec::new();
    let mut seen: BTreeSet<&'static str> = BTreeSet::new();

    let mut push_specs = |specs: &[CommandSpec]| {
        for spec in specs {
            if !spec.mcp_tool_name.is_empty() && seen.insert(spec.mcp_tool_name) {
                let mut tool = spec.to_mcp_tool_json();
                if output_schema {
                    if let (Some(schema), Some(obj)) =
                        (core_output_schema(spec.mcp_tool_name), tool.as_object_mut())
                    {
                        obj.insert("outputSchema".into(), schema);
                    }
                }
                tools.push(tool);
            }
        }
    };

    if profile == McpProfile::Compiler {
        push_specs(COMPILER_MCP_SPECS);
        return Value::Array(tools);
    }

    // Core 7 verbs are ALWAYS included first across every standard profile.
    push_specs(COMMAND_SPECS);

    match profile {
        McpProfile::Core | McpProfile::Compiler => {}
        McpProfile::Aec => push_specs(AEC_EXTRA_SPECS),
        McpProfile::Mcad => push_specs(MCAD_EXTRA_SPECS),
        McpProfile::Full => {
            push_specs(FULL_LEGACY_EXTRA_SPECS);
        }
        McpProfile::Extended => {
            push_specs(FULL_LEGACY_EXTRA_SPECS);
            push_specs(AEC_EXTRA_SPECS);
            push_specs(MCAD_EXTRA_SPECS);
        }
    }

    Value::Array(tools)
}

// ---------------------------------------------------------------------------
// MCP `outputSchema` of the 7 Core Tools (hand-written; checked against real CLI output)
// ---------------------------------------------------------------------------

const DOC_ID_DESC: &str = "Document identity. Equals the file version token (32 hex digits, a dash and the byte size) for drawings without external references, or v2: followed by 32 hex digits when external references are present. Null for directory and sheet-set roots. Each project graph member (an entry of project_graph.sheets in directory and sheet-set results) carries its own doc_id as its first key; sheet-set entries without a loaded drawing have null.";

const PROJECT_CONSISTENCY_DESC: &str = "Directory and .dst audits only: structural checks over the provided drawings (scope provided_inputs) - sheet index vs provided sheets, dangling references backed by field codes, attribute blocks or fraction texts (dangling_refs[].evidence_level is E1 (cached value of a sheet-set sheet-number field code), E2 (attribute value of a block insert with two or three attributes) or E3 (a whole text of the form label/sheet)), and title block project/company values grouped by value. Null when disabled.";

const PROJECT_GRAPH_DESC: &str = "Directory and .dst inputs only. inspect and audit reduce project graph sheets the same way: each drawing is read with the automatic layout and rotation (the layout and no_rotate arguments of a directory inspect only affect its catalog rows), and .dst sheet sets in the directory or given as input apply their Number and Title, so drawing_no values agree between inspect and audit for the same drawings.";

const DIFF_DOC_ID_DESC: &str = "Identity of file_b, the revised drawing, in the same format as other tools. The identity of file_a is not reported.";

/// Agent-facing fields shared by every core tool, in declaration order.
fn agent_properties(diff: bool) -> Map<String, Value> {
    let mut props = Map::new();
    props.insert("ok".into(), json!({ "type": "boolean" }));
    props.insert(
        "doc_id".into(),
        json!({
            "type": ["string", "null"],
            "description": if diff { DIFF_DOC_ID_DESC } else { DOC_ID_DESC },
        }),
    );
    props.insert("degraded".into(), json!({ "type": "boolean" }));
    props.insert(
        "degraded_reasons".into(),
        json!({ "type": "array", "items": { "type": "string" } }),
    );
    props.insert(
        "degraded_hints".into(),
        json!({
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "reason_code": { "type": "string" },
                    "message": { "type": "string" },
                    "suggested_call": { "type": ["object", "null"] },
                },
                "required": ["reason_code", "message", "suggested_call"],
            },
            "description": "One entry per degraded_reasons item, in the same order.",
        }),
    );
    props.insert(
        "executed".into(),
        json!({
            "type": "boolean",
            "description": "Whether the call ran: true on success (an annotate edit with dry_run also reports true; its published says whether a file was written); on an annotate failure, whether output files may already have been written.",
        }),
    );
    props.insert(
        "output_truncated".into(),
        json!({
            "type": "boolean",
            "description": "Set on compact receipts when the full result exceeded the MCP result limit after files were written.",
        }),
    );
    props.insert(
        "omitted".into(),
        json!({
            "type": "array",
            "items": { "type": "string" },
            "description": "Top-level keys dropped from a compact receipt.",
        }),
    );
    props.insert("result_bytes".into(), json!({ "type": "integer" }));
    props.insert("limit_bytes".into(), json!({ "type": "integer" }));
    props.insert("elicitation".into(), json!({ "type": "object" }));
    props
}

/// Typed top-level output keys of one core tool, in declaration order. Every emitting
/// site of a typed key must produce one of the declared types.
fn typed_output_properties(tool: &str) -> Map<String, Value> {
    let mut props = Map::new();
    let mut put = |schema: Value, keys: &[&str]| {
        for key in keys {
            props.insert((*key).to_owned(), schema.clone());
        }
    };
    match tool {
        "cad_inspect" => {
            put(json!({ "type": "string" }), &["active_layout"]);
            put(
                json!({
                    "type": "integer",
                    "description": "Count of direct entities in the selected Model or PaperSpace layout after visibility and annotation-scale checks. Does not add block contents or Model entities projected through viewports. With layout=all, each layouts_inspected entry has its own count; there is no drawing-wide total.",
                }),
                &["visible_entities"],
            );
            put(json!({ "type": ["object", "null"] }), &["title_block"]);
            put(
                json!({ "type": "array" }),
                &[
                    "texts", "dims", "native_tables", "grid_tables", "design_notes", "xref_status",
                    "layouts_inspected",
                ],
            );
            put(
                json!({ "type": "boolean" }),
                &["needs_oda_fallback", "texts_truncated", "dims_truncated", "multi_layout"],
            );
            put(json!({ "type": "integer" }), &["texts_total", "dims_total", "layout_count"]);
            put(json!({ "type": "object", "description": PROJECT_GRAPH_DESC }), &["project_graph"]);
        }
        "cad_query" => {
            put(json!({ "type": "string" }), &["active_layout", "query"]);
            put(
                json!({
                    "type": "string",
                    "description": "Same value as doc_id during the compatibility window; dependencies and suggest_links results carry the drawing file version used by annotate edit instead.",
                }),
                &["snapshot_version"],
            );
            put(json!({ "type": "object" }), &["units", "drawing_properties"]);
            put(
                json!({ "type": "array", "items": { "type": "string" } }),
                &["missing_shx_fonts"],
            );
            put(
                json!({ "type": "integer" }),
                &[
                    "total", "offset", "returned", "depth_truncated_count", "cycle_refs_count",
                    "invalid_entities_skipped", "occluded_entities_count", "hit_count",
                    "returned_hits", "layout_count",
                ],
            );
            put(json!({ "type": "boolean" }), &["truncated", "multi_layout"]);
            put(json!({ "type": ["integer", "null"] }), &["next_offset"]);
            put(
                json!({ "type": "array" }),
                &["entities", "hits", "instances", "dynamic_blocks", "blocks"],
            );
        }
        "cad_measure" => {
            put(json!({ "type": "string" }), &["active_layout"]);
            put(
                json!({ "type": "integer" }),
                &[
                    "total",
                    "returned",
                    "offset",
                    "rooms_count",
                    "legend_tables_found",
                    "legend_templates_count",
                    "unlabeled_clusters_count",
                    "total_symbol_groups",
                    "total_field_instances",
                    "total_legend_excluded",
                ],
            );
            put(json!({ "type": "boolean" }), &["truncated"]);
            put(json!({ "type": ["integer", "null"] }), &["next_offset"]);
            put(
                json!({ "type": "array" }),
                &["loops", "by_block", "by_layer", "instances", "rooms", "door_openings", "symbols"],
            );
            put(
                json!({ "type": ["number", "null"] }),
                &[
                    "total_net_area",
                    "total_net_area_m2",
                    "total_linear_length",
                    "total_closed_area",
                    "rooms_total_area_m2",
                ],
            );
            put(
                json!({ "type": ["object", "null"] }),
                &["rooms_meta", "room_reconciliation"],
            );
        }
        "cad_render" => {
            put(json!({ "type": "string" }), &["out_path", "layout", "render_backend"]);
            put(json!({ "type": ["string", "null"] }), &["render_backend_fallback"]);
            put(
                json!({ "type": "integer" }),
                &["width", "height", "total_pages", "elements_written", "tile_count"],
            );
            put(
                json!({ "type": "array", "items": { "type": "string" }, "description": "layout=all to PDF: sheets left out because they have no visible content. Missing when there are none." }),
                &["skipped_layouts"],
            );
            put(json!({ "type": "number" }), &["size_kb"]);
            put(json!({ "type": "boolean" }), &["doc_cache_hit"]);
        }
        "cad_audit" => {
            put(json!({ "type": "string" }), &["domain", "active_layout", "mode"]);
            put(
                json!({ "type": "integer" }),
                &["total_dims", "dim_anomalies_total", "sheets_count", "members_total", "members_checked"],
            );
            put(
                json!({ "type": "array" }),
                &["dim_anomalies", "leader_bindings", "area_checks", "layouts_data"],
            );
            put(json!({ "type": "boolean" }), &["dim_anomalies_truncated"]);
            put(json!({ "type": "object" }), &["health"]);
            put(json!({ "type": "object", "description": PROJECT_GRAPH_DESC }), &["project_graph"]);
            put(
                json!({ "type": ["object", "null"], "description": PROJECT_CONSISTENCY_DESC }),
                &["project_consistency"],
            );
            put(
                json!({
                    "type": ["string", "null"],
                    "description": "disabled when MAIYULAO_DISABLE_PROJECT_CONSISTENCY=1 turned the checks off; null otherwise.",
                }),
                &["project_consistency_unavailable_reason"],
            );
        }
        "cad_diff" => {
            put(json!({ "type": "string" }), &["file_a", "file_b", "layout"]);
            put(
                json!({ "type": "integer" }),
                &["total_a", "total_b", "unchanged", "added", "removed", "modified", "total_changes"],
            );
            put(json!({ "type": "array" }), &["changes"]);
            put(json!({ "type": ["string", "null"] }), &["redline_pdf", "redline_jpg"]);
            put(json!({ "type": "boolean" }), &["changes_truncated", "revclouds_truncated"]);
        }
        "cad_annotate" => {
            put(
                json!({ "type": "string" }),
                &[
                    "input_path", "out_dxf_path", "layer", "mode", "format",
                    "input_snapshot_version", "scope", "target_layout",
                    "xref_base_path", "xref_type", "xref_block_name",
                ],
            );
            // An annotate edit with dry_run publishes nothing and reports out_path null.
            put(json!({ "type": ["string", "null"] }), &["out_path"]);
            put(
                json!({ "type": "integer" }),
                &[
                    "annotations_added", "audit_anomalies_added", "entities_created",
                    "blocks_created", "layers_created", "dimension_styles_created",
                    "layouts_created", "viewports_created", "omitted_arch_records",
                ],
            );
            put(
                json!({ "type": "boolean" }),
                &["readback_verified", "associations_updated", "published", "overlay_mode"],
            );
            put(json!({ "type": "integer" }), &["assertions_checked"]);
            put(json!({ "type": "array" }), &["changes", "write_warnings"]);
        }
        _ => {}
    }
    props
}

/// MCP `outputSchema` of a core tool (`cad_inspect`..`cad_annotate`), or `None` for any other
/// tool. Properties are the shared agent fields, then the tool's typed keys, then the remaining
/// [`CommandSpec::json_output_keys`] with the empty schema `{}`. Only `ok` is required and the
/// root stays open to additional keys; a value that may be null uses a `["T", "null"]` union.
pub fn core_output_schema(tool: &str) -> Option<Value> {
    let spec = COMMAND_SPECS.iter().find(|s| s.mcp_tool_name == tool)?;
    let mut props = agent_properties(tool == "cad_diff");
    props.extend(typed_output_properties(tool));
    for key in spec.json_output_keys {
        if !props.contains_key(*key) {
            props.insert((*key).to_owned(), json!({}));
        }
    }
    Some(json!({
        "type": "object",
        "properties": Value::Object(props),
        "required": ["ok"],
    }))
}

fn verify_single_spec_parity(spec: &CommandSpec, mcp_tool: &Value) -> Result<(), String> {
    let cli_detail = generate_command_cli_schema_json(spec.name)?;
    let cmd_name = spec.name;
    let actual_mcp = mcp_tool["name"].as_str().unwrap_or("");
    if spec.mcp_tool_name != actual_mcp {
        return Err(format!(
            "MCP tool name mismatch for '{cmd_name}': expected '{}', got '{actual_mcp}'",
            spec.mcp_tool_name
        ));
    }

    let cli_pos = cli_detail
        .get("args")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("CLI schema missing 'args' for '{cmd_name}'"))?;
    let cli_flags = cli_detail
        .get("flags")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("CLI schema missing 'flags' for '{cmd_name}'"))?;
    let mcp_props = mcp_tool["inputSchema"]["properties"]
        .as_object()
        .ok_or_else(|| format!("MCP tool '{actual_mcp}' missing inputSchema.properties"))?;
    let mcp_req: BTreeSet<&str> = mcp_tool["inputSchema"]["required"]
        .as_array()
        .ok_or_else(|| format!("MCP tool '{actual_mcp}' missing inputSchema.required"))?
        .iter()
        .filter_map(Value::as_str)
        .collect();

    let mut expected_shared_mcp_keys = BTreeSet::new();
    let mut expected_all_mcp_keys = BTreeSet::new();

    for arg in spec.args {
        let mcp_key = arg.effective_mcp_name();
        let expected_cli_name = arg.cli_flag.unwrap_or(arg.name);
        let cli_pool = if arg.cli_flag.is_some() {
            cli_flags
        } else {
            cli_pos
        };
        let cli_entry = cli_pool
            .iter()
            .find(|e| e.get("name").and_then(Value::as_str) == Some(expected_cli_name));

        if arg.cli_only {
            if cli_entry.is_none() {
                return Err(format!(
                    "cli_only arg '{expected_cli_name}' missing from CLI schema of '{cmd_name}'"
                ));
            }
            if mcp_props.contains_key(mcp_key) {
                return Err(format!(
                    "cli_only arg '{expected_cli_name}' leaked into MCP properties of '{actual_mcp}' as '{mcp_key}'"
                ));
            }
            continue;
        }

        expected_all_mcp_keys.insert(mcp_key.to_string());

        if arg.mcp_only {
            if cli_entry.is_some() {
                return Err(format!(
                    "mcp_only arg '{mcp_key}' leaked into CLI schema of '{cmd_name}'"
                ));
            }
            let mcp_val = mcp_props.get(mcp_key).ok_or_else(|| {
                format!("mcp_only arg '{mcp_key}' missing from MCP properties of '{actual_mcp}'")
            })?;
            let expected_mcp_schema = arg.to_mcp_property_schema();
            if mcp_val != &expected_mcp_schema {
                return Err(format!(
                    "mcp_only schema mismatch on '{actual_mcp}.{mcp_key}'"
                ));
            }
            continue;
        }

        // Shared CLI + MCP argument: verify 1-to-1 match in type, description, defaults, enum & required!
        expected_shared_mcp_keys.insert(mcp_key.to_string());

        let cli_val = cli_entry.ok_or_else(|| {
            format!("Shared arg '{expected_cli_name}' missing from CLI schema of '{cmd_name}'")
        })?;
        let mcp_val = mcp_props.get(mcp_key).ok_or_else(|| {
            format!(
                "Shared arg '{expected_cli_name}' missing from MCP '{actual_mcp}' property '{mcp_key}'"
            )
        })?;

        // 1. Type parity
        let cli_ty = cli_val.get("type").and_then(Value::as_str).unwrap_or("");
        if cli_ty != arg.arg_type.cli_type_name() {
            return Err(format!(
                "CLI type mismatch on '{cmd_name}.{expected_cli_name}': expected '{}', got '{cli_ty}'",
                arg.arg_type.cli_type_name()
            ));
        }
        let expected_mcp_schema = arg.to_mcp_property_schema();
        if mcp_val.get("type") != expected_mcp_schema.get("type") {
            return Err(format!(
                "MCP type mismatch on '{actual_mcp}.{mcp_key}': expected {:?}, got {:?}",
                expected_mcp_schema.get("type"),
                mcp_val.get("type")
            ));
        }

        // 2. Description parity
        let cli_desc = cli_val.get("description").and_then(Value::as_str);
        let mcp_desc = mcp_val.get("description").and_then(Value::as_str);
        if cli_desc != Some(arg.description) || cli_desc != mcp_desc {
            return Err(format!(
                "Description drift on '{cmd_name}.{expected_cli_name}' <-> '{actual_mcp}.{mcp_key}': cli={cli_desc:?}, mcp={mcp_desc:?}"
            ));
        }

        // 3. Default parity
        let expected_def = arg.parsed_default();
        if cli_val.get("default") != expected_def.as_ref()
            || mcp_val.get("default") != expected_def.as_ref()
        {
            return Err(format!(
                "Default drift on '{cmd_name}.{expected_cli_name}' <-> '{actual_mcp}.{mcp_key}': expected={expected_def:?}, cli={:?}, mcp={:?}",
                cli_val.get("default"),
                mcp_val.get("default")
            ));
        }

        // 4. Enum parity
        if cli_val.get("enum") != mcp_val.get("enum") {
            return Err(format!(
                "Enum drift on '{cmd_name}.{expected_cli_name}' <-> '{actual_mcp}.{mcp_key}'"
            ));
        }

        // 5. Required parity
        let cli_req = cli_val
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let is_mcp_req = mcp_req.contains(mcp_key);
        if cli_req != arg.required || is_mcp_req != arg.required {
            return Err(format!(
                "Required drift on '{cmd_name}.{expected_cli_name}' <-> '{actual_mcp}.{mcp_key}': spec={}, cli={cli_req}, mcp={is_mcp_req}",
                arg.required
            ));
        }
    }

    // Verify no undocumented extra properties exist on either CLI or MCP side
    let mut actual_shared_from_cli = BTreeSet::new();
    for item in cli_pos.iter().chain(cli_flags.iter()) {
        if item.get("cli_only").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let mapped = item
            .get("mcp_key")
            .and_then(Value::as_str)
            .or_else(|| item.get("canonical_key").and_then(Value::as_str))
            .or_else(|| item.get("name").and_then(Value::as_str))
            .unwrap_or("");
        actual_shared_from_cli.insert(mapped.to_string());
    }
    if actual_shared_from_cli != expected_shared_mcp_keys {
        return Err(format!(
            "CLI shared key set mismatch on '{cmd_name}': actual={actual_shared_from_cli:?}, expected={expected_shared_mcp_keys:?}"
        ));
    }

    let actual_mcp_keys: BTreeSet<String> = mcp_props.keys().cloned().collect();
    if actual_mcp_keys != expected_all_mcp_keys {
        return Err(format!(
            "MCP key set mismatch on '{actual_mcp}': actual={actual_mcp_keys:?}, expected={expected_all_mcp_keys:?}"
        ));
    }

    Ok(())
}

/// Self-check verifying 100% zero flag drift between [`generate_cli_schema_json`] /
/// [`generate_command_cli_schema_json`] and [`generate_mcp_tools_list`] across core,
/// legacy, and domain MCP tools.
pub fn verify_cli_mcp_flag_parity() -> Result<(), String> {
    let cli_schema = generate_cli_schema_json();
    let cli_cmds = cli_schema
        .get("commands")
        .and_then(Value::as_array)
        .ok_or("CLI schema missing commands array")?;

    let expected_top_len = COMMAND_SPECS.len() + CLI_META_SPECS.len();
    if cli_cmds.len() != expected_top_len {
        return Err(format!(
            "Top-level CLI command count mismatch: expected {expected_top_len}, got {}",
            cli_cmds.len()
        ));
    }

    let core_mcp = generate_mcp_tools_list(McpProfile::Core);
    let core_arr = core_mcp
        .as_array()
        .ok_or("Core MCP tools list must be a JSON array")?;
    if core_arr.len() != COMMAND_SPECS.len() {
        return Err(format!(
            "Core MCP tool count mismatch: expected {}, got {}",
            COMMAND_SPECS.len(),
            core_arr.len()
        ));
    }

    for (spec, mcp_tool) in COMMAND_SPECS.iter().zip(core_arr.iter()) {
        verify_single_spec_parity(spec, mcp_tool)?;
    }

    let full_mcp = generate_mcp_tools_list(McpProfile::Full);
    let full_arr = full_mcp
        .as_array()
        .ok_or("Full MCP tools list must be a JSON array")?;
    let expected_full_len = COMMAND_SPECS.len() + FULL_LEGACY_EXTRA_SPECS.len();
    if full_arr.len() != expected_full_len {
        return Err(format!(
            "Full MCP tool count mismatch: expected {expected_full_len}, got {}",
            full_arr.len()
        ));
    }

    let aec_mcp = generate_mcp_tools_list(McpProfile::Aec);
    let aec_arr = aec_mcp
        .as_array()
        .ok_or("AEC MCP tools list must be a JSON array")?;
    let expected_aec_len = COMMAND_SPECS.len() + AEC_EXTRA_SPECS.len();
    if aec_arr.len() != expected_aec_len {
        return Err(format!(
            "AEC MCP tool count mismatch: expected {expected_aec_len}, got {}",
            aec_arr.len()
        ));
    }

    let mcad_mcp = generate_mcp_tools_list(McpProfile::Mcad);
    let mcad_arr = mcad_mcp
        .as_array()
        .ok_or("MCAD MCP tools list must be a JSON array")?;
    let expected_mcad_len = COMMAND_SPECS.len() + MCAD_EXTRA_SPECS.len();
    if mcad_arr.len() != expected_mcad_len {
        return Err(format!(
            "MCAD MCP tool count mismatch: expected {expected_mcad_len}, got {}",
            mcad_arr.len()
        ));
    }

    for alias in LEGACY_CLI_ALIASES {
        generate_command_cli_schema_json(alias).map_err(|e| {
            format!("Legacy alias '{alias}' missing from CLI schema lookup: {e}")
        })?;
    }

    let ext_mcp = generate_mcp_tools_list(McpProfile::Extended);
    let ext_arr = ext_mcp
        .as_array()
        .ok_or("Extended MCP tools list must be a JSON array")?;

    for table in [FULL_LEGACY_EXTRA_SPECS, AEC_EXTRA_SPECS, MCAD_EXTRA_SPECS] {
        for spec in table {
            let mcp_tool = ext_arr
                .iter()
                .find(|t| t["name"].as_str() == Some(spec.mcp_tool_name))
                .ok_or_else(|| {
                    format!(
                        "Extended MCP profile missing tool '{}' for CLI '{}'",
                        spec.mcp_tool_name, spec.name
                    )
                })?;
            verify_single_spec_parity(spec, mcp_tool)?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod annotations_tests {
    use super::*;

    #[test]
    fn inspect_schema_describes_the_optional_per_layout_entity_count() {
        let cli = generate_command_cli_schema_json("inspect").unwrap();
        assert!(cli["json_output_keys"]
            .as_array()
            .unwrap()
            .contains(&json!("visible_entities")));

        let tools = generate_mcp_tools_list_with_output_schema(McpProfile::Core);
        let inspect = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "cad_inspect")
            .unwrap();
        let schema = &inspect["outputSchema"];
        assert_eq!(schema["required"], json!(["ok"]));
        let count = &schema["properties"]["visible_entities"];
        assert_eq!(count["type"], "integer");
        let description = count["description"].as_str().unwrap();
        for concept in [
            "direct entities",
            "annotation-scale",
            "block contents",
            "viewports",
            "layouts_inspected",
        ] {
            assert!(description.contains(concept), "missing {concept:?}: {description}");
        }
    }

    #[test]
    fn drawing_schema_advertises_native_wipeout_and_linear_dimension_options() {
        let cli = generate_command_cli_schema_json("annotate").unwrap();
        let tools = generate_mcp_tools_list(McpProfile::Core);
        let annotate = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "cad_annotate")
            .unwrap();
        let drawing = &cli["drawing_schema"];
        assert_eq!(drawing, &annotate["inputSchema"]["properties"]["create"]);
        let root = &drawing["properties"];
        assert_eq!(root["wipeout_frame"]["enum"], json!([0, 1, 2]));
        let item = &root["entities"]["items"];
        let props = &item["properties"];
        assert!(props["type"]["enum"].as_array().unwrap().contains(&json!("wipeout")));
        assert!(props["type"]["enum"].as_array().unwrap().contains(&json!("point")));
        assert_eq!(
            props["mode"]["enum"],
            json!(["linear", "aligned", "radius", "diameter", "angular"])
        );
        assert_eq!(props["rotation_deg"]["type"], "number");
        assert_eq!(props["ext_line_rotation_deg"]["type"], "number");
        for name in ["dim_line_point", "text_middle_point"] {
            assert_eq!(props[name]["type"], "array");
            assert_eq!(props[name]["minItems"], 2);
            assert_eq!(props[name]["maxItems"], 2);
            assert_eq!(props[name]["items"]["type"], "number");
        }
        let wipeout = &item["allOf"][0];
        assert_eq!(wipeout["if"]["properties"]["type"]["const"], "wipeout");
        assert_eq!(wipeout["then"]["required"], json!(["points"]));
        assert_eq!(wipeout["then"]["properties"]["points"]["minItems"], 3);
        assert_eq!(wipeout["then"]["properties"]["points"]["items"]["minItems"], 2);
        assert_eq!(wipeout["then"]["properties"]["points"]["items"]["maxItems"], 2);
        assert_eq!(item["then"]["required"], json!(["at"]));
    }

    #[test]
    fn every_tool_carries_truthful_annotations() {
        let tools = generate_mcp_tools_list(McpProfile::Extended);
        let arr = tools.as_array().expect("tools list must be an array");
        assert_eq!(arr.len(), 21);
        for tool in arr {
            let name = tool["name"].as_str().unwrap_or_default();
            let ann = &tool["annotations"];
            assert!(ann.is_object(), "{name} missing annotations");
            for hint in [
                "readOnlyHint",
                "destructiveHint",
                "idempotentHint",
                "openWorldHint",
            ] {
                assert!(ann[hint].is_boolean(), "{name} missing {hint}");
            }
            // Local-only server: never touches the open world.
            assert_eq!(ann["openWorldHint"], false, "{name}");
            assert_eq!(ann["idempotentHint"], true, "{name}");
            let expect_read_only = !matches!(
                name,
                "cad_render"
                    | "cad_annotate"
                    | "cad_crop"
                    | "cad_svg"
                    | "cad_pdf"
                    | "cad_tile"
                    | "cad_batch"
            );
            assert_eq!(ann["readOnlyHint"], expect_read_only, "{name}");
            assert_eq!(
                ann["destructiveHint"],
                name == "cad_annotate",
                "{name}"
            );
        }
    }
}
