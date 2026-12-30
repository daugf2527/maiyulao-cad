//! Centralized, strongly-typed runtime configuration boundary (`#283`).
//!
//! All `L1..L5` modules in `cad-runtime` and `maiyulao-cad` read runtime configuration
//! exclusively through [`RuntimeConfig`] rather than calling `std::env::var` / `var_os`
//! with scattered string keys. Every registered knob declares a canonical `MAIYULAO_*`
//! primary name alongside its backwards-compatible `CADPEEK_*` alias in [`ENV_VAR_SPECS`].
//!
//! Note: [`RuntimeConfig`] intentionally exposes **no** arbitrary string-key pass-through
//! (`var(&str)` / `var_os(&str)`), ensuring every runtime environment variable is registered,
//! typed, documented, and unit-testable via [`RuntimeConfig::from_lookup`] without unsafe
//! `std::env::set_var` races.

use std::ffi::OsString;

/// Default memory & budget constants mirrored from runtime subsystems (`3 GiB` working-set cap).
pub const DEFAULT_WORKING_SET_MB: usize = 3072;
/// Default raw file byte budget for JS `cad.open()` / `eval --max-open-bytes` (`256 MiB`, paired with `3 GiB` working set).
pub const DEFAULT_MAX_OPEN_DOC_BYTES: u64 = 256 * 1024 * 1024;
pub const DEFAULT_DOC_CACHE_MB: usize = 192;
pub const DEFAULT_SCENE_CACHE_MB: usize = 512;
pub const DEFAULT_SURFACE_CACHE_MB: usize = 16;
pub const DEFAULT_FONT_CACHE_ENTRIES: usize = 4;
pub const DEFAULT_FONT_CACHE_MB: usize = 64;
pub const DEFAULT_SHX_CACHE_ENTRIES: usize = 8;
pub const DEFAULT_SHX_CACHE_MB: usize = 128;
pub const DEFAULT_MAX_DWG_DECOMPRESSED_MB: usize = 512;
pub const DEFAULT_MCP_INPUT_MB: usize = 64;
pub const DEFAULT_MCP_OUTPUT_MB: usize = 64;
pub const DEFAULT_MCP_RESULT_MB: usize = 6;
pub const DEFAULT_NODING_BUDGET_MS: u64 = 30_000;
pub const DEFAULT_WEB_MAX_STORED_MB: usize = 4096;
/// Production cap on `trace.entity` events per stage and request; dropped events are counted.
pub const DEFAULT_TRACE_ENTITY_LIMIT: u64 = 256;

/// Machine-readable descriptor for every supported runtime environment variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvVarSpec {
    pub primary: &'static str,
    pub legacy_alias: Option<&'static str>,
    pub description: &'static str,
}

