//! B4: Single Declarative `CommandSpec` Registry (`command_spec.rs`).
//!
//! Declares all 7 orthogonal core verbs (`inspect`, `query`, `measure`, `render`,
//! `audit`, `diff`, `annotate`) and domain/legacy profile extensions in ONE static
//! source of truth (`COMMAND_SPECS`). Both [`generate_cli_schema_json`] and
//! [`generate_mcp_tools_list`] project directly from `COMMAND_SPECS`, guaranteeing
//! 100% zero flag drift between CLI schema introspection and MCP `inputSchema`.

use crate::elicitation::VerbKind;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

/// Crate & CLI schema version reported by [`generate_cli_schema_json`].
pub const SPEC_VERSION: &str = env!("CARGO_PKG_VERSION");

/// MCP server tool exposure profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpProfile {
    /// Strict 7 orthogonal core tools (`cad_inspect`..`cad_annotate`).
    Core,
    /// 7 core tools + AEC domain tools (`cad_axes`, `cad_cross_check`, `cad_overlay_check`).
    Aec,
    /// 7 core tools + MCAD domain tools (`cad_pmi`).
    Mcad,
    /// Strict superset: 7 core tools + AEC + MCAD + legacy alias tools.
    Full,
}

impl McpProfile {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "aec" => Self::Aec,
            "mcad" => Self::Mcad,
            "full" => Self::Full,
            _ => Self::Core,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Aec => "aec",
            Self::Mcad => "mcad",
            Self::Full => "full",
        }
    }
}

/// Abstract parameter type mapped identically into CLI schema and MCP JSON Schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArgType {
    String,
    Path,
    Integer,
    Number,
    Boolean,
    Csv,
    StringArray,
    Bbox,
    JsonOrPath,
}

impl ArgType {
    pub fn cli_type_name(&self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Path => "path",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "bool",
            Self::Csv => "csv",
            Self::StringArray => "string[]",
            Self::Bbox => "string",
            Self::JsonOrPath => "json|path",
        }
    }

    pub fn mcp_schema_type(&self) -> Value {
        match self {
            Self::String | Self::Path => json!("string"),
            Self::Integer => json!("integer"),
            Self::Number => json!("number"),
            Self::Boolean => json!("boolean"),
            Self::Csv | Self::StringArray => json!(["array", "string"]),
            Self::Bbox => json!(["string", "array"]),
            Self::JsonOrPath => json!(["string", "object"]),
        }
    }
}

/// Declarative specification for a single positional argument or named CLI/MCP flag.
#[derive(Debug, Clone, Copy)]
pub struct ArgSpec {
    /// Canonical snake_case key used in MCP `inputSchema.properties` (and CLI canonical mapping).
    pub name: &'static str,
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
    /// If `true`, emitted in CLI schema only (e.g. `--json`, since MCP always returns JSON).
    pub cli_only: bool,
}

impl ArgSpec {
    pub fn parsed_default(&self) -> Option<Value> {
        self.default_json
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
    }