/// Complete single-source catalog of `L1..L5` runtime configuration environment knobs.
pub const ENV_VAR_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec { primary: "MAIYULAO_VERIFY_CONTENT", legacy_alias: Some("CADPEEK_VERIFY_CONTENT"), description: "Hash file bytes during cache version checks when set to 1" },
    EnvVarSpec { primary: "MAIYULAO_XREF_CACHE", legacy_alias: Some("CADPEEK_XREF_CACHE"), description: "Enable XREF/scene/measure caches unless set to 0" },
    EnvVarSpec { primary: "MAIYULAO_XREF_ROOT", legacy_alias: Some("CADPEEK_XREF_ROOT"), description: "Explicit strict root directory for XREF sandbox policy" },
    EnvVarSpec { primary: "MAIYULAO_XREF_SANDBOX", legacy_alias: Some("CADPEEK_XREF_SANDBOX"), description: "XREF sandbox policy mode (disabled|allow_local|strict_dir)" },
    EnvVarSpec { primary: "MAIYULAO_MCP_STRUCTURED", legacy_alias: Some("CADPEEK_MCP_STRUCTURED"), description: "Emit structured MCP tool output unless set to 0" },
    EnvVarSpec { primary: "MAIYULAO_MCP_WORKERS", legacy_alias: Some("CADPEEK_MCP_WORKERS"), description: "MCP worker thread count override" },
    EnvVarSpec { primary: "MAIYULAO_MCP_INPUT_MB", legacy_alias: Some("CADPEEK_MCP_INPUT_MB"), description: "Max MCP inbound JSON-RPC message size in MiB" },
    EnvVarSpec { primary: "MAIYULAO_MCP_OUTPUT_MB", legacy_alias: Some("CADPEEK_MCP_OUTPUT_MB"), description: "Max MCP buffered output size in MiB" },
    EnvVarSpec { primary: "MAIYULAO_MCP_RESULT_MB", legacy_alias: Some("CADPEEK_MCP_RESULT_MB"), description: "Max single MCP tool result size in MiB" },
    EnvVarSpec { primary: "MAIYULAO_WORKING_SET_MB", legacy_alias: Some("CADPEEK_WORKING_SET_MB"), description: "Process working-set admission budget in MiB" },
    EnvVarSpec { primary: "MAIYULAO_DOC_CACHE_MB", legacy_alias: Some("CADPEEK_DOC_CACHE_MB"), description: "In-memory parsed CAD document LRU cache budget in MiB" },
    EnvVarSpec { primary: "MAIYULAO_SCENE_CACHE_MB", legacy_alias: Some("CADPEEK_SCENE_CACHE_MB"), description: "NormalizedScene LRU cache budget in MiB" },
    EnvVarSpec { primary: "MAIYULAO_SURFACE_CACHE_MB", legacy_alias: Some("CADPEEK_SURFACE_CACHE_MB"), description: "3D solid and surface explode cache budget in MiB, per request and per scene build; 0 turns it off" },
    EnvVarSpec { primary: "MAIYULAO_FONT_CACHE_ENTRIES", legacy_alias: None, description: "Max TrueType/OpenType fonts kept in the process font cache (the newest is always kept)" },
    EnvVarSpec { primary: "MAIYULAO_FONT_CACHE_MB", legacy_alias: None, description: "Process font cache budget in MiB (the newest font is always kept)" },
    EnvVarSpec { primary: "MAIYULAO_SHX_CACHE_ENTRIES", legacy_alias: None, description: "Max SHX font registries kept in the process cache (the newest is always kept)" },
    EnvVarSpec { primary: "MAIYULAO_SHX_CACHE_MB", legacy_alias: None, description: "SHX font registry cache budget in MiB (the newest registry is always kept)" },
    EnvVarSpec { primary: "MAIYULAO_MAX_DWG_DECOMPRESSED_MB", legacy_alias: Some("CADPEEK_MAX_DWG_DECOMPRESSED_MB"), description: "DWG decompression ceiling in MiB" },
    EnvVarSpec { primary: "MAIYULAO_TRACE_JSONL", legacy_alias: Some("CADPEEK_TRACE_JSONL"), description: "Optional JSONL path for structured runtime traces" },
    EnvVarSpec { primary: "MAIYULAO_TRACE_ENTITY_LIMIT", legacy_alias: None, description: "trace.entity events kept per stage and request (default 256, dropped ones are counted in trace.end); `full` records every event for audits" },
    EnvVarSpec { primary: "MAIYULAO_MEASURE_CACHE_DIR", legacy_alias: Some("CADPEEK_MEASURE_CACHE_DIR"), description: "Opt-in disk directory for CLI measure cache" },
    EnvVarSpec { primary: "MAIYULAO_PDF_OCG", legacy_alias: Some("CADPEEK_PDF_OCG"), description: "Override PDF Optional Content Group (OCG) layer export" },
    EnvVarSpec { primary: "MAIYULAO_BATCH_THREADS", legacy_alias: Some("CADPEEK_BATCH_THREADS"), description: "Dedicated Rayon batch thread pool size" },
    EnvVarSpec { primary: "RAYON_NUM_THREADS", legacy_alias: None, description: "Global Rayon worker thread count" },
    EnvVarSpec { primary: "MAIYULAO_PYTHON_THREADS", legacy_alias: Some("CADPEEK_PYTHON_THREADS"), description: "PyO3 worker thread count override" },
    EnvVarSpec { primary: "MAIYULAO_CAD_MAX_EXPANDED", legacy_alias: Some("CADPEEK_MAX_EXPANDED_ENTITIES"), description: "Max expanded INSERT/MINSERT entities per drawing (0 disables)" },
    EnvVarSpec { primary: "MAIYULAO_CAD_MAX_OLE_BYTES", legacy_alias: Some("CADPEEK_MAX_OLE_BYTES"), description: "Max OLE2 payload bytes per drawing (0 disables)" },
    EnvVarSpec { primary: "MAIYULAO_ACCORE_BIN", legacy_alias: None, description: "Optional AutoCAD Core Console sidecar binary path" },
    EnvVarSpec { primary: "MAIYULAO_ACCORE_COMMANDS", legacy_alias: None, description: "Optional comma-separated AcCore sidecar command list" },
    EnvVarSpec { primary: "MAIYULAO_KEEP_ACCORE_SANDBOX", legacy_alias: None, description: "Retain AcCore sidecar temporary directory when set to 1/true" },
    EnvVarSpec { primary: "MAIYULAO_DIMENSION_FONTS", legacy_alias: None, description: "JSON map of exact DWG typeface names to absolute font files for driven decimal dimension labels" },
    EnvVarSpec { primary: "MAIYULAO_CAD_FONT", legacy_alias: Some("CADPEEK_CJK_FONT"), description: "Preferred CJK/TrueType font file path for rendering" },
    EnvVarSpec { primary: "MAIYULAO_NODING_BUDGET_MS", legacy_alias: Some("CADPEEK_NODING_BUDGET_MS"), description: "Planar cycle noding virtual millisecond budget" },
    EnvVarSpec { primary: "MAIYULAO_CAD_LOOP_WORK_BUDGET", legacy_alias: Some("CADPEEK_LOOP_WORK_BUDGET"), description: "Closed-loop work-unit budget cap" },
    EnvVarSpec { primary: "MAIYULAO_CAD_LOOP_BUDGET_MS", legacy_alias: Some("CADPEEK_LOOP_BUDGET_MS"), description: "Closed-loop virtual millisecond budget cap" },
    EnvVarSpec { primary: "MAIYULAO_CAD_LOOP_MAX_CONTOURS", legacy_alias: Some("CADPEEK_LOOP_MAX_CONTOURS"), description: "Closed-loop maximum contour count cap" },
    EnvVarSpec { primary: "MAIYULAO_OVERLAY_POINT_BUDGET", legacy_alias: Some("CADPEEK_OVERLAY_POINT_BUDGET"), description: "Maximum overlay polygon vertex budget" },
    EnvVarSpec { primary: "MAIYULAO_POLYGONIZER", legacy_alias: Some("CADPEEK_POLYGONIZER"), description: "Select polygonizer engine (`legacy` enables fallback)" },
    EnvVarSpec { primary: "MAIYULAO_SHX_DIR", legacy_alias: Some("CADPEEK_SHX_DIR"), description: "Extra AutoCAD .shx font directories (platform path list) searched before the standard ones" },
    EnvVarSpec { primary: "MAIYULAO_DISABLE_DOMAIN_LEXICONS", legacy_alias: Some("MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN"), description: "Turn off all domain lexicons when any of its names is 1/true/yes/on (ablation)" },
    EnvVarSpec { primary: "MAIYULAO_NO_TITLEBLOCK_LEXICON", legacy_alias: None, description: "Second legacy name of MAIYULAO_DISABLE_DOMAIN_LEXICONS" },
    EnvVarSpec { primary: "MAIYULAO_DISABLE_PROJECT_CONSISTENCY", legacy_alias: None, description: "Turn off the project consistency checks of directory and sheet-set audits when 1/true/yes/on" },
    EnvVarSpec { primary: "MAIYULAO_WEB_HOST", legacy_alias: None, description: "Bind host address override for the embedded web viewer server" },
    EnvVarSpec { primary: "MAIYULAO_WEB_PORT", legacy_alias: None, description: "Bind TCP port override for the embedded web viewer server" },
    EnvVarSpec { primary: "MAIYULAO_WEB_UI_DIR", legacy_alias: None, description: "Override directory containing built web UI assets" },
    EnvVarSpec { primary: "MAIYULAO_WEB_WORK_DIR", legacy_alias: None, description: "Working directory override for web viewer session storage" },
    EnvVarSpec { primary: "MAIYULAO_WEB_SAMPLES_DIR", legacy_alias: None, description: "Sample CAD drawings directory override for the web viewer" },
    EnvVarSpec { primary: "MAIYULAO_WEB_MAX_STORED_MB", legacy_alias: None, description: "Max stored web session/upload disk budget in MiB (default 4096)" },
    EnvVarSpec { primary: "MAIYULAO_WEB_DEV_PROXY", legacy_alias: None, description: "Enable frontend dev-server proxy mode when set to 1/true/yes/on" },
];

/// A runtime variable whose feature was removed. Nothing reads it any more; `doctor` names it
/// while it is still set, so the removal never goes unnoticed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetiredEnvVar {
    pub name: &'static str,
    pub note: &'static str,
}

const OCR_SIDECAR_RETIRED_NOTE: &str = "The external stroke-OCR sidecar was removed, so this variable has no effect. Stroked text is reported as geometric ROIs instead (`inspect`: exploded_stroke_text.candidate_text_rois; PDF import: stroked_text_rois) for a VLM to read.";

/// Retired variables, each with what replaced it.
pub const RETIRED_ENV_VARS: &[RetiredEnvVar] = &[
    RetiredEnvVar { name: "MAIYULAO_OCR_SIDECAR", note: OCR_SIDECAR_RETIRED_NOTE },
    RetiredEnvVar { name: "CADPEEK_OCR_SIDECAR", note: OCR_SIDECAR_RETIRED_NOTE },
];

/// Immutable, strongly-typed snapshot of all `L1..L5` runtime configuration knobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeConfig {
    pub verify_content: bool,
    pub xref_cache_enabled: bool,
    pub xref_root: Option<String>,
    pub xref_sandbox: Option<String>,
    pub mcp_structured: bool,
    pub mcp_workers: Option<usize>,
    pub mcp_input_mb: usize,
    pub mcp_output_mb: usize,
    pub mcp_result_mb: usize,
    pub working_set_mb: usize,
    pub doc_cache_mb: usize,
    pub scene_cache_mb: usize,
    pub surface_cache_mb: usize,
    pub font_cache_entries: usize,
    pub font_cache_mb: usize,
    pub shx_cache_entries: usize,
    pub shx_cache_mb: usize,
    pub max_dwg_decompressed_mb: usize,
    pub trace_jsonl: Option<String>,
    /// Per-stage `trace.entity` cap of one request; `None` records every event (`full`).
    pub trace_entity_limit: Option<u64>,
    pub measure_cache_dir: Option<OsString>,
    pub pdf_ocg: Option<OsString>,
    pub batch_threads: Option<usize>,
    pub rayon_num_threads: Option<usize>,
    pub rayon_num_threads_is_set: bool,
    pub python_threads: Result<String, std::env::VarError>,
    pub max_expanded_entities: Option<u64>,
    pub max_ole_bytes: Option<usize>,
    pub accore_bin: Option<String>,
    pub accore_commands: Option<String>,
    pub keep_accore_sandbox: bool,
    pub font_paths: Vec<String>,
    /// Environment variable that supplied each entry of [`Self::font_paths`], in the same
    /// order (`MAIYULAO_CAD_FONT` or `CADPEEK_CJK_FONT`); used by `doctor` font diagnostics.
    pub font_path_sources: Vec<&'static str>,
    pub xdg_data_home: Option<String>,
    pub home_dir: Option<String>,
    pub noding_budget_ms: u64,
    pub loop_work_budget: Option<u64>,
    pub loop_budget_ms: Option<u64>,
    pub loop_max_contours: Option<usize>,
    pub overlay_point_budget: Option<usize>,
    pub polygonizer_legacy: bool,
    /// Variable that supplied the SHX search directories, and its raw path-list value.
    pub shx_dir: Option<(&'static str, OsString)>,
    pub domain_lexicons_disabled: bool,
    pub project_consistency_disabled: bool,
    pub web_host: Option<String>,
    pub web_port: Option<u16>,
    pub web_ui_dir: Option<String>,
    pub web_work_dir: Option<String>,
    pub web_samples_dir: Option<String>,
    pub web_max_stored_mb: usize,
    pub web_dev_proxy: bool,
}

struct EnvLookup<F> {
    lookup: F,
}

impl<F: FnMut(&str) -> Option<OsString>> EnvLookup<F> {
    fn os(&mut self, primary: &str, alias: Option<&str>) -> Option<OsString> {
        (self.lookup)(primary).or_else(|| alias.and_then(&mut self.lookup))
    }