    fn to_cli_schema_value(&self) -> Value {
        let mut obj = Map::new();
        if let Some(flag) = self.cli_flag {
            obj.insert("name".into(), json!(flag));
            obj.insert("canonical_key".into(), json!(self.name));
        } else {
            obj.insert("name".into(), json!(self.name));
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

    fn to_mcp_property_schema(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("type".into(), self.arg_type.mcp_schema_type());
        if matches!(self.arg_type, ArgType::Csv | ArgType::StringArray) {
            obj.insert("items".into(), json!({ "type": "string" }));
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
    /// MCP tool name (e.g. `"cad_inspect"`, `"cad_measure"`).
    pub mcp_tool_name: &'static str,
    /// Associated core [`VerbKind`] (for elicitation verb gating).
    pub verb: VerbKind,
    /// Concise summary shared across CLI schema and MCP tool description.
    pub summary: &'static str,
    /// Output format family descriptor.
    pub output_kind: &'static str,
    /// Complete ordered list of positional args and flags.
    pub args: &'static [ArgSpec],
    /// Top-level JSON keys emitted by this command.
    pub json_output_keys: &'static [&'static str],
    /// Example CLI invocations.
    pub examples: &'static [&'static str],
}

impl CommandSpec {
    /// Project this `CommandSpec` into a CLI command detail schema JSON object.
    pub fn to_cli_detail_json(&self) -> Value {
        let positional: Vec<Value> = self
            .args
            .iter()
            .filter(|a| a.cli_flag.is_none())
            .map(ArgSpec::to_cli_schema_value)
            .collect();
        let flags: Vec<Value> = self
            .args
            .iter()
            .filter(|a| a.cli_flag.is_some())
            .map(ArgSpec::to_cli_schema_value)
            .collect();
        json!({
            "command": self.name,
            "mcp_tool": self.mcp_tool_name,
            "verb": self.verb,
            "summary": self.summary,
            "output_kind": self.output_kind,
            "args": positional,
            "flags": flags,
            "json_output_keys": self.json_output_keys,
            "examples": self.examples,
        })
    }

    /// Project this `CommandSpec` into an MCP tool definition (`{name, description, inputSchema}`).
    pub fn to_mcp_tool_json(&self) -> Value {
        let mut properties = Map::new();
        let mut required = Vec::new();
        for arg in self.args {
            if arg.cli_only {
                continue;
            }
            properties.insert(arg.name.to_string(), arg.to_mcp_property_schema());
            if arg.required {
                required.push(arg.name);
            }
        }
        json!({
            "name": self.mcp_tool_name,
            "description": self.summary,
            "inputSchema": {
                "type": "object",
                "properties": Value::Object(properties),
                "required": required,
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Shared Reusable ArgSpec Constructors (const fn)
// ---------------------------------------------------------------------------

const fn pos(name: &'static str, arg_type: ArgType, required: bool, description: &'static str) -> ArgSpec {
    ArgSpec {
        name,
        cli_flag: None,
        short: None,
        arg_type,
        required,
        default_json: None,
        enum_values: &[],
        description,
        cli_only: false,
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
        cli_flag: Some(cli_flag),
        short,
        arg_type,
        required,
        default_json,
        enum_values,
        description,
        cli_only: false,
    }
}

const ARG_JSON_CLI_ONLY: ArgSpec = ArgSpec {
    name: "json",
    cli_flag: Some("--json"),
    short: None,
    arg_type: ArgType::Boolean,
    required: false,
    default_json: Some("false"),
    enum_values: &[],
    description: "Output machine-readable JSON on stdout (recommended for AI Agents)",
    cli_only: true,
};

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
    "Optional CAD world bbox: xmin,ymin,xmax,ymax (negative coordinates supported)",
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

const ARG_LAYER: ArgSpec = flg(
    "layer",
    "--layer",
    None,
    ArgType::Csv,
    false,
    None,
    &[],
    "Optional comma-separated or repeated layer filter (e.g. A-WALL,A-DOOR)",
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
    "Allow external XREF resolution outside the drawing's directory tree",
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

// ---------------------------------------------------------------------------
// Per-Command Declarative Arg Tables (7 Orthogonal Core Verbs)
// ---------------------------------------------------------------------------

const INSPECT_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg/.dxf file or directory of drawings"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg("preview", "--preview", None, ArgType::Path, false, None, &[], "Optional path to render an overview JPEG alongside inspect"),
    ARG_THEME,
    flg("ctb", "--ctb", None, ArgType::Path, false, None, &[], "Optional AutoCAD .ctb plot-style file for --preview"),
    flg("grid", "--grid", None, ArgType::Boolean, false, Some("false"), &[], "Overlay CAD world coordinate ruler grid on --preview"),
    flg("max_px", "--max-px", None, ArgType::Integer, false, Some("980"), &[], "Max image edge in pixels for --preview"),
    flg("max_kb", "--max-kb", None, ArgType::Integer, false, Some("98"), &[], "Target max JPEG file size in KB for --preview"),
    flg("fields", "--fields", None, ArgType::Csv, false, None, &[], "Comma-separated top-level inspect fields to retain"),
    flg("full", "--full", None, ArgType::Boolean, false, Some("false"), &[], "Include full unfiltered texts, dims & callout_clusters"),
    flg("include_entities", "--include-entities", None, ArgType::Boolean, false, Some("false"), &[], "Include raw entity_rows (omitted by default)"),
    ARG_INCLUDE_OCCLUDED,
    flg("max_texts", "--max-texts", None, ArgType::Integer, false, Some("80"), &[], "Cap texts, dims & callout_clusters in summary mode"),
    flg("budget_tokens", "--budget-tokens", None, ArgType::Integer, false, None, &[], "Approximate token budget for --json output"),
    flg("out", "--out", Some("-o"), ArgType::Path, false, None, &[], "Catalog output directory when input is a directory"),
    flg("recursive", "--recursive", None, ArgType::Boolean, false, Some("true"), &[], "Recursively scan subdirectories in directory mode"),
    flg("no_recursive", "--no-recursive", None, ArgType::Boolean, false, Some("false"), &[], "Disable recursive subdirectory scanning in directory mode"),
    flg("max_files", "--max-files", None, ArgType::Integer, false, None, &[], "Optional max files to process in directory mode"),
    ARG_ALLOW_EXTERNAL_XREFS,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

const QUERY_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg/.dxf file (or catalog/drawing directory when --text is set)"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    ARG_BBOX,
    ARG_NORM,
    ARG_LAYER,
    flg("entity_type", "--type", None, ArgType::Csv, false, None, &[], "Comma-separated entity type filter (e.g. LINE,ARC,INSERT, or ANY_TEXT)"),
    flg("block", "--block", None, ArgType::String, false, None, &[], "Filter entities or block instances by block name"),
    flg("include_points", "--include-points", None, ArgType::Boolean, false, Some("false"), &[], "Include full vertex coordinates on each entity"),
    ARG_INCLUDE_OCCLUDED,
    flg("text", "--text", None, ArgType::String, false, None, &[], "Text substring or regex pattern to search texts, tables & notes"),
    flg("regex", "--regex", None, ArgType::Boolean, false, Some("false"), &[], "Interpret --text pattern as a regular expression"),
    flg("instances", "--instances", None, ArgType::Boolean, false, Some("false"), &[], "Expand INSERT/MINSERT block instances with coordinates, rotation & ATTRIBs"),
    flg("like_bbox", "--like-bbox", None, ArgType::Bbox, false, None, &[], "Match-by-example template bbox (xmin,ymin,xmax,ymax) to find similar exploded symbols"),
    flg("min_score", "--min-score", None, ArgType::Number, false, Some("0.85"), &[], "Minimum geometric similarity score [0..1] for --like-bbox"),
    flg("allow_scale", "--allow-scale", None, ArgType::Boolean, false, Some("false"), &[], "Allow scaled copies (0.5x..2.0x) when matching --like-bbox"),
    flg("allow_mirror", "--allow-mirror", None, ArgType::Boolean, false, Some("false"), &[], "Allow mirrored copies when matching --like-bbox"),
    ARG_WITH_AXES,
    flg("offset", "--offset", None, ArgType::Integer, false, Some("0"), &[], "Zero-based cursor offset for pagination"),
    flg("limit", "--limit", None, ArgType::Integer, false, Some("200"), &[], "Maximum items to return (0 = unlimited for geometry/instances)"),
    ARG_ALLOW_EXTERNAL_XREFS,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

const MEASURE_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_BBOX,
    ARG_NORM,
    ARG_LAYER,
    ARG_NO_ROTATE,
    flg("block", "--block", None, ArgType::String, false, None, &[], "Filter --instances output by block name substring"),
    flg("loops", "--loops", None, ArgType::Boolean, false, Some("false"), &[], "Extract individual closed planar polygon loops with area_m2 and contained_texts"),
    flg("min_area", "--min-area", None, ArgType::Number, false, Some("0.0"), &[], "Minimum polygon area in CAD squared units (when --loops is set)"),
    flg("no_vertices", "--no-vertices", None, ArgType::Boolean, false, Some("false"), &[], "Omit polygon vertex coordinates from --loops output"),
    flg("instances", "--instances", None, ArgType::Boolean, false, Some("false"), &[], "Emit per-INSERT/MINSERT coordinates, rotation, scale, handle & attributes"),
    flg("unit", "--unit", None, ArgType::String, false, Some("\"auto\""), &["auto", "mm", "cm", "m", "in", "ft"], "Explicit unit override for physical area/length reporting"),
    flg("scale", "--scale", None, ArgType::Number, false, None, &[], "Linear scale multiplier (e.g. 20 for 1:20 detail views)"),
    flg("include_nonplot_layers", "--include-nonplot-layers", None, ArgType::Boolean, false, Some("false"), &[], "Include non-plotting layers (Defpoints / Layer.plot=false)"),
    ARG_INCLUDE_OCCLUDED,
    flg("gap_tol", "--gap-tol", None, ArgType::Number, false, None, &[], "Optional endpoint snapping tolerance in CAD world units to close drafting micro-gaps"),
    flg("csv_dir", "--csv-dir", None, ArgType::Path, false, None, &[], "Optional directory to export blocks.csv & layers.csv"),
    flg("offset", "--offset", None, ArgType::Integer, false, Some("0"), &[], "Zero-based cursor offset for pagination"),
    flg("limit", "--limit", None, ArgType::Integer, false, Some("200"), &[], "Maximum loops or instances to return (0 = unlimited)"),
    ARG_ALLOW_EXTERNAL_XREFS,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
    ARG_JSON_CLI_ONLY,
];

const RENDER_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    flg("out", "--out", Some("-o"), ArgType::Path, true, None, &[], "Output path (.jpg/.png/.pdf/.svg, or directory when --split-frames or --tiles is set)"),
    ARG_LAYOUT,
    ARG_BBOX,
    ARG_NORM,
    ARG_LAYER,
    ARG_NO_ROTATE,
    ARG_THEME,
    flg("max_px", "--max-px", None, ArgType::Integer, false, Some("1200"), &[], "Max output edge in pixels (8..4096)"),
    flg("max_kb", "--max-kb", None, ArgType::Integer, false, Some("100"), &[], "Target max JPEG size in KB (use <=100 for VLM context windows)"),
    flg("ctb", "--ctb", None, ArgType::Path, false, None, &[], "Optional AutoCAD .ctb plot-style file"),
    flg("grid", "--grid", None, ArgType::Boolean, false, Some("false"), &[], "Overlay CAD world coordinate ruler grid"),
    flg("font", "--font", None, ArgType::Path, false, None, &[], "Optional explicit TTF/TTC/OTF CJK font file path"),
    flg("shx_dir", "--shx-dir", None, ArgType::Path, false, None, &[], "Directory containing AutoCAD .shx fonts"),
    flg("labels_json", "--labels-json", None, ArgType::Path, false, None, &[], "Export grounded pixel/world bounding boxes for visible text/labels to JSON"),
    flg("split_frames", "--split-frames", None, ArgType::Boolean, false, Some("false"), &[], "Auto-detect all drawing frames and export one JPEG, PDF, or CAD sheet per frame"),
    flg("export_cad_dir", "--export-cad-dir", None, ArgType::Path, false, None, &[], "Directory to split detected frames into standalone .dwg or .dxf files"),
    flg("cad_format", "--cad-format", None, ArgType::String, false, Some("\"dwg\""), &["dwg", "dxf"], "Format for --export-cad-dir (dwg or dxf)"),
    flg("tiles", "--tiles", None, ArgType::Boolean, false, Some("false"), &[], "Generate multi-zoom Slippy XYZ or Deep-Zoom tile pyramid into -o directory"),
    flg("min_zoom", "--min-zoom", None, ArgType::Integer, false, Some("0"), &[], "Minimum zoom level (when --tiles is set)"),
    flg("max_zoom", "--max-zoom", None, ArgType::Integer, false, Some("4"), &[], "Maximum zoom level (when --tiles is set)"),
    flg("tile_size", "--tile-size", None, ArgType::Integer, false, Some("256"), &[], "Tile width/height in pixels (when --tiles is set)"),
    flg("format", "--format", None, ArgType::String, false, Some("\"png\""), &["png", "jpg", "geojson"], "Tile output format (when --tiles is set)"),
    flg("epsg", "--epsg", None, ArgType::Integer, false, None, &[], "Optional EPSG code override (when --tiles is set)"),
    flg("gcp", "--gcp", None, ArgType::StringArray, false, None, &[], "Repeatable Ground Control Point 'cad_x,cad_y,lon,lat' (>=2 for 4-param overlay)"),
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
    ARG_LAYER,
    ARG_NO_ROTATE,
    flg("domain", "--domain", None, ArgType::String, false, Some("\"core\""), &["core", "aec", "mcad", "auto"], "Audit rule domain profile"),
    ARG_STANDARDS,
    ARG_WITH_AXES,
    flg("gap_tol", "--gap-tol", None, ArgType::Number, false, None, &[], "Optional endpoint snapping tolerance in CAD world units"),
    ARG_INCLUDE_OCCLUDED,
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
    flg("auto_align", "--auto-align", None, ArgType::Boolean, false, Some("false"), &[], "Auto-align shifted, rotated, or rescaled drawings via 2D similarity RANSAC"),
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

const ANNOTATE_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to source .dwg or .dxf file"),
    flg("out", "--out", Some("-o"), ArgType::Path, true, None, &[], "Output .dxf or .dwg file path (must differ from input file)"),
    flg("note", "--note", None, ArgType::StringArray, false, None, &[], "Repeatable review callout: \"x,y,message\" (commas allowed in message)"),
    flg("notes_json", "--notes-json", None, ArgType::Path, false, None, &[], "Optional JSON file containing [{x,y,message,radius?,severity?}]"),
    flg("include_audit", "--include-audit", None, ArgType::Boolean, false, Some("false"), &[], "Automatically include overridden dimension anomalies from audit"),
    flg("layer", "--layer", None, ArgType::String, false, Some("\"AI_REVIEW_NOTES\""), &[], "Target DXF/DWG layer for AI review annotations"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg("allow_lossy_dwg", "--allow-lossy-dwg", None, ArgType::Boolean, false, Some("false"), &[], "Allow lossy DWG version upgrade or stripping non-encodable custom records when writing .dwg"),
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
            "ok", "active_layout", "bbox", "sheet_bbox", "title_block", "design_notes",
            "native_tables", "grid_tables", "frames", "texts", "dims", "geodata",
            "xref_status", "needs_oda_fallback", "elicitation",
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
        summary: "Unified search & spatial R*-Tree query: text/regex search (file or catalog dir), geometry filtering, block instance/ATTRIB expansion, or match-by-example (--like-bbox)",
        output_kind: "json",
        args: QUERY_ARGS,
        json_output_keys: &[
            "ok", "active_layout", "units", "total", "offset", "returned",
            "truncated", "next_offset", "entities", "hits", "instances", "matches", "elicitation",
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
            "ok", "active_layout", "ucs_deg", "total_visible_entities", "total_inserts",
            "total_linear_length", "total_closed_area", "by_block", "by_layer",
            "total_net_area", "total_net_area_m2", "loops", "instances", "elicitation",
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
            "ok", "out_path", "width", "height", "size_kb", "layout", "bbox",
            "total_pages", "elements_written", "tile_count", "labels_json", "elicitation",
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
        summary: "Unified engineering QA audit with objective hygiene findings, dimension override anomalies, leader binding, closed-loop area checks, external --standards (.dws/.dwt/.toml) & domain profiles",
        output_kind: "json",
        args: AUDIT_ARGS,
        json_output_keys: &[
            "ok", "domain", "active_layout", "total_dims", "dim_anomalies",
            "leader_bindings", "total_net_area_cad", "area_checks", "health",
            "standards_violations", "elicitation",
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
            "ok", "layout", "total_a", "total_b", "unchanged", "added",
            "removed", "modified", "changes", "redline_pdf", "redline_jpg",
            "alignment", "elicitation",
        ],
        examples: &[
            "maiyulao-cad diff v1.dwg v2.dwg -o redline.jpg --auto-align --json",
        ],
    },
    CommandSpec {
        name: "annotate",
        mcp_tool_name: "cad_annotate",
        verb: VerbKind::Annotate,
        summary: "Non-destructively draw AI review revision clouds & callouts on a dedicated layer to a new .dxf or .dwg file",
        output_kind: "dxf|dwg+json",
        args: ANNOTATE_ARGS,
        json_output_keys: &[
            "ok", "input_path", "out_dxf_path", "layer",
            "annotations_added", "audit_anomalies_added", "elicitation",
        ],
        examples: &[
            "maiyulao-cad annotate drawing.dwg -o reviewed.dxf --note \"1200,850,Verify clearance\" --include-audit --json",
        ],
    },
];

// ---------------------------------------------------------------------------
// Domain & Full Profile Extensions (Derived via the Exact Same CommandSpec Type)
// ---------------------------------------------------------------------------

const AXES_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg("locate", "--locate", None, ArgType::Bbox, false, None, &[], "Optional CAD point 'x,y' or [x,y] to resolve into grid coordinates"),
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
];

const CROSS_CHECK_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
];

const OVERLAY_CHECK_ARGS: &[ArgSpec] = &[
    pos("files", ArgType::StringArray, true, "List of >=2 .dwg/.dxf files (first is master reference)"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg("base_layers", "--base-layers", None, ArgType::Csv, false, None, &[], "Layer filter for master drawing"),
    flg("other_layers", "--other-layers", None, ArgType::Csv, false, None, &[], "Layer filter for overlay drawings"),
    flg("clash_tol", "--clash-tol", None, ArgType::Number, false, Some("0.0"), &[], "Clash detection tolerance"),
    flg("limit", "--limit", None, ArgType::Integer, false, Some("200"), &[], "Max clashes to return"),
    ARG_CONTEXT,
];

const PMI_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    ARG_CONTEXT,
    ARG_SAVE_CONTEXT,
];

const LEGACY_HEALTH_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
];

const LEGACY_FRAMES_ARGS: &[ArgSpec] = &[
    pos("file", ArgType::Path, true, "Path to .dwg or .dxf file"),
    ARG_LAYOUT,
    ARG_NO_ROTATE,
    flg("export_dir", "--export-dir", None, ArgType::Path, false, None, &[], "Optional directory to export one JPEG per detected frame"),
    flg("export_pdf", "--export-pdf", None, ArgType::Path, false, None, &[], "Optional path to export a multi-page vector PDF"),
];

static AEC_EXTRA_SPECS: &[CommandSpec] = &[
    CommandSpec {
        name: "axes",
        mcp_tool_name: "cad_axes",
        verb: VerbKind::Audit,
        summary: "[AEC Domain] Extract structural/architectural axis grid (1..N, A..Z) and optionally locate a CAD point (x,y) on the grid.",
        output_kind: "json",
        args: AXES_ARGS,
        json_output_keys: &["ok", "axes", "intersections", "location"],
        examples: &["maiyulao-cad axes plan.dwg --json"],
    },
    CommandSpec {
        name: "cross-check",
        mcp_tool_name: "cad_cross_check",
        verb: VerbKind::Audit,
        summary: "[AEC Domain] Reconcile Door/Window/Equipment schedule tables against plan occurrences outside schedule bboxes.",
        output_kind: "json",
        args: CROSS_CHECK_ARGS,
        json_output_keys: &["ok", "reconciled", "discrepancies"],
        examples: &["maiyulao-cad cross-check plan.dwg --json"],
    },
    CommandSpec {
        name: "overlay-check",
        mcp_tool_name: "cad_overlay_check",
        verb: VerbKind::Diff,
        summary: "[AEC Domain] Align 2..N discipline drawings (Arch + Struct + MEP) via shared axis intersections and detect spatial clashes.",
        output_kind: "json",
        args: OVERLAY_CHECK_ARGS,
        json_output_keys: &["ok", "alignments", "clashes"],
        examples: &["maiyulao-cad overlay-check arch.dwg struct.dwg --json"],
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
        json_output_keys: &["ok", "gdt_frames", "fits", "roughness", "balloons"],
        examples: &["maiyulao-cad pmi part.dwg --json"],
    },
];

static FULL_LEGACY_EXTRA_SPECS: &[CommandSpec] = &[
    CommandSpec {
        name: "health",
        mcp_tool_name: "cad_health",
        verb: VerbKind::Audit,
        summary: "[Legacy Alias] Report objective CAD drawing hygiene findings (prefer cad_audit).",
        output_kind: "json",
        args: LEGACY_HEALTH_ARGS,
        json_output_keys: &["ok", "status", "findings"],
        examples: &["maiyulao-cad health drawing.dwg --json"],
    },
    CommandSpec {
        name: "frames",
        mcp_tool_name: "cad_frames",
        verb: VerbKind::Inspect,
        summary: "[Legacy Alias] Detect multi-frame drawing sheets and optionally batch-export (prefer cad_inspect / cad_render --split-frames).",
        output_kind: "json",
        args: LEGACY_FRAMES_ARGS,
        json_output_keys: &["ok", "frame_count", "frames"],
        examples: &["maiyulao-cad frames multi.dwg --json"],
    },
];

/// Look up a core [`CommandSpec`] by CLI name or MCP tool name.
pub fn find_command_spec(name: &str) -> Option<&'static CommandSpec> {
    let key = name.trim().to_ascii_lowercase();
    COMMAND_SPECS
        .iter()
        .find(|spec| spec.name == key || spec.mcp_tool_name == key)
}

/// Generate the complete CLI introspection schema JSON directly from [`COMMAND_SPECS`].
pub fn generate_cli_schema_json() -> Value {
    let commands: Vec<Value> = COMMAND_SPECS
        .iter()
        .map(CommandSpec::to_cli_detail_json)
        .collect();
    json!({
        "ok": true,
        "tool": "maiyulao-cad",
        "version": SPEC_VERSION,
        "runtime": "pure-rust-standalone",
        "single_source_of_truth": "cad_plugin_api::command_spec::COMMAND_SPECS",
        "global_flags": ["--allow-external-xrefs", "--context", "--save-context"],
        "commands": commands,
        "exit_codes": {
            "0": "Success",
            "1": "Runtime, I/O, format, or parse error",
            "2": "CLI argument / usage error"
        }
    })
}

/// Generate the CLI schema JSON for a single core command by name.
pub fn generate_command_cli_schema_json(command_name: &str) -> Result<Value, String> {
    find_command_spec(command_name)
        .map(CommandSpec::to_cli_detail_json)
        .ok_or_else(|| format!("Unknown core command '{command_name}'"))
}

/// Generate the MCP `tools/list` JSON array directly from [`COMMAND_SPECS`] for the given [`McpProfile`].
pub fn generate_mcp_tools_list(profile: McpProfile) -> Value {
    let mut tools: Vec<Value> = Vec::new();
    let mut seen: BTreeSet<&'static str> = BTreeSet::new();

    let mut push_specs = |specs: &[CommandSpec]| {
        for spec in specs {
            if seen.insert(spec.mcp_tool_name) {
                tools.push(spec.to_mcp_tool_json());
            }
        }
    };

    // Core 7 verbs are ALWAYS included first across every profile.
    push_specs(COMMAND_SPECS);

    match profile {
        McpProfile::Core => {}
        McpProfile::Aec => push_specs(AEC_EXTRA_SPECS),
        McpProfile::Mcad => push_specs(MCAD_EXTRA_SPECS),
        McpProfile::Full => {
            push_specs(AEC_EXTRA_SPECS);
            push_specs(MCAD_EXTRA_SPECS);
            push_specs(FULL_LEGACY_EXTRA_SPECS);
        }
    }

    Value::Array(tools)
}

/// Self-check verifying 100% zero flag drift between [`generate_cli_schema_json`]
/// and [`generate_mcp_tools_list`] (`McpProfile::Core`).
pub fn verify_cli_mcp_flag_parity() -> Result<(), String> {
    let cli_schema = generate_cli_schema_json();
    let mcp_tools = generate_mcp_tools_list(McpProfile::Core);

    let cli_cmds = cli_schema
        .get("commands")
        .and_then(Value::as_array)
        .ok_or("CLI schema missing commands array")?;
    let mcp_arr = mcp_tools
        .as_array()
        .ok_or("MCP tools list must be a JSON array")?;

    if cli_cmds.len() != COMMAND_SPECS.len() || mcp_arr.len() != COMMAND_SPECS.len() {
        return Err(format!(
            "Command count mismatch: specs={}, cli={}, mcp={}",
            COMMAND_SPECS.len(),
            cli_cmds.len(),
            mcp_arr.len()
        ));
    }

    for (cli_cmd, mcp_tool) in cli_cmds.iter().zip(mcp_arr.iter()) {
        let cmd_name = cli_cmd["command"].as_str().unwrap_or("");
        let expected_mcp = cli_cmd["mcp_tool"].as_str().unwrap_or("");
        let actual_mcp = mcp_tool["name"].as_str().unwrap_or("");
        if expected_mcp != actual_mcp {
            return Err(format!(
                "MCP tool name mismatch for '{cmd_name}': expected '{expected_mcp}', got '{actual_mcp}'"
            ));
        }

        let mut cli_keys = BTreeSet::new();
        if let Some(pos_args) = cli_cmd.get("args").and_then(Value::as_array) {
            for a in pos_args {
                if let Some(k) = a.get("name").and_then(Value::as_str) {
                    cli_keys.insert(k.to_string());
                }
            }
        }
        if let Some(flags) = cli_cmd.get("flags").and_then(Value::as_array) {
            for f in flags {
                if f.get("cli_only").and_then(Value::as_bool).unwrap_or(false) {
                    continue;
                }
                let k = f
                    .get("canonical_key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("Flag missing canonical_key in '{cmd_name}'"))?;
                cli_keys.insert(k.to_string());
            }
        }

        let mcp_props = mcp_tool["inputSchema"]["properties"]
            .as_object()
            .ok_or_else(|| format!("MCP tool '{actual_mcp}' missing inputSchema.properties"))?;
        let mcp_keys: BTreeSet<String> = mcp_props.keys().cloned().collect();

        if cli_keys != mcp_keys {
            return Err(format!(
                "Flag drift detected for '{cmd_name}': cli_only={:?}, mcp_only={:?}",
                cli_keys.difference(&mcp_keys).collect::<Vec<_>>(),
                mcp_keys.difference(&cli_keys).collect::<Vec<_>>()
            ));
        }
    }

    Ok(())
}