    fn text(&mut self, primary: &str, alias: Option<&str>) -> Option<String> {
        self.os(primary, alias).and_then(|v| v.into_string().ok())
    }

    fn non_blank_text(&mut self, primary: &str, alias: Option<&str>) -> Option<String> {
        self.text(primary, alias)
            .filter(|v| !v.trim().is_empty())
    }

    fn result(&mut self, primary: &str, alias: Option<&str>) -> Result<String, std::env::VarError> {
        match self.os(primary, alias) {
            None => Err(std::env::VarError::NotPresent),
            Some(v) => v.into_string().map_err(std::env::VarError::NotUnicode),
        }
    }

    fn u16_opt(&mut self, primary: &str, alias: Option<&str>) -> Option<u16> {
        self.text(primary, alias)
            .and_then(|v| v.trim().parse::<u16>().ok())
    }

    fn usize_opt(&mut self, primary: &str, alias: Option<&str>) -> Option<usize> {
        self.text(primary, alias)
            .and_then(|v| v.trim().parse::<usize>().ok())
    }

    fn u64_opt(&mut self, primary: &str, alias: Option<&str>) -> Option<u64> {
        self.text(primary, alias)
            .and_then(|v| v.trim().parse::<u64>().ok())
    }

    /// `full` or `unlimited` lift the cap, a positive integer replaces it. Like the
    /// OpenTelemetry span limits, an unparsable value keeps the default; `0` would
    /// silently drop the replay journal, so it is rejected the same way.
    fn trace_entity_limit(&mut self) -> Option<u64> {
        let Some(raw) = self.text("MAIYULAO_TRACE_ENTITY_LIMIT", None) else {
            return Some(DEFAULT_TRACE_ENTITY_LIMIT);
        };
        let raw = raw.trim();
        if ["full", "unlimited"].iter().any(|w| raw.eq_ignore_ascii_case(w)) {
            return None;
        }
        Some(
            raw.parse::<u64>()
                .ok()
                .filter(|n| *n > 0)
                .unwrap_or(DEFAULT_TRACE_ENTITY_LIMIT),
        )
    }

    /// Truthy flag: `1`, `true`, `yes` or `on` (trimmed, case-insensitive).
    fn flag(&mut self, key: &str) -> bool {
        self.text(key, None).is_some_and(|v| {
            ["1", "true", "yes", "on"].iter().any(|on| v.trim().eq_ignore_ascii_case(on))
        })
    }

    /// First SHX directory variable with a non-blank value, so a blank primary never masks the alias.
    fn shx_dir(&mut self) -> Option<(&'static str, OsString)> {
        ["MAIYULAO_SHX_DIR", "CADPEEK_SHX_DIR"].into_iter().find_map(|key| {
            (self.lookup)(key)
                .filter(|value| !value.to_string_lossy().trim().is_empty())
                .map(|value| (key, value))
        })
    }
}

impl RuntimeConfig {
    /// Snapshot the current process environment into a typed [`RuntimeConfig`].
    pub fn from_env() -> Self {
        Self::from_os_lookup(|key| std::env::var_os(key))
    }

    /// Read once per associative edit, independently of display-font preferences.
    /// A missing or invalid mapping preserves the existing label placement.
    pub fn dimension_fonts_from_env() -> std::collections::BTreeMap<String, String> {
        std::env::var("MAIYULAO_DIMENSION_FONTS")
            .ok()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    /// Only [`Self::shx_dir`] from the process environment: SHX fonts are looked up once per
    /// decoded text, too often to build a whole snapshot each time.
    pub fn shx_dir_from_env() -> Option<(&'static str, OsString)> {
        EnvLookup { lookup: |key: &str| std::env::var_os(key) }.shx_dir()
    }

    /// [`RETIRED_ENV_VARS`] that are set in the process environment, a blank value included.
    pub fn retired_env_vars_from_env() -> Vec<RetiredEnvVar> {
        Self::retired_env_vars_from_lookup(|key| std::env::var_os(key))
    }

    /// [`Self::retired_env_vars_from_env`] over an arbitrary OS-string lookup closure.
    pub fn retired_env_vars_from_lookup<F>(mut lookup: F) -> Vec<RetiredEnvVar>
    where
        F: FnMut(&str) -> Option<OsString>,
    {
        RETIRED_ENV_VARS.iter().copied().filter(|v| lookup(v.name).is_some()).collect()
    }

    /// Build a [`RuntimeConfig`] from a pure UTF-8 lookup closure (zero global env mutation).
    pub fn from_lookup<'a, F>(mut lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<&'a str>,
    {
        Self::from_os_lookup(|key| lookup(key).map(OsString::from))
    }

    /// Build a [`RuntimeConfig`] from an arbitrary OS-string lookup closure.
    pub fn from_os_lookup<F>(lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<OsString>,
    {
        let mut env = EnvLookup { lookup };
        let rayon_raw = env.os("RAYON_NUM_THREADS", None);
        let rayon_num_threads_is_set = rayon_raw.is_some();
        let rayon_num_threads = rayon_raw
            .and_then(|v| v.into_string().ok())
            .and_then(|v| v.trim().parse::<usize>().ok());
        let mut font_paths = Vec::new();
        let mut font_path_sources = Vec::new();
        for k in ["MAIYULAO_CAD_FONT", "CADPEEK_CJK_FONT"] {
            if let Some(v) = env.text(k, None).filter(|s| !s.is_empty()) {
                font_paths.push(v);
                font_path_sources.push(k);
            }
        }
        Self {
            verify_content: env.os("MAIYULAO_VERIFY_CONTENT", Some("CADPEEK_VERIFY_CONTENT")).is_some_and(|v| v == "1"),
            xref_cache_enabled: env.os("MAIYULAO_XREF_CACHE", Some("CADPEEK_XREF_CACHE")).is_none_or(|v| v != "0"),
            xref_root: env.text("MAIYULAO_XREF_ROOT", Some("CADPEEK_XREF_ROOT")),
            xref_sandbox: env.text("MAIYULAO_XREF_SANDBOX", Some("CADPEEK_XREF_SANDBOX")),
            mcp_structured: env.text("MAIYULAO_MCP_STRUCTURED", Some("CADPEEK_MCP_STRUCTURED")).is_none_or(|v| v.trim() != "0"),
            mcp_workers: env.usize_opt("MAIYULAO_MCP_WORKERS", Some("CADPEEK_MCP_WORKERS")),
            mcp_input_mb: env.usize_opt("MAIYULAO_MCP_INPUT_MB", Some("CADPEEK_MCP_INPUT_MB")).unwrap_or(DEFAULT_MCP_INPUT_MB),
            mcp_output_mb: env.usize_opt("MAIYULAO_MCP_OUTPUT_MB", Some("CADPEEK_MCP_OUTPUT_MB")).unwrap_or(DEFAULT_MCP_OUTPUT_MB),
            mcp_result_mb: env.usize_opt("MAIYULAO_MCP_RESULT_MB", Some("CADPEEK_MCP_RESULT_MB")).unwrap_or(DEFAULT_MCP_RESULT_MB),
            working_set_mb: env.usize_opt("MAIYULAO_WORKING_SET_MB", Some("CADPEEK_WORKING_SET_MB")).unwrap_or(DEFAULT_WORKING_SET_MB),
            doc_cache_mb: env.usize_opt("MAIYULAO_DOC_CACHE_MB", Some("CADPEEK_DOC_CACHE_MB")).unwrap_or(DEFAULT_DOC_CACHE_MB),
            scene_cache_mb: env.usize_opt("MAIYULAO_SCENE_CACHE_MB", Some("CADPEEK_SCENE_CACHE_MB")).unwrap_or(DEFAULT_SCENE_CACHE_MB),
            surface_cache_mb: env.usize_opt("MAIYULAO_SURFACE_CACHE_MB", Some("CADPEEK_SURFACE_CACHE_MB")).unwrap_or(DEFAULT_SURFACE_CACHE_MB),
            font_cache_entries: env.usize_opt("MAIYULAO_FONT_CACHE_ENTRIES", None).unwrap_or(DEFAULT_FONT_CACHE_ENTRIES),
            font_cache_mb: env.usize_opt("MAIYULAO_FONT_CACHE_MB", None).unwrap_or(DEFAULT_FONT_CACHE_MB),
            shx_cache_entries: env.usize_opt("MAIYULAO_SHX_CACHE_ENTRIES", None).unwrap_or(DEFAULT_SHX_CACHE_ENTRIES),
            shx_cache_mb: env.usize_opt("MAIYULAO_SHX_CACHE_MB", None).unwrap_or(DEFAULT_SHX_CACHE_MB),
            max_dwg_decompressed_mb: env.usize_opt("MAIYULAO_MAX_DWG_DECOMPRESSED_MB", Some("CADPEEK_MAX_DWG_DECOMPRESSED_MB")).unwrap_or(DEFAULT_MAX_DWG_DECOMPRESSED_MB),
            trace_jsonl: env.text("MAIYULAO_TRACE_JSONL", Some("CADPEEK_TRACE_JSONL")).filter(|v| !v.trim().is_empty()),
            trace_entity_limit: env.trace_entity_limit(),
            measure_cache_dir: env.os("MAIYULAO_MEASURE_CACHE_DIR", Some("CADPEEK_MEASURE_CACHE_DIR")).filter(|v| !v.is_empty()),
            pdf_ocg: env.os("MAIYULAO_PDF_OCG", Some("CADPEEK_PDF_OCG")),
            batch_threads: env.usize_opt("MAIYULAO_BATCH_THREADS", Some("CADPEEK_BATCH_THREADS")),
            rayon_num_threads,
            rayon_num_threads_is_set,
            python_threads: env.result("MAIYULAO_PYTHON_THREADS", Some("CADPEEK_PYTHON_THREADS")),
            max_expanded_entities: env.u64_opt("MAIYULAO_CAD_MAX_EXPANDED", Some("CADPEEK_MAX_EXPANDED_ENTITIES")),
            max_ole_bytes: env.usize_opt("MAIYULAO_CAD_MAX_OLE_BYTES", Some("CADPEEK_MAX_OLE_BYTES")),
            accore_bin: env.text("MAIYULAO_ACCORE_BIN", None).filter(|v| !v.trim().is_empty()),
            accore_commands: env.text("MAIYULAO_ACCORE_COMMANDS", None),
            keep_accore_sandbox: env.text("MAIYULAO_KEEP_ACCORE_SANDBOX", None).is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES")),
            font_paths,
            font_path_sources,
            xdg_data_home: env.text("XDG_DATA_HOME", None),
            home_dir: env.text("HOME", None),
            noding_budget_ms: env.u64_opt("MAIYULAO_NODING_BUDGET_MS", Some("CADPEEK_NODING_BUDGET_MS")).unwrap_or(DEFAULT_NODING_BUDGET_MS),
            loop_work_budget: env.u64_opt("MAIYULAO_CAD_LOOP_WORK_BUDGET", Some("CADPEEK_LOOP_WORK_BUDGET")),
            loop_budget_ms: env.u64_opt("MAIYULAO_CAD_LOOP_BUDGET_MS", Some("CADPEEK_LOOP_BUDGET_MS")),
            loop_max_contours: env.usize_opt("MAIYULAO_CAD_LOOP_MAX_CONTOURS", Some("CADPEEK_LOOP_MAX_CONTOURS")),
            overlay_point_budget: env.usize_opt("MAIYULAO_OVERLAY_POINT_BUDGET", Some("CADPEEK_OVERLAY_POINT_BUDGET")),
            polygonizer_legacy: env.text("MAIYULAO_POLYGONIZER", Some("CADPEEK_POLYGONIZER")).is_some_and(|v| v.trim() == "legacy"),
            shx_dir: env.shx_dir(),
            // Any of the three names turns the switch on, so a falsy one never masks another.
            domain_lexicons_disabled: ["MAIYULAO_DISABLE_DOMAIN_LEXICONS", "MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN", "MAIYULAO_NO_TITLEBLOCK_LEXICON"]
                .into_iter()
                .any(|key| env.flag(key)),
            project_consistency_disabled: env.flag("MAIYULAO_DISABLE_PROJECT_CONSISTENCY"),
            web_host: env
                .non_blank_text("MAIYULAO_WEB_HOST", None)
                .map(|v| v.trim().to_owned()),
            web_port: env.u16_opt("MAIYULAO_WEB_PORT", None),
            web_ui_dir: env.non_blank_text("MAIYULAO_WEB_UI_DIR", None),
            web_work_dir: env.non_blank_text("MAIYULAO_WEB_WORK_DIR", None),
            web_samples_dir: env.non_blank_text("MAIYULAO_WEB_SAMPLES_DIR", None),
            web_max_stored_mb: env
                .usize_opt("MAIYULAO_WEB_MAX_STORED_MB", None)
                .unwrap_or(DEFAULT_WEB_MAX_STORED_MB),
            web_dev_proxy: env.flag("MAIYULAO_WEB_DEV_PROXY"),
        }
    }

    #[inline]
    pub fn working_set_bytes(&self) -> usize {
        self.working_set_mb.saturating_mul(1024 * 1024)
    }

    #[inline]
    pub fn doc_cache_bytes(&self) -> usize {
        self.doc_cache_mb.saturating_mul(1024 * 1024)
    }

    #[inline]
    pub fn scene_cache_bytes(&self) -> usize {
        self.scene_cache_mb.saturating_mul(1024 * 1024)
    }

    #[inline]
    pub fn surface_cache_bytes(&self) -> usize {
        self.surface_cache_mb.saturating_mul(1024 * 1024)
    }

    #[inline]
    pub fn font_cache_bytes(&self) -> usize {
        self.font_cache_mb.saturating_mul(1024 * 1024)
    }

    #[inline]
    pub fn shx_cache_bytes(&self) -> usize {
        self.shx_cache_mb.saturating_mul(1024 * 1024)
    }

    #[inline]
    pub fn max_dwg_decompressed_bytes(&self) -> usize {
        self.max_dwg_decompressed_mb.saturating_mul(1024 * 1024)
    }

    #[inline]
    pub fn mcp_input_bytes(&self) -> usize {
        self.mcp_input_mb.saturating_mul(1024 * 1024)
    }

    #[inline]
    pub fn mcp_output_bytes(&self) -> usize {
        self.mcp_output_mb.saturating_mul(1024 * 1024)
    }

    #[inline]
    pub fn mcp_result_bytes(&self) -> usize {
        self.mcp_result_mb.saturating_mul(1024 * 1024)
    }

    /// Collect sorted runtime environment pairs for CLI measure disk-cache key fingerprinting,
    /// excluding trace output paths so enabling tracing never invalidates cached measurements.
    pub fn fingerprint_env_vars() -> Vec<(OsString, OsString)> {
        let mut settings: Vec<_> = std::env::vars_os()
            .filter(|(k, _)| {
                let k = k.to_string_lossy();
                (k.starts_with("CADPEEK_")
                    || k.starts_with("MAIYULAO_")
                    || k == "RAYON_NUM_THREADS")
                    && k != "CADPEEK_TRACE_JSONL"
                    && k != "MAIYULAO_TRACE_JSONL"
                    && k != "MAIYULAO_TRACE_ENTITY_LIMIT"
            })
            .collect();
        settings.sort();
        settings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_config_prefers_maiyulao_primary_and_falls_back_to_cadpeek_alias() {
        let legacy = RuntimeConfig::from_lookup(|k| match k {
            "CADPEEK_WORKING_SET_MB" => Some("512"),
            "CADPEEK_VERIFY_CONTENT" => Some("1"),
            "CADPEEK_XREF_CACHE" => Some("0"),
            "CADPEEK_NODING_BUDGET_MS" => Some("12000"),
            "CADPEEK_POLYGONIZER" => Some("legacy"),
            _ => None,
        });
        assert_eq!(legacy.working_set_mb, 512);
        assert!(legacy.verify_content);
        assert!(!legacy.xref_cache_enabled);
        assert_eq!(legacy.noding_budget_ms, 12_000);
        assert!(legacy.polygonizer_legacy);

        let primary_wins = RuntimeConfig::from_lookup(|k| match k {
            "MAIYULAO_WORKING_SET_MB" => Some("1024"),
            "CADPEEK_WORKING_SET_MB" => Some("512"),
            "MAIYULAO_MCP_STRUCTURED" => Some("0"),
            "CADPEEK_MCP_STRUCTURED" => Some("1"),
            _ => None,
        });
        assert_eq!(primary_wins.working_set_mb, 1024);
        assert!(!primary_wins.mcp_structured);
    }

    #[test]
    fn font_and_shx_cache_limits_are_configurable() {
        let cfg = RuntimeConfig::from_lookup(|k| match k {
            "MAIYULAO_FONT_CACHE_ENTRIES" => Some("2"),
            "MAIYULAO_FONT_CACHE_MB" => Some("32"),
            "MAIYULAO_SHX_CACHE_ENTRIES" => Some("3"),
            "MAIYULAO_SHX_CACHE_MB" => Some("not a number"),
            _ => None,
        });
        assert_eq!((cfg.font_cache_entries, cfg.font_cache_bytes()), (2, 32 << 20));
        assert_eq!((cfg.shx_cache_entries, cfg.shx_cache_mb), (3, DEFAULT_SHX_CACHE_MB));
    }

    #[test]
    fn shx_dir_prefers_primary_and_keeps_legacy_name() {
        let legacy = RuntimeConfig::from_lookup(|k| match k {
            "CADPEEK_SHX_DIR" => Some("/old/shx"),
            _ => None,
        });
        assert_eq!(legacy.shx_dir, Some(("CADPEEK_SHX_DIR", OsString::from("/old/shx"))));

        let primary = RuntimeConfig::from_lookup(|k| match k {
            "MAIYULAO_SHX_DIR" => Some("/new/shx"),
            "CADPEEK_SHX_DIR" => Some("/old/shx"),
            _ => None,
        });
        assert_eq!(primary.shx_dir, Some(("MAIYULAO_SHX_DIR", OsString::from("/new/shx"))));
    }

    #[test]
    fn blank_shx_dir_does_not_mask_the_legacy_name() {
        let shx_dir = |primary: &'static str, legacy: &'static str| {
            RuntimeConfig::from_lookup(|k| match k {
                "MAIYULAO_SHX_DIR" => Some(primary),
                "CADPEEK_SHX_DIR" => Some(legacy),
                _ => None,
            })
            .shx_dir
        };
        for blank in ["", "  ", "\t\n"] {
            assert_eq!(shx_dir(blank, "/old/shx"), Some(("CADPEEK_SHX_DIR", OsString::from("/old/shx"))), "{blank:?}");
            assert_eq!(shx_dir("/new/shx", blank), Some(("MAIYULAO_SHX_DIR", OsString::from("/new/shx"))), "{blank:?}");
            assert_eq!(shx_dir(blank, blank), None, "{blank:?}");
        }
        // Only blank values are skipped; a non-blank value is passed on untouched.
        assert_eq!(shx_dir(" /new/shx ", "/old/shx"), Some(("MAIYULAO_SHX_DIR", OsString::from(" /new/shx "))));
    }

    #[test]
    fn ablation_switches_accept_every_name_and_truthy_spelling() {
        let lexicons_off = |name: &str, value: &'static str| {
            RuntimeConfig::from_lookup(|k| (k == name).then_some(value)).domain_lexicons_disabled
        };
        for name in ["MAIYULAO_DISABLE_DOMAIN_LEXICONS", "MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN", "MAIYULAO_NO_TITLEBLOCK_LEXICON"] {
            for on in ["1", " TRUE ", "yes", "On"] {
                assert!(lexicons_off(name, on), "{name}={on}");
            }
            for off in ["", "0", "false", "2"] {
                assert!(!lexicons_off(name, off), "{name}={off}");
            }
        }
        // A falsy primary does not mask a truthy legacy name.
        let mixed = RuntimeConfig::from_lookup(|k| match k {
            "MAIYULAO_DISABLE_DOMAIN_LEXICONS" => Some("0"),
            "MAIYULAO_NO_TITLEBLOCK_LEXICON" => Some("1"),
            _ => None,
        });
        assert!(mixed.domain_lexicons_disabled && !mixed.project_consistency_disabled);
        let consistency = RuntimeConfig::from_lookup(|k| (k == "MAIYULAO_DISABLE_PROJECT_CONSISTENCY").then_some("1"));
        assert!(consistency.project_consistency_disabled && !consistency.domain_lexicons_disabled);
    }

    #[test]
    fn retired_ocr_sidecar_names_are_reported_but_never_read() {
        assert!(RuntimeConfig::retired_env_vars_from_lookup(|_| None).is_empty());
        let blank_legacy =
            RuntimeConfig::retired_env_vars_from_lookup(|k| (k == "CADPEEK_OCR_SIDECAR").then(OsString::new));
        assert_eq!(blank_legacy.iter().map(|v| v.name).collect::<Vec<_>>(), ["CADPEEK_OCR_SIDECAR"]);
        let both = RuntimeConfig::retired_env_vars_from_lookup(|k| {
            matches!(k, "MAIYULAO_OCR_SIDECAR" | "CADPEEK_OCR_SIDECAR").then(|| OsString::from("/opt/ocr"))
        });
        assert_eq!(both.iter().map(|v| v.name).collect::<Vec<_>>(), ["MAIYULAO_OCR_SIDECAR", "CADPEEK_OCR_SIDECAR"]);
        for v in RETIRED_ENV_VARS {
            assert!(!v.note.is_empty());
            assert!(
                ENV_VAR_SPECS.iter().all(|s| s.primary != v.name && s.legacy_alias != Some(v.name)),
                "{} is registered as live and retired at once",
                v.name
            );
        }
    }

    #[test]
    fn runtime_config_defaults_match_documented_budgets() {
        let cfg = RuntimeConfig::from_lookup(|_| None);
        assert_eq!((cfg.font_cache_entries, cfg.font_cache_mb), (DEFAULT_FONT_CACHE_ENTRIES, DEFAULT_FONT_CACHE_MB));
        assert_eq!((cfg.shx_cache_entries, cfg.shx_cache_mb), (DEFAULT_SHX_CACHE_ENTRIES, DEFAULT_SHX_CACHE_MB));
        assert_eq!(cfg.working_set_mb, DEFAULT_WORKING_SET_MB);
        assert_eq!(DEFAULT_WORKING_SET_MB, 3072);
        assert_eq!(DEFAULT_MAX_OPEN_DOC_BYTES, 256 * 1024 * 1024);
        assert_eq!(cfg.doc_cache_mb, DEFAULT_DOC_CACHE_MB);
        assert_eq!(cfg.scene_cache_mb, DEFAULT_SCENE_CACHE_MB);
        assert_eq!(cfg.surface_cache_mb, DEFAULT_SURFACE_CACHE_MB);
        assert_eq!(cfg.max_dwg_decompressed_mb, DEFAULT_MAX_DWG_DECOMPRESSED_MB);
        assert_eq!(cfg.noding_budget_ms, DEFAULT_NODING_BUDGET_MS);
        assert_eq!(cfg.trace_entity_limit, Some(DEFAULT_TRACE_ENTITY_LIMIT));
        assert_eq!(DEFAULT_TRACE_ENTITY_LIMIT, 256);
        assert!(cfg.xref_cache_enabled);
        assert!(cfg.mcp_structured);
        assert!(!cfg.verify_content);
        assert!(!cfg.polygonizer_legacy);
        assert_eq!(cfg.shx_dir, None);
        assert!(!cfg.domain_lexicons_disabled && !cfg.project_consistency_disabled);
        assert_eq!(cfg.web_host, None);
        assert_eq!(cfg.web_port, None);
        assert_eq!(cfg.web_ui_dir, None);
        assert_eq!(cfg.web_work_dir, None);
        assert_eq!(cfg.web_samples_dir, None);
        assert_eq!(cfg.web_max_stored_mb, DEFAULT_WEB_MAX_STORED_MB);
        assert_eq!(cfg.web_max_stored_mb, 4096);
        assert!(!cfg.web_dev_proxy);
        assert!(ENV_VAR_SPECS.len() >= 30);
    }

    #[test]
    fn trace_entity_limit_is_explicitly_full_or_a_positive_cap() {
        let limit = |raw: &'static str| {
            let lookup = move |k: &str| (k == "MAIYULAO_TRACE_ENTITY_LIMIT").then_some(raw);
            RuntimeConfig::from_lookup(lookup).trace_entity_limit
        };
        assert_eq!(limit("full"), None);
        assert_eq!(limit(" Unlimited "), None);
        assert_eq!(limit("4096"), Some(4096));
        assert_eq!(limit("1"), Some(1));
        for kept_default in ["0", "-1", "", "all", "256x"] {
            assert_eq!(limit(kept_default), Some(DEFAULT_TRACE_ENTITY_LIMIT), "{kept_default:?}");
        }
        assert!(ENV_VAR_SPECS.iter().any(|s| s.primary == "MAIYULAO_TRACE_ENTITY_LIMIT"));
    }

    #[test]
    fn web_config_fields_default_and_parse_from_lookup() {
        let defaults = RuntimeConfig::from_lookup(|_| None);
        assert_eq!(defaults.web_host, None);
        assert_eq!(defaults.web_port, None);
        assert_eq!(defaults.web_ui_dir, None);
        assert_eq!(defaults.web_work_dir, None);
        assert_eq!(defaults.web_samples_dir, None);
        assert_eq!(defaults.web_max_stored_mb, 4096);
        assert!(!defaults.web_dev_proxy);

        let configured = RuntimeConfig::from_lookup(|k| match k {
            "MAIYULAO_WEB_HOST" => Some(" 0.0.0.0 "),
            "MAIYULAO_WEB_PORT" => Some("8080"),
            "MAIYULAO_WEB_UI_DIR" => Some("/srv/cad-ui"),
            "MAIYULAO_WEB_WORK_DIR" => Some("/var/tmp/cad-work"),
            "MAIYULAO_WEB_SAMPLES_DIR" => Some("/srv/cad-samples"),
            "MAIYULAO_WEB_MAX_STORED_MB" => Some("1024"),
            "MAIYULAO_WEB_DEV_PROXY" => Some(" TRUE "),
            _ => None,
        });
        assert_eq!(configured.web_host.as_deref(), Some("0.0.0.0"));
        assert_eq!(configured.web_port, Some(8080));
        assert_eq!(configured.web_ui_dir.as_deref(), Some("/srv/cad-ui"));
        assert_eq!(configured.web_work_dir.as_deref(), Some("/var/tmp/cad-work"));
        assert_eq!(configured.web_samples_dir.as_deref(), Some("/srv/cad-samples"));
        assert_eq!(configured.web_max_stored_mb, 1024);
        assert!(configured.web_dev_proxy);

        let invalid = RuntimeConfig::from_lookup(|k| match k {
            "MAIYULAO_WEB_HOST" => Some("   "),
            "MAIYULAO_WEB_PORT" => Some("70000"),
            "MAIYULAO_WEB_UI_DIR" => Some(""),
            "MAIYULAO_WEB_MAX_STORED_MB" => Some("not-a-number"),
            "MAIYULAO_WEB_DEV_PROXY" => Some("0"),
            _ => None,
        });
        assert_eq!(invalid.web_host, None);
        assert_eq!(invalid.web_port, None);
        assert_eq!(invalid.web_ui_dir, None);
        assert_eq!(invalid.web_max_stored_mb, DEFAULT_WEB_MAX_STORED_MB);
        assert!(!invalid.web_dev_proxy);
    }
}
