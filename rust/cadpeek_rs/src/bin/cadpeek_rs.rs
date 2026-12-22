//! `cadpeek-rs` — Standalone zero-Python, zero-ODA, zero-PyMuPDF CAD engineering CLI.
//!
//! Single native Rust binary (~8–12 MB) capable of:
//! - Reading binary DWG (AC1009–AC1032) & DXF natively (`acadrust`)
//! - Inspecting text, dimensions, ACAD_TABLE, MULTILEADER, XREF, layers, UCS
//! - Headless color/dark/bw JPEG rendering with PaperSpace VIEWPORTs, CTB, linetypes & grid (`tiny-skia`)
//! - Vector PDF export with CJK font subsetting & multi-page `--layout all` (`krilla`)
//! - Multi-frame sheet detection (`frames`), BOM/length/area stats (`stats`)
//! - Dimension/leader/topology area audit (`audit` via `rstar` + `i_overlay`)
//! - 3-tier revision diff with redline vector PDF & JPEG (`diff`)

#[path = "cadpeek_rs/measure_cache.rs"]
mod measure_cache;

use _rust_core::block_defs;
use _rust_core::cli_schema as schema;
use _rust_core::domains::{
    aec, attach_axis_locations_to_json_with_pack, locate_items_with_grid, AxisGridSummary,
};
use _rust_core::elicitation_eval::{
    self, ContextEnvelope, EnvelopeFinalizeOpts, SceneSummarySignals,
};
use _rust_core::native_enablers_bridge::{
    self, AuditComplianceMetrics, AuditNativeOpts, InspectNativeEnrichments, InspectNativeOpts,
};
use _rust_core::project_audit::{self, ProjectAuditOptions};
use _rust_core::rule_pack_ctx;

use _rust_core::batch_frames::{
    batch_catalog_rs, detect_frames_rs, export_frames_unified_with_cad_rs, search_catalog_rs,
    search_dir_or_catalog_rs,
};
use _rust_core::command_dispatch::{
    self, AuditLayoutBuildOpts, ContextOpts, InspectPreviewOpts, InspectRequest, InspectTarget,
    LoopsRequest, MatchSymbolRequest, MeasureFinalizeOpts, MeasureFlagSpec, PdfRenderOutput,
    PdfRenderRequest, QueryFinalizeOpts, QueryFlagSpec, RasterRenderOutput, RasterRenderRequest,
    RenderRequest, RenderRoute, StatsRequest, SvgRenderRequest, TileRenderRequest,
};
use _rust_core::error_classify::CadError;
use _rust_core::health_annotate::{audit_with_health, ReviewAnnotation};
use _rust_core::mcp_stdio::{run_mcp_stdio_with_config, validate_workspace_arg, McpServerConfig};
use _rust_core::render::{load_font_bytes, render_file_ex, RenderBackend, RenderOutcome};
use _rust_core::scene_ir::{
    clear_scene_cache, extract_closed_loops_rs_with_all_opts,
    query_layouts_paged, QueryPage,
};
use _rust_core::tiles::{parse_gcp_arg, GcpPoint};
use _rust_core::response_envelope::{
    format_inspect_typed_value, AuditLayoutBody, AuditLayoutBodyOpts, AuditLayoutItemEnvelope,
    BlockInstancesPageBody, Chain2, Chain3, EmptyExtra, InspectBody, InspectCliEnvelope,
    InspectFormatOpts, MeasureFacesExtra, MultiLayoutAuditBody, QueryPageBody, RenderLabelsExtra,
    ResponseEnvelope, TypedAgentEnvelope,
};
use _rust_core::{
    build_layer_states, clear_cad_doc_cache, inspect_for_output_with_aliases,
    list_target_layouts_for_all_file, load_cad_doc_cached, load_cad_doc_cached_with_hit,
    maybe_trim_heap, resolve_measure_layout_with_reason, search_file_rs_filtered_paged,
    stats_impl_with_all_opts, InspectOutput, InspectOutputOpts, BUILD_GIT_HEAD, BUILD_ID,
    BUILD_SRC_HASH, CORE_VERSION,
};
use cad_plugin_api::VerbKind;
use clap::{Args, Parser, Subcommand};

#[cfg(not(any(target_os = "android", target_vendor = "win7")))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(not(any(target_os = "android", target_vendor = "win7")))]
fn purge_mimalloc_heap() {
    extern "C" {
        fn mi_collect(force: bool);
    }
    // SAFETY: `mi_collect(true)` is thread-safe and linked via `GLOBAL: mimalloc::MiMalloc`.
    unsafe {
        mi_collect(true);
    }
}

#[cfg(not(any(target_os = "android", target_vendor = "win7")))]
fn configure_mimalloc_defaults() {
    extern "C" {
        fn mi_option_set_default(option: i32, value: std::ffi::c_long);
    }
    // `mi_option_purge_delay = 15` in mimalloc v2/v3 `mi_option_e`.
    // Setting default to `0` returns freed pages to the OS promptly while still respecting
    // explicit user `MIMALLOC_PURGE_DELAY=...` environment overrides.
    const MI_OPTION_PURGE_DELAY: i32 = 15;
    // SAFETY: Called once at process startup before spawning worker threads.
    unsafe {
        mi_option_set_default(MI_OPTION_PURGE_DELAY, 0);
    }
}

fn linux_rlimit_as() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        rustix::process::getrlimit(rustix::process::Resource::As).current
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
fn linux_vm_size_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmSize:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

/// Compute the planned Rayon thread count without spawning any OS threads.
fn planned_rayon_threads() -> usize {
    if let Some(n) = cad_runtime::runtime_config::RuntimeConfig::from_env().rayon_num_threads {
        if n > 0 {
            return n;
        }
    }
    let cores = std::thread::available_parallelism().map_or(2, usize::from);
    if linux_rlimit_as().is_some_and(|bytes| bytes <= 768 * 1024 * 1024) {
        1
    } else {
        cores.clamp(2, 4)
    }
}

fn configure_global_rayon_pool() -> Result<(), String> {
    // Bound global Rayon threads (unless user explicitly set `RAYON_NUM_THREADS`) and
    // give every worker an 8 MiB stack under normal limits so deep CAD block hierarchies
    // never overflow 2 MiB stacks or spawn 16–32 idle threads holding separate mimalloc
    // thread-local segments. Under tight Linux RLIMIT_AS caps, shrink thread count and
    // stack reservation so thread creation does not exhaust virtual address space.
    let rlimit_as = linux_rlimit_as();
    let tight_as = rlimit_as.is_some_and(|bytes| bytes <= 768 * 1024 * 1024);
    let very_tight_as = rlimit_as.is_some_and(|bytes| bytes <= 256 * 1024 * 1024);
    let stack_bytes = if very_tight_as {
        2 * 1024 * 1024
    } else {
        8 * 1024 * 1024
    };

    #[cfg(target_os = "linux")]
    if let (Some(limit), Some(vm_used)) = (rlimit_as, linux_vm_size_bytes()) {
        // Spawning a Rayon worker thread needs virtual address space for its stack,
        // glibc TLS destructor registration (`__cxa_thread_atexit_impl`, which aborts on
        // ENOMEM), and mimalloc thread-local metadata. Refuse cleanly before `pthread_create`
        // if remaining virtual address-space headroom is too small.
        let required_headroom = (stack_bytes as u64).saturating_add(16 * 1024 * 1024);
        let free_as = limit.saturating_sub(vm_used);
        if free_as < required_headroom {
            return Err(format!(
                "ResourceLimitExceeded: insufficient virtual address-space headroom ({} MiB free, need >= {} MiB) to initialize Rayon worker pool",
                free_as / (1024 * 1024),
                required_headroom / (1024 * 1024),
            ));
        }
    }

    let build_with = |stack: Option<usize>, force_single: bool| {
        let mut builder = rayon::ThreadPoolBuilder::new()
            .thread_name(|i| format!("cadpeek-rayon-{i}"));
        if let Some(sz) = stack {
            builder = builder.stack_size(sz);
        }
        if force_single {
            builder = builder.num_threads(1);
        } else if !cad_runtime::runtime_config::RuntimeConfig::from_env().rayon_num_threads_is_set {
            builder = builder.num_threads(planned_rayon_threads());
        }
        builder.build_global()
    };

    if let Err(first_err) = build_with(Some(stack_bytes), false) {
        // Under tight RLIMIT_AS, retry with 1 worker + OS default stack before giving up.
        if tight_as {
            if let Err(second_err) = build_with(None, true) {
                return Err(format!(
                    "ResourceLimitExceeded: Rayon worker thread initialization exceeded address-space budget: {second_err}"
                ));
            }
        } else {
            return Err(format!("Rayon initialization failed: {first_err}"));
        }
    }
    _rust_core::cad_trace!("runtime.rayon", "threads" => rayon::current_num_threads(),
        "explicit" => cad_runtime::runtime_config::RuntimeConfig::from_env().rayon_num_threads_is_set);
    Ok(())
}
use serde_json::{json, Value};
#[cfg(test)]
use std::collections::HashSet;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::ExitCode;

fn write_bytes_to<W: Write>(mut writer: W, bytes: &[u8]) -> Result<(), String> {
    match writer.write_all(bytes) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

fn write_stdout_bytes(bytes: &[u8]) -> Result<(), String> {
    write_bytes_to(std::io::stdout().lock(), bytes)
}

fn write_stdout_line(args: std::fmt::Arguments<'_>) {
    let mut out = std::io::stdout().lock();
    if let Err(err) = out.write_fmt(args).and_then(|()| out.write_all(b"\n")) {
        if err.kind() == std::io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
        let _ = writeln!(std::io::stderr(), "error: stdout write failed: {err}");
        std::process::exit(1);
    }
}

/// Shadow `std::println!` in the CLI binary so piping output to consumers that close
/// stdout early (e.g. `| head`) exits cleanly on `ErrorKind::BrokenPipe` instead of panicking.
macro_rules! println {
    () => {
        write_stdout_line(format_args!(""))
    };
    ($($arg:tt)*) => {
        write_stdout_line(format_args!($($arg)*))
    };
}

const TOP_LONG_ABOUT: &str = "\
卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) engine for humans & AI Agents.
Zero Python, zero ODA, zero GUI required. Reads binary DWG (AC1009–AC1032) & DXF natively with
7 orthogonal core primitives (inspect, query, measure, render, audit, diff, annotate),
deterministic exit codes (0=ok, 1=runtime/parse error, 2=CLI usage error), and structured --json.";

const AGENT_AFTER_HELP: &str = "\
AI AGENT QUICKSTART (7 ORTHOGONAL CORE PRIMITIVES):
  1. inspect <path> — File triage (title_block, design_notes, tables, frames) OR directory catalog:
       maiyulao-cad inspect drawing.dwg --json
       maiyulao-cad inspect drawing.dwg --preview overview.jpg --grid --max-kb 98 --json
       maiyulao-cad inspect ./drawings -o ./catalog --json   # folder -> parallel catalog

  2. query <path> — Unified text/regex search (file or catalog dir), spatial RTree filter, or --instances:
       maiyulao-cad query drawing.dwg --text \"M10|DN100|DOOR\" --regex --json
       maiyulao-cad query ./drawings --text \"TITLE\" --json
       maiyulao-cad query drawing.dwg --layer A-WALL --type LINE,ARC --bbox -100,-100,500,500 --json
       maiyulao-cad query drawing.dwg --instances --layer A-DOOR --json

  3. measure <file> — Unified engineering takeoff (BOM stats, --csv-dir, --instances, or --loops):
       maiyulao-cad measure drawing.dwg --csv-dir ./bom_csv --json
       maiyulao-cad measure drawing.dwg --loops --layer A-AREA --min-area 10 --json

  4. render <file> -o <out> — Output-polymorphic renderer (.jpg/.png, .pdf, .svg, --split-frames, --tiles):
       maiyulao-cad render drawing.dwg -o overview.jpg --grid --max-px 1200 --max-kb 100 --json
       maiyulao-cad render drawing.dwg -o detail.jpg --norm 0.35,0.35,0.65,0.65 --labels-json labels.json --json
       maiyulao-cad render drawing.dwg -o drawing.pdf --layout all --json
       maiyulao-cad render drawing.dwg -o drawing.svg --theme dark --json
       maiyulao-cad render map.dwg -o ./tiles --tiles --min-zoom 0 --max-zoom 4 --json

  5. audit / diff / annotate — QA audit (with objective hygiene findings), revision diff & review markup:
       maiyulao-cad audit drawing.dwg --json
       maiyulao-cad diff rev1.dwg rev2.dwg -o redline.jpg --json
       maiyulao-cad annotate --create drawing.json -o plan.dwg --json
       maiyulao-cad annotate drawing.dwg -o reviewed.dxf --note \"100,200,Check clearance\" --include-audit --json
       maiyulao-cad mcp   # pure-Rust stdio MCP server (exposes embedded JS/TS compiler tool `cad_eval` by default)

CRITICAL RULES FOR AI AGENTS:
  * Always pass --json to get pure machine-readable JSON on stdout (errors go to stderr).
  * --norm takes [0..1] fractions (e.g. 0.2,0.1,0.6,0.5), NOT 0..1000.
  * --bbox xmin,ymin,xmax,ymax accepts negative coordinates directly (no quoting hack needed).
  * Always check `needs_oda_fallback` in `inspect --json`: if true (3D ACIS solid or proprietary
    custom objects), inform the user that full 3D/proprietary geometry requires AutoCAD/ODA.
  * For VLM context efficiency, keep --max-kb <= 100 and --max-px <= 1200.
  * Set CADPEEK_SHX_DIR or pass --shx-dir <DIR> to enable native AutoCAD .shx vector fonts.
  * Run `maiyulao-cad schema` or `maiyulao-cad <SUBCOMMAND> --help` for exact flags and JSON fields.";

#[derive(Parser)]
#[command(
    name = "maiyulao-cad",
    version = CORE_VERSION,
    about = "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD DWG/DXF CLI for humans & AI Agents (zero Python/ODA)",
    long_about = TOP_LONG_ABOUT,
    after_long_help = AGENT_AFTER_HELP
)]
struct Cli {
    /// Allow external XREF resolution outside the drawing's directory tree (acts as a hard security ceiling for `mcp`)
    #[arg(long = "allow-external-xrefs", global = true)]
    allow_external_xrefs: bool,
    #[command(subcommand)]
    command: Commands,
}

fn format_top_level_version_args(args: &[String]) -> Option<String> {
    // Only trigger when no subcommand precedes `--version` / `-V` (only flags like `--json`, `--version`, `-V`).
    if args.len() <= 1 {
        return None;
    }
    let tail = &args[1..];
    let mut has_ver = false;
    let mut has_json = false;
    for a in tail {
        match a.as_str() {
            "--version" | "-V" => has_ver = true,
            "--json" => has_json = true,
            _ => return None,
        }
    }
    if !has_ver {
        return None;
    }
    if has_json {
        let obj = json!({
            "ok": true,
            "name": "maiyulao-cad",
            "version": CORE_VERSION,
            "build_id": BUILD_ID,
            "git_head": BUILD_GIT_HEAD,
            "src_hash": BUILD_SRC_HASH,
        });
        Some(serde_json::to_string_pretty(&obj).unwrap_or_else(|_| obj.to_string()))
    } else {
        Some(format!("maiyulao-cad {} ({})", CORE_VERSION, BUILD_ID))
    }
}

#[derive(Args)]
struct InspectArgs {
    /// Path to .dwg/.dxf file or directory of drawings
    #[arg(value_name = "PATH")]
    file: String,
    /// Layout name ('auto' picks richest layout, or 'Model' / PaperSpace name)
    #[arg(long, default_value = "auto")]
    layout: String,
    /// Disable automatic UCS rotation normalization
    #[arg(long)]
    no_rotate: bool,
    /// Optional path to simultaneously render an overview JPEG (file mode)
    #[arg(long)]
    preview: Option<String>,
    /// Color theme for --preview: color | dark | bw
    #[arg(long, default_value = "color")]
    theme: String,
    /// Optional AutoCAD .ctb plot-style file for --preview
    #[arg(long)]
    ctb: Option<String>,
    /// Overlay CAD world coordinate ruler grid on --preview
    #[arg(long)]
    grid: bool,
    /// Max image edge in pixels for --preview
    #[arg(long, default_value_t = 980)]
    max_px: u32,
    /// Target max JPEG file size in KB for --preview
    #[arg(long, default_value_t = 98)]
    max_kb: usize,
    /// Optional comma-separated top-level inspect fields (e.g. title_block,grid_tables,frames,bbox)
    #[arg(long)]
    fields: Option<String>,
    /// Include full unfiltered texts and dims in --json output (entity_rows still requires --include-entities)
    #[arg(long)]
    full: bool,
    /// Include entity_rows in --json output (omitted by default even with --full)
    #[arg(long)]
    include_entities: bool,
    /// Include texts occluded behind higher-draw-order WIPEOUT masks
    #[arg(long)]
    include_occluded: bool,
    /// Max items for texts, dims, and callout_clusters in default summary --json mode
    #[arg(long, default_value_t = 80)]
    max_texts: usize,
    /// Optional approximate token budget for --json inspect output (prunes lower-priority arrays with retrieval hints; e.g. 5000 targets <= 20 KB; doc_id and degraded_hints are added after pruning and are not counted)
    #[arg(long)]
    budget_tokens: Option<usize>,
    /// Output catalog directory when <PATH> is a directory (default: <PATH>/.cadpeek_catalog)
    #[arg(short = 'o', long = "out")]
    out: Option<String>,
    /// Recursively scan subdirectories in directory mode (default: true; pass --no-recursive to disable)
    #[arg(long, default_value_t = true, action = clap::ArgAction::SetTrue)]
    recursive: bool,
    /// Disable recursive subdirectory scanning in directory mode
    #[arg(long)]
    no_recursive: bool,
    /// Optional max number of files to process in directory mode
    #[arg(long)]
    max_files: Option<usize>,
    /// Optional AutoCAD .dst Sheet Set file for resolving AcSm dynamic fields (auto-discovers sibling .dst when omitted)
    #[arg(long)]
    sheet_set: Option<String>,
    /// Inline ProjectContext JSON or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)
    #[arg(long)]
    context: Option<String>,
    /// Atomically merge and persist answered --context fields into <drawing_dir>/.maiyulao-context.toml
    #[arg(long)]
    save_context: bool,
    /// Output machine-readable JSON (recommended for AI Agents)
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct PdfArgs {
    /// Path to .dwg or .dxf file
    file: String,
    /// Output PDF path (or output directory when --split-frames is set)
    #[arg(short = 'o', long = "out")]
    out: String,
    /// Layout name ('auto', 'all' for multi-page, 'Model', or PaperSpace name)
    #[arg(long, default_value = "auto")]
    layout: String,
    /// Disable automatic UCS rotation normalization
    #[arg(long)]
    no_rotate: bool,
    /// Color theme: color | dark | bw
    #[arg(long, default_value = "color")]
    theme: String,
    /// Optional CAD world bbox: xmin,ymin,xmax,ymax (negative values supported)
    #[arg(long, allow_hyphen_values = true)]
    bbox: Option<String>,
    /// Optional AutoCAD .ctb plot-style file
    #[arg(long)]
    ctb: Option<String>,
    /// Overlay CAD world coordinate ruler grid
    #[arg(long)]
    grid: bool,
    /// Optional explicit TTF/TTC/OTF CJK font file path
    #[arg(long)]
    font: Option<String>,
    /// Auto-detect all drawing frames and export per-frame PDFs into -o dir
    #[arg(long)]
    split_frames: bool,
    /// Output machine-readable JSON metadata
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct SvgArgs {
    /// Path to .dwg or .dxf file
    file: String,
    /// Output SVG file path
    #[arg(short = 'o', long = "out")]
    out: String,
    /// CAD world bbox: xmin,ymin,xmax,ymax (negative values supported)
    #[arg(long, allow_hyphen_values = true)]
    bbox: Option<String>,
    /// Normalized bbox in [0..1]: u0,v0,u1,v1 (e.g. 0.2,0.1,0.6,0.5)
    #[arg(long, allow_hyphen_values = true)]
    norm: Option<String>,
    /// Layout name (default: auto)
    #[arg(long, default_value = "auto")]
    layout: String,
    /// Disable automatic UCS rotation normalization
    #[arg(long)]
    no_rotate: bool,
    /// Color theme: color | dark | bw
    #[arg(long, default_value = "color")]
    theme: String,
    /// Max output viewport edge in SVG pixels (8..4096)
    #[arg(long, default_value_t = 1600)]
    max_px: u32,
    /// Optional AutoCAD .ctb plot-style file
    #[arg(long)]
    ctb: Option<String>,
    /// Output machine-readable JSON metadata
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct MeasureArgs {
    /// Path to .dwg or .dxf file
    file: String,
    /// Measure a native source_ref or a viewport path in paper units
    #[arg(long, conflicts_with_all = ["instances","loops","rooms","line_faces","mixed_faces","layer","block","bbox","norm","unit","scale","csv_dir"])]
    source: Option<String>,
    /// Layout name (default: auto)
    #[arg(long, default_value = "auto")]
    layout: String,
    /// Optional CAD world bbox filter: xmin,ymin,xmax,ymax (negative values supported)
    #[arg(long, allow_hyphen_values = true)]
    bbox: Option<String>,
    /// Optional normalized bbox in [0..1]: u0,v0,u1,v1
    #[arg(long, allow_hyphen_values = true)]
    norm: Option<String>,
    /// Comma-separated layer filter (e.g. A-WALL,A-AREA)
    #[arg(long)]
    layer: Vec<String>,
    /// Disable automatic UCS rotation normalization
    #[arg(long)]
    no_rotate: bool,
    /// Filter --instances output by block name substring
    #[arg(long)]
    block: Option<String>,
    /// Extract individual closed planar polygon loops with area_m2 & contained_texts
    #[arg(long)]
    loops: bool,
    /// Extract semantic enclosed rooms (excluding Axes/grid seams, bridging open doorways) with schedule reconciliation
    #[arg(long, conflicts_with_all = ["source", "loops", "symbols", "instances", "line_faces", "mixed_faces", "only", "csv_dir", "block"])]
    rooms: bool,
    /// Count exploded vector symbols via structural legend-table matching and 0-layer unsupervised clustering
    #[arg(long, conflicts_with_all = ["source", "loops", "rooms", "instances", "line_faces", "mixed_faces", "only", "csv_dir", "block"])]
    symbols: bool,
    /// Report LINE-only faces before gap repair, hole deduction and area filters. Use --loops for details.
    #[arg(long, requires = "json", conflicts_with = "instances")]
    line_faces: bool,
    /// Compare current and source-curve faces per local partition. Does not affect quantities.
    #[arg(long, requires = "json", conflicts_with = "instances")]
    mixed_faces: bool,
    /// Skip area solving. Return grouped blocks or Model lengths for one layout.
    #[arg(long, value_parser = ["blocks", "lengths"], conflicts_with_all = [
        "source", "loops", "rooms", "symbols", "instances", "line_faces", "mixed_faces", "csv_dir", "gap_tol", "block",
    ])]
    only: Option<String>,
    /// Minimum polygon area in CAD squared units (when --loops is set)
    #[arg(long, default_value_t = 0.0)]
    min_area: f64,
    /// Omit polygon vertex coordinates from --loops output
    #[arg(long)]
    no_vertices: bool,
    /// Emit full per-INSERT/MINSERT coordinates, rotation, scale, handle & attributes
    #[arg(long)]
    instances: bool,
    /// Optional explicit unit override for physical area/length reporting (auto|mm|cm|m|in|ft)
    #[arg(long)]
    unit: Option<String>,
    /// Optional linear scale multiplier (e.g. --scale 20 for 1:20 detail views)
    #[arg(long)]
    scale: Option<f64>,
    /// Include non-plotting layers (Defpoints / Layer.plot=false) in area/loop calculations
    #[arg(long)]
    include_nonplot_layers: bool,
    /// Include entities occluded behind higher-draw-order WIPEOUT masks in area/length/loop calculations
    #[arg(long)]
    include_occluded: bool,
    /// Optional endpoint snapping tolerance in CAD world units to close small open-segment drafting gaps
    #[arg(long)]
    gap_tol: Option<f64>,
    /// Export blocks.csv and layers.csv from full statistics for one layout
    #[arg(long)]
    csv_dir: Option<String>,
    /// Zero-based offset for instances or LINE face details (does not page ordinary loops)
    #[arg(long, default_value_t = 0)]
    offset: usize,
    /// Maximum number of loops or instances to return (0 = unlimited)
    #[arg(long, default_value_t = 200)]
    limit: usize,
    /// Inline ProjectContext JSON or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)
    #[arg(long)]
    context: Option<String>,
    /// Atomically merge and persist answered --context fields into <drawing_dir>/.maiyulao-context.toml
    #[arg(long)]
    save_context: bool,
    /// Output machine-readable JSON
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct RenderArgs {
    /// Plot a full paper layout to PDF using its mm page size and physical lineweights
    #[arg(long,conflicts_with_all=["source","preview","tiles","split_frames","export_cad_dir","bbox","norm","grid"])]
    plot: bool,
    /// JSON object mapping CAD layers to named STB styles (PDF plot only)
    #[arg(long,requires_all=["plot","ctb"])]
    stb_layers: Option<String>,
    /// Path to .dwg or .dxf file
    file: String,
    /// Highlight a native entity or viewport path by source_ref in an isolated PNG
    #[arg(long, conflicts_with_all = ["preview","tiles","split_frames","export_cad_dir","grid","ctb","layer","bbox","norm","labels_json"])]
    source: Option<String>,
    /// Output path (.jpg/.png/.pdf/.svg/.glb, or directory when --split-frames or --tiles is set)
    #[arg(short = 'o', long = "out")]
    out: String,
    /// Extract the embedded native DWG preview thumbnail (0ms, zero rendering) directly to --out
    #[arg(long)]
    preview: bool,
    /// Chord tolerance in drawing units when exporting 3D .glb (default: 0.05)
    #[arg(long)]
    chord_tol: Option<f64>,
    /// Layout name ('auto', 'all' for multi-page PDF, 'Model', or PaperSpace name)
    #[arg(long, default_value = "auto")]
    layout: String,
    /// CAD world bbox: xmin,ymin,xmax,ymax (negative values supported)
    #[arg(long, allow_hyphen_values = true)]
    bbox: Option<String>,
    /// Normalized bbox in [0..1]: u0,v0,u1,v1 (e.g. 0.2,0.1,0.6,0.5)
    #[arg(long, allow_hyphen_values = true)]
    norm: Option<String>,
    /// Optional layer filter
    #[arg(long)]
    layer: Vec<String>,
    /// Disable automatic UCS rotation normalization
    #[arg(long)]
    no_rotate: bool,
    /// Color theme: color | dark | bw
    #[arg(long, default_value = "color")]
    theme: String,
    /// Max output edge in pixels (8..4096)
    #[arg(long, default_value_t = 1200)]
    max_px: u32,
    /// Target max JPEG size in KB (use <=100 for VLM context windows)
    #[arg(long, default_value_t = 100)]
    max_kb: usize,
    /// Optional AutoCAD .ctb plot-style file
    #[arg(long)]
    ctb: Option<String>,
    /// Overlay CAD world coordinate ruler grid
    #[arg(long)]
    grid: bool,
    /// Optional explicit TTF/TTC/OTF CJK font file path
    #[arg(long)]
    font: Option<String>,
    /// Directory containing AutoCAD .shx fonts (overrides/augments CADPEEK_SHX_DIR)
    #[arg(long)]
    shx_dir: Option<String>,
    /// Export grounded pixel/world bounding boxes for visible text/labels to JSON
    #[arg(long)]
    labels_json: Option<String>,
    /// Auto-detect all drawing frames and export one JPEG, PDF, or CAD sheet per frame
    #[arg(long)]
    split_frames: bool,
    /// Optional directory to physically split detected frames into standalone .dwg or .dxf files
    #[arg(long)]
    export_cad_dir: Option<String>,
    /// Format for --export-cad-dir: dwg (native binary) | dxf
    #[arg(long, default_value = "dwg")]
    cad_format: String,
    /// Generate multi-zoom Slippy XYZ or Deep-Zoom tile pyramid into -o directory
    #[arg(long)]
    tiles: bool,
    /// Minimum zoom level (when --tiles is set)
    #[arg(long, default_value_t = 0)]
    min_zoom: u32,
    /// Maximum zoom level (when --tiles is set)
    #[arg(long, default_value_t = 4)]
    max_zoom: u32,
    /// Tile width/height in pixels (when --tiles is set)
    #[arg(long, default_value_t = 256)]
    tile_size: u32,
    /// Raster output format: png | jpg | jpeg (extension of -o is adjusted to match);
    /// tile output format: png | jpg | geojson (when --tiles is set, default png).
    /// When omitted, the -o extension decides (.png -> PNG, .jpg/.jpeg -> JPEG).
    #[arg(long)]
    format: Option<String>,
    /// Optional EPSG code override (when --tiles is set)
    #[arg(long)]
    epsg: Option<u32>,
    /// Ground Control Point 'cad_x,cad_y,lon,lat' (repeat >=2x to georeference unprojected CAD onto satellite maps)
    #[arg(long, allow_hyphen_values = true)]
    gcp: Vec<String>,
    /// Raster backend: tiny-skia (default) | vello | auto
    #[arg(long, default_value = "tiny-skia")]
    renderer: String,
    /// Inline ProjectContext JSON or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)
    #[arg(long)]
    context: Option<String>,
    /// Atomically merge and persist answered --context fields into <drawing_dir>/.maiyulao-context.toml
    #[arg(long)]
    save_context: bool,
    /// Output machine-readable JSON metadata
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct CropArgs {
    /// Path to .dwg or .dxf file
    file: String,
    /// Output JPEG path (or output directory when --split-frames is set)
    #[arg(short = 'o', long = "out")]
    out: String,
    /// CAD world bbox: xmin,ymin,xmax,ymax (negative values supported)
    #[arg(long, allow_hyphen_values = true)]
    bbox: Option<String>,
    /// Normalized bbox in [0..1]: u0,v0,u1,v1 (e.g. 0.2,0.1,0.6,0.5)
    #[arg(long, allow_hyphen_values = true)]
    norm: Option<String>,
    /// Layout name (default: auto)
    #[arg(long, default_value = "auto")]
    layout: String,
    /// Disable automatic UCS rotation normalization
    #[arg(long)]
    no_rotate: bool,
    /// Color theme: color | dark | bw
    #[arg(long, default_value = "color")]
    theme: String,
    /// Max output edge in pixels (8..4096)
    #[arg(long, default_value_t = 1200)]
    max_px: u32,
    /// Target max JPEG size in KB (use <=100 for VLM context windows)
    #[arg(long, default_value_t = 100)]
    max_kb: usize,
    /// Optional AutoCAD .ctb plot-style file
    #[arg(long)]
    ctb: Option<String>,
    /// Overlay CAD world coordinate ruler grid
    #[arg(long)]
    grid: bool,
    /// Optional explicit TTF/TTC/OTF CJK font file path
    #[arg(long)]
    font: Option<String>,
    /// Auto-detect all drawing frames and export one clean JPEG per frame into -o dir
    #[arg(long)]
    split_frames: bool,
    /// Directory containing AutoCAD .shx fonts (overrides/augments CADPEEK_SHX_DIR)
    #[arg(long)]
    shx_dir: Option<String>,
    /// Export grounded pixel/world bounding boxes for visible text/labels to JSON
    #[arg(long)]
    labels_json: Option<String>,
    /// Output machine-readable JSON metadata
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct TileArgs {
    /// Path to .dwg or .dxf file
    file: String,
    /// Output directory for tile pyramid, tilemap.json & index.html
    #[arg(short = 'o', long = "out")]
    out: String,
    /// Layout name (default: auto)
    #[arg(long, default_value = "auto")]
    layout: String,
    /// Disable automatic UCS rotation normalization
    #[arg(long)]
    no_rotate: bool,
    /// Color theme: color | dark | bw
    #[arg(long, default_value = "color")]
    theme: String,
    /// Minimum zoom level (inclusive)
    #[arg(long, default_value_t = 0)]
    min_zoom: u32,
    /// Maximum zoom level (inclusive; auto-capped safely at 4096 total tiles)
    #[arg(long, default_value_t = 4)]
    max_zoom: u32,
    /// Tile width/height in pixels (typically 256 or 512)
    #[arg(long, default_value_t = 256)]
    tile_size: u32,
    /// Tile output format: png (transparent for geo overlays) | jpg | geojson
    #[arg(long, default_value = "png")]
    format: String,
    /// Optional EPSG code override (e.g. 4490, 4326, 3857, 3301, 27700, 4525..4554)
    #[arg(long)]
    epsg: Option<u32>,
    /// Ground Control Point 'cad_x,cad_y,lon,lat' (repeat >=2x to georeference unprojected CAD onto satellite maps)
    #[arg(long, allow_hyphen_values = true)]
    gcp: Vec<String>,
    /// Optional AutoCAD .ctb plot-style file
    #[arg(long)]
    ctb: Option<String>,
    /// Optional explicit TTF/TTC/OTF CJK font file path
    #[arg(long)]
    font: Option<String>,
    /// Directory containing AutoCAD .shx fonts
    #[arg(long)]
    shx_dir: Option<String>,
    /// Output machine-readable JSON summary
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum Commands {
    /// Environment & built-in pure-Rust engine self-check
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad doctor --json
JSON OUTPUT:
  { ok, version, build_id, git_head, src_hash, runtime, rayon_threads, allocator, python_required, oda_required, engines, cjk_font_detected, identity_fastpath, cache_budgets, xref_policy, mcp, ablation, fonts }")]
    Doctor {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Inspect CAD file (structure, title_block, tables, frames) OR batch-index a directory into a catalog
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad inspect drawing.dwg --json
  maiyulao-cad inspect drawing.dwg --preview overview.jpg --grid --max-kb 98 --json
  maiyulao-cad inspect ./drawings -o ./catalog --json
AI AGENT NOTES:
  Start here on any unseen drawing or directory. On a file, inspects title_block, design_notes,
  native_tables, grid_tables, stitched_tables, ole_tables, diagonal_headers, frames summary,
  dims, geodata (AcDbGeoData EPSG), xref_status, bbox, and needs_oda_fallback.
  On a directory, routes to parallel batch catalog indexing (default -o <dir>/.cadpeek_catalog).")]
    Inspect(Box<InspectArgs>),
    /// Search text, MTEXT, MULTILEADER, DIMENSION, tables & design notes with CAD coordinates
    #[command(hide = true, after_long_help = "\
EXAMPLES:
  maiyulao-cad search drawing.dwg \"TITLE\" --json
  maiyulao-cad search drawing.dwg \"M10|DN100|DOOR\" --regex --json
AI AGENT NOTES:
  Legacy alias; prefer `maiyulao-cad query drawing.dwg --text ...`!")]
    Search {
        /// Path to .dwg or .dxf file
        file: String,
        /// Substring (case-insensitive) or regex pattern (with --regex)
        pattern: String,
        /// Interpret PATTERN as a regular expression
        #[arg(long)]
        regex: bool,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Maximum number of hits to return
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Unified search & spatial RTree query (text/regex search, geometry filtering, or --instances)
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad query drawing.dwg --layer A-WALL --type LINE,ARC --json
  maiyulao-cad query drawing.dwg --bbox -100,-100,500,500 --include-points --json
  maiyulao-cad query drawing.dwg --text \"M10|DN100|DOOR\" --regex --json
  maiyulao-cad query ./drawings --text \"TITLE\" --json
  maiyulao-cad query drawing.dwg --instances --layer A-DOOR --json
AI AGENT NOTES:
  * Pass --text <pattern> on a file to search texts/tables/notes with suggested_bbox, or on a
    directory/catalog to search across indexed drawings. A named layout searches source drawings
    instead of the folder's index. Standalone catalog indexes accept only auto; use layout all on
    individual drawings, not directory text search.
  * Pass --instances to expand INSERT/MINSERT block instances and ATTRIBs.
  * Otherwise queries the normalized 2D scene IR using an R*-Tree spatial index.")]
    Query {
        /// Path to .dwg/.dxf file (or catalog/drawing directory when --text is set)
        #[arg(value_name = "PATH")]
        file: String,
        /// List native instances by hex handle or resolve a native or viewport source_ref
        #[arg(long, conflicts_with_all = ["text","instances","include_blocks","block","like_bbox","layer","entity_type","bbox","norm","include_points","with_axes"])]
        source: Option<String>,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Optional CAD world bbox: xmin,ymin,xmax,ymax (negative values supported)
        #[arg(long, allow_hyphen_values = true)]
        bbox: Option<String>,
        /// Normalized bbox in [0..1]: u0,v0,u1,v1 (e.g. 0.2,0.1,0.6,0.5)
        #[arg(long, allow_hyphen_values = true)]
        norm: Option<String>,
        /// Comma-separated layer filter (e.g. A-WALL,A-DOOR)
        #[arg(long)]
        layer: Vec<String>,
        /// Comma-separated entity type filter (e.g. LINE,ARC,INSERT, or ANY_TEXT for all text entities)
        #[arg(long = "type")]
        entity_type: Vec<String>,
        /// Filter entities or block instances by block name
        #[arg(long)]
        block: Option<String>,
        /// Include full vertex coordinates on each returned entity
        #[arg(long)]
        include_points: bool,
        /// Include entities occluded behind higher-draw-order WIPEOUT masks
        #[arg(long)]
        include_occluded: bool,
        /// Include entities on frozen, turned-off, or viewport-frozen layers
        #[arg(long)]
        include_hidden: bool,
        /// Text substring or regex pattern to search (file or catalog directory)
        #[arg(long)]
        text: Option<String>,
        /// Interpret --text pattern as a regular expression
        #[arg(long)]
        regex: bool,
        /// Expand INSERT/MINSERT block instances with coordinates, rotation, scale & ATTRIBs
        #[arg(long)]
        instances: bool,
        /// With --instances: include referenced block definitions (base_point, attdefs, local entities)
        #[arg(long)]
        include_blocks: bool,
        /// Count all matches before pagination without returning rows
        #[arg(long)]
        count_only: bool,
        /// Count by layer, type or block_name (implies --count-only)
        #[arg(long)]
        group_by: Option<String>,
        /// Preview a possible width binding for a Model linear dimension handle
        #[arg(long)]
        suggest_links: Option<String>,
        /// Inspect incoming and outgoing native links for a Model entity handle
        #[arg(long, conflicts_with = "suggest_links")]
        dependencies: Option<String>,
        /// Match-by-example template bbox (xmin,ymin,xmax,ymax) to find all similar exploded symbols
        #[arg(long, allow_hyphen_values = true)]
        like_bbox: Option<String>,
        /// Minimum geometric similarity score in [0..1] for --like-bbox (default: 0.85)
        #[arg(long, default_value_t = 0.85)]
        min_score: f64,
        /// Allow scaled copies (0.25x..4.0x) when matching --like-bbox
        #[arg(long)]
        allow_scale: bool,
        /// Allow mirrored copies when matching --like-bbox
        #[arg(long)]
        allow_mirror: bool,
        /// Automatically attach human-readable structural axis grid coordinates (e.g. "2-3轴交B-C轴") to every result
        #[arg(long)]
        with_axes: bool,
        /// Zero-based cursor offset for pagination
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Maximum number of items to return (0 = unlimited for geometry/instances)
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Optional snapshot_version token from a previous page; fails with INPUT_CHANGED if drawing changed between pages
        #[arg(long)]
        snapshot_version: Option<String>,
        /// Inline ProjectContext JSON or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)
        #[arg(long)]
        context: Option<String>,
        /// Atomically merge and persist answered --context fields into <drawing_dir>/.maiyulao-context.toml
        #[arg(long)]
        save_context: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Legacy alias for `query --like-bbox`: find all rotated/mirrored/scaled copies of an exploded symbol
    #[command(hide = true, name = "match-symbol")]
    MatchSymbol {
        /// Path to .dwg or .dxf file
        file: String,
        /// Example symbol bbox: xmin,ymin,xmax,ymax (negative values supported)
        #[arg(long, allow_hyphen_values = true)]
        sample_bbox: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Comma-separated layer filter
        #[arg(long)]
        layer: Vec<String>,
        /// Minimum geometric similarity score in [0..1] (default: 0.85)
        #[arg(long, default_value_t = 0.85)]
        min_score: f64,
        /// Allow scaled copies (0.25x..4.0x)
        #[arg(long)]
        allow_scale: bool,
        /// Allow mirrored copies
        #[arg(long)]
        allow_mirror: bool,
        /// Maximum matches to return (0 = unlimited)
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Unified engineering takeoff: BOM stats, per-layer lengths/areas (--csv-dir), --instances, or --loops
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad measure drawing.dwg --json
  maiyulao-cad measure drawing.dwg --layer A-WALL --csv-dir ./bom_csv --json
  maiyulao-cad measure drawing.dwg --only lengths --layout Model --json
  maiyulao-cad measure drawing.dwg --only blocks --json
  maiyulao-cad measure drawing.dwg --loops --layer A-AREA --min-area 10.0 --json
  maiyulao-cad measure drawing.dwg --instances --block DOOR --json
AI AGENT NOTES:
  * Default: computes block BOM counts and per-layer lengths/closed areas (optional --csv-dir).
  * With --loops: extracts individual closed planar polygon loops with area_m2 and contained_texts.
  * With --instances: emits per-INSERT/MINSERT coordinates, rotation, scale, handle & ATTRIBs.")]
    Measure(Box<MeasureArgs>),
    /// Unified output-polymorphic CAD renderer (.jpg/.png, .pdf, .svg, --split-frames, or --tiles)
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad render drawing.dwg -o overview.jpg --grid --max-px 1200 --max-kb 100 --json
  maiyulao-cad render drawing.dwg -o detail.jpg --norm 0.35,0.35,0.65,0.65 --labels-json labels.json --json
  maiyulao-cad render drawing.dwg -o drawing.pdf --layout all --json
  maiyulao-cad render drawing.dwg -o drawing.svg --theme dark --json
  maiyulao-cad render multi.dwg -o ./frames_dir --split-frames --json
  maiyulao-cad render multi.dwg -o ./frames_dir --split-frames --format pdf --json
  maiyulao-cad render map.dwg -o ./tiles --tiles --min-zoom 0 --max-zoom 4 --json
AI AGENT NOTES:
  Routes automatically by --tiles, --split-frames, or -o file extension:
    * --tiles        -> Slippy XYZ or Deep-Zoom tile pyramid + tilemap.json + Leaflet viewer
    * --split-frames -> -o is ALWAYS an output directory; use --format jpg (default) or --format pdf (writes per-frame PDFs + <out>/frames_all.pdf)
    * -o *.pdf       -> searchable vector PDF (supports --layout all)
    * -o *.svg       -> layer-grouped vector SVG
    * -o *.jpg/.png  -> VLM-optimized raster crop")]
    Render(Box<RenderArgs>),
    /// Extract closed planar polygon loops with exact area, $INSUNITS m2 conversion & contained text
    #[command(hide = true, after_long_help = "\
EXAMPLES:
  maiyulao-cad loops drawing.dwg --layer A-WALL --min-area 10.0 --json
  maiyulao-cad loops drawing.dwg --bbox 0,0,1000,1000 --no-vertices --json
AI AGENT NOTES:
  Legacy alias; prefer `maiyulao-cad measure drawing.dwg --loops`!")]
    Loops {
        /// Path to .dwg or .dxf file
        file: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Comma-separated layer filter (e.g. A-WALL,A-AREA)
        #[arg(long)]
        layer: Vec<String>,
        /// Optional CAD world bbox: xmin,ymin,xmax,ymax (negative values supported)
        #[arg(long, allow_hyphen_values = true)]
        bbox: Option<String>,
        /// Minimum polygon area in CAD squared units
        #[arg(long, default_value_t = 0.0)]
        min_area: f64,
        /// Omit polygon vertex coordinates from output
        #[arg(long)]
        no_vertices: bool,
        /// Optional endpoint snapping tolerance in CAD world units to close small open-segment drafting gaps
        #[arg(long)]
        gap_tol: Option<f64>,
        /// Maximum number of loops to return (0 = unlimited)
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Render full drawing, cropped region (--bbox/--norm), or split frames (--split-frames) to JPEG
    #[command(hide = true, after_long_help = "\
EXAMPLES:
  maiyulao-cad crop drawing.dwg -o full.jpg --grid --max-px 1200 --max-kb 100
  maiyulao-cad crop drawing.dwg -o detail.jpg --bbox -1660,-560,-460,-100 --labels-json labels.json --json
  maiyulao-cad crop drawing.dwg -o center.jpg --norm 0.35,0.35,0.65,0.65 --max-kb 100
  maiyulao-cad crop multi.dwg -o ./frames_dir --split-frames --json
AI AGENT NOTES:
  Legacy alias; prefer `maiyulao-cad render`!")]
    Crop(Box<CropArgs>),
    /// Export pure-Rust vector PDF (supports --layout all, --split-frames & CJK font subsetting)
    #[command(hide = true, after_long_help = "\
EXAMPLES:
  maiyulao-cad pdf drawing.dwg -o drawing.pdf --layout all --json
  maiyulao-cad pdf multi.dwg -o ./frames_pdf --split-frames --json
AI AGENT NOTES:
  Legacy alias; prefer `maiyulao-cad render drawing.dwg -o drawing.pdf`!")]
    Pdf(Box<PdfArgs>),
    /// Detect multi-frame drawing sheets and optionally batch-export JPGs / multi-page PDF
    #[command(hide = true, after_long_help = "\
EXAMPLES:
  maiyulao-cad frames drawing.dwg --json
  maiyulao-cad frames drawing.dwg --export-dir ./sheets --export-pdf sheets.pdf --json
AI AGENT NOTES:
  Legacy alias; prefer `maiyulao-cad inspect` (frames summary) or `maiyulao-cad render --split-frames`!")]
    Frames {
        /// Path to .dwg or .dxf file
        file: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Optional directory to export one JPEG per detected frame
        #[arg(long)]
        export_dir: Option<String>,
        /// Optional path to export a multi-page vector PDF (one page per frame)
        #[arg(long)]
        export_pdf: Option<String>,
        /// Optional directory to physically split detected frames into standalone .dwg or .dxf files
        #[arg(long)]
        export_cad_dir: Option<String>,
        /// Format for --export-cad-dir: dwg (native binary) | dxf
        #[arg(long, default_value = "dwg")]
        cad_format: String,
        /// Color theme: color | dark | bw
        #[arg(long, default_value = "color")]
        theme: String,
        /// Max edge in pixels for exported frame JPEGs
        #[arg(long, default_value_t = 980)]
        max_px: u32,
        /// Target max KB for exported frame JPEGs
        #[arg(long, default_value_t = 98)]
        max_kb: usize,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Compute block BOM counts, per-layer lengths & closed areas, or per-INSERT/MINSERT instances
    #[command(hide = true, after_long_help = "\
EXAMPLES:
  maiyulao-cad stats drawing.dwg --json
  maiyulao-cad stats drawing.dwg --layer A-WALL --csv-dir ./bom_csv --json
  maiyulao-cad stats drawing.dwg --instances --layer A-DOOR --json")]
    Stats {
        /// Path to .dwg or .dxf file
        file: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Filter statistics or instances to a specific layer name
        #[arg(long)]
        layer: Option<String>,
        /// Optional CAD world bbox filter: xmin,ymin,xmax,ymax (negative values supported)
        #[arg(long, allow_hyphen_values = true)]
        bbox: Option<String>,
        /// Emit full per-INSERT/MINSERT coordinates, rotation, scale, layer, handle & attributes
        #[arg(long)]
        instances: bool,
        /// Filter --instances output by block name substring
        #[arg(long)]
        block: Option<String>,
        /// Maximum number of block instances to return when --instances is set (0 = unlimited)
        #[arg(long, default_value_t = 500)]
        limit: usize,
        /// Export BOM and layer length CSV tables from one layout, without --instances
        #[arg(long)]
        csv_dir: Option<String>,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Unified engineering QA audit (with objective hygiene findings)
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad audit drawing.dwg --json
AI AGENT NOTES:
  Flags tampered/overridden dimensions (where displayed text disagrees with true CAD geometry),
  binds callout leaders to nearby geometry, computes closed-loop polygon areas, and embeds
  the objective `health` findings object directly in --json output.")]
    Audit {
        /// Path to .dwg or .dxf file
        file: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Optional CAD world bbox: xmin,ymin,xmax,ymax (negative values supported)
        #[arg(long, allow_hyphen_values = true)]
        bbox: Option<String>,
        /// Optional normalized bbox in [0..1]: u0,v0,u1,v1
        #[arg(long, allow_hyphen_values = true)]
        norm: Option<String>,
        /// Optional comma-separated layer filter
        #[arg(long)]
        layer: Vec<String>,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Report LINE-only faces before gap repair, hole deduction and area filters.
        #[arg(long, requires = "json")]
        line_faces: bool,
        /// Audit rule domain profile: core | auto | aec | mcad
        #[arg(long, default_value = "core", value_parser = ["core", "auto", "aec", "mcad"])]
        domain: String,
        /// External engineering standards pack (.dws, .dwt, or .toml) for CHECKSTANDARDS compliance audit
        #[arg(long)]
        standards: Option<String>,
        /// External AutoCAD .las layer-state file to validate drawing layer properties against
        #[arg(long)]
        layer_state: Option<String>,
        /// Read-only step-budgeted AutoLISP probe expression (e.g. '(sslength (ssget "X"))')
        #[arg(long)]
        lisp: Option<String>,
        /// Optional AutoCAD/ZWCAD plugin (.arx/.dbx/.dll/.vlx/.fas/.lsp) to stage or execute headlessly via MAIYULAO_ACCORE_BIN
        #[arg(long)]
        accore_plugin: Option<String>,
        /// Automatically attach structural axis grid coordinates to every anomaly & area check
        #[arg(long)]
        with_axes: bool,
        /// Optional endpoint snapping tolerance in CAD world units to close small drafting gaps
        #[arg(long)]
        gap_tol: Option<f64>,
        /// Recursively scan subdirectories in directory mode (default: true; ignored for .dst sheet sets)
        #[arg(long, default_value_t = true, action = clap::ArgAction::SetTrue)]
        recursive: bool,
        /// Disable recursive subdirectory scanning in directory mode
        #[arg(long)]
        no_recursive: bool,
        /// Optional max number of drawings to check in directory or .dst mode
        #[arg(long)]
        max_files: Option<usize>,
        /// Inline ProjectContext JSON or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)
        #[arg(long)]
        context: Option<String>,
        /// Atomically merge and persist answered --context fields into <drawing_dir>/.maiyulao-context.toml
        #[arg(long)]
        save_context: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// 3-tier spatial/semantic revision diff between two CAD files with optional redline PDF/JPG
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad diff rev_old.dwg rev_new.dwg -o redline.jpg --json
  maiyulao-cad diff rev_old.dwg rev_new.dwg --jpg redline.jpg --pdf redline.pdf --json
AI AGENT NOTES:
  Compares geometry, text/notes, and dimensions between two revisions and draws revcloud
  highlights onto -o (.pdf or .jpg) or --jpg / --pdf.")]
    Diff {
        /// Baseline (old) .dwg or .dxf file
        file_a: String,
        /// Revised (new) .dwg or .dxf file
        file_b: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Spatial matching tolerance in CAD world units (default: adaptive from drawing scale)
        #[arg(long)]
        tol: Option<f64>,
        /// Auto-align shifted, rotated, or rescaled drawings via 2D similarity RANSAC before diffing
        #[arg(long)]
        auto_align: bool,
        /// Automatically attach structural axis grid coordinates (from revised drawing B) to every diff change
        #[arg(long)]
        with_axes: bool,
        /// Optional redline output path (auto-routed by .pdf or .jpg/.jpeg extension)
        #[arg(short = 'o', long = "out")]
        out: Option<String>,
        /// Optional redline vector PDF output path
        #[arg(long)]
        pdf: Option<String>,
        /// Optional redline JPEG output path
        #[arg(long)]
        jpg: Option<String>,
        /// Color theme: color | dark | bw
        #[arg(long, default_value = "color")]
        theme: String,
        /// Inline ProjectContext JSON or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)
        #[arg(long)]
        context: Option<String>,
        /// Atomically merge and persist answered --context fields into <drawing_dir>/.maiyulao-context.toml
        #[arg(long)]
        save_context: bool,
        /// Output machine-readable JSON diff summary
        #[arg(long)]
        json: bool,
    },
    /// Generate multi-zoom Slippy XYZ or Deep-Zoom tile pyramid + self-contained Leaflet viewer
    #[command(hide = true, after_long_help = "\
EXAMPLES:
  maiyulao-cad tile shanghai.dwg -o ./tiles_sh --min-zoom 0 --max-zoom 4 --format png --json
AI AGENT NOTES:
  Legacy alias; prefer `maiyulao-cad render map.dwg -o ./tiles --tiles`!")]
    Tile(Box<TileArgs>),
    /// Batch-inspect a folder of DWG/DXF drawings in parallel and build a searchable catalog
    #[command(hide = true, after_long_help = "\
EXAMPLES:
  maiyulao-cad batch ./project_drawings -o ./catalog --recursive --json
AI AGENT NOTES:
  Legacy alias; prefer `maiyulao-cad inspect ./project_drawings -o ./catalog`!")]
    Batch {
        /// Input directory containing .dwg / .dxf files
        input_dir: String,
        /// Output catalog directory
        #[arg(short = 'o', long = "out")]
        out: String,
        /// Recursively scan subdirectories (default: true; pass --no-recursive to disable)
        #[arg(long, default_value_t = true, action = clap::ArgAction::SetTrue)]
        recursive: bool,
        /// Disable recursive subdirectory scanning
        #[arg(long)]
        no_recursive: bool,
        /// Layout name per drawing (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Optional max number of files to process
        #[arg(long)]
        max_files: Option<usize>,
        /// Output machine-readable JSON summary
        #[arg(long)]
        json: bool,
    },
    /// Search across a batch-indexed CAD catalog directory (title blocks, tables, notes, texts)
    #[command(hide = true, after_long_help = "\
EXAMPLES:
  maiyulao-cad catalog-search ./catalog \"TITLE\" --json
AI AGENT NOTES:
  Legacy alias; prefer `maiyulao-cad query ./catalog --text \"TITLE\"`!")]
    CatalogSearch {
        /// Catalog directory previously generated by `maiyulao-cad batch`
        catalog_dir: String,
        /// Substring (case-insensitive) or regex pattern (with --regex)
        query: String,
        /// Interpret QUERY as a regular expression
        #[arg(long)]
        regex: bool,
        /// Maximum number of matching drawings to return
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Machine-readable command & parameter schema introspection for AI Agents
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad schema
  maiyulao-cad schema render")]
    Schema {
        /// Optional subcommand name (core primitive or legacy alias)
        command: Option<String>,
        /// Compatibility flag (schema always outputs JSON)
        #[arg(long)]
        json: bool,
    },
    /// Start native pure-Rust JSON-RPC 2.0 stdio MCP Server (exposes embedded JS/TS compiler tool `cad_eval` by default)
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad mcp
  maiyulao-cad mcp --workspace ./drawings
AI AGENT NOTES:
  Speaks newline-delimited JSON-RPC 2.0 or Content-Length LSP framing over stdin/stdout
  (protocolVersion 2024-11-05 / 2025-06-18 / 2025-11-25). Exposes the embedded Rust
  JS/TS CAD compiler tool `cad_eval` by default.")]
    Mcp {
        /// Hidden test/legacy MCP tool exposure profile
        #[arg(long, default_value = "compiler", hide = true, value_parser = ["compiler", "core", "full", "aec", "mcad", "extended"])]
        profile: String,
        /// Optional workspace root directory permitted for MCP disk output paths
        #[arg(long)]
        workspace: Option<String>,
        /// Allow MCP tools to write output files outside input drawing directory, --workspace, and server startup working directory
        #[arg(long)]
        allow_external_output: bool,
    },
    /// Execute JavaScript/TypeScript in-process against the pure-Rust CAD compiler & geometry coach
    Eval {
        /// Optional '-' to read JavaScript/TypeScript source from stdin
        input: Option<String>,
        /// Inline JavaScript/TypeScript source to execute
        #[arg(long)]
        code: Option<String>,
        /// Path to a .js/.ts script file to execute
        #[arg(long)]
        file: Option<String>,
        /// Print built-in compiler.d.ts API declaration to stdout and exit 0
        #[arg(long)]
        dts: bool,
        /// Base directory for resolving relative drawing paths
        #[arg(long)]
        workspace: Option<String>,
        /// Deterministic VM instruction budget (default: 5_000_000)
        #[arg(long, default_value_t = 5_000_000)]
        max_instructions: usize,
        /// Output machine-readable JSON (eval always emits JSON when executing scripts)
        #[arg(long)]
        json: bool,
    },
    /// [AEC Domain] Extract structural axis grid (1..N, A..Z) and optionally locate a CAD point
    #[command(hide = true, name = "axes")]
    Axes {
        /// Path to .dwg or .dxf file
        file: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Optional CAD point "x,y" to locate on the extracted axis grid
        #[arg(long, allow_hyphen_values = true)]
        locate: Option<String>,
        /// Project context JSON string or .toml/.json file path
        #[arg(long)]
        context: Option<String>,
        /// Persist effective project context into .maiyulao-context.toml beside target drawing
        #[arg(long)]
        save_context: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// [AEC Domain] Reconcile door/window/equipment schedules against plan occurrences
    #[command(hide = true, name = "cross-check")]
    CrossCheck {
        /// Path to .dwg or .dxf file
        file: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Project context JSON string or .toml/.json file path
        #[arg(long)]
        context: Option<String>,
        /// Persist effective project context into .maiyulao-context.toml beside target drawing
        #[arg(long)]
        save_context: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// [AEC Domain] Align 2..N discipline drawings by shared axis grid and detect spatial clashes
    #[command(hide = true, name = "overlay-check")]
    OverlayCheck {
        /// Two or more .dwg/.dxf files (first file is master reference frame)
        #[arg(required = true, num_args = 2..)]
        files: Vec<String>,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Comma-separated layer filter for base drawing (first file)
        #[arg(long)]
        base_layer: Vec<String>,
        /// Comma-separated layer filter for secondary drawings
        #[arg(long)]
        other_layer: Vec<String>,
        /// Spatial clash tolerance in base CAD units
        #[arg(long, default_value_t = 0.0)]
        clash_tol: f64,
        /// Max clash items to return (0 = default 500)
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Project context JSON string or .toml/.json file path
        #[arg(long)]
        context: Option<String>,
        /// Persist effective project context into .maiyulao-context.toml beside target drawing
        #[arg(long)]
        save_context: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// [MCAD Domain] Extract GD&T frames, ISO 286 tolerance bands/fits, threads, chamfers & roughness
    #[command(hide = true, name = "pmi")]
    Pmi {
        /// Path to .dwg or .dxf file
        file: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Project context JSON string or .toml/.json file path
        #[arg(long)]
        context: Option<String>,
        /// Persist effective project context into .maiyulao-context.toml beside target drawing
        #[arg(long)]
        save_context: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Export pure-Rust layer-grouped vector SVG (supports --bbox/--norm, themes & .ctb)
    #[command(hide = true, after_long_help = "\
EXAMPLES:
  maiyulao-cad svg drawing.dwg -o drawing.svg --json
AI AGENT NOTES:
  Legacy alias; prefer `maiyulao-cad render drawing.dwg -o drawing.svg`!")]
    Svg(Box<SvgArgs>),
    /// Report objective CAD drawing engineering hygiene findings and advisories
    #[command(hide = true, after_long_help = "\
EXAMPLES:
  maiyulao-cad health drawing.dwg --json
AI AGENT NOTES:
  Legacy alias; health is automatically embedded in `maiyulao-cad audit --json`!")]
    Health {
        /// Path to .dwg or .dxf file
        file: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Output machine-readable JSON health report
        #[arg(long)]
        json: bool,
    },
    /// Create CAD geometry, edit Model entities or add review notes to a copy
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad annotate --create drawing.json -o plan.dwg --json
  maiyulao-cad annotate plan.dwg --edit moves.json -o moved.dwg --json
  maiyulao-cad annotate drawing.dwg -o reviewed.dxf --note \"1200,850,Check beam depth, verify stirrups\" --json
  maiyulao-cad annotate drawing.dwg -o reviewed.dwg --notes-json notes.json --include-audit --json
  maiyulao-cad annotate drawing.dwg -o review_overlay.dwg --overlay --note \"1200,850,Check beam depth\" --json
AI AGENT NOTES:
  * --create takes JSON, see maiyulao-cad schema annotate for drawing_schema. The output must be new.
  * --overlay creates a lightweight standalone XREF Overlay (.dwg/.dxf) referencing the untouched source file.
  * Supports both .dxf and .dwg output paths (via DxfWriter / DwgWriter).
  * Strictly refuses to overwrite the input CAD file (must specify a distinct -o .dxf/.dwg path).
  * --note is repeatable; parses the first 2 commas (`x,y,message`) so messages can contain commas.
  * --include-audit automatically adds overridden dimension anomalies from `audit`.")]
    Annotate {
        /// Path to source .dwg or .dxf file
        file: Option<String>,
        /// Create an editable Model drawing from JSON (units, layers, blocks, entities). Use - for stdin.
        #[arg(long, conflicts_with_all = ["file", "note", "notes_json", "include_audit", "layer", "layout", "no_rotate", "allow_lossy_dwg", "strict_lossless", "overlay", "context", "save_context"])]
        create: Option<String>,
        /// Apply a JSON transaction to Model entities. Use - for stdin. See schema annotate.
        #[arg(long, requires = "file", conflicts_with_all = ["create", "note", "notes_json", "include_audit", "layer", "layout", "no_rotate", "allow_lossy_dwg", "strict_lossless", "overlay", "context", "save_context"])]
        edit: Option<String>,
        /// Output .dxf or .dwg file path (must differ from input file)
        #[arg(short = 'o', long = "out")]
        out: String,
        /// Repeatable review callout: "x,y,message" (negative coords and commas in message supported)
        #[arg(long = "note", allow_hyphen_values = true)]
        note: Vec<String>,
        /// Optional JSON file containing ReviewAnnotation items ([{x,y,message,radius?,severity?}])
        #[arg(long = "notes-json")]
        notes_json: Option<String>,
        /// Automatically include overridden dimension anomalies from `audit`
        #[arg(long)]
        include_audit: bool,
        /// Target DXF/DWG layer for AI review clouds, leaders, and callouts
        #[arg(long, default_value = "AI_REVIEW_NOTES")]
        layer: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Explicitly allow lossy DWG/DXF writeback (version upgrade or omitting/substituting unsupported custom/proxy records)
        #[arg(long, alias = "allow-lossy")]
        allow_lossy_dwg: bool,
        /// Refuse publishing output (.dxf or .dwg) if readback detects any metadata, XDATA, handle, custom-record, or version loss
        #[arg(long)]
        strict_lossless: bool,
        /// Emit a lightweight non-destructive XREF Overlay drawing referencing the untouched source file
        #[arg(long, alias = "xref-overlay")]
        overlay: bool,
        /// Inline ProjectContext JSON or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)
        #[arg(long)]
        context: Option<String>,
        /// Atomically merge and persist answered --context fields into <drawing_dir>/.maiyulao-context.toml
        #[arg(long)]
        save_context: bool,
        /// Output machine-readable JSON metadata
        #[arg(long)]
        json: bool,
    },
}

fn parse_bbox4(s: &str) -> Result<(f64, f64, f64, f64), CadError> {
    command_dispatch::parse_bbox4_str(s)
}

#[cfg(test)]
fn validate_norm4(u0: f64, v0: f64, u1: f64, v1: f64) -> Result<(), CadError> {
    _rust_core::error_classify::validate_norm4_typed(u0, v0, u1, v1)
}

fn resolve_effective_measure_layout(file: &str, layout: &str) -> Result<String, CadError> {
    command_dispatch::resolve_measure_norm_layout(file, layout).map(|(resolved, _)| resolved)
}

fn resolve_bbox_or_norm_opts(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    bbox: Option<&str>,
    norm: Option<&str>,
    full_norm_unbounded: bool,
) -> Result<Option<(f64, f64, f64, f64)>, CadError> {
    let bb = bbox.map(parse_bbox4).transpose()?;
    let nm = norm.map(parse_bbox4).transpose()?;
    command_dispatch::resolve_bbox_or_norm_coords(
        file,
        layout,
        auto_rotate,
        bb,
        nm,
        full_norm_unbounded,
    )
}

fn parse_review_note_arg(raw: &str) -> Result<ReviewAnnotation, String> {
    let mut parts = raw.splitn(3, ',');
    let x_s = parts
        .next()
        .ok_or_else(|| format!("InvalidArgs: invalid --note '{raw}': expected 'x,y,message'"))?
        .trim();
    let y_s = parts
        .next()
        .ok_or_else(|| format!("InvalidArgs: invalid --note '{raw}': expected 'x,y,message'"))?
        .trim();
    let msg_s = parts
        .next()
        .ok_or_else(|| format!("InvalidArgs: invalid --note '{raw}': expected 'x,y,message'"))?
        .trim();
    if msg_s.is_empty() {
        return Err(format!("InvalidArgs: invalid --note '{raw}': message must not be empty"));
    }
    let x: f64 = x_s
        .parse()
        .map_err(|_| format!("InvalidArgs: invalid --note '{raw}': invalid x coordinate '{x_s}'"))?;
    let y: f64 = y_s
        .parse()
        .map_err(|_| format!("InvalidArgs: invalid --note '{raw}': invalid y coordinate '{y_s}'"))?;
    if !x.is_finite() || !y.is_finite() {
        return Err(format!("InvalidArgs: invalid --note '{raw}': coordinates must be finite"));
    }
    Ok(ReviewAnnotation {
        x,
        y,
        message: msg_s.to_string(),
        radius: None,
        severity: None,
    })
}

fn parse_notes_json_file(path: &str) -> Result<Vec<ReviewAnnotation>, String> {
    if !Path::new(path).exists() {
        return Err(format!("FileNotFound: notes JSON file does not exist: {path}"));
    }
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed reading notes JSON '{path}': {e}"))?;
    let val: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("InvalidArgs: invalid notes JSON '{path}': {e}"))?;
    let arr_val = if val.is_array() {
        val
    } else if let Some(n) = val.get("notes").filter(|v| v.is_array()) {
        n.clone()
    } else if let Some(a) = val.get("annotations").filter(|v| v.is_array()) {
        a.clone()
    } else {
        return Err(format!(
            "InvalidArgs: invalid notes JSON '{path}': expected JSON array or object with 'notes' array"
        ));
    };
    serde_json::from_value::<Vec<ReviewAnnotation>>(arr_val)
        .map_err(|e| format!("InvalidArgs: invalid notes JSON schema '{path}': {e}"))
}

fn parse_csv_list(items: &[String]) -> Vec<String> {
    items
        .iter()
        .flat_map(|s| s.split(','))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// CLI `inspect --json` doc_id: the inspect result's own identity, else the request snapshot's.
fn inspect_doc_id(res: &InspectOutput, file: &str) -> Option<String> {
    res.doc_id
        .clone()
        .or_else(|| _rust_core::request_doc_id_or_derive(file))
}

#[cfg(test)]
fn format_inspect_json(
    res: &InspectOutput,
    preview_out: Option<&RenderOutcome>,
    fields: Option<&str>,
    full: bool,
    include_entities: bool,
    max_texts: usize,
) -> Value {
    let val = format_inspect_typed_value(
        res,
        res.doc_id.clone(),
        &InspectFormatOpts {
            frames_out: None,
            fields,
            full,
            max_texts,
            include_entities,
            native: None,
        },
        ContextEnvelope::default(),
    );
    serde_json::to_value(InspectCliEnvelope {
        doc_id: res.doc_id.as_deref(),
        inspect: &val,
        preview: preview_out,
    })
    .unwrap_or_else(|_| json!({}))
}

#[cfg(test)]
fn classify_error(msg: &str) -> (&'static str, &'static str) {
    let c = _rust_core::error_classify::classify_error_message(msg);
    (c.code, c.hint)
}

const TEXT_QUERY_PREVIEW_LIMIT: usize = 50;

fn print_text_query_preview_note(page_rows: usize) {
    if page_rows > TEXT_QUERY_PREVIEW_LIMIT {
        println!(
            "  Showing first {TEXT_QUERY_PREVIEW_LIMIT} of {page_rows} rows on this page. Use --json to see all rows on this page."
        );
    }
}

/// JSON value of `val` with `degraded_hints` derived from its `degraded_reasons` (idempotent).
fn with_degraded_hints<T: serde::Serialize>(val: &T) -> Result<Value, String> {
    let mut value = serde_json::to_value(val).map_err(|e| format!("json serialize: {e}"))?;
    _rust_core::agent_hints::attach_degraded_hints(&mut value);
    Ok(value)
}

fn write_json_to<W: Write, T: serde::Serialize>(
    writer: W,
    val: &T,
    pretty: bool,
) -> Result<(), String> {
    let mut writer = BufWriter::new(writer);
    let ser_res = if pretty {
        serde_json::to_writer_pretty(&mut writer, val)
    } else {
        serde_json::to_writer(&mut writer, val)
    };
    if let Err(e) = ser_res {
        if e.io_error_kind() == Some(std::io::ErrorKind::BrokenPipe) {
            return Ok(());
        }
        return Err(format!("json serialize: {e}"));
    }
    if let Err(e) = writeln!(&mut writer) {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            return Ok(());
        }
        return Err(format!("json write newline: {e}"));
    }
    if let Err(e) = writer.flush() {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            return Ok(());
        }
        return Err(format!("json flush: {e}"));
    }
    Ok(())
}

fn emit_inspect_all_layouts_cli(
    req: &command_dispatch::InspectRequest<'_>,
    cached: &_rust_core::CachedCadDoc,
    source_file: Option<&Path>,
    pack: &cad_plugin_api::RulePack,
    preview_out: Option<&RenderOutcome>,
    json: bool,
) -> Result<(), CadError> {
    if json && req.budget_tokens.is_none_or(|n| n == 0) {
        let (res, stream_env) = command_dispatch::inspect_all_layouts_streaming_envelope(
            req, cached, source_file, pack, true,
        )?;
        let doc_id = inspect_doc_id(&res, req.file);
        let wrapped = TypedAgentEnvelope::with_doc_id(&stream_env, doc_id.as_deref(), EmptyExtra);
        let cli_env = InspectCliEnvelope {
            doc_id: doc_id.as_deref(),
            inspect: &wrapped,
            preview: preview_out,
        };
        if req.full || req.fields.is_some() {
            print_json_pretty(&cli_env)?;
        } else {
            print_json_compact(&cli_env)?;
        }
        return Ok(());
    }
    let (res, top_inspect) = command_dispatch::inspect_all_layouts_enriched(
        req, cached, source_file, pack, json,
    )?;
    if json {
        let doc_id = inspect_doc_id(&res, req.file);
        let wrapped = TypedAgentEnvelope::with_doc_id(&top_inspect, doc_id.as_deref(), EmptyExtra);
        let cli_env = InspectCliEnvelope {
            doc_id: doc_id.as_deref(),
            inspect: &wrapped,
            preview: preview_out,
        };
        if req.full || req.fields.is_some() {
            print_json_pretty(&cli_env)?;
        } else {
            print_json_compact(&cli_env)?;
        }
    } else {
        let lc = top_inspect.get("layout_count").and_then(|v| v.as_u64()).unwrap_or(1);
        println!("File         : {} (multi_layout=all, layouts={})", req.file, lc);
        println!("Primary      : {} (visible={})", res.active_layout, res.visible_entities);
    }
    Ok(())
}

fn print_json_pretty<T: serde::Serialize>(val: &T) -> Result<(), String> {
    write_json_to(std::io::stdout().lock(), val, true)
}

fn print_json_compact<T: serde::Serialize>(val: &T) -> Result<(), String> {
    write_json_to(std::io::stdout().lock(), val, false)
}

fn print_inspect_streaming(
    res: &InspectOutput,
    preview_out: Option<&RenderOutcome>,
    doc_id: Option<String>,
    opts: &InspectFormatOpts<'_>,
    envelope: ContextEnvelope,
) -> Result<(), String> {
    let body = InspectBody::from_inspect(
        res,
        opts.frames_out,
        opts.full,
        opts.max_texts,
        opts.include_entities,
        opts.native,
    );
    let inspect_env = ResponseEnvelope::with_context(doc_id.clone(), body, envelope);
    let cli_env = InspectCliEnvelope {
        doc_id: doc_id.as_deref(),
        inspect: &inspect_env,
        preview: preview_out,
    };
    if opts.full {
        print_json_pretty(&cli_env)
    } else {
        print_json_compact(&cli_env)
    }
}

#[derive(serde::Serialize)]
struct CliQueryMapExtra<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    blocks: Option<&'a [block_defs::BlockDefinitionOut]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dynamic_blocks: Option<&'a [cad_enablers::DynamicBlockInstanceInfo]>,
    #[serde(flatten)]
    context: &'a ContextEnvelope,
}

/// Stream a JSON-shaped query result (`like_bbox` / `--layout all`) with verified
/// `snapshot_version`, `doc_id`, live `degraded_hints`, optional `blocks`/`dynamic_blocks`,
/// and persisted [`ContextEnvelope`] without mutating a `serde_json::Map`.
fn print_finalized_query_value(
    val: &Value,
    blocks: Option<&[block_defs::BlockDefinitionOut]>,
    opts: &QueryFinalizeOpts<'_>,
    expected: Option<&str>,
) -> Result<(), String> {
    if Path::new(opts.file).is_dir() {
        let envelope = elicitation_eval::finalize_context_only(&EnvelopeFinalizeOpts {
            target_path: Path::new(opts.file),
            source_file: opts.source_file,
            pack: opts.pack,
            save_context: opts.save_context,
            fields_filter: None,
        })?;
        return print_json_pretty(&TypedAgentEnvelope::with_doc_id(val, None, &envelope));
    }
    let doc_id = _rust_core::verify_request_snapshot_version(Path::new(opts.file), expected)?;
    let missing_shx: Vec<String> = val
        .get("missing_shx_fonts")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let (dyn_blocks, envelope) = command_dispatch::finalize_query_context_and_enrich(
        &missing_shx,
        opts,
    )?;
    print_json_pretty(
        &TypedAgentEnvelope::with_doc_id(
            val,
            Some(doc_id.as_str()),
            CliQueryMapExtra {
                blocks,
                dynamic_blocks: dyn_blocks.as_deref(),
                context: &envelope,
            },
        )
        .with_snapshot_version(Some(doc_id.as_str())),
    )
}

struct QueryStreamOpts<'a> {
    axes: Option<(&'a str, bool)>,
    file: &'a str,
    layout: &'a str,
    auto_rotate: bool,
    source_file: Option<&'a Path>,
    pack: &'a cad_plugin_api::RulePack,
    save_context: bool,
    expected: Option<&'a str>,
}

fn print_query_entities_page<Row: serde::Serialize + _rust_core::domains::HasAxisPoint>(
    res: &_rust_core::scene_ir::QueryResult<Row>,
    pattern: Option<&str>,
    opts: QueryStreamOpts<'_>,
) -> Result<(), String> {
    let doc_id =
        _rust_core::verify_request_snapshot_version(Path::new(opts.file), opts.expected)?;
    let (_, envelope) = command_dispatch::finalize_query_context_and_enrich(
        &res.missing_shx_fonts,
        &QueryFinalizeOpts {
            file: opts.file,
            layout: opts.layout,
            auto_rotate: opts.auto_rotate,
            instances: false,
            source_file: opts.source_file,
            pack: opts.pack,
            save_context: opts.save_context,
        },
    )?;
    if let Some((ax_layout, ax_rotate)) = opts.axes {
        let grid = aec::extract_axis_grid_rs_with_pack(
            opts.file,
            ax_layout,
            ax_rotate,
            Some(opts.pack),
        )?;
        let annotated = locate_items_with_grid(res.entities.as_slice(), &grid);
        let body =
            QueryPageBody::from_query_result_mapped(res, annotated.as_slice(), pattern)
                .with_axis_grid_summary(Some(AxisGridSummary::from_grid(&grid)));
        let env =
            ResponseEnvelope::with_snapshot(Some(doc_id.clone()), Some(doc_id), body, envelope);
        return print_json_pretty(&env);
    }
    let body = QueryPageBody::from_query_result(res, pattern);
    let env = ResponseEnvelope::with_snapshot(Some(doc_id.clone()), Some(doc_id), body, envelope);
    print_json_pretty(&env)
}

fn print_block_instances_page<Row: serde::Serialize + _rust_core::domains::HasAxisPoint>(
    res: &_rust_core::scene_ir::BlockInstancesResult<Row>,
    blocks: Option<&[block_defs::BlockDefinitionOut]>,
    opts: QueryStreamOpts<'_>,
) -> Result<(), String> {
    let doc_id =
        _rust_core::verify_request_snapshot_version(Path::new(opts.file), opts.expected)?;
    let (dyn_blocks, envelope) = command_dispatch::finalize_query_context_and_enrich(
        &[],
        &QueryFinalizeOpts {
            file: opts.file,
            layout: opts.layout,
            auto_rotate: opts.auto_rotate,
            instances: true,
            source_file: opts.source_file,
            pack: opts.pack,
            save_context: opts.save_context,
        },
    )?;
    if let Some((ax_layout, ax_rotate)) = opts.axes {
        let grid = aec::extract_axis_grid_rs_with_pack(
            opts.file,
            ax_layout,
            ax_rotate,
            Some(opts.pack),
        )?;
        let annotated = locate_items_with_grid(res.instances.as_slice(), &grid);
        let body = BlockInstancesPageBody::from_instances_result_mapped(
            res,
            annotated.as_slice(),
            blocks,
            dyn_blocks.as_deref(),
        )
        .with_axis_grid_summary(Some(AxisGridSummary::from_grid(&grid)));
        let env =
            ResponseEnvelope::with_snapshot(Some(doc_id.clone()), Some(doc_id), body, envelope);
        return print_json_pretty(&env);
    }
    let body =
        BlockInstancesPageBody::from_instances_result(res, blocks, dyn_blocks.as_deref());
    let env = ResponseEnvelope::with_snapshot(Some(doc_id.clone()), Some(doc_id), body, envelope);
    print_json_pretty(&env)
}

/// Stream any strongly-typed render outcome directly to stdout with `doc_id`, live
/// `degraded_hints`, and optional persisted [`ContextEnvelope`].
fn print_render_outcome(
    body: &impl serde::Serialize,
    active_layout: &str,
    file: &str,
    v7_ctx: Option<(Option<&Path>, &cad_plugin_api::RulePack, bool)>,
) -> Result<(), String> {
    let envelope = match v7_ctx {
        Some((source_file, pack, save_context)) => Some(command_dispatch::finalize_render_envelope(
            file,
            active_layout,
            source_file,
            pack,
            save_context,
        )?),
        None => None,
    };
    let doc_id = _rust_core::request_doc_id_or_derive(file);
    print_json_pretty(&TypedAgentEnvelope::with_doc_id(
        body,
        doc_id.as_deref(),
        envelope,
    ))
}

/// The part of a version before its second '.' (`0.12.0` -> `0.12`); a version with fewer than
/// two dots is returned unchanged.
fn major_minor(v: &str) -> &str {
    v.match_indices('.').nth(1).map_or(v, |(i, _)| &v[..i])
}

fn build_doctor_json() -> Value {
    use _rust_core::engine_versions::{
        ACADRUST, ACADRUST_GIT_REV, FONTDUE, I_OVERLAY, KRILLA, RSTAR, TINY_SKIA, TTF_PARSER,
    };
    let font_ok = load_font_bytes(None).is_some();
    let allocator = if cfg!(not(any(target_os = "android", target_vendor = "win7"))) {
        "mimalloc"
    } else {
        "system"
    };
    let mut obj = serde_json::json!({
        "ok": true,
        "version": CORE_VERSION,
        "build_id": BUILD_ID,
        "git_head": BUILD_GIT_HEAD,
        "src_hash": BUILD_SRC_HASH,
        "runtime": "pure-rust-standalone",
        "rayon_threads": planned_rayon_threads(),
        "allocator": allocator,
        "python_required": false,
        "oda_required": false,
        "engines": {
            "parser": format!("acadrust {ACADRUST}"),
            "rasterizer": format!("tiny-skia {} + ttf-parser {}", major_minor(TINY_SKIA), major_minor(TTF_PARSER)),
            "vector_pdf": format!("krilla {} (CJK subsetting + ToUnicode)", major_minor(KRILLA)),
            "topology": format!("i_overlay {I_OVERLAY} + geo-polygonize-core + planar half-edge"),
            "spatial_index": format!("rstar {}", major_minor(RSTAR)),
            "ctb_parser": "native flate2",
            "cad_plugin_api": format!("{} (epistemic elicitation + .maiyulao-context.toml + CommandSpec)", env!("CARGO_PKG_VERSION")),
            "cad_enablers": format!("{} (dynamic blocks + annotative + DIESEL fields + smart count + DB audit + vertical classes)", env!("CARGO_PKG_VERSION")),
            "cad_standards": format!("{} (.dws/.dwt/.toml CHECKSTANDARDS + .dst sheet sets + .las layer states)", env!("CARGO_PKG_VERSION")),
            "cad_sidecar": format!("{} (ProjectGraph + exploded stroke-OCR + accoreconsole bridge + AutoLISP probe)", env!("CARGO_PKG_VERSION")),
            "parser_git_rev": (!ACADRUST_GIT_REV.is_empty()).then_some(ACADRUST_GIT_REV),
            "font_raster": format!("fontdue {FONTDUE} (via acadrust)")
        },
        "cjk_font_detected": font_ok
    });
    if let Value::Object(map) = &mut obj {
        map.extend(_rust_core::runtime_report::doctor_runtime_fields(measure_cache::enabled()));
        // Appended last so every existing key keeps its position.
        map.insert("fonts".to_string(), build_doctor_fonts_json());
    }
    obj
}

/// Read-only font diagnostics for `doctor` (#133): SHX search directories and the TTF font
/// rendering selects without `--font`. Nothing is created, downloaded or written.
fn build_doctor_fonts_json() -> Value {
    let (shx_env, dirs) = _rust_core::shx_font::shx_search_dir_report();
    let search_dirs: Vec<Value> = dirs
        .iter()
        .map(|d| {
            serde_json::json!({
                "path": d.path.to_string_lossy(),
                "source": d.source,
                "exists": d.exists,
                "shx_files": d.shx_files,
            })
        })
        .collect();
    let shx_found: usize = dirs.iter().map(|d| d.shx_files.len()).sum();
    let ttf = match _rust_core::render::diagnose_font_selection() {
        Some(f) => serde_json::json!({
            "path": f.path,
            "source": f.source,
            "face_index": f.face_index,
            "covers_cjk": f.covers_cjk,
        }),
        None => Value::Null,
    };
    serde_json::json!({
        "shx": {
            "env_var": "CADPEEK_SHX_DIR",
            "env_value": shx_env,
            "search_dirs": search_dirs,
            "shx_files_found": shx_found,
            "drawing_dir_note": "Some commands also look for .shx files in the drawing directory and its fonts/ and shx/ subdirectories; doctor does not list those per-drawing directories",
        },
        "ttf": ttf,
        "setup_hint": "maiyulao-cad does not bundle or download SHX fonts; copy licensed .shx files into one of the search directories, or pass --shx-dir <dir> / set CADPEEK_SHX_DIR. For CJK text pass --font <path> or set MAIYULAO_CAD_FONT.",
    })
}

/// Append the font diagnostic lines to the `doctor` text report.
fn print_doctor_font_lines(obj: &Value) {
    fn text(v: &Value) -> &str {
        v.as_str().unwrap_or_default()
    }
    let fonts = &obj["fonts"];
    let shx = &fonts["shx"];
    let dirs: Vec<String> = shx["search_dirs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            let files: Vec<&str> = d["shx_files"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let state = if d["exists"].as_bool() == Some(true) {
                if files.is_empty() { "exists, no .shx".to_string() } else { format!("exists, .shx: {}", files.join(", ")) }
            } else {
                "missing".to_string()
            };
            format!("{} [{}, {}]", text(&d["path"]), text(&d["source"]), state)
        })
        .collect();
    println!(
        "SHX dirs    : CADPEEK_SHX_DIR={}; {}",
        shx["env_value"].as_str().unwrap_or("(not set)"),
        dirs.join("; ")
    );
    let ttf = &fonts["ttf"];
    if ttf.is_object() {
        println!(
            "TTF font    : {} (source {}, CJK {})",
            text(&ttf["path"]),
            text(&ttf["source"]),
            if ttf["covers_cjk"].as_bool() == Some(true) { "covered" } else { "not covered" }
        );
    } else {
        println!("TTF font    : none found");
    }
    println!("Font setup  : {}", text(&fonts["setup_hint"]));
}


fn execute_batch_cmd(
    input_dir: &str,
    out: &str,
    effective_recursive: bool,
    layout: &str,
    no_rotate: bool,
    max_files: Option<usize>,
    json: bool,
) -> Result<(), String> {
    let t0 = std::time::Instant::now();
    let mut res = batch_catalog_rs(
        input_dir,
        out,
        effective_recursive,
        layout,
        !no_rotate,
        max_files,
    )?;
    res.elapsed_ms = Some(t0.elapsed().as_millis() as u64);
    if json {
        print_json_pretty(&res)?;
    } else {
        println!(
            "Batch Catalog -> {} (files={}, ok={}, err={}, {} ms)",
            res.out_dir,
            res.total_files,
            res.succeeded,
            res.failed,
            res.elapsed_ms.unwrap_or(0)
        );
        println!("  JSON  : {}", res.catalog_json_path);
        println!("  CSV   : {}", res.catalog_csv_path);
        println!("  JSONL : {}", res.catalog_jsonl_path);
    }
    Ok(())
}

fn execute_search_file_cmd_paged(
    file: &str,
    pattern: &str,
    regex: bool,
    layout: &str,
    no_rotate: bool,
    offset: usize,
    limit: usize,
    json: bool,
) -> Result<(), String> {
    execute_search_file_cmd_filtered_paged(
        file,
        pattern,
        regex,
        layout,
        no_rotate,
        None,
        &[],
        &[],
        offset,
        limit,
        json,
    )
}

fn execute_search_file_cmd_filtered_paged(
    file: &str,
    pattern: &str,
    regex: bool,
    layout: &str,
    no_rotate: bool,
    bb: Option<[f64; 4]>,
    layers: &[String],
    types: &[String],
    offset: usize,
    limit: usize,
    json: bool,
) -> Result<(), String> {
    let out = search_file_rs_filtered_paged(
        file,
        pattern,
        regex,
        layout,
        !no_rotate,
        bb,
        layers,
        types,
        offset,
        limit,
    )?;
    if json {
        print_json_pretty(&out)?;
    } else {
        println!(
            "Layout: {} | Hits: {} (offset={}, returned={}, truncated={})",
            out.active_layout, out.hit_count, out.offset, out.returned_hits, out.truncated
        );
        print_text_query_preview_note(out.hits.len());
        for (i, h) in out.hits.iter().take(TEXT_QUERY_PREVIEW_LIMIT).enumerate() {
            println!(
                "  {:>2}. [{} | {} | {}] ({:.1}, {:.1}) {}",
                i + 1,
                h.source,
                h.layer,
                h.handle.as_deref().unwrap_or("-"),
                h.x,
                h.y,
                h.text
            );
        }
    }
    Ok(())
}

fn execute_search_file_cmd(
    file: &str,
    pattern: &str,
    regex: bool,
    layout: &str,
    no_rotate: bool,
    limit: usize,
    json: bool,
) -> Result<(), String> {
    execute_search_file_cmd_paged(file, pattern, regex, layout, no_rotate, 0, limit, json)
}

fn execute_catalog_search_cmd(
    catalog_dir: &str,
    query: &str,
    regex: bool,
    limit: usize,
    json: bool,
) -> Result<(), String> {
    let res = search_catalog_rs(catalog_dir, query, regex, limit)?;
    if json {
        print_json_pretty(&res)?;
    } else {
        println!(
            "Catalog Search \"{}\" -> {} hits across {}/{} drawings",
            res.query, res.total_hits, res.matched_drawings, res.total_drawings_searched
        );
        for (i, h) in res.results.iter().enumerate() {
            println!(
                "  {:>2}. [score={} | {}] {} | no={:?} title={:?} | {}",
                i + 1,
                h.score,
                h.source,
                h.rel_path,
                h.drawing_no,
                h.drawing_title,
                h.matched_snippet
            );
        }
    }
    Ok(())
}

fn execute_instances_cmd_paged(
    file: &str,
    layout: &str,
    no_rotate: bool,
    block: Option<&str>,
    bb: Option<[f64; 4]>,
    layers: &[String],
    offset: usize,
    limit: usize,
    json: bool,
) -> Result<(), String> {
    let page = QueryPage::load(file, layout, !no_rotate, bb, layers, &[], block, None, true, offset, limit)?;
    let res = page.instances()?;
    if json {
        print_json_pretty(&res)?;
    } else {
        println!(
            "Layout: {} | Instances: {} (offset={}, returned={}, truncated={})",
            res.active_layout, res.total, res.offset, res.returned, res.truncated
        );
        print_text_query_preview_note(res.instances.len());
        for (i, inst) in res.instances.iter().take(TEXT_QUERY_PREVIEW_LIMIT).enumerate() {
            println!(
                "  {:>2}. [{} | {} | {}] ({:.2}, {:.2}) rot={:.1}deg scale=({:.2},{:.2}) attrs={}",
                i + 1,
                inst.block_name,
                inst.layer,
                inst.handle_hex,
                inst.x,
                inst.y,
                inst.rotation_deg,
                inst.scale_x,
                inst.scale_y,
                inst.attribs.len()
            );
        }
    }
    Ok(())
}

fn execute_instances_cmd(
    file: &str,
    layout: &str,
    no_rotate: bool,
    block: Option<&str>,
    bb: Option<[f64; 4]>,
    layers: &[String],
    limit: usize,
    json: bool,
) -> Result<(), String> {
    execute_instances_cmd_paged(file, layout, no_rotate, block, bb, layers, 0, limit, json)
}

fn execute_stats_cmd(req: &StatsRequest<'_>, json: bool) -> Result<(), CadError> {
    let res = command_dispatch::execute_stats(req)?;
    if json {
        print_json_pretty(&with_degraded_hints(&res)?)?;
    } else {
        println!(
            "Layout: {} | Visible: {} | Inserts: {} | Length: {:.2} | Closed Area: {:?}",
            res.active_layout,
            res.total_visible_entities,
            res.total_inserts,
            res.total_linear_length,
            res.total_closed_area
        );
        println!("Top Blocks:");
        for b in res.by_block.iter().take(10) {
            println!("  {:30} x{}", b.block, b.count);
        }
        println!("Top Layers:");
        for l in res.by_layer.iter().take(10) {
            let area_s = l
                .closed_area
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "N/A".to_string());
            println!(
                "  {:30} ents={:<6} len={:<12.2} area={}",
                l.layer, l.entity_count, l.total_length, area_s
            );
        }
    }
    Ok(())
}

fn execute_loops_cmd(req: &LoopsRequest<'_>, json: bool) -> Result<(), CadError> {
    let res = command_dispatch::execute_loops(req)?;
    if json {
        print_json_pretty(&with_degraded_hints(&res)?)?;
    } else {
        println!(
            "Layout: {} | Loops: {} (returned={}, truncated={}, incomplete={}) | Net Area: {:?} ({:?} m2)",
            res.active_layout,
            res.total,
            res.returned,
            res.truncated,
            res.loops_incomplete,
            res.total_net_area,
            res.total_net_area_m2
        );
        for (i, lp) in res.loops.iter().take(30).enumerate() {
            println!(
                "  {:>2}. [{} | {}] area={:.2} ({:?} m2) texts={:?}",
                i + 1,
                lp.source,
                lp.layer,
                lp.area,
                lp.area_m2,
                lp.contained_texts
            );
        }
    }
    Ok(())
}

fn execute_crop_cmd(
    req: &RasterRenderRequest<'_>,
    json: bool,
    v7_ctx: Option<(Option<&Path>, &cad_plugin_api::RulePack, bool)>,
) -> Result<(), CadError> {
    match command_dispatch::execute_raster_render(req)? {
        RasterRenderOutput::SplitFrames(res) => {
            if json {
                print_render_outcome(&res, &res.active_layout, req.file, v7_ctx)?;
            } else if req.split_frames_pdf {
                println!(
                    "Split Frames PDF -> {} ({} frames, combined={:?})",
                    res.out_dir, res.frame_count, res.combined_pdf_path
                );
                for it in &res.items {
                    println!(
                        "  #{:>2} {} -> {:?}",
                        it.index,
                        it.drawing_no.as_deref().unwrap_or("-"),
                        it.pdf_path
                    );
                }
            } else {
                println!(
                    "Split Frames JPG -> {} ({} frames, layout={}, manifest={})",
                    res.out_dir, res.frame_count, res.active_layout, res.frames_json_path
                );
                for it in &res.items {
                    println!(
                        "  #{:>2} {} {} -> {:?}",
                        it.index,
                        it.drawing_no.as_deref().unwrap_or("-"),
                        it.drawing_title.as_deref().unwrap_or(""),
                        it.jpg_path
                    );
                }
            }
        }
        RasterRenderOutput::Image(res, labels_out) => {
            if json {
                let envelope = match v7_ctx {
                    Some((source_file, pack, save_context)) => Some(
                        command_dispatch::finalize_render_envelope(
                            req.file,
                            "auto",
                            source_file,
                            pack,
                            save_context,
                        )?,
                    ),
                    None => None,
                };
                let doc_id = _rust_core::request_doc_id_or_derive(req.file);
                print_json_pretty(&TypedAgentEnvelope::with_doc_id(
                    &res,
                    doc_id.as_deref(),
                    Chain2 {
                        a: RenderLabelsExtra::from_outcome(labels_out.as_ref(), false),
                        b: envelope,
                    },
                ))?;
            } else {
                println!(
                    "Rendered {} ({}x{}, {:.1} KB, drawn={}, text={}, layout={})",
                    res.out_path,
                    res.width,
                    res.height,
                    res.size_kb,
                    res.drawn_primitives,
                    res.text_drawn,
                    res.layout
                );
                if let Some(ref lo) = labels_out {
                    println!(
                        "Labels JSON  : {} ({} labels)",
                        lo.out_json_path, lo.label_count
                    );
                }
            }
        }
    }
    Ok(())
}

fn execute_pdf_cmd(
    req: &PdfRenderRequest<'_>,
    json: bool,
    v7_ctx: Option<(Option<&Path>, &cad_plugin_api::RulePack, bool)>,
) -> Result<(), CadError> {
    match command_dispatch::execute_pdf_render(req)? {
        PdfRenderOutput::SplitFrames(res) => {
            if json {
                print_render_outcome(&res, &res.active_layout, req.file, v7_ctx)?;
            } else {
                println!(
                    "Split Frames PDF -> {} ({} frames, combined={:?})",
                    res.out_dir, res.frame_count, res.combined_pdf_path
                );
                for it in &res.items {
                    println!(
                        "  #{:>2} {} -> {:?}",
                        it.index,
                        it.drawing_no.as_deref().unwrap_or("-"),
                        it.pdf_path
                    );
                }
            }
        }
        PdfRenderOutput::Document(res) => {
            if json {
                print_render_outcome(&res, "auto", req.file, v7_ctx)?;
            } else {
                println!(
                    "Exported Vector PDF {} ({} pages, {:.1} KB)",
                    res.out_path, res.total_pages, res.size_kb
                );
                for (i, p) in res.pages.iter().enumerate() {
                    println!(
                        "  Page {}: {} ({:.0}x{:.0} pt, drawn={}, text={})",
                        i + 1,
                        p.label,
                        p.width_pt,
                        p.height_pt,
                        p.drawn_primitives,
                        p.text_drawn
                    );
                }
            }
        }
    }
    Ok(())
}

fn execute_svg_cmd(
    req: &SvgRenderRequest<'_>,
    json: bool,
    v7_ctx: Option<(Option<&Path>, &cad_plugin_api::RulePack, bool)>,
) -> Result<(), CadError> {
    let res = command_dispatch::execute_svg_render(req)?;
    if json {
        print_render_outcome(&res, "auto", req.file, v7_ctx)?;
    } else {
        println!(
            "Exported SVG {} ({}x{}, {:.1} KB, elements={}, text={}, layout={})",
            res.out_path,
            res.width,
            res.height,
            res.size_kb,
            res.elements_written,
            res.text_elements,
            res.layout
        );
    }
    Ok(())
}

fn execute_match_symbol_cmd(req: &MatchSymbolRequest<'_>, json: bool) -> Result<(), CadError> {
    let res = command_dispatch::execute_match_symbol(req)?.outcome;
    if json {
        print_json_pretty(&res)?;
    } else {
        println!(
            "SymbolMatch [{}]: {} matches (returned={}, template segs={}, circles={}, truncated={})",
            res.layout,
            res.total_matches,
            res.returned,
            res.template.segment_count,
            res.template.circle_count,
            res.truncated
        );
        for m in res.matches.iter().take(30) {
            println!(
                "  #{:>2} center=({:.2}, {:.2}) rot={:.1}deg scale={:.2}x mirror={} score={:.3}{}",
                m.index,
                m.center[0],
                m.center[1],
                m.rotation_deg,
                m.scale,
                m.mirrored,
                m.score,
                if m.is_sample { " [SAMPLE]" } else { "" }
            );
        }
    }
    Ok(())
}

fn execute_tile_cmd(
    req: &TileRenderRequest<'_>,
    json: bool,
    v7_ctx: Option<(Option<&Path>, &cad_plugin_api::RulePack, bool)>,
) -> Result<(), CadError> {
    let res = command_dispatch::execute_tile_render(req)?;
    if json {
        print_render_outcome(&res, "auto", req.file, v7_ctx)?;
    } else if let Some(ref gj) = res.geojson_path {
        println!(
            "GeoJSON [{}] -> {} (features={}, epsg={:?}, {} ms)",
            res.mode,
            gj,
            res.feature_count.unwrap_or(0),
            res.epsg,
            res.elapsed_ms
        );
    } else {
        println!(
            "Tiles [{}] -> {} (zoom {}-{}, tiles={}, skipped_empty={}, epsg={:?}, {} ms)",
            res.mode,
            res.out_dir,
            res.min_zoom,
            res.max_zoom,
            res.tile_count,
            res.skipped_empty_tiles,
            res.epsg,
            res.elapsed_ms
        );
        if let Some(ref fit) = res.gcp_fit {
            println!(
                "GCP Fit: n={}, rms={:.3}m, scale={:.5} m/unit, rot={:.2}deg",
                fit.count, fit.rms_m, fit.scale_m_per_unit, fit.rotation_deg
            );
        }
        if let Some(ref html) = res.index_html_path {
            println!("Viewer: {html}");
        }
    }
    Ok(())
}

fn run() -> Result<(), CadError> {
    let raw_args: Vec<String> = std::env::args().collect();
    if let Some(ver_out) = format_top_level_version_args(&raw_args) {
        println!("{ver_out}");
        return Ok(());
    }
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            use clap::error::ErrorKind;
            if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
                e.exit();
            }
            if std::env::args().any(|a| a == "--json") {
                let msg = e.to_string();
                let envelope = json!({
                    "ok": false,
                    "error_code": "INVALID_ARGS",
                    "message": msg.trim(),
                    "hint": "Run `maiyulao-cad --help` for usage.",
                });
                match serde_json::to_string_pretty(&envelope) {
                    Ok(s) => {
                        let _ = writeln!(std::io::stdout().lock(), "{s}");
                    }
                    Err(_) => {
                        let _ = writeln!(
                            std::io::stdout().lock(),
                            "{{\"ok\":false,\"error_code\":\"INVALID_ARGS\",\"message\":\"Invalid CLI arguments\",\"hint\":\"Run `maiyulao-cad --help` for usage.\"}}"
                        );
                    }
                }
                std::process::exit(2);
            }
            e.exit();
        }
    };
    #[cfg(not(any(target_os = "android", target_vendor = "win7")))]
    {
        configure_mimalloc_defaults();
        _rust_core::register_heap_collector(purge_mimalloc_heap);
    }
    if !matches!(
        cli.command,
        Commands::Doctor { .. } | Commands::Schema { .. } | Commands::Eval { dts: true, .. }
    ) {
        configure_global_rayon_pool()?;
    }
    if cli.allow_external_xrefs {
        _rust_core::fidelity_ext::set_allow_external_xrefs(true);
    }
    // One identity.summary per CLI command (MCP emits per tools/call); re-parse only when tracing.
    let _identity_trace = if _rust_core::cad_trace::is_enabled()
        && !matches!(cli.command, Commands::Mcp { .. })
    {
        let verb = <Cli as clap::CommandFactory>::command()
            .try_get_matches_from(&raw_args)
            .ok()
            .and_then(|m| m.subcommand_name().map(str::to_owned))
            .unwrap_or_default();
        _rust_core::cad_trace::IdentityTrace::begin("cli", &verb)
    } else {
        None
    };
    match cli.command {
        Commands::Doctor { json } => {
            let obj = build_doctor_json();
            if json {
                print_json_pretty(&obj)?;
            } else {
                use _rust_core::engine_versions::{I_OVERLAY, KRILLA, RSTAR};
                fn text(v: &Value) -> &str {
                    v.as_str().unwrap_or_default()
                }
                fn on_off(v: &Value) -> &'static str {
                    if v.as_bool() == Some(true) { "on" } else { "off" }
                }
                let font_ok = obj["cjk_font_detected"].as_bool().unwrap_or(false);
                let allocator = obj["allocator"].as_str().unwrap_or("system");
                let engines = &obj["engines"];
                let budgets = &obj["cache_budgets"];
                let mcp = &obj["mcp"];
                let protocols: Vec<&str> = mcp["protocol_versions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let lexicons = if obj["ablation"]["domain_lexicons_disabled"].as_bool() == Some(true) {
                    "disabled"
                } else {
                    "enabled"
                };
                println!("cadpeek-rs {}", CORE_VERSION);
                println!("Runtime     : Pure-Rust standalone (ZERO Python / ZERO ODA / ZERO PyMuPDF)");
                println!("Allocator   : {}", allocator);
                println!("Parser      : {} (native binary DWG AC1009..AC1032 + DXF)", text(&engines["parser"]));
                println!("Rasterizer  : {} (PaperSpace VIEWPORT + CTB + Grid)", text(&engines["rasterizer"]));
                println!("Vector PDF  : krilla {} (multi-page + CJK font subsetting + searchable text)", major_minor(KRILLA));
                println!(
                    "Topology    : i_overlay {} + rstar {} (unbounded segment stitching)",
                    major_minor(I_OVERLAY),
                    major_minor(RSTAR)
                );
                println!("Font raster : {}", text(&engines["font_raster"]));
                println!("XREF policy : {}", text(&obj["xref_policy"]));
                println!(
                    "MCP         : protocols {} (default {}), result limit {} MiB, output limit {} MiB, structured {}",
                    protocols.join(", "),
                    text(&mcp["default_protocol"]),
                    mcp["result_limit_mb"],
                    mcp["output_limit_mb"],
                    on_off(&mcp["structured"])
                );
                println!(
                    "Caches      : doc {} MiB, scene {} MiB, working set {} MiB (effective {} MiB), XREF scene reuse {}, measure disk cache {}",
                    budgets["doc_cache_mb"],
                    budgets["scene_cache_mb"],
                    budgets["working_set_mb"],
                    budgets["working_set_effective_mb"],
                    on_off(&budgets["xref_scene_cache"]),
                    on_off(&budgets["measure_disk_cache"])
                );
                println!("Identity    : fast path {}", on_off(&obj["identity_fastpath"]));
                println!(
                    "Ablation    : domain lexicons {}, verify content {}",
                    lexicons,
                    on_off(&obj["ablation"]["verify_content"])
                );
                println!("CJK Font    : {}", if font_ok { "OK (detected)" } else { "MISSING (install fonts-noto-cjk)" });
                print_doctor_font_lines(&obj);
            }
        }
        Commands::Inspect(args) => _rust_core::with_request_layout_snapshot(&args.file.clone(), &args.layout.clone(), || -> Result<(), CadError> {
            let InspectArgs {
                file,
                layout,
                no_rotate,
                preview,
                theme,
                ctb,
                grid,
                max_px,
                max_kb,
                fields,
                full,
                include_entities,
                include_occluded,
                max_texts,
                budget_tokens,
                out,
                recursive,
                no_recursive,
                max_files,
                sheet_set,
                context,
                save_context,
                json,
            } = *args;
            let effective_recursive = recursive && !no_recursive;
            let inspect_req = InspectRequest {
                file: &file,
                layout: &layout,
                auto_rotate: !no_rotate,
                fields: fields.as_deref(),
                full,
                include_entities,
                include_occluded,
                max_texts,
                budget_tokens,
                sheet_set: sheet_set.as_deref(),
                out: out.as_deref(),
                recursive: effective_recursive,
                max_files,
                preview: preview.as_deref().map(|p_out| InspectPreviewOpts {
                    out: p_out,
                    theme: &theme,
                    ctb: ctb.as_deref(),
                    grid,
                    max_px,
                    max_kb,
                }),
                ctx: ContextOpts {
                    context: context.as_deref(),
                    save_context,
                },
            };
            inspect_req.validate()?;
            let (source_file, pack) =
                rule_pack_ctx::resolve_rule_pack_readonly(Path::new(&file), context.as_deref())?;
            match inspect_req.target_kind() {
                InspectTarget::SheetSetDst => {
                    let val = command_dispatch::execute_inspect_dst(
                        &inspect_req,
                        source_file.as_deref(),
                        &pack,
                    )?;
                    if json {
                        print_json_pretty(&val)?;
                    } else {
                        let sheets_n = val
                            .pointer("/project_graph/sheets")
                            .and_then(Value::as_array)
                            .map(|a| a.len())
                            .unwrap_or(0);
                        println!("Sheet Set (.dst): {} (sheets={})", file, sheets_n);
                    }
                }
                InspectTarget::Directory => {
                    let out_dir = inspect_req.default_catalog_out_dir();
                    if json {
                        let (_, val) = command_dispatch::execute_inspect_directory(
                            &inspect_req,
                            &out_dir,
                            source_file.as_deref(),
                            &pack,
                        )?;
                        print_json_pretty(&val)?;
                    } else {
                        execute_batch_cmd(
                            &file,
                            &out_dir,
                            effective_recursive,
                            &layout,
                            no_rotate,
                            max_files,
                            false,
                        )?;
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                    }
                }
                InspectTarget::FileAllLayouts => {
                    let preview_out = if let Some(ref p) = preview {
                        Some(render_file_ex(
                            &file,
                            p,
                            "auto",
                            !no_rotate,
                            &theme,
                            None,
                            max_px,
                            max_kb,
                            None,
                            ctb.as_deref(),
                            grid,
                        )?)
                    } else {
                        None
                    };
                    let cached = load_cad_doc_cached(&file)?;
                    emit_inspect_all_layouts_cli(
                        &inspect_req,
                        &cached,
                        source_file.as_deref(),
                        &pack,
                        preview_out.as_ref(),
                        json,
                    )?;
                }
                InspectTarget::FileSingleLayout => {
                let (cached, _) = load_cad_doc_cached_with_hit(&file)?;
                let tb_aliases = rule_pack_ctx::compile_titleblock_aliases_arc(&pack);
                let (res, frames_out) = inspect_for_output_with_aliases(
                    &file,
                    &cached,
                    InspectOutputOpts {
                        layout: &layout,
                        rotate: !no_rotate,
                        include_occluded,
                        fields: fields.as_deref(),
                        include_entities,
                        single_layout: true,
                        tb_aliases,
                    },
                )?;
                let preview_out = if let Some(ref p) = preview {
                    Some(render_file_ex(
                        &file,
                        p,
                        &layout,
                        !no_rotate,
                        &theme,
                        None,
                        max_px,
                        max_kb,
                        None,
                        ctb.as_deref(),
                        grid,
                    )?)
                } else {
                    None
                };
                let fields_set = _rust_core::parse_fields_set(fields.as_deref());
                let file_path = Path::new(&file);
                let (native_enrich, context_env) = if json {
                    let signals = SceneSummarySignals::from_inspect(
                        Some(file_path),
                        &res,
                        frames_out.as_ref(),
                    );
                    let native = native_enablers_bridge::build_inspect_native_enrichments(
                        &cached.doc,
                        &InspectNativeOpts {
                            texts_total: res.texts.len(),
                            fields_filter: fields_set.as_ref(),
                            dwg_path: Some(file_path),
                            sheet_set_path: sheet_set.as_deref().map(Path::new),
                        },
                    );
                    let env = elicitation_eval::finalize_context_and_envelope(
                        Some(VerbKind::Inspect),
                        Some(&cached.doc),
                        Some(&signals),
                        &EnvelopeFinalizeOpts {
                            target_path: file_path,
                            source_file: source_file.as_deref(),
                            pack: &pack,
                            save_context,
                            fields_filter: fields_set.as_ref(),
                        },
                    )?;
                    (native, env)
                } else {
                    if save_context {
                        rule_pack_ctx::persist_rule_pack_context(file_path, &pack)?;
                    }
                    (InspectNativeEnrichments::default(), ContextEnvelope::default())
                };
                drop(cached);
                clear_cad_doc_cache();
                clear_scene_cache();
                maybe_trim_heap(100_000);
                if json {
                    let doc_id = inspect_doc_id(&res, &file);
                    let fmt_opts = InspectFormatOpts {
                        frames_out: frames_out.as_ref(),
                        fields: fields.as_deref(),
                        full,
                        max_texts,
                        include_entities,
                        native: Some(&native_enrich),
                    };
                    if fields_set.is_none() && budget_tokens.is_none() {
                        print_inspect_streaming(
                            &res,
                            preview_out.as_ref(),
                            doc_id,
                            &fmt_opts,
                            context_env,
                        )?;
                    } else {
                        let mut inspect_val = format_inspect_typed_value(
                            &res,
                            doc_id.clone(),
                            &fmt_opts,
                            context_env,
                        );
                        if let Some(bt) = budget_tokens.filter(|&n| n > 0) {
                            _rust_core::json_projection::apply_token_budget(
                                &mut inspect_val,
                                bt,
                                &file,
                                false,
                            );
                        }
                        let cli_env = InspectCliEnvelope {
                            doc_id: doc_id.as_deref(),
                            inspect: &inspect_val,
                            preview: preview_out.as_ref(),
                        };
                        if full || fields.is_some() {
                            print_json_pretty(&cli_env)?;
                        } else {
                            print_json_compact(&cli_env)?;
                        }
                    }
                } else {
                    println!("File         : {}", file);
                    println!(
                        "Version      : {} ({:.1} KB)",
                        res.probe.version_code.as_deref().unwrap_or("DXF/unknown"),
                        res.probe.file_size_bytes as f64 / 1024.0
                    );
                    println!("Active Layout: {} (UCS={:.1} deg)", res.active_layout, res.ucs_deg);
                    println!("Visible Ents : {}", res.visible_entities);
                    if let Some(ref bb) = res.bbox {
                        println!(
                            "Smart BBox   : [{:.1}, {:.1}] -> [{:.1}, {:.1}] ({:.1} x {:.1})",
                            bb.xmin, bb.ymin, bb.xmax, bb.ymax, bb.width, bb.height
                        );
                    }
                    println!(
                        "Extracted    : {} texts ({} rows, {} vertical), {} dims, {} tables ({} native + {} grid), {} xrefs",
                        res.texts.len(),
                        res.text_rows.len(),
                        res.vertical_labels.len(),
                        res.dims.len(),
                        res.native_tables.len() + res.grid_tables.len(),
                        res.native_tables.len(),
                        res.grid_tables.len(),
                        res.xrefs.len()
                    );
                    if let Some(ref fr) = frames_out {
                        println!("Frames       : {}", fr.frame_count);
                    }
                    if res.layouts.len() > 1 {
                        let names: Vec<String> = res
                            .layouts
                            .iter()
                            .map(|l| format!("{}({})", l.name, l.entities))
                            .collect();
                        println!("Layouts      : {}", names.join(", "));
                    }
                    if res.probe.tianzheng_suspected {
                        println!(
                            "WARNING      : Tianzheng markers detected: {:?}",
                            res.probe.tianzheng_markers
                        );
                    }
                    if let Some(po) = preview_out {
                        println!(
                            "Preview JPG  : {} ({}x{}, {:.1} KB, drawn={})",
                            po.out_path, po.width, po.height, po.size_kb, po.drawn_primitives
                        );
                    }
                }
                }
            }
            Ok(())
        })?,
        Commands::Search {
            file,
            pattern,
            regex,
            layout,
            no_rotate,
            limit,
            json,
        } => {
            if Path::new(&file).is_dir() {
                let res = search_dir_or_catalog_rs(
                    &file,
                    &pattern,
                    regex,
                    &layout,
                    !no_rotate,
                    limit.max(1),
                )?;
                if json {
                    print_json_pretty(&res)?;
                } else {
                    println!(
                        "Catalog Search \"{}\" -> {} hits across {}/{} drawings",
                        res.query, res.total_hits, res.matched_drawings, res.total_drawings_searched
                    );
                    for (i, h) in res.results.iter().enumerate() {
                        println!(
                            "  {:>2}. [score={} | {}] {} | no={:?} title={:?} | {}",
                            i + 1,
                            h.score,
                            h.source,
                            h.rel_path,
                            h.drawing_no,
                            h.drawing_title,
                            h.matched_snippet
                        );
                    }
                }
            } else {
                execute_search_file_cmd(&file, &pattern, regex, &layout, no_rotate, limit, json)?;
            }
        }
        Commands::Query {
            file,
            source,
            layout,
            no_rotate,
            bbox,
            norm,
            layer,
            entity_type,
            block,
            include_points,
            include_occluded,
            include_hidden,
            text,
            regex,
            instances,
            include_blocks,
            count_only,
            group_by,
            suggest_links,
            dependencies,
            like_bbox,
            min_score,
            allow_scale,
            allow_mirror,
            with_axes,
            offset,
            limit,
            snapshot_version,
            context,
            save_context,
            json,
        } => _rust_core::with_request_layout_snapshot(&file, &layout, || -> Result<(), CadError> {
            let kinds = parse_csv_list(&entity_type);
            if let Some(key) = dependencies.as_ref().or(suggest_links.as_ref()) {
                let filters = source.is_some()
                    || bbox.is_some()
                    || norm.is_some()
                    || !layer.is_empty()
                    || !kinds.is_empty()
                    || block.is_some()
                    || include_points
                    || include_occluded
                    || include_hidden
                    || text.is_some()
                    || regex
                    || instances
                    || include_blocks
                    || count_only
                    || group_by.is_some()
                    || like_bbox.is_some()
                    || with_axes
                    || offset != 0
                    || limit != 200
                    || save_context
                    || context.is_some()
                    || allow_scale
                    || allow_mirror;
                let query = if dependencies.is_some() {
                    _rust_core::drawing::dependencies
                } else {
                    _rust_core::drawing::suggest_links
                };
                // Edit-preparation results keep their own file-level snapshot_version and no
                // doc_id, so CLI, MCP and Python return the same JSON.
                _rust_core::verify_request_snapshot_version(Path::new(&file), snapshot_version.as_deref())?;
                let res = query(&file, key, &layout, filters)?;
                print_json_pretty(&res)?;
                return Ok(());
            }
            let instances = _rust_core::scene_ir::instance_mode(&kinds, instances, group_by.as_deref())?;
            let layers_parsed = parse_csv_list(&layer);
            let group_canon = QueryFlagSpec {
                has_source: source.is_some(),
                has_text: text.is_some(),
                has_like_bbox: like_bbox.is_some(),
                has_instances: instances,
                include_blocks,
                has_block: block.is_some(),
                count_only,
                group_by: group_by.as_deref(),
                offset,
                is_dir: Path::new(&file).is_dir(),
                has_spatial_filter: bbox.is_some() || norm.is_some(),
                has_layer_filter: !layers_parsed.is_empty(),
                has_type_filter: !kinds.is_empty(),
            }
            .validate()?;
            let (source_file, pack) =
                rule_pack_ctx::resolve_rule_pack_readonly(Path::new(&file), context.as_deref())?;
            if count_only || group_canon.is_some() {
                let bb = resolve_bbox_or_norm_opts(&file,&layout,!no_rotate,bbox.as_deref(),norm.as_deref(),true)?
                    .map(|(x,y,u,v)| [x,y,u,v]);
                let counts = QueryPage::counts_typed(
                    &file, &layout,
                    &_rust_core::scene_ir::QueryCountsOpts {
                        auto_rotate: !no_rotate,
                        filter: _rust_core::scene_ir::SceneQueryFilter {
                            bbox: bb, layers: &layers_parsed, etypes: &kinds,
                            block_name: block.as_deref(), text_filter: None,
                            include_occluded, include_hidden_layers: include_hidden,
                        },
                        instances, group_by: group_canon,
                    },
                )?;
                let doc_id = _rust_core::verify_request_snapshot_version(Path::new(&file), snapshot_version.as_deref())?;
                let envelope = elicitation_eval::finalize_context_only(&EnvelopeFinalizeOpts {
                    target_path: Path::new(&file),
                    source_file: source_file.as_deref(),
                    pack: &pack,
                    save_context,
                    fields_filter: None,
                })?;
                print_json_pretty(
                    &TypedAgentEnvelope::with_doc_id(&counts, Some(doc_id.as_str()), &envelope)
                        .with_snapshot_version(Some(doc_id.as_str())),
                )?;
                return Ok(());
            }
            if let Some(id) = source {
                use _rust_core::scene_ir::source::{run, Action};
                let result = run(&file, &layout, !no_rotate, &id, Action::Query { offset, limit })?;
                let doc_id = _rust_core::verify_request_snapshot_version(Path::new(&file), snapshot_version.as_deref())?;
                let envelope = elicitation_eval::finalize_context_only(&EnvelopeFinalizeOpts {
                    target_path: Path::new(&file),
                    source_file: source_file.as_deref(),
                    pack: &pack,
                    save_context,
                    fields_filter: None,
                })?;
                print_json_pretty(
                    &TypedAgentEnvelope::with_doc_id(&result, Some(doc_id.as_str()), &envelope)
                        .with_snapshot_version(Some(doc_id.as_str())),
                )?;
                return Ok(());
            }
            // Text output has no JSON finalization step, so an explicit cursor binding is
            // still checked before any work.
            if !json && snapshot_version.is_some() && !Path::new(&file).is_dir() {
                _rust_core::verify_request_snapshot_version(Path::new(&file), snapshot_version.as_deref())?;
            }
            if let Some(ref sample_bb) = like_bbox {
                let layers = parse_csv_list(&layer);
                let (x0, y0, x1, y1) = parse_bbox4(sample_bb)?;
                let req = MatchSymbolRequest {
                    file: &file,
                    sample_bbox: [x0, y0, x1, y1],
                    layout: &layout,
                    auto_rotate: !no_rotate,
                    min_score,
                    allow_scale,
                    allow_mirror,
                    layers: &layers,
                    offset,
                    limit,
                };
                if json {
                    let res = command_dispatch::execute_match_symbol(&req)?;
                    let mut val = serde_json::to_value(&res)
                        .map_err(|e| format!("Failed serializing symbol match: {e}"))?;
                    if with_axes {
                        attach_axis_locations_to_json_with_pack(&mut val, &file, &layout, !no_rotate, Some(&pack))?;
                    }
                    print_finalized_query_value(
                        &val,
                        None,
                        &QueryFinalizeOpts {
                            file: &file,
                            layout: &layout,
                            auto_rotate: !no_rotate,
                            instances: false,
                            source_file: source_file.as_deref(),
                            pack: &pack,
                            save_context,
                        },
                        snapshot_version.as_deref(),
                    )?;
                } else {
                    execute_match_symbol_cmd(&req, false)?;
                    if save_context {
                        rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                    }
                }
            } else if let Some(ref pattern) = text {
                let layers = parse_csv_list(&layer);
                let etypes = parse_csv_list(&entity_type);
                let eff_limit = if limit == 0 { 0 } else { limit.max(1) };
                if Path::new(&file).is_dir() {
                    let res = _rust_core::batch_frames::search_dir_or_catalog_paged_rs(
                        &file,
                        pattern,
                        regex,
                        &layout,
                        !no_rotate,
                        offset,
                        eff_limit,
                    )?;
                    let envelope = elicitation_eval::finalize_context_only(&EnvelopeFinalizeOpts {
                        target_path: Path::new(&file),
                        source_file: source_file.as_deref(),
                        pack: &pack,
                        save_context,
                        fields_filter: None,
                    })?;
                    if json {
                        print_json_pretty(&TypedAgentEnvelope::with_doc_id(&res, None, &envelope))?;
                    } else {
                        println!(
                            "Catalog Search \"{}\" -> {} hits across {}/{} drawings",
                            res.query,
                            res.total_hits,
                            res.matched_drawings,
                            res.total_drawings_searched
                        );
                        for (i, h) in res.results.iter().enumerate() {
                            println!(
                                "  {:>2}. [score={} | {}] {} | no={:?} title={:?} | {}",
                                i + 1,
                                h.score,
                                h.source,
                                h.rel_path,
                                h.drawing_no,
                                h.drawing_title,
                                h.matched_snippet
                            );
                        }
                    }
                } else if layout.eq_ignore_ascii_case("all") {
                    // Unified NormalizedScene pipeline for ALL `query --text` calls (`P1-7`, `P1-10`, `BOMB-10`):
                    // identical `SceneEntityOut` schema with or without `block`, honoring `--include-occluded` & `--include-hidden`.
                    let (layout_names, mut val) = query_all_layouts_to_value(
                        &file,
                        &_rust_core::scene_ir::QueryExecOpts {
                            auto_rotate: !no_rotate,
                            filter: _rust_core::scene_ir::SceneQueryFilter {
                                bbox: None, layers: &layers, etypes: &etypes,
                                block_name: block.as_deref(), text_filter: Some((pattern.as_str(), regex)),
                                include_occluded, include_hidden_layers: include_hidden,
                            },
                            cursor: _rust_core::scene_ir::PageCursor::new(offset, eff_limit),
                            include_points, instances: false,
                        },
                        bbox.as_deref(),
                        norm.as_deref(),
                    )?;
                    if with_axes {
                        _rust_core::domains::attach_axis_locations_for_layout_or_all_with_pack(&mut val, &file, "all", !no_rotate, Some(&pack));
                    }
                    if json {
                        print_finalized_query_value(
                            &val, None,
                            &QueryFinalizeOpts {
                                file: &file, layout: "all", auto_rotate: !no_rotate, instances: false,
                                source_file: source_file.as_deref(), pack: &pack, save_context,
                            },
                            snapshot_version.as_deref(),
                        )?;
                    } else {
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                        println!("Layout: all ({} layouts) | Matched entities: {}", layout_names.len(), val["total"]);
                    }
                } else {
                    let bb = resolve_bbox_or_norm_opts(
                        &file,
                        &layout,
                        !no_rotate,
                        bbox.as_deref(),
                        norm.as_deref(),
                        true,
                    )?
                    .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
                    let page = QueryPage::load_with_opts(
                        &file, &layout, !no_rotate,
                        &_rust_core::scene_ir::SceneQueryFilter {
                            bbox: bb, layers: &layers, etypes: &etypes, block_name: block.as_deref(),
                            text_filter: Some((pattern.as_str(), regex)), include_occluded, include_hidden_layers: include_hidden,
                        },
                        _rust_core::scene_ir::PageCursor::new(offset, eff_limit), false,
                    )?;
                    let res = page.entities(include_points, include_occluded)?;
                    if json {
                        print_query_entities_page(
                            &res,
                            Some(pattern),
                            QueryStreamOpts {
                                axes: with_axes.then_some((&layout, !no_rotate)),
                                file: &file,
                                layout: &layout,
                                auto_rotate: !no_rotate,
                                source_file: source_file.as_deref(),
                                pack: &pack,
                                save_context,
                                expected: snapshot_version.as_deref(),
                            },
                        )?;
                    } else {
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                        println!(
                            "Layout: {} | Matched entities: {} (showing {})",
                            res.active_layout, res.total, res.returned
                        );
                        for e in &res.entities {
                            let e = e.entity;
                            println!(
                                "  [{}] {} | layer={} | block={:?} | text={:?}",
                                e.handle_hex, e.etype, e.layer, e.block_path, e.text
                            );
                        }
                    }
                }
            } else if layout.eq_ignore_ascii_case("all") {
                let layers = parse_csv_list(&layer);
                let (layout_names, mut val) = query_all_layouts_to_value(
                    &file,
                    &_rust_core::scene_ir::QueryExecOpts {
                        auto_rotate: !no_rotate,
                        filter: _rust_core::scene_ir::SceneQueryFilter {
                            bbox: None, layers: &layers, etypes: if instances { &[] } else { &kinds },
                            block_name: block.as_deref(), text_filter: None,
                            include_occluded, include_hidden_layers: include_hidden,
                        },
                        cursor: _rust_core::scene_ir::PageCursor::new(offset, limit),
                        include_points, instances,
                    },
                    bbox.as_deref(),
                    norm.as_deref(),
                )?;
                if with_axes {
                    _rust_core::domains::attach_axis_locations_for_layout_or_all_with_pack(&mut val, &file, "all", !no_rotate, Some(&pack));
                }
                if json {
                    let blocks = (instances && include_blocks).then(|| extract_blocks_for_instances_val(&file, &val)).flatten();
                    print_finalized_query_value(
                        &val, blocks.as_deref(),
                        &QueryFinalizeOpts {
                            file: &file, layout: "all", auto_rotate: !no_rotate, instances,
                            source_file: source_file.as_deref(), pack: &pack, save_context,
                        },
                        snapshot_version.as_deref(),
                    )?;
                } else {
                    if save_context {
                        rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                    }
                    println!("Layout: all ({} layouts) | Matched: {}", layout_names.len(), val["total"]);
                }
            } else {
                let bb = resolve_bbox_or_norm_opts(
                    &file,
                    &layout,
                    !no_rotate,
                    bbox.as_deref(),
                    norm.as_deref(),
                    true,
                )?
                .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
                let layers = parse_csv_list(&layer);
                if instances {
                    if json {
                        let page = QueryPage::load_with_opts(
                            &file, &layout, !no_rotate,
                            &_rust_core::scene_ir::SceneQueryFilter {
                                bbox: bb, layers: &layers, etypes: &[], block_name: block.as_deref(),
                                text_filter: None, include_occluded: false, include_hidden_layers: include_hidden,
                            },
                            _rust_core::scene_ir::PageCursor::new(offset, limit), true,
                        )?;
                        let res = page.instances()?;
                        let blocks = if include_blocks {
                            let ref_names: Vec<String> = res
                                .instances
                                .iter()
                                .map(|r| {
                                    if !r.raw_block_name.is_empty() {
                                        r.raw_block_name.clone()
                                    } else {
                                        r.block_name.clone()
                                    }
                                })
                                .collect();
                            load_cad_doc_cached(&file).ok().map(|cached| {
                                block_defs::extract_referenced_block_definitions(
                                    &cached.doc,
                                    &ref_names,
                                )
                            })
                        } else {
                            None
                        };
                        print_block_instances_page(
                            &res,
                            blocks.as_deref(),
                            QueryStreamOpts {
                                axes: with_axes.then_some((&layout, !no_rotate)),
                                file: &file,
                                layout: &layout,
                                auto_rotate: !no_rotate,
                                source_file: source_file.as_deref(),
                                pack: &pack,
                                save_context,
                                expected: snapshot_version.as_deref(),
                            },
                        )?;
                    } else {
                        execute_instances_cmd_paged(
                            &file,
                            &layout,
                            no_rotate,
                            block.as_deref(),
                            bb,
                            &layers,
                            offset,
                            limit,
                            false,
                        )?;
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                    }
                } else {
                    let etypes = parse_csv_list(&entity_type);
                    let page = QueryPage::load_with_opts(
                        &file, &layout, !no_rotate,
                        &_rust_core::scene_ir::SceneQueryFilter {
                            bbox: bb, layers: &layers, etypes: &etypes, block_name: block.as_deref(),
                            text_filter: None, include_occluded, include_hidden_layers: include_hidden,
                        },
                        _rust_core::scene_ir::PageCursor::new(offset, limit), false,
                    )?;
                    let res = page.entities(include_points, include_occluded)?;
                    if json {
                        print_query_entities_page(
                            &res,
                            None,
                            QueryStreamOpts {
                                axes: with_axes.then_some((&layout, !no_rotate)),
                                file: &file,
                                layout: &layout,
                                auto_rotate: !no_rotate,
                                source_file: source_file.as_deref(),
                                pack: &pack,
                                save_context,
                                expected: snapshot_version.as_deref(),
                            },
                        )?;
                    } else {
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                        println!(
                            "Layout: {} | Units: {} | Matched: {} (returned={}, truncated={})",
                            res.active_layout, res.units.name, res.total, res.returned, res.truncated
                        );
                        print_text_query_preview_note(res.entities.len());
                        for (i, ent) in res.entities.iter().take(TEXT_QUERY_PREVIEW_LIMIT).enumerate() {
                            let ent = ent.entity;
                            println!(
                                "  {:>2}. [{} | {} | {}] bbox={:?} len={:.2} area={:.2} {}",
                                i + 1,
                                ent.etype,
                                ent.layer,
                                ent.handle_hex,
                                ent.bbox,
                                ent.length,
                                ent.area,
                                ent.text.as_deref().unwrap_or("")
                            );
                        }
                    }
                }
            }
            Ok(())
        })?,
        Commands::MatchSymbol {
            file,
            sample_bbox,
            layout,
            no_rotate,
            layer,
            min_score,
            allow_scale,
            allow_mirror,
            limit,
            json,
        } => {
            let layers = parse_csv_list(&layer);
            let (x0, y0, x1, y1) = parse_bbox4(&sample_bbox)?;
            execute_match_symbol_cmd(
                &MatchSymbolRequest {
                    file: &file,
                    sample_bbox: [x0, y0, x1, y1],
                    layout: &layout,
                    auto_rotate: !no_rotate,
                    min_score,
                    allow_scale,
                    allow_mirror,
                    layers: &layers,
                    offset: 0,
                    limit,
                },
                json,
            )?;
        }
        Commands::Measure(boxed) => _rust_core::with_request_layout_snapshot(&boxed.file.clone(), &boxed.layout.clone(), || -> Result<(), CadError> {
            let MeasureArgs {
                file,
                source,
                layout,
                bbox,
                norm,
                layer,
                no_rotate,
                block,
                loops,
                rooms,
                symbols,
                line_faces,
                mixed_faces,
                only,
                min_area,
                no_vertices,
                instances,
                unit,
                scale,
                include_nonplot_layers,
                include_occluded,
                gap_tol,
                csv_dir,
                offset,
                limit,
                context,
                save_context,
                json,
            } = *boxed;
            let only_canon = MeasureFlagSpec {
                layout: &layout,
                only: only.as_deref(),
                loops,
                rooms,
                symbols,
                instances,
                line_faces,
                mixed_faces,
                has_csv_dir: csv_dir.is_some(),
                has_gap_tol: gap_tol.is_some(),
                has_block: block.is_some(),
                has_source: source.is_some(),
                unit: unit.as_deref(),
                scale,
                gap_tol,
                min_area: Some(min_area),
            }
            .validate()?;
            if let Some(id) = source {
                use _rust_core::scene_ir::source::{run, Action};
                let val = run(&file, &layout, !no_rotate, &id, Action::Measure)?;
                let doc_id = _rust_core::request_doc_id_or_derive(&file);
                print_json_pretty(&TypedAgentEnvelope::with_doc_id(
                    &val,
                    doc_id.as_deref(),
                    EmptyExtra,
                ))?;
                return Ok(());
            }
            let (source_file, pack) =
                rule_pack_ctx::resolve_rule_pack_readonly(Path::new(&file), context.as_deref())?;
            let (eff_unit, eff_scale, unit_from_context) =
                rule_pack_ctx::resolve_measure_priors(unit.as_deref(), scale, &pack);
            if layout.eq_ignore_ascii_case("all") {
                let layout_names = list_target_layouts_for_all_file(&file)?;
                let layers = parse_csv_list(&layer);
                let layer_csv = (!layers.is_empty()).then(|| layers.join(","));
                let mut agg = _rust_core::command_dispatch::MultiLayoutMeasureAggregator::new(loops);
                if instances && !loops {
                    let val = query_layouts_paged(
                        &file, &layout_names, !no_rotate, &layers, &[], block.as_deref(),
                        None, true, false, false, offset, limit,
                        |lay| {
                            Ok(resolve_bbox_or_norm_opts(
                                &file, lay, !no_rotate, bbox.as_deref(), norm.as_deref(), true,
                            )?.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]))
                        },
                    )?;
                    if json {
                        let (native, envelope) = command_dispatch::finalize_measure_enrichments(
                            &MeasureFinalizeOpts {
                                file: &file,
                                active_layout: Some("all"),
                                unit_name: None,
                                region_bbox: None,
                                skip_block_enrichments: false,
                                unit_from_context,
                                source_file: source_file.as_deref(),
                                pack: &pack,
                                save_context,
                            },
                        )?;
                        let doc_id = _rust_core::request_doc_id_or_derive(&file);
                        print_json_pretty(
                            &TypedAgentEnvelope::with_doc_id(
                                &val,
                                doc_id.as_deref(),
                                Chain2 {
                                    a: &native,
                                    b: &envelope,
                                },
                            )
                            .with_context_verified(unit_from_context),
                        )?;
                    } else {
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                        println!(
                            "Measure Instances Layout: all ({} layouts) | total={} offset={} returned={}",
                            layout_names.len(), val["total"], val["offset"], val["returned"]
                        );
                    }
                } else if loops {
                    let mut layouts_data = Vec::with_capacity(layout_names.len());
                    for lay in &layout_names {
                        let bb = resolve_bbox_or_norm_opts(
                            &file,
                            lay,
                            !no_rotate,
                            bbox.as_deref(),
                            norm.as_deref(),
                            true,
                        )?;
                        let bb_arr = bb.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
                        let mut res = extract_closed_loops_rs_with_all_opts(
                            &file,
                            lay,
                            !no_rotate,
                            &layers,
                            bb_arr,
                            min_area,
                            !no_vertices,
                            limit,
                            eff_unit,
                            eff_scale,
                            include_nonplot_layers,
                            gap_tol,
                            include_occluded,
                        )?;
                        command_dispatch::apply_measure_context_verified_to_loops(
                            &mut res,
                            unit_from_context,
                        );
                        agg.push_layout(lay, res.total_net_area, None);
                        if json {
                            layouts_data.push(TypedAgentEnvelope::hints_only(res, EmptyExtra));
                        }
                    }
                    let (summary_net_area, _) = agg.resolved_net_area();
                    let (summary_linear_len, _) = agg.resolved_linear_length();
                    if json {
                        let (native, envelope) = command_dispatch::finalize_measure_enrichments(
                            &MeasureFinalizeOpts {
                                file: &file,
                                active_layout: Some("all"),
                                unit_name: None,
                                region_bbox: None,
                                skip_block_enrichments: false,
                                unit_from_context,
                                source_file: source_file.as_deref(),
                                pack: &pack,
                                save_context,
                            },
                        )?;
                        let doc_id = _rust_core::request_doc_id_or_derive(&file);
                        let body = agg
                            .into_body(layouts_data)
                            .with_measure_finalize(unit_from_context, Some(native));
                        let env = ResponseEnvelope::with_context(doc_id, body, envelope);
                        print_json_pretty(&env)?;
                    } else {
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                        println!(
                            "Measure Layout: all ({} layouts) | total_linear_length={:?} | total_net_area={:?}",
                            layout_names.len(),
                            summary_linear_len,
                            summary_net_area
                        );
                    }
                } else {
                    let mut layouts_data = Vec::with_capacity(layout_names.len());
                    for lay in &layout_names {
                        let bb = resolve_bbox_or_norm_opts(
                            &file,
                            lay,
                            !no_rotate,
                            bbox.as_deref(),
                            norm.as_deref(),
                            true,
                        )?;
                        let mut res = stats_impl_with_all_opts(
                            &file,
                            lay,
                            !no_rotate,
                            layer_csv.as_deref(),
                            bb,
                            eff_unit,
                            eff_scale,
                            include_nonplot_layers,
                            gap_tol,
                            include_occluded,
                        )?;
                        command_dispatch::apply_measure_context_verified_to_stats(
                            &mut res,
                            unit_from_context,
                        );
                        agg.push_layout(lay, res.total_net_area, Some(res.total_linear_length));
                        if json {
                            layouts_data.push(TypedAgentEnvelope::hints_only(res, EmptyExtra));
                        }
                    }
                    let (summary_net_area, _) = agg.resolved_net_area();
                    let (summary_linear_len, _) = agg.resolved_linear_length();
                    if json {
                        let (native, envelope) = command_dispatch::finalize_measure_enrichments(
                            &MeasureFinalizeOpts {
                                file: &file,
                                active_layout: Some("all"),
                                unit_name: None,
                                region_bbox: None,
                                skip_block_enrichments: false,
                                unit_from_context,
                                source_file: source_file.as_deref(),
                                pack: &pack,
                                save_context,
                            },
                        )?;
                        let doc_id = _rust_core::request_doc_id_or_derive(&file);
                        let body = agg
                            .into_body(layouts_data)
                            .with_measure_finalize(unit_from_context, Some(native));
                        let env = ResponseEnvelope::with_context(doc_id, body, envelope);
                        print_json_pretty(&env)?;
                    } else {
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                        println!(
                            "Measure Layout: all ({} layouts) | total_linear_length={:?} | total_net_area={:?}",
                            layout_names.len(),
                            summary_linear_len,
                            summary_net_area
                        );
                    }
                }
            } else {
                let (norm_layout, layout_selection_reason) =
                    command_dispatch::resolve_measure_norm_layout(&file, &layout)?;
                let bb = resolve_bbox_or_norm_opts(
                    &file,
                    &norm_layout,
                    !no_rotate,
                    bbox.as_deref(),
                    norm.as_deref(),
                    true,
                )?;
                let bb_arr = bb.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
                let layers = parse_csv_list(&layer);
                let cache = if json && !save_context && csv_dir.is_none() && !line_faces
                    && !mixed_faces && !instances && !rooms && only.is_none() && measure_cache::enabled()
                {
                    // Load the scene under the key the loops/stats pipeline uses, so the cache
                    // key carries the doc_id this request reports; the pipeline then hits it.
                    let cached = load_cad_doc_cached(&file)?;
                    let (measure_layout, _, _) = resolve_measure_layout_with_reason(
                        &cached.doc, &layout, &build_layer_states(&cached.doc),
                    )?;
                    drop(cached);
                    _rust_core::scene_ir::load_or_build_scene_with_rotate(&file, &measure_layout, !no_rotate)?;
                    _rust_core::request_doc_id(&file).and_then(|snapshot| {
                        measure_cache::Entry::new(&file, &raw_args, &pack, source_file.as_deref(), &snapshot)
                    })
                } else {
                    None
                };
                if let Some(bytes) = cache.as_ref().and_then(measure_cache::Entry::read) {
                    write_stdout_bytes(&bytes).map_err(CadError::runtime)?;
                    return Ok(());
                }
                if symbols {
                    let body = command_dispatch::execute_measure_symbols(
                        &command_dispatch::MeasureSymbolsRequest {
                            file: &file,
                            layout: &layout,
                            auto_rotate: !no_rotate,
                            layers: &layers,
                            bbox: bb,
                            limit,
                            pack: &pack,
                        },
                    )?;
                    if json {
                        let (_, envelope) = command_dispatch::finalize_measure_enrichments(
                            &MeasureFinalizeOpts {
                                file: &file,
                                active_layout: Some(body.active_layout.as_str()),
                                unit_name: None,
                                region_bbox: bb_arr,
                                skip_block_enrichments: true,
                                unit_from_context,
                                source_file: source_file.as_deref(),
                                pack: &pack,
                                save_context,
                            },
                        )?;
                        let doc_id = _rust_core::request_doc_id_or_derive(&file);
                        let env = ResponseEnvelope::with_context(doc_id, body, envelope);
                        print_json_pretty(&env)?;
                    } else {
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                        println!(
                            "Symbols Layout: {} | groups={} (legend={}, auto={}) | field_instances={} | legend_excluded={}",
                            body.active_layout,
                            body.total_symbol_groups,
                            body.legend_templates_count,
                            body.unlabeled_clusters_count,
                            body.total_field_instances,
                            body.total_legend_excluded
                        );
                        for s in &body.symbols {
                            println!(
                                "  [{}] {} => count={} (legend_excluded={})",
                                s.source, s.label, s.field_count, s.legend_excluded_count
                            );
                        }
                    }
                    return Ok(());
                }
                if rooms {
                    let body = command_dispatch::execute_measure_rooms(
                        &command_dispatch::MeasureRoomsRequest {
                            file: &file,
                            layout: &layout,
                            auto_rotate: !no_rotate,
                            layers: &layers,
                            bbox: bb,
                            include_vertices: !no_vertices,
                            limit,
                            pack: &pack,
                        },
                    )?;
                    if json {
                        let (_, envelope) = command_dispatch::finalize_measure_enrichments(
                            &MeasureFinalizeOpts {
                                file: &file,
                                active_layout: Some(body.active_layout.as_str()),
                                unit_name: None,
                                region_bbox: bb_arr,
                                skip_block_enrichments: true,
                                unit_from_context,
                                source_file: source_file.as_deref(),
                                pack: &pack,
                                save_context,
                            },
                        )?;
                        let doc_id = _rust_core::request_doc_id_or_derive(&file);
                        let env = ResponseEnvelope::with_context(doc_id, body, envelope);
                        print_json_pretty(&env)?;
                    } else {
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                        println!(
                            "Rooms Layout: {} | count={} | total_area_m2={:?} | wall_pairs={} | bridges={}",
                            body.active_layout,
                            body.rooms_count,
                            body.rooms_total_area_m2,
                            body.rooms_meta.wall_pairs_detected,
                            body.rooms_meta.virtual_bridges_inserted,
                        );
                        for r in &body.rooms {
                            println!(
                                "  #{:2} area_m2={:<8} bridges={} name={:?} labels={:?}",
                                r.id,
                                r.area_m2.map(|v| format!("{v:.3}")).unwrap_or_else(|| "None".to_string()),
                                r.virtual_bridges_used,
                                r.name,
                                r.labels
                            );
                        }
                        if let Some(ref rec) = body.room_reconciliation {
                            println!(
                                "Schedule Reconciliation: tables={} | matched={}/{} | within_2%={} | within_5%={} | standalone_1to1={}",
                                rec.schedule_tables_found,
                                rec.rooms_matched,
                                rec.scheduled_rooms_total,
                                rec.rooms_within_2_pct,
                                rec.rooms_within_5_pct,
                                rec.standalone_one_to_one_matched,
                            );
                            for cap in &rec.capacity_checks {
                                println!(
                                    "  Capacity [{}]: declared={} actual={} diff={} ({})",
                                    cap.room_label, cap.declared_seats, cap.actual_blocks, cap.diff, cap.status
                                );
                            }
                        }
                    }
                    return Ok(());
                }
                if let Some(mode) = only_canon {
                    let val = _rust_core::measure_only(
                        &file, &layout, !no_rotate, &layers, bb, eff_unit, eff_scale,
                        include_nonplot_layers, include_occluded, mode,
                    )?;
                    let active_lay = val
                        .get("active_layout")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let unit_name = val
                        .get("units")
                        .and_then(|u| u.get("name"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let (native, envelope) = command_dispatch::finalize_measure_enrichments(
                        &MeasureFinalizeOpts {
                            file: &file,
                            active_layout: active_lay.as_deref(),
                            unit_name: unit_name.as_deref(),
                            region_bbox: bb_arr,
                            skip_block_enrichments: mode == "lengths",
                            unit_from_context,
                            source_file: source_file.as_deref(),
                            pack: &pack,
                            save_context,
                        },
                    )?;
                    let doc_id = _rust_core::request_doc_id_or_derive(&file);
                    print_json_pretty(
                        &TypedAgentEnvelope::with_doc_id(
                            &val,
                            doc_id.as_deref(),
                            Chain2 {
                                a: &native,
                                b: &envelope,
                            },
                        )
                        .with_context_verified(unit_from_context),
                    )?;
                    return Ok(());
                }
                let build_faces = |active: &str| -> Result<MeasureFacesExtra, String> {
                    if !line_faces && !mixed_faces {
                        return Ok(MeasureFacesExtra::default());
                    }
                    use _rust_core::scene_ir::{
                        line_faces as lf, load_or_build_scene_with_rotate, mixed_faces as mf,
                    };
                    let scene = load_or_build_scene_with_rotate(&file, active, !no_rotate)?;
                    let opts = lf::Options {
                        include_nonplot_layers,
                        include_occluded,
                        details: loops,
                        no_vertices,
                        offset,
                        limit,
                    };
                    let lf_val = if line_faces {
                        Some(lf::report(&scene, &layers, bb_arr, &opts)?)
                    } else {
                        None
                    };
                    let mf_val = if mixed_faces {
                        Some(mf::report(&scene, &layers, bb_arr, &opts)?)
                    } else {
                        None
                    };
                    Ok(MeasureFacesExtra {
                        line_faces: lf_val,
                        mixed_faces: mf_val,
                    })
                };
                if loops {
                    if json {
                        let mut res = extract_closed_loops_rs_with_all_opts(
                            &file,
                            &layout,
                            !no_rotate,
                            &layers,
                            bb_arr,
                            min_area,
                            !no_vertices,
                            limit,
                            eff_unit,
                            eff_scale,
                            include_nonplot_layers,
                            gap_tol,
                            include_occluded,
                        )?;
                        command_dispatch::apply_measure_context_verified_to_loops(
                            &mut res,
                            unit_from_context,
                        );
                        let (native, envelope) = command_dispatch::finalize_measure_enrichments(
                            &MeasureFinalizeOpts {
                                file: &file,
                                active_layout: Some(&res.active_layout),
                                unit_name: Some(&res.units.name),
                                region_bbox: bb_arr,
                                skip_block_enrichments: false,
                                unit_from_context,
                                source_file: source_file.as_deref(),
                                pack: &pack,
                                save_context,
                            },
                        )?;
                        let faces = build_faces(&res.active_layout)?;
                        let doc_id = _rust_core::request_doc_id_or_derive(&file);
                        let cache_summary = json!({
                            "degraded": res.degraded,
                            "loops_incomplete": res.loops_incomplete,
                            "total_net_area": res.total_net_area,
                        });
                        let env = TypedAgentEnvelope::with_doc_id(
                            &res,
                            doc_id.as_deref(),
                            Chain3 {
                                a: &native,
                                b: &envelope,
                                c: &faces,
                            },
                        );
                        measure_cache::output(cache, &cache_summary, &env)?;
                    } else {
                        execute_loops_cmd(
                            &LoopsRequest {
                                file: &file,
                                layout: &layout,
                                auto_rotate: !no_rotate,
                                layers: &layers,
                                bbox: bb_arr,
                                min_area,
                                include_vertices: !no_vertices,
                                limit,
                                unit: eff_unit,
                                scale: eff_scale,
                                include_nonplot_layers,
                                gap_tol,
                                include_occluded,
                            },
                            false,
                        )?;
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                    }
                } else if instances {
                    if json {
                        let page = QueryPage::load(&file, &norm_layout, !no_rotate, bb_arr, &layers, &[],
                            block.as_deref(), None, true, offset, limit)?;
                        let res = page.instances()?;
                        let (native, envelope) = command_dispatch::finalize_measure_enrichments(
                            &MeasureFinalizeOpts {
                                file: &file,
                                active_layout: Some(&res.active_layout),
                                unit_name: Some(&res.units.name),
                                region_bbox: bb_arr,
                                skip_block_enrichments: false,
                                unit_from_context,
                                source_file: source_file.as_deref(),
                                pack: &pack,
                                save_context,
                            },
                        )?;
                        let doc_id = _rust_core::request_doc_id_or_derive(&file);
                        let body = BlockInstancesPageBody::from_instances_result(&res, None, None)
                            .with_measure_meta(
                                layout_selection_reason.as_deref(),
                                unit_from_context,
                                Some(&native),
                            );
                        let env = ResponseEnvelope::with_snapshot(
                            doc_id,
                            res.snapshot_version.clone(),
                            body,
                            envelope,
                        );
                        print_json_pretty(&env)?;
                    } else {
                        execute_instances_cmd_paged(
                            &file,
                            &norm_layout,
                            no_rotate,
                            block.as_deref(),
                            bb_arr,
                            &layers,
                            offset,
                            limit,
                            false,
                        )?;
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                    }
                } else {
                    let layer_csv = (!layers.is_empty()).then(|| layers.join(","));
                    if json {
                        let mut res = stats_impl_with_all_opts(
                            &file,
                            &layout,
                            !no_rotate,
                            layer_csv.as_deref(),
                            bb,
                            eff_unit,
                            eff_scale,
                            include_nonplot_layers,
                            gap_tol,
                            include_occluded,
                        )?;
                        if let Some(dir) = csv_dir.as_deref() {
                            _rust_core::batch_frames::write_stats_csv(Path::new(dir), &res)?;
                        }
                        command_dispatch::apply_measure_context_verified_to_stats(
                            &mut res,
                            unit_from_context,
                        );
                        let (native, envelope) = command_dispatch::finalize_measure_enrichments(
                            &MeasureFinalizeOpts {
                                file: &file,
                                active_layout: Some(&res.active_layout),
                                unit_name: Some(&res.units.name),
                                region_bbox: bb_arr,
                                skip_block_enrichments: false,
                                unit_from_context,
                                source_file: source_file.as_deref(),
                                pack: &pack,
                                save_context,
                            },
                        )?;
                        let faces = build_faces(&res.active_layout)?;
                        let doc_id = _rust_core::request_doc_id_or_derive(&file);
                        let cache_summary = json!({
                            "degraded": res.degraded,
                            "loops_incomplete": res.loops_incomplete,
                            "total_net_area": res.total_net_area,
                        });
                        let env = TypedAgentEnvelope::with_doc_id(
                            &res,
                            doc_id.as_deref(),
                            Chain3 {
                                a: &native,
                                b: &envelope,
                                c: &faces,
                            },
                        );
                        measure_cache::output(cache, &cache_summary, &env)?;
                    } else {
                        execute_stats_cmd(
                            &StatsRequest {
                                file: &file,
                                layout: &layout,
                                auto_rotate: !no_rotate,
                                layer_csv: layer_csv.as_deref(),
                                bbox: bb,
                                unit: eff_unit,
                                scale: eff_scale,
                                csv_dir: csv_dir.as_deref(),
                                include_nonplot_layers,
                                gap_tol,
                                include_occluded,
                            },
                            false,
                        )?;
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                    }
                }
            }
            Ok(())
        })?,
        Commands::Render(boxed) => _rust_core::with_request_layout_snapshot(&boxed.file.clone(), &boxed.layout.clone(), || -> Result<(), CadError> {
            let RenderArgs {
                plot,
                stb_layers,
                file,
                source,
                out,
                preview,
                chord_tol,
                layout,
                bbox,
                norm,
                layer,
                no_rotate,
                theme,
                max_px,
                max_kb,
                ctb,
                grid,
                font,
                shx_dir,
                labels_json,
                split_frames,
                export_cad_dir,
                cad_format,
                tiles,
                min_zoom,
                max_zoom,
                tile_size,
                format,
                epsg,
                gcp,
                renderer,
                context,
                save_context,
                json,
            } = *boxed;
            let renderer_backend = renderer
                .parse::<RenderBackend>()
                .map_err(CadError::invalid_args)?;
            let bbox_parsed = bbox.as_deref().map(parse_bbox4).transpose()?;
            let norm_parsed = norm.as_deref().map(parse_bbox4).transpose()?;
            let layers = parse_csv_list(&layer);
            let layers_opt = (!layers.is_empty()).then_some(layers.as_slice());
            let render_req = RenderRequest {
                file: &file,
                out: &out,
                layout: &layout,
                auto_rotate: !no_rotate,
                theme: &theme,
                bbox: bbox_parsed,
                norm: norm_parsed,
                layers: &layers,
                max_px,
                max_kb,
                ctb: ctb.as_deref(),
                grid,
                font: font.as_deref(),
                shx_dir: shx_dir.as_deref(),
                labels_json: labels_json.as_deref(),
                overwrite: false,
                plot,
                stb_layers: stb_layers.as_deref(),
                source: source.as_deref(),
                preview,
                chord_tol,
                close_gaps: None,
                split_frames,
                export_cad_dir: export_cad_dir.as_deref(),
                cad_format: &cad_format,
                tiles,
                min_zoom,
                max_zoom,
                tile_size,
                format: format.as_deref(),
                epsg,
                renderer: renderer_backend,
                ctx: ContextOpts {
                    context: context.as_deref(),
                    save_context,
                },
            };
            let route = render_req.validate_and_route()?;
            if route == RenderRoute::Source {
                let id = source.expect("route Source");
                use _rust_core::scene_ir::source::{run, Action};
                let val = run(
                    &file,
                    &layout,
                    !no_rotate,
                    &id,
                    Action::Render {
                        out: &out,
                        max_px,
                        render: _rust_core::render::render_source_entity_highlight,
                    },
                )?;
                let doc_id = _rust_core::request_doc_id_or_derive(&file);
                print_json_pretty(&TypedAgentEnvelope::with_doc_id(
                    &val,
                    doc_id.as_deref(),
                    EmptyExtra,
                ))?;
                return Ok(());
            }
            let (source_file, pack) =
                rule_pack_ctx::resolve_rule_pack_readonly(Path::new(&file), context.as_deref())?;
            let v7_ctx = Some((source_file.as_deref(), &pack, save_context));
            match route {
                RenderRoute::Source => unreachable!(),
                RenderRoute::Preview => {
                    let res = _rust_core::rich_ir::explode_bridge::extract_dwg_preview_file(&file, &out)?;
                    if json {
                        print_render_outcome(&res, "auto", &file, v7_ctx)?;
                    } else {
                        println!(
                            "Preview extracted [{}]: {} ({:.2} KB)",
                            res.format, res.out_path, res.size_kb
                        );
                    }
                }
                RenderRoute::Tiles => {
                    let mut gcps: Vec<GcpPoint> = Vec::with_capacity(gcp.len());
                    for raw in &gcp {
                        gcps.push(parse_gcp_arg(raw)?);
                    }
                    execute_tile_cmd(
                        &TileRenderRequest {
                            file: &file,
                            out: &out,
                            layout: &layout,
                            auto_rotate: !no_rotate,
                            theme: &theme,
                            min_zoom,
                            max_zoom,
                            tile_size,
                            format: format.as_deref().unwrap_or("png"),
                            epsg,
                            gcps: &gcps,
                            ctb: ctb.as_deref(),
                            font: font.as_deref(),
                            shx_dir: shx_dir.as_deref(),
                            layers: layers_opt,
                        },
                        json,
                        v7_ctx,
                    )?;
                }
                RenderRoute::ExportCad => {
                    let out_is_pdf = Path::new(&out)
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("pdf"))
                        .unwrap_or(false);
                    let exp_dir = if split_frames && !out_is_pdf {
                        Some(out.as_str())
                    } else {
                        None
                    };
                    let exp_pdf = if out_is_pdf { Some(out.as_str()) } else { None };
                    let res = export_frames_unified_with_cad_rs(
                        &file,
                        &layout,
                        !no_rotate,
                        exp_dir,
                        exp_pdf,
                        export_cad_dir.as_deref(),
                        &cad_format,
                        &theme,
                        max_px,
                        max_kb,
                        ctb.as_deref(),
                        font.as_deref(),
                        grid,
                    )?;
                    if json {
                        print_render_outcome(&res, &res.active_layout, &file, v7_ctx)?;
                    } else {
                        println!(
                            "SplitFrames CAD [{}]: {} frames -> {:?}",
                            res.active_layout, res.frame_count, export_cad_dir
                        );
                    }
                }
                RenderRoute::SplitFrames { export_pdf } => {
                    execute_crop_cmd(
                        &RasterRenderRequest {
                            file: &file,
                            out: &out,
                            layout: &layout,
                            auto_rotate: !no_rotate,
                            theme: &theme,
                            bbox: bbox_parsed,
                            norm: norm_parsed,
                            max_px,
                            max_kb,
                            ctb: ctb.as_deref(),
                            grid,
                            font: font.as_deref(),
                            split_frames: true,
                            split_frames_pdf: export_pdf,
                            shx_dir: shx_dir.as_deref(),
                            labels_json: None,
                            allow_labels_overwrite: false,
                            revclouds: &[],
                            layers: layers_opt,
                            renderer: renderer_backend,
                        },
                        json,
                        v7_ctx,
                    )?;
                }
                RenderRoute::Glb => {
                    let res = _rust_core::rich_ir::explode_bridge::export_document_glb_file(
                        &file,
                        &out,
                        chord_tol,
                        None,
                    )?;
                    if json {
                        print_render_outcome(&res, "auto", &file, v7_ctx)?;
                    } else {
                        println!(
                            "GLB exported: {} ({:.2} KB, {} tris, {} verts, unit={})",
                            res.out_path,
                            res.size_kb,
                            res.triangle_count,
                            res.vertex_count,
                            res.source_unit
                        );
                    }
                }
                RenderRoute::Pdf => execute_pdf_cmd(
                    &PdfRenderRequest {
                        file: &file,
                        out: &out,
                        layout: &layout,
                        auto_rotate: !no_rotate,
                        theme: &theme,
                        bbox: bbox_parsed,
                        norm: norm_parsed,
                        full_norm_unbounded: false,
                        ctb: ctb.as_deref(),
                        grid,
                        font: font.as_deref(),
                        split_frames: false,
                        layers: layers_opt,
                        plot,
                        stb_layers: stb_layers.as_deref(),
                    },
                    json,
                    v7_ctx,
                )?,
                RenderRoute::Svg => execute_svg_cmd(
                    &SvgRenderRequest {
                        file: &file,
                        out: &out,
                        layout: &layout,
                        auto_rotate: !no_rotate,
                        theme: &theme,
                        bbox: bbox_parsed,
                        norm: norm_parsed,
                        max_px,
                        ctb: ctb.as_deref(),
                        font: font.as_deref(),
                        layers: layers_opt,
                    },
                    json,
                    v7_ctx,
                )?,
                RenderRoute::Raster => {
                    let eff_out =
                        _rust_core::render::resolve_raster_out_path(&out, format.as_deref())?;
                    execute_crop_cmd(
                        &RasterRenderRequest {
                            file: &file,
                            out: &eff_out,
                            layout: &layout,
                            auto_rotate: !no_rotate,
                            theme: &theme,
                            bbox: bbox_parsed,
                            norm: norm_parsed,
                            max_px,
                            max_kb,
                            ctb: ctb.as_deref(),
                            grid,
                            font: font.as_deref(),
                            split_frames: false,
                            split_frames_pdf: false,
                            shx_dir: shx_dir.as_deref(),
                            labels_json: labels_json.as_deref(),
                            allow_labels_overwrite: false,
                            revclouds: &[],
                            layers: layers_opt,
                            renderer: renderer_backend,
                        },
                        json,
                        v7_ctx,
                    )?;
                }
            }
            if !json && save_context {
                rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
            }
            Ok(())
        })?,
        Commands::Loops {
            file,
            layout,
            no_rotate,
            layer,
            bbox,
            min_area,
            no_vertices,
            gap_tol,
            limit,
            json,
        } => {
            let bb = match bbox {
                Some(ref s) => {
                    let (x0, y0, x1, y1) = parse_bbox4(s)?;
                    Some([x0, y0, x1, y1])
                }
                None => None,
            };
            let layers = parse_csv_list(&layer);
            execute_loops_cmd(
                &LoopsRequest {
                    file: &file,
                    layout: &layout,
                    auto_rotate: !no_rotate,
                    layers: &layers,
                    bbox: bb,
                    min_area,
                    include_vertices: !no_vertices,
                    limit,
                    unit: None,
                    scale: None,
                    include_nonplot_layers: false,
                    gap_tol,
                    include_occluded: false,
                },
                json,
            )?;
        }
        Commands::Crop(boxed) => _rust_core::with_request_layout_snapshot(&boxed.file.clone(), &boxed.layout.clone(), || -> Result<(), CadError> {
            let CropArgs {
                file,
                out,
                bbox,
                norm,
                layout,
                no_rotate,
                theme,
                max_px,
                max_kb,
                ctb,
                grid,
                font,
                split_frames,
                shx_dir,
                labels_json,
                json,
            } = *boxed;
            execute_crop_cmd(
                &RasterRenderRequest {
                    file: &file,
                    out: &out,
                    layout: &layout,
                    auto_rotate: !no_rotate,
                    theme: &theme,
                    bbox: bbox.as_deref().map(parse_bbox4).transpose()?,
                    norm: norm.as_deref().map(parse_bbox4).transpose()?,
                    max_px,
                    max_kb,
                    ctb: ctb.as_deref(),
                    grid,
                    font: font.as_deref(),
                    split_frames,
                    split_frames_pdf: false,
                    shx_dir: shx_dir.as_deref(),
                    labels_json: labels_json.as_deref(),
                    allow_labels_overwrite: false,
                    revclouds: &[],
                    layers: None,
                    renderer: RenderBackend::TinySkia,
                },
                json,
                None,
            )?;
            Ok(())
        })?,
        Commands::Pdf(args) => _rust_core::with_request_layout_snapshot(&args.file.clone(), &args.layout.clone(), || -> Result<(), CadError> {
            let PdfArgs {
                file,
                out,
                layout,
                no_rotate,
                theme,
                bbox,
                ctb,
                grid,
                font,
                split_frames,
                json,
            } = *args;
            execute_pdf_cmd(
                &PdfRenderRequest {
                    file: &file,
                    out: &out,
                    layout: &layout,
                    auto_rotate: !no_rotate,
                    theme: &theme,
                    bbox: bbox.as_deref().map(parse_bbox4).transpose()?,
                    norm: None,
                    full_norm_unbounded: false,
                    ctb: ctb.as_deref(),
                    grid,
                    font: font.as_deref(),
                    split_frames,
                    layers: None,
                    plot: false,
                    stb_layers: None,
                },
                json,
                None,
            )?;
            Ok(())
        })?,
        Commands::Frames {
            file,
            layout,
            no_rotate,
            export_dir,
            export_pdf,
            export_cad_dir,
            cad_format,
            theme,
            max_px,
            max_kb,
            json,
        } => {
            if export_dir.is_none() && export_pdf.is_none() && export_cad_dir.is_none() {
                let res = detect_frames_rs(&file, &layout, !no_rotate)?;
                if json {
                    print_json_pretty(&res)?;
                } else {
                    println!("Layout: {} | Detected Frames: {}", res.active_layout, res.frame_count);
                    for f in &res.frames {
                        println!(
                            "  #{:>2} [{} | {}] {:.0}x{:.0} bbox={:?} no={:?} title={:?} (texts={}, tables={})",
                            f.index,
                            f.source,
                            f.layer,
                            f.width,
                            f.height,
                            f.bbox,
                            f.drawing_no,
                            f.drawing_title,
                            f.text_count,
                            f.table_count
                        );
                    }
                }
            } else {
                let res = export_frames_unified_with_cad_rs(
                    &file,
                    &layout,
                    !no_rotate,
                    export_dir.as_deref(),
                    export_pdf.as_deref(),
                    export_cad_dir.as_deref(),
                    &cad_format,
                    &theme,
                    max_px,
                    max_kb,
                    None,
                    None,
                    false,
                )?;
                if json {
                    print_json_pretty(&res)?;
                } else {
                    println!("Layout: {} | Detected Frames: {}", res.active_layout, res.frame_count);
                    for f in &res.frames {
                        println!(
                            "  #{:>2} [{} | {}] {:.0}x{:.0} bbox={:?} no={:?} title={:?}",
                            f.index,
                            f.source,
                            f.layer,
                            f.width,
                            f.height,
                            f.bbox,
                            f.drawing_no,
                            f.drawing_title
                        );
                    }
                    if let Some(ref p) = res.combined_pdf_path {
                        println!("Exported Multi-Page PDF: {}", p);
                    }
                }
            }
        }
        Commands::Stats {
            file,
            layout,
            no_rotate,
            layer,
            bbox,
            instances,
            block,
            limit,
            csv_dir,
            json,
        } => {
            _rust_core::command_dispatch::validate_stats_csv_mode(
                csv_dir.is_some(), &layout, !instances,
            )?;
            let bb = match bbox {
                Some(ref s) => Some(parse_bbox4(s)?),
                None => None,
            };
            if instances {
                let bb_arr = bb.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
                let layers: Vec<String> = layer.into_iter().collect();
                execute_instances_cmd(
                    &file,
                    &layout,
                    no_rotate,
                    block.as_deref(),
                    bb_arr,
                    &layers,
                    limit,
                    json,
                )?;
            } else {
                execute_stats_cmd(
                    &StatsRequest {
                        file: &file,
                        layout: &layout,
                        auto_rotate: !no_rotate,
                        layer_csv: layer.as_deref(),
                        bbox: bb,
                        unit: None,
                        scale: None,
                        csv_dir: csv_dir.as_deref(),
                        include_nonplot_layers: false,
                        gap_tol: None,
                        include_occluded: false,
                    },
                    json,
                )?;
            }
        }
        Commands::Audit {
            file,
            layout,
            bbox,
            norm,
            layer,
            no_rotate,
            domain,
            line_faces,
            standards,
            layer_state,
            lisp,
            accore_plugin,
            with_axes,
            gap_tol,
            recursive,
            no_recursive,
            max_files,
            context,
            save_context,
            json,
        } => _rust_core::with_request_layout_snapshot(&file, &layout, || -> Result<(), CadError> {
            command_dispatch::validate_audit_line_faces(&file, &layout, line_faces)?;
            _rust_core::error_classify::validate_domain_typed(&domain)?;
            let (source_file, pack) =
                rule_pack_ctx::resolve_rule_pack_readonly(Path::new(&file), context.as_deref())?;
            if Path::new(&file).is_dir() || project_audit::is_dst_path(Path::new(&file)) {
                project_audit::validate_project_audit_region(bbox.is_some(), norm.is_some())?;
                let opts = ProjectAuditOptions { recursive: recursive && !no_recursive, max_files };
                let val = project_audit::audit_project_graph_path(Path::new(&file), &opts)?;
                let envelope = elicitation_eval::finalize_context_only(&EnvelopeFinalizeOpts {
                    target_path: Path::new(&file),
                    source_file: source_file.as_deref(),
                    pack: &pack,
                    save_context,
                    fields_filter: None,
                })?;
                if json {
                    print_json_pretty(&TypedAgentEnvelope::with_doc_id(&val, None, &envelope))?;
                } else {
                    println!(
                        "ProjectGraph Audit: {} | sheets={} | contradictions={} | dangling_callouts={}",
                        file,
                        val["sheets_count"].as_u64().unwrap_or(0),
                        val["contradictions_count"].as_u64().unwrap_or(0),
                        val["dangling_callouts_count"].as_u64().unwrap_or(0),
                    );
                }
            } else {
                let eff_domain = rule_pack_ctx::resolve_audit_domain(&domain, &pack).to_string();
                let layers = parse_csv_list(&layer);
                let native_opts = AuditNativeOpts {
                    dwg_path: Some(Path::new(&file)),
                    standards_path: standards.as_deref(),
                    layer_state_path: layer_state.as_deref(),
                    lisp_expr: lisp.as_deref(),
                    accore_plugin_path: accore_plugin.as_deref(),
                };
                let env_opts = EnvelopeFinalizeOpts {
                    target_path: Path::new(&file),
                    source_file: source_file.as_deref(),
                    pack: &pack,
                    save_context,
                    fields_filter: None,
                };
                if layout.eq_ignore_ascii_case("all") {
                    let layout_names = list_target_layouts_for_all_file(&file)?;
                    let mut layouts_data: Vec<Value> = Vec::with_capacity(layout_names.len());
                    let mut total_dims = 0usize;
                    let mut total_anomalies = 0usize;
                    let mut total_anchor_anomalies = 0usize;
                    let mut total_chain_anomalies = 0usize;
                    let mut agg_metrics = AuditComplianceMetrics::default();
                    let mut primary_signals: Option<SceneSummarySignals> = None;
                    for lay in &layout_names {
                        let bbox_arr = resolve_bbox_or_norm_opts(
                            &file,
                            lay,
                            !no_rotate,
                            bbox.as_deref(),
                            norm.as_deref(),
                            true,
                        )?
                        .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
                        let (res, health) = audit_with_health(
                            &file, lay, !no_rotate, bbox_arr, &layers, gap_tol,
                        )?;
                        total_dims += res.total_dims;
                        total_anomalies += res.dim_anomalies.len();
                        total_anchor_anomalies += res.dim_anchor_anomalies_total;
                        total_chain_anomalies += res.dim_chain_anomalies_total;
                        let prepared = command_dispatch::prepare_audit_layout(
                            &res,
                            &AuditLayoutBuildOpts {
                                file: &file,
                                layout: lay,
                                auto_rotate: !no_rotate,
                                domain: &eff_domain,
                                bbox_filter: bbox_arr,
                                layers: &layers,
                                max_anomalies: None,
                                pack: &pack,
                            },
                        )?;
                        if json {
                            let (item_grid, axis_summary) =
                                command_dispatch::resolve_audit_axis_grid(
                                    with_axes,
                                    &prepared.domain_result,
                                    &file,
                                    lay,
                                    !no_rotate,
                                    &pack,
                                )?;
                            let body = AuditLayoutBody::from_opts(AuditLayoutBodyOpts {
                                res: &res,
                                health: &health,
                                domain: &eff_domain,
                                domain_payload: &prepared.domain_result.payload,
                                extra_degraded_reasons: &prepared
                                    .domain_result
                                    .extra_degraded_reasons,
                                max_anomalies: None,
                                item_axis_grid: item_grid.as_deref(),
                                axis_grid_summary: axis_summary,
                                native: None,
                                context: None,
                                line_faces: None,
                            });
                            layouts_data.push(
                                serde_json::to_value(&AuditLayoutItemEnvelope { ok: true, body })
                                    .map_err(|e| {
                                        CadError::runtime(format!(
                                            "Failed serializing layout audit result: {e}"
                                        ))
                                    })?,
                            );
                        }
                        agg_metrics.merge_from(&prepared.metrics);
                        if primary_signals.is_none() {
                            primary_signals = Some(prepared.signals);
                        }
                    }
                    let signals =
                        primary_signals.unwrap_or_else(|| SceneSummarySignals::from_file(&file));
                    let (native, envelope) = command_dispatch::build_audit_enablers_and_envelope(
                        &file,
                        &signals,
                        &agg_metrics,
                        &native_opts,
                        &env_opts,
                        json,
                    )?;
                    if json {
                        let doc_id = _rust_core::request_doc_id_or_derive(&file);
                        let multi_body = MultiLayoutAuditBody {
                            multi_layout: true,
                            active_layout: "all",
                            layout_count: layouts_data.len(),
                            domain: &eff_domain,
                            total_dims,
                            dim_anomalies_total: total_anomalies,
                            dim_anchor_anomalies_total: total_anchor_anomalies,
                            dim_chain_anomalies_total: total_chain_anomalies,
                            layouts_data,
                            native: Some(&native),
                        };
                        let env = ResponseEnvelope::with_context(
                            doc_id,
                            multi_body,
                            envelope.unwrap_or_default(),
                        );
                        print_json_pretty(&env)?;
                    } else {
                        println!(
                            "Audit Layout: all ({} layouts) [domain={}] | total_dims={} | dim_anomalies={} | anchor_anomalies={} | chain_anomalies={}",
                            layout_names.len(),
                            eff_domain,
                            total_dims,
                            total_anomalies,
                            total_anchor_anomalies,
                            total_chain_anomalies
                        );
                        if let Some(ref sa) = native.standards_audit {
                            if let Ok(v) = serde_json::to_value(sa) {
                                println!("  [STANDARDS] {v}");
                            }
                        }
                        if let Some(ref ls) = native.layer_state_audit {
                            if let Ok(v) = serde_json::to_value(ls) {
                                println!("  [LAYER-STATE] {v}");
                            }
                        }
                        if let Some(ref lp) = native.lisp_probe {
                            if let Ok(v) = serde_json::to_value(lp) {
                                println!("  [LISP] {v}");
                            }
                        }
                        if let Some(ref ap) = native.accore_plugin {
                            println!("  [ACCORE] {ap}");
                        }
                    }
                } else {
                    let norm_layout = if norm.is_some() && layout.eq_ignore_ascii_case("auto") {
                        resolve_effective_measure_layout(&file, &layout)?
                    } else {
                        layout.clone()
                    };
                    let bbox_arr = resolve_bbox_or_norm_opts(
                        &file,
                        &norm_layout,
                        !no_rotate,
                        bbox.as_deref(),
                        norm.as_deref(),
                        true,
                    )?
                    .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
                    let (res, health) = audit_with_health(
                        &file, &layout, !no_rotate, bbox_arr, &layers, gap_tol,
                    )?;
                    let eff_audit_layout = res.active_layout.clone();
                    let has_native_flags = standards.is_some()
                        || layer_state.is_some()
                        || lisp.is_some()
                        || accore_plugin.is_some();
                    if json || has_native_flags {
                        let prepared = command_dispatch::prepare_audit_layout(
                            &res,
                            &AuditLayoutBuildOpts {
                                file: &file,
                                layout: &eff_audit_layout,
                                auto_rotate: !no_rotate,
                                domain: &eff_domain,
                                bbox_filter: bbox_arr,
                                layers: &layers,
                                max_anomalies: None,
                                pack: &pack,
                            },
                        )?;
                        let (native, envelope) =
                            command_dispatch::build_audit_enablers_and_envelope(
                                &file,
                                &prepared.signals,
                                &prepared.metrics,
                                &native_opts,
                                &env_opts,
                                json,
                            )?;
                        if json {
                            let (item_grid, axis_summary) =
                                command_dispatch::resolve_audit_axis_grid(
                                    with_axes,
                                    &prepared.domain_result,
                                    &file,
                                    &eff_audit_layout,
                                    !no_rotate,
                                    &pack,
                                )?;
                            let line_faces_val = if line_faces {
                                use _rust_core::scene_ir::{
                                    line_faces as lf, load_or_build_scene_with_rotate,
                                };
                                let scene = load_or_build_scene_with_rotate(
                                    &file,
                                    &eff_audit_layout,
                                    !no_rotate,
                                )?;
                                Some(lf::report(&scene, &layers, bbox_arr, &Default::default())?)
                            } else {
                                None
                            };
                            let doc_id = _rust_core::request_doc_id_or_derive(&file);
                            let body = AuditLayoutBody::from_opts(AuditLayoutBodyOpts {
                                res: &res,
                                health: &health,
                                domain: &eff_domain,
                                domain_payload: &prepared.domain_result.payload,
                                extra_degraded_reasons: &prepared
                                    .domain_result
                                    .extra_degraded_reasons,
                                max_anomalies: None,
                                item_axis_grid: item_grid.as_deref(),
                                axis_grid_summary: axis_summary,
                                native: Some(&native),
                                context: envelope.as_ref(),
                                line_faces: line_faces_val,
                            });
                            let env = ResponseEnvelope::new(doc_id, body);
                            print_json_pretty(&env)?;
                        } else {
                            println!(
                                "Audit Layout: {} [domain={}] | Health: {} ({} findings) | Dims: {} (overrides: {}, anchor: {}, chain: {}) | Leaders bound: {}",
                                res.active_layout,
                                eff_domain,
                                health.status,
                                health.finding_count,
                                res.total_dims,
                                res.dim_anomalies.len(),
                                res.dim_anchor_anomalies_total,
                                res.dim_chain_anomalies_total,
                                res.leader_bindings.len()
                            );
                            println!(
                                "Topology    : {} open segments -> {} stitched cycles | i_overlay shapes: {} | net area: {:?}",
                                res.open_segments_processed,
                                res.stitched_open_cycles,
                                res.overlay_shapes_count,
                                res.total_net_area_cad
                            );
                            if let Some(ref sa) = native.standards_audit {
                                if let Ok(v) = serde_json::to_value(sa) {
                                    println!("  [STANDARDS] {v}");
                                }
                            }
                            if let Some(ref ls) = native.layer_state_audit {
                                if let Ok(v) = serde_json::to_value(ls) {
                                    println!("  [LAYER-STATE] {v}");
                                }
                            }
                            if let Some(ref lp) = native.lisp_probe {
                                if let Ok(v) = serde_json::to_value(lp) {
                                    println!("  [LISP] {v}");
                                }
                            }
                            if let Some(ref ap) = native.accore_plugin {
                                println!("  [ACCORE] {ap}");
                            }
                        }
                    } else {
                        if save_context {
                            rule_pack_ctx::persist_rule_pack_context(Path::new(&file), &pack)?;
                        }
                        println!(
                            "Audit Layout: {} [domain={}] | Health: {} ({} findings) | Dims: {} (overrides: {}, anchor: {}, chain: {}) | Leaders bound: {}",
                            res.active_layout,
                            eff_domain,
                            health.status,
                            health.finding_count,
                            res.total_dims,
                            res.dim_anomalies.len(),
                            res.dim_anchor_anomalies_total,
                            res.dim_chain_anomalies_total,
                            res.leader_bindings.len()
                        );
                        println!(
                            "Topology    : {} open segments -> {} stitched cycles | i_overlay shapes: {} | net area: {:?}",
                            res.open_segments_processed,
                            res.stitched_open_cycles,
                            res.overlay_shapes_count,
                            res.total_net_area_cad
                        );
                        for a in res.dim_anomalies.iter().take(15) {
                            println!(
                                "  [DIM {}] handle={} shown=\"{}\" measured={:.2} ratio={:?}",
                                a.severity, a.handle, a.shown, a.measured_cad, a.ratio
                            );
                        }
                        for aa in res.dim_anchor_anomalies.iter().take(15) {
                            println!(
                                "  [ANCHOR {}] handle={} {} shown=\"{}\" kind={} drift_cad={:?} nearest={:?}",
                                aa.severity, aa.handle, aa.anchor_which, aa.shown, aa.kind, aa.axis_drift_cad, aa.nearest_handle
                            );
                        }
                        for ca in res.dim_chain_anomalies.iter().take(10) {
                            println!(
                                "  [CHAIN {}] total={} (\"{}\", {:.2}) vs {} subs (sum={:.2}, diff={:+.2}) kind={}",
                                ca.severity, ca.total_handle, ca.total_shown, ca.total_measured_cad, ca.sub_handles.len(), ca.sub_sum_measured_cad, ca.geometric_diff_cad, ca.kind
                            );
                        }
                        for ac in res.area_checks.iter().take(10) {
                            println!(
                                "  [AREA {}] claimed={:.2} m2 matched={:?} diff={:?}% ({})",
                                ac.status, ac.claimed_m2, ac.matched_loop_area_m2, ac.rel_diff_pct, ac.text
                            );
                        }
                    }
                }
            }
            Ok(())
        })?,
        Commands::Diff {
            file_a,
            file_b,
            layout,
            no_rotate,
            tol,
            auto_align,
            with_axes,
            out,
            pdf,
            jpg,
            theme,
            context,
            save_context,
            json,
        } => {
            let (res, val) = _rust_core::command_dispatch::execute_diff(
                _rust_core::command_dispatch::DiffRequest {
                    file_a: &file_a,
                    file_b: &file_b,
                    layout: &layout,
                    auto_rotate: !no_rotate,
                    tol,
                    auto_align,
                    with_axes,
                    out: out.as_deref(),
                    pdf: pdf.as_deref(),
                    jpg: jpg.as_deref(),
                    theme: &theme,
                    ctx: _rust_core::command_dispatch::ContextOpts {
                        context: context.as_deref(),
                        save_context,
                    },
                },
            )?;
            if json {
                print_json_pretty(&val)?;
            } else {
                println!(
                    "Diff [{}] A({}) vs B({}): unchanged={}, added={}, removed={}, modified={}",
                    res.layout,
                    res.total_a,
                    res.total_b,
                    res.unchanged,
                    res.added,
                    res.removed,
                    res.modified
                );
                if let Some(ref doc) = res.document_changes {
                    println!("Document: $INSUNITS {} -> {}", doc.insunits.from, doc.insunits.to);
                }
                if let Some(ref al) = res.alignment {
                    println!(
                        "Alignment [{}]: applied={}, scale={:.4}, rot={:.2}deg, trans=({:.2}, {:.2}), inliers={}/{}, rms={:.4}",
                        al.method, al.applied, al.scale, al.rotation_deg, al.translation[0], al.translation[1], al.inliers, al.total_landmarks, al.rms_error
                    );
                }
                for c in res.changes.iter().take(20) {
                    println!(
                        "  [{:>8}] {} @ {} ({})",
                        c.status, c.entity_type, c.layer, c.detail
                    );
                }
                if let Some(ref p) = res.redline_pdf {
                    println!("Redline Vector PDF: {}", p);
                }
                if let Some(ref j) = res.redline_jpg {
                    println!("Redline JPG       : {}", j);
                }
            }
        }
        Commands::Tile(boxed) => {
            let TileArgs {
                file,
                out,
                layout,
                no_rotate,
                theme,
                min_zoom,
                max_zoom,
                tile_size,
                format,
                epsg,
                gcp,
                ctb,
                font,
                shx_dir,
                json,
            } = *boxed;
            let mut gcps: Vec<GcpPoint> = Vec::with_capacity(gcp.len());
            for raw in &gcp {
                gcps.push(parse_gcp_arg(raw)?);
            }
            execute_tile_cmd(
                &TileRenderRequest {
                    file: &file,
                    out: &out,
                    layout: &layout,
                    auto_rotate: !no_rotate,
                    theme: &theme,
                    min_zoom,
                    max_zoom,
                    tile_size,
                    format: &format,
                    epsg,
                    gcps: &gcps,
                    ctb: ctb.as_deref(),
                    font: font.as_deref(),
                    shx_dir: shx_dir.as_deref(),
                    layers: None,
                },
                json,
                None,
            )?;
        }
        Commands::Batch {
            input_dir,
            out,
            recursive,
            no_recursive,
            layout,
            no_rotate,
            max_files,
            json,
        } => {
            let effective_recursive = recursive && !no_recursive;
            execute_batch_cmd(
                &input_dir,
                &out,
                effective_recursive,
                &layout,
                no_rotate,
                max_files,
                json,
            )?;
        }
        Commands::CatalogSearch {
            catalog_dir,
            query,
            regex,
            limit,
            json,
        } => {
            execute_catalog_search_cmd(&catalog_dir, &query, regex, limit, json)?;
        }
        Commands::Schema { command, json: _ } => {
            let val = match command {
                Some(ref cmd) => schema::build_command_schema(cmd)?,
                None => schema::build_top_schema(),
            };
            print_json_pretty(&val)?;
        }
        Commands::Mcp {
            profile,
            workspace,
            allow_external_output,
        } => {
            let ws = match workspace {
                Some(ref dir) => Some(validate_workspace_arg(dir)?),
                None => None,
            };
            let cfg = McpServerConfig {
                profile,
                workspace: ws,
                allow_external_output,
                allow_external_xrefs: cli.allow_external_xrefs,
                ..Default::default()
            };
            run_mcp_stdio_with_config(cfg)?;
        }
        Commands::Eval {
            input,
            code,
            file,
            dts,
            workspace,
            max_instructions,
            json: _,
        } => {
            if !run_eval_cmd(EvalCmdArgs { input, code, file, dts, workspace, max_instructions })? {
                drop(_identity_trace);
                std::process::exit(1);
            }
        }
        Commands::Axes {
            file,
            layout,
            no_rotate,
            locate,
            context,
            save_context,
            json,
        } => {
            let locate_xy = match locate.as_deref() {
                Some(pt_str) => Some(_rust_core::command_dispatch::parse_xy_str(pt_str)?),
                None => None,
            };
            let (grid, located, val) = _rust_core::command_dispatch::execute_axes(
                _rust_core::command_dispatch::AxesRequest {
                    file: &file,
                    layout: &layout,
                    auto_rotate: !no_rotate,
                    locate: locate_xy,
                    ctx: _rust_core::command_dispatch::ContextOpts {
                        context: context.as_deref(),
                        save_context,
                    },
                },
            )?;
            if json {
                print_json_pretty(&val)?;
            } else {
                println!(
                    "Axes [{}]: {} X-axes, {} Y-axes, {} intersections",
                    grid.layout,
                    grid.x_axes.len(),
                    grid.y_axes.len(),
                    grid.intersections.len()
                );
                if let Some(loc) = located {
                    println!("Located: {}", loc.description);
                }
            }
        }
        Commands::CrossCheck {
            file,
            layout,
            no_rotate,
            context,
            save_context,
            json,
        } => {
            let (rep, val) = _rust_core::command_dispatch::execute_cross_check(
                _rust_core::command_dispatch::CrossCheckRequest {
                    file: &file,
                    layout: &layout,
                    auto_rotate: !no_rotate,
                    ctx: _rust_core::command_dispatch::ContextOpts {
                        context: context.as_deref(),
                        save_context,
                    },
                },
            )?;
            if json {
                print_json_pretty(&val)?;
            } else {
                println!(
                    "CrossCheck [{}]: tables={} items={} match={} missing={} extra={}",
                    rep.layout,
                    rep.schedule_tables_found,
                    rep.items_checked,
                    rep.matched,
                    rep.plan_missing,
                    rep.plan_extra
                );
                for it in rep.items.iter().take(30) {
                    println!(
                        "  [{}] {} table={} plan={} delta={:+}",
                        it.status, it.code, it.table_qty, it.plan_qty, it.delta
                    );
                }
            }
        }
        Commands::OverlayCheck {
            files,
            layout,
            no_rotate,
            base_layer,
            other_layer,
            clash_tol,
            limit,
            context,
            save_context,
            json,
        } => {
            let bl = parse_csv_list(&base_layer);
            let ol = parse_csv_list(&other_layer);
            let (rep, val) = _rust_core::command_dispatch::execute_overlay_check(
                _rust_core::command_dispatch::OverlayCheckRequest {
                    files: &files,
                    layout: &layout,
                    auto_rotate: !no_rotate,
                    base_layers: &bl,
                    other_layers: &ol,
                    clash_tol,
                    limit,
                    ctx: _rust_core::command_dispatch::ContextOpts {
                        context: context.as_deref(),
                        save_context,
                    },
                },
            )?;
            if json {
                print_json_pretty(&val)?;
            } else {
                println!(
                    "OverlayCheck base={} axes={}x{} clashes={}",
                    rep.base_file, rep.base_axes[0], rep.base_axes[1], rep.total_clashes
                );
                for al in &rep.alignments {
                    println!(
                        "  Align {}: aligned={} matches={} scale={:?} rot={:?}deg rms={:?}",
                        al.file, al.aligned, al.matched_intersections, al.scale, al.rotation_deg, al.rms_error
                    );
                }
            }
        }
        Commands::Pmi {
            file,
            layout,
            no_rotate,
            context,
            save_context,
            json,
        } => {
            let (rep, val) = _rust_core::command_dispatch::execute_pmi(
                _rust_core::command_dispatch::PmiRequest {
                    file: &file,
                    layout: &layout,
                    auto_rotate: !no_rotate,
                    ctx: _rust_core::command_dispatch::ContextOpts {
                        context: context.as_deref(),
                        save_context,
                    },
                },
            )?;
            if json {
                print_json_pretty(&val)?;
            } else {
                println!(
                    "PMI [{}]: GD&T={} ISO286={} Threads={} Chamfers={} Roughness={}",
                    rep.layout,
                    rep.gdt_count,
                    rep.iso286_count,
                    rep.thread_count,
                    rep.chamfer_count,
                    rep.roughness_count
                );
            }
        }
        Commands::Svg(args) => _rust_core::with_request_layout_snapshot(&args.file.clone(), &args.layout.clone(), || -> Result<(), CadError> {
            let SvgArgs {
                file,
                out,
                bbox,
                norm,
                layout,
                no_rotate,
                theme,
                max_px,
                ctb,
                json,
            } = *args;
            execute_svg_cmd(
                &SvgRenderRequest {
                    file: &file,
                    out: &out,
                    layout: &layout,
                    auto_rotate: !no_rotate,
                    theme: &theme,
                    bbox: bbox.as_deref().map(parse_bbox4).transpose()?,
                    norm: norm.as_deref().map(parse_bbox4).transpose()?,
                    max_px,
                    ctb: ctb.as_deref(),
                    font: None,
                    layers: None,
                },
                json,
                None,
            )?;
            Ok(())
        })?,
        Commands::Health {
            file,
            layout,
            no_rotate,
            json,
        } => {
            let (res, val) = _rust_core::command_dispatch::execute_health(
                _rust_core::command_dispatch::HealthRequest {
                    file: &file,
                    layout: &layout,
                    auto_rotate: !no_rotate,
                },
            )?;
            if json {
                print_json_pretty(&val)?;
            } else {
                println!(
                    "Health [{}]: {} ({} findings) | visible={}, texts={}, tables={}, oda_fallback={}",
                    res.layout,
                    res.status,
                    res.finding_count,
                    res.visible_entities,
                    res.text_count,
                    res.table_count,
                    res.needs_oda_fallback
                );
                for f in &res.findings {
                    println!(
                        "  [{} | {} | count={}] {} -> {}",
                        f.severity, f.code, f.count, f.message, f.recommendation
                    );
                }
            }
        }
        Commands::Annotate {
            file,
            create,
            edit,
            out,
            note,
            notes_json,
            include_audit,
            layer,
            layout,
            no_rotate,
            allow_lossy_dwg,
            strict_lossless,
            overlay,
            context,
            save_context,
            json,
        } => {
            if let Some(spec) = create {
                let result = _rust_core::drawing::create_from_file(&spec, &out)?;
                if json {
                    print_json_pretty(&result)?;
                } else {
                    println!("Created {} ({} model entities)", out, result["entities_created"]);
                }
                return Ok(());
            }
            let file = file.ok_or("InvalidArgs: provide a source drawing or --create <spec.json>")?;
            if let Some(spec) = edit {
                let result = _rust_core::drawing::edit_from_file(&file, &spec, &out)?;
                if json || result["published"] != true {
                    print_json_pretty(&result)?;
                } else {
                    println!("Saved verified Model edits to {out}");
                }
                return Ok(());
            }
            let mut all_notes: Vec<ReviewAnnotation> = Vec::new();
            if let Some(ref np) = notes_json {
                all_notes.extend(parse_notes_json_file(np)?);
            }
            for raw_note in &note {
                all_notes.push(parse_review_note_arg(raw_note)?);
            }
            let (res, val) = _rust_core::command_dispatch::execute_annotate(
                _rust_core::command_dispatch::AnnotateRequest {
                    file: &file,
                    out: &out,
                    notes: &all_notes,
                    include_audit,
                    layer: Some(&layer),
                    layout: &layout,
                    auto_rotate: !no_rotate,
                    allow_lossy_dwg,
                    strict_lossless,
                    overlay,
                    ctx: _rust_core::command_dispatch::ContextOpts {
                        context: context.as_deref(),
                        save_context,
                    },
                },
            )?;
            if json {
                print_json_pretty(&val)?;
            } else {
                print_annotate_human_summary(&res);
            }
        }
    }
    _rust_core::cad_trace::record_step("cli.exit", "ok", "ok");
    Ok(())
}

fn print_annotate_human_summary(res: &_rust_core::health_annotate::AnnotateReviewOutcome) {
    if res.overlay_mode {
        println!(
            "Annotated XREF overlay -> {} (base={}, layer={}, added={}, audit_anomalies={})",
            res.out_dxf_path,
            res.xref_base_path.as_deref().unwrap_or(""),
            res.layer,
            res.annotations_added,
            res.audit_anomalies_added
        );
    } else {
        println!(
            "Annotated DXF -> {} (layer={}, added={}, audit_anomalies={})",
            res.out_dxf_path,
            res.layer,
            res.annotations_added,
            res.audit_anomalies_added
        );
    }
}

fn query_all_layouts_to_value(
    file: &str,
    opts: &_rust_core::scene_ir::QueryExecOpts<'_>,
    bbox: Option<&str>,
    norm: Option<&str>,
) -> Result<(Vec<String>, Value), CadError> {
    let layout_names = list_target_layouts_for_all_file(file)?;
    let typed = _rust_core::scene_ir::query_layouts_paged_typed(
        file,
        &layout_names,
        opts,
        |lay| {
            Ok(
                resolve_bbox_or_norm_opts(file, lay, opts.auto_rotate, bbox, norm, true)?
                    .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]),
            )
        },
    )?;
    let val = serde_json::to_value(typed)
        .map_err(|e| CadError::runtime(format!("Failed serializing multi-layout query: {e}")))?;
    Ok((layout_names, val))
}

fn extract_blocks_for_instances_val(
    file: &str,
    val: &Value,
) -> Option<Vec<block_defs::BlockDefinitionOut>> {
    let ref_names: Vec<String> = val
        .get("instances")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|row| {
                    row.get("raw_block_name")
                        .or_else(|| row.get("block_name"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    load_cad_doc_cached(file)
        .ok()
        .map(|cached| block_defs::extract_referenced_block_definitions(&cached.doc, &ref_names))
}

struct EvalCmdArgs {
    input: Option<String>,
    code: Option<String>,
    file: Option<String>,
    dts: bool,
    workspace: Option<String>,
    max_instructions: usize,
}

fn run_eval_cmd(args: EvalCmdArgs) -> Result<bool, CadError> {
    #[cfg(feature = "agent-compiler")]
    {
        let EvalCmdArgs { input, code, file, dts, workspace, max_instructions } = args;
        if dts {
            print!("{}", _rust_core::compiler_host::COMPILER_DTS);
            return Ok(true);
        }
        let stdin_mode = input.as_deref() == Some("-");
        if let Some(ref pos) = input {
            if pos != "-" && file.is_some() {
                return Err(CadError::invalid_args(
                    "eval: specify only one of positional input, --file, or --code",
                ));
            }
        }
        let src_count = usize::from(code.is_some())
            + usize::from(file.is_some())
            + usize::from(input.is_some());
        if src_count != 1 {
            return Err(CadError::invalid_args(
                "eval: pass exactly one of --code '<js>', --file <path>, '-', or --dts",
            ));
        }
        let (source, filename) = if let Some(inline) = code {
            (inline, "<inline>.js".to_owned())
        } else if stdin_mode {
            use std::io::Read as _;
            let mut buf = String::new();
            std::io::stdin()
                .read_to_string(&mut buf)
                .map_err(|e| CadError::runtime(format!("eval: failed reading stdin: {e}")))?;
            (buf, "<stdin>.js".to_owned())
        } else {
            let path_str = file.or(input).unwrap_or_default();
            let text = std::fs::read_to_string(&path_str).map_err(|e| {
                CadError::runtime(format!("eval: failed reading '{path_str}': {e}"))
            })?;
            (text, path_str)
        };
        let ws = match workspace {
            Some(ref dir) => Some(validate_workspace_arg(dir)?),
            None => std::env::current_dir().ok(),
        };
        let opts = _rust_core::compiler_host::CompilerEvalOpts {
            workspace: ws,
            max_instructions,
            filename,
        };
        match _rust_core::compiler_host::eval_cad_script(&source, &opts) {
            Ok(val) => {
                print_json_pretty(&val)?;
                Ok(true)
            }
            Err(err_val) => {
                let code = err_val
                    .get("error_code")
                    .and_then(Value::as_str)
                    .unwrap_or("EVAL_ERROR");
                _rust_core::cad_trace::mark_outcome(false, code);
                _rust_core::cad_trace::record_step("cli.exit", "eval", &format!("ERR:{code}"));
                print_json_pretty(&err_val)?;
                Ok(false)
            }
        }
    }
    #[cfg(not(feature = "agent-compiler"))]
    {
        let _ = args;
        Err(CadError::runtime(
            "eval requires building maiyulao-cad with the `agent-compiler` feature",
        ))
    }
}

fn main() -> ExitCode {
    _rust_core::ensure_domain_hooks_registered();
    let want_json = std::env::args().any(|a| a == "--json");
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let classified = err.classify();
            let message = err.to_string();
            let error_code = classified.code;
            let hint = classified.hint;
            if want_json {
                let envelope = json!({
                    "ok": false,
                    "error_code": error_code,
                    "message": message,
                    "hint": hint,
                });
                match serde_json::to_string_pretty(&envelope) {
                    Ok(s) => {
                        let _ = writeln!(std::io::stdout().lock(), "{s}");
                    }
                    Err(ser_err) => eprintln!("error [{error_code}]: {message} (json serialize failed: {ser_err})"),
                }
                eprintln!("error [{error_code}]: {message}");
            } else {
                eprintln!("error: {message}");
            }
            ExitCode::from(classified.exit_code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn test_classify_error_codes() {
        assert_eq!(classify_error("InputChanged: snapshot_version mismatch").0, "INPUT_CHANGED");
        assert_eq!(classify_error("StaleSource: check drawing").0, "STALE_SOURCE");
        assert_eq!(classify_error("AmbiguousSource: multiple rows").0, "AMBIGUOUS_SOURCE");
        assert_eq!(classify_error("FileNotFound: /tmp/a.dwg").0, "FILE_NOT_FOUND");
        assert_eq!(classify_error("Expected 4 comma-separated numbers, got: '1,2'").0, "INVALID_BBOX");
        assert_eq!(classify_error("EmptyFile: /tmp/empty.dwg").0, "EMPTY_DRAWING");
        assert_eq!(classify_error("Unsupported extension: .txt").0, "UNSUPPORTED_FORMAT");
        assert_eq!(classify_error("Invalid regex: unclosed group").0, "PARSE_ERROR");
        assert_eq!(classify_error("ResourceLimitExceeded: OLE payload").0, "RESOURCE_LIMIT");
        assert_eq!(classify_error("ExpansionBudgetExceeded: 16M").0, "RESOURCE_LIMIT");
        assert_eq!(classify_error("acadrust panicked while reading CAD file").0, "UPSTREAM_PANIC");
        assert_eq!(classify_error("something unexpected").0, "RUNTIME_ERROR");
    }

    #[test]
    fn test_schema_builders_cover_commands() {
        let top = schema::build_top_schema();
        let cmds = top["commands"].as_array().unwrap();
        assert_eq!(cmds.len(), 11);
        let top_names: Vec<&str> = cmds.iter().filter_map(|c| c["name"].as_str()).collect();
        assert_eq!(
            top_names,
            vec![
                "inspect", "query", "measure", "render", "audit", "diff", "annotate", "doctor",
                "schema", "mcp", "eval",
            ]
        );
        let legacy = top["legacy_aliases"].as_array().unwrap();
        assert_eq!(legacy.len(), 16);

        for name in [
            "doctor",
            "inspect",
            "search",
            "query",
            "match-symbol",
            "axes",
            "cross-check",
            "overlay-check",
            "pmi",
            "measure",
            "render",
            "loops",
            "crop",
            "pdf",
            "frames",
            "stats",
            "audit",
            "diff",
            "tile",
            "batch",
            "catalog-search",
            "schema",
            "mcp",
            "eval",
            "svg",
            "health",
            "annotate",
        ] {
            let s = schema::build_command_schema(name).unwrap();
            assert_eq!(s["command"], name);
        }
        let crop = schema::build_command_schema("crop").unwrap();
        assert!(crop["flags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["name"] == "--labels-json"));
        assert!(schema::build_command_schema("unknown_cmd").is_err());
    }

    #[test]
    fn test_cli_flags_query_loops_stats_batch_and_negative_bbox() {
        let q = Cli::try_parse_from([
            "maiyulao-cad",
            "query",
            "a.dwg",
            "--bbox",
            "-100,-200,300,400",
            "--layer",
            "A-WALL,A-DOOR",
            "--type",
            "LINE,ARC,INSERT",
            "--block",
            "DOOR_1",
            "--include-points",
            "--limit",
            "50",
            "--json",
        ])
        .unwrap();
        match q.command {
            Commands::Query {
                bbox,
                layer,
                entity_type,
                block,
                include_points,
                limit,
                ..
            } => {
                assert_eq!(bbox.as_deref(), Some("-100,-200,300,400"));
                assert_eq!(parse_csv_list(&layer), vec!["A-WALL", "A-DOOR"]);
                assert_eq!(parse_csv_list(&entity_type), vec!["LINE", "ARC", "INSERT"]);
                assert_eq!(block.as_deref(), Some("DOOR_1"));
                assert!(include_points);
                assert_eq!(limit, 50);
            }
            _ => panic!("expected Query"),
        }

        let lp = Cli::try_parse_from([
            "maiyulao-cad",
            "loops",
            "a.dwg",
            "--bbox",
            "-50,-50,50,50",
            "--min-area",
            "12.5",
            "--no-vertices",
            "--json",
        ])
        .unwrap();
        match lp.command {
            Commands::Loops {
                bbox,
                min_area,
                no_vertices,
                limit,
                ..
            } => {
                assert_eq!(bbox.as_deref(), Some("-50,-50,50,50"));
                assert!((min_area - 12.5).abs() < 1e-9);
                assert!(no_vertices);
                assert_eq!(limit, 200);
            }
            _ => panic!("expected Loops"),
        }

        let st = Cli::try_parse_from([
            "maiyulao-cad",
            "stats",
            "a.dwg",
            "--instances",
            "--block",
            "VALVE",
            "--layer",
            "P-VALVE",
            "--limit",
            "25",
            "--json",
        ])
        .unwrap();
        match st.command {
            Commands::Stats {
                instances,
                block,
                layer,
                limit,
                ..
            } => {
                assert!(instances);
                assert_eq!(block.as_deref(), Some("VALVE"));
                assert_eq!(layer.as_deref(), Some("P-VALVE"));
                assert_eq!(limit, 25);
            }
            _ => panic!("expected Stats"),
        }

        let b_default = Cli::try_parse_from(["maiyulao-cad", "batch", "in", "-o", "out"]).unwrap();
        match b_default.command {
            Commands::Batch {
                recursive,
                no_recursive,
                ..
            } => assert!(recursive && !no_recursive),
            _ => panic!("expected Batch"),
        }

        let b_no_rec = Cli::try_parse_from([
            "maiyulao-cad",
            "batch",
            "in",
            "-o",
            "out",
            "--no-recursive",
        ])
        .unwrap();
        match b_no_rec.command {
            Commands::Batch {
                recursive,
                no_recursive,
                ..
            } => assert!(!(recursive && !no_recursive)),
            _ => panic!("expected Batch"),
        }

        let cr = Cli::try_parse_from(["maiyulao-cad", "crop", "a.dwg", "-o", "a.jpg"]).unwrap();
        match cr.command {
            Commands::Crop(ref a) => assert_eq!(a.max_kb, 100),
            _ => panic!("expected Crop"),
        }
    }

    #[test]
    fn test_format_inspect_json_preserves_dims_and_safety_flags_with_fields() {
        use _rust_core::{BBoxDict, DimItem, ProbeInfo};
        let out = InspectOutput {
            ok: true,
            doc_id: None,
            probe: ProbeInfo {
                version_code: None,
                tianzheng_suspected: false,
                tianzheng_markers: Vec::new(),
                file_size_bytes: 10,
                skipped_records: 0,
                recovered_errors: 0,
                preserved_auxiliary_records: None,
                unknown_entities: 0,
                extended_entities: 0,
                diag_count: 0,
                invalid_entities: 0,
                invalid_entity_samples: Vec::new(),
                minsert_clamped_count: 0,
                dxf_has_geodata_marker: false,
                ..Default::default()
            },
            active_layout: "Model".to_string(),
            raw_layout: "Model".to_string(),
            layout_selection_reason: "explicit_arg".to_string(),
            ucs_deg: 0.0,
            visible_entities: 1,
            bbox: Some(BBoxDict {
                xmin: 0.0,
                ymin: 0.0,
                xmax: 10.0,
                ymax: 10.0,
                width: 10.0,
                height: 10.0,
            }),
            sheet_bbox: Some(BBoxDict {
                xmin: 0.0,
                ymin: 0.0,
                xmax: 10.0,
                ymax: 10.0,
                width: 10.0,
                height: 10.0,
            }),
            extents_bbox: Some(BBoxDict {
                xmin: 0.0,
                ymin: 0.0,
                xmax: 10.0,
                ymax: 10.0,
                width: 10.0,
                height: 10.0,
            }),
            bbox_outliers_excluded: 0,
            layouts: Vec::new(),
            rich_other_layouts: Vec::new(),
            other_layouts: Vec::new(),
            entity_types: std::collections::BTreeMap::new(),
            layers_counts: std::collections::BTreeMap::new(),
            aci_counts: std::collections::BTreeMap::new(),
            texts: Vec::new(),
            text_rows: Vec::new(),
            vertical_labels: Vec::new(),
            callout_clusters: Vec::new(),
            dims: (0..5)
                .map(|i| DimItem {
                    x: i as f64,
                    y: 0.0,
                    shown: format!("{i}"),
                    override_txt: String::new(),
                    measured_cad: Some(i as f64),
                    layer: "0".to_string(),
                    aci: 7,
                    handle: None,
                    ..Default::default()
                })
                .collect(),
            native_tables: Vec::new(),
            grid_tables: Vec::new(),
            grid_tables_total: 0,
            grid_tables_truncated: false,
            grid_tables_skipped_reason: None,
            design_notes: Vec::new(),
            title_block: None,
            xrefs: Vec::new(),
            has_3d: std::collections::BTreeMap::new(),
            needs_oda_fallback: false,
            oda_fallback_reason: None,
            degraded: false,
            degraded_reasons: Vec::new(),
            degraded_hints: Vec::new(),
            calibrated_scale: None,
            warning_counts: std::collections::BTreeMap::new(),
            warning_samples: std::collections::BTreeMap::new(),
            entity_rows: Vec::new(),
            entity_rows_total: 0,
            geodata: None,
            diagonal_headers: Vec::new(),
            stitched_tables: Vec::new(),
            ole_tables: Vec::new(),
            xref_status: Vec::new(),
            missing_shx_fonts: Vec::new(),
            rebar_font_inferred_by_name: false,
            undecodable_percent_codes: 0,
            unit_mismatch_warning: None,
            depth_truncated_count: 0,
            cycle_refs_count: 0,
            stitched_tokens_total: 0,
            occluded_entities_count: 0,
            paper_layouts_summary: Vec::new(),
            dynamic_fields: Vec::new(),
            layout_rot_rad: 0.0,
            layout_canon_bbox: None,
            layout_canon_grid_bboxes: Vec::new(),
            layout_canon_note_bboxes: Vec::new(),
            layout_canon_tb_bbox: None,
        };

        let val = format_inspect_json(&out, None, Some("bbox"), false, false, 2);
        let ins = &val["inspect"];
        assert_eq!(ins["ok"], true);
        assert!(ins["bbox"].is_object());
        assert_eq!(ins["dims_total"], 5);
        assert_eq!(ins["dims_truncated"], true);
        assert_eq!(ins["texts_total"], 0);
        assert_eq!(ins["texts_truncated"], false);
        assert!(ins.get("probe").is_none());
    }

    #[test]
    fn test_parse_review_note_arg_preserves_commas_and_negatives() {
        let n = parse_review_note_arg("-125.5, 420.25, Check beam depth, verify stirrups").unwrap();
        assert!((n.x + 125.5).abs() < 1e-9);
        assert!((n.y - 420.25).abs() < 1e-9);
        assert_eq!(n.message, "Check beam depth, verify stirrups");
        assert!(parse_review_note_arg("100,200").is_err());
        assert!(parse_review_note_arg("100,200,   ").is_err());
        assert!(parse_review_note_arg("nan,200,msg").is_err());
    }

    #[test]
    fn test_doctor_payload_reports_allocator() {
        let payload = build_doctor_json();
        let expected = if cfg!(not(any(target_os = "android", target_vendor = "win7"))) {
            "mimalloc"
        } else {
            "system"
        };
        assert_eq!(payload["allocator"], expected);
        let doc_schema = schema::build_command_schema("doctor").unwrap();
        let keys = doc_schema["json_output_keys"].as_array().unwrap();
        assert!(keys.iter().any(|k| k == "allocator"));
    }

    #[test]
    fn test_validate_norm4_and_cli_no_rotate_flags() {
        assert!(validate_norm4(0.0, 0.0, 1.0, 1.0).is_ok());
        assert!(validate_norm4(0.25, 0.75, 0.5, 0.25).is_ok());

        let err_range = validate_norm4(-0.1, 0.0, 1.0, 1.0).err();
        assert!(err_range
            .as_ref()
            .is_some_and(|e| e.to_string().contains("--norm expects normalized [0.0..1.0] fractions")));
        assert_eq!(
            err_range.as_ref().map(|e| e.classify().code),
            Some("INVALID_BBOX")
        );
        assert!(validate_norm4(0.0, 0.0, 1.1, 1.0).is_err());
        assert!(validate_norm4(f64::NAN, 0.0, 1.0, 1.0).is_err());
        assert!(validate_norm4(0.5, 0.0, 0.5, 1.0).is_err());
        assert!(validate_norm4(0.0, 0.3, 1.0, 0.3).is_err());

        let q = Cli::try_parse_from(["maiyulao-cad", "query", "a.dwg", "--no-rotate"]);
        assert!(matches!(
            q,
            Ok(Cli {
                command: Commands::Query { no_rotate: true, .. },
                ..
            })
        ));

        let lp = Cli::try_parse_from(["maiyulao-cad", "loops", "a.dwg", "--no-rotate"]);
        assert!(matches!(
            lp,
            Ok(Cli {
                command: Commands::Loops { no_rotate: true, .. },
                ..
            })
        ));

        let ann = Cli::try_parse_from([
            "maiyulao-cad",
            "annotate",
            "a.dwg",
            "-o",
            "out.dxf",
            "--layout",
            "Layout1",
            "--no-rotate",
        ]);
        assert!(matches!(
            ann,
            Ok(Cli {
                command: Commands::Annotate { layout, no_rotate: true, .. },
                ..
            }) if layout == "Layout1"
        ));
    }

    #[test]
    fn test_v9_seven_orthogonal_primitives_and_hidden_aliases() {
        let cmd = Cli::command();
        let mut visible: Vec<&str> = cmd
            .get_subcommands()
            .filter(|sc| !sc.is_hide_set())
            .map(|sc| sc.get_name())
            .collect();
        visible.sort_unstable();
        assert_eq!(
            visible,
            vec![
                "annotate", "audit", "diff", "doctor", "eval", "inspect", "mcp", "measure",
                "query", "render", "schema",
            ]
        );

        let mut hidden: Vec<&str> = cmd
            .get_subcommands()
            .filter(|sc| sc.is_hide_set())
            .map(|sc| sc.get_name())
            .collect();
        hidden.sort_unstable();
        assert_eq!(
            hidden,
            vec![
                "axes",
                "batch",
                "catalog-search",
                "crop",
                "cross-check",
                "frames",
                "health",
                "loops",
                "match-symbol",
                "overlay-check",
                "pdf",
                "pmi",
                "search",
                "stats",
                "svg",
                "tile",
            ]
        );

        // M3 CLI flags parse cleanly on core verbs
        assert!(matches!(
            Cli::try_parse_from([
                "maiyulao-cad", "query", "a.dwg", "--like-bbox", "-10,-20,30,40",
                "--min-score", "0.88", "--allow-scale", "--allow-mirror", "--json",
            ]).unwrap().command,
            Commands::Query { like_bbox: Some(_), allow_scale: true, allow_mirror: true, .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["maiyulao-cad", "diff", "old.dwg", "new.dwg", "--auto-align", "--json"])
                .unwrap().command,
            Commands::Diff { auto_align: true, .. }
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "maiyulao-cad", "render", "site.dwg", "-o", "./tiles", "--tiles",
                "--format", "geojson", "--gcp", "0,0,114.05,22.54", "--gcp", "100,0,114.06,22.54", "--json",
            ]).unwrap().command,
            Commands::Render(ref a) if a.tiles && a.gcp.len() == 2
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "maiyulao-cad", "frames", "multi.dwg", "--export-cad-dir", "./sheets",
                "--cad-format", "dwg", "--json",
            ]).unwrap().command,
            Commands::Frames { export_cad_dir: Some(_), ref cad_format, .. } if cad_format == "dwg"
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "maiyulao-cad", "measure", "a.dwg", "--loops", "--min-area", "15.5",
                "--no-vertices", "--norm", "0.1,0.1,0.9,0.9", "--layer", "A-AREA", "--json",
            ]).unwrap().command,
            Commands::Measure(ref a) if a.loops && a.no_vertices
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "maiyulao-cad", "measure", "a.dwg", "--csv-dir", "./bom",
                "--instances", "--block", "VALVE", "--json",
            ]).unwrap().command,
            Commands::Measure(ref a) if a.instances && a.csv_dir.is_some() && a.block.is_some()
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "maiyulao-cad", "render", "map.dwg", "-o", "./tiles", "--tiles",
                "--min-zoom", "1", "--max-zoom", "3", "--format", "jpg", "--epsg", "3857", "--json",
            ]).unwrap().command,
            Commands::Render(ref a) if a.tiles && a.min_zoom == 1 && a.max_zoom == 3 && a.epsg == Some(3857)
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "maiyulao-cad", "render", "a.dwg", "-o", "out.pdf", "--split-frames",
                "--norm", "0.2,0.2,0.8,0.8", "--layer", "A-WALL", "--json",
            ]).unwrap().command,
            Commands::Render(ref a) if a.split_frames
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "maiyulao-cad", "inspect", "./drawings", "-o", "./cat",
                "--no-recursive", "--max-files", "10", "--json",
            ]).unwrap().command,
            Commands::Inspect(ref a) if a.no_recursive && a.max_files == Some(10) && a.out.is_some()
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "maiyulao-cad", "query", "a.dwg", "--text", "M10|DN100",
                "--regex", "--instances", "--norm", "0.0,0.0,1.0,1.0",
            ]).unwrap().command,
            Commands::Query { text: Some(_), regex: true, instances: true, norm: Some(_), .. }
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "maiyulao-cad", "audit", "a.dwg", "--domain", "aec",
                "--bbox", "-10,-10,100,100", "--layer", "A-DIM", "--json",
            ]).unwrap().command,
            Commands::Audit { domain, .. } if domain == "aec"
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "maiyulao-cad", "diff", "v1.dwg", "v2.dwg", "-o", "redline.pdf", "--theme", "dark",
            ]).unwrap().command,
            Commands::Diff { out: Some(_), theme, .. } if theme == "dark"
        ));
        assert!(matches!(
            Cli::try_parse_from(["maiyulao-cad", "mcp"]).unwrap().command,
            Commands::Mcp {
                profile,
                workspace: None,
                allow_external_output: false
            } if profile == "compiler"
        ));
        assert!(matches!(
            Cli::try_parse_from(["maiyulao-cad", "mcp", "--profile", "core"]).unwrap().command,
            Commands::Mcp {
                profile,
                workspace: None,
                allow_external_output: false
            } if profile == "core"
        ));
        assert!(matches!(
            Cli::try_parse_from(["maiyulao-cad", "mcp", "--profile", "full"]).unwrap().command,
            Commands::Mcp {
                profile,
                workspace: None,
                allow_external_output: false
            } if profile == "full"
        ));
        {
            use clap::CommandFactory;
            let top_cmd = Cli::command();
            let mcp_cmd = top_cmd.find_subcommand("mcp").expect("mcp subcommand");
            let profile_arg = mcp_cmd
                .get_arguments()
                .find(|a| a.get_long() == Some("profile"))
                .expect("mcp --profile argument");
            assert!(profile_arg.is_hide_set(), "mcp --profile must be hidden from public --help");
        }
        assert!(matches!(
            Cli::try_parse_from([
                "maiyulao-cad",
                "mcp",
                "--workspace",
                "./out",
                "--allow-external-output"
            ])
            .unwrap()
            .command,
            Commands::Mcp {
                workspace: Some(_),
                allow_external_output: true,
                ..
            }
        ));
        // Top-level --version --json returns structured build_id JSON
        let vj = format_top_level_version_args(&[
            "maiyulao-cad".to_string(),
            "--version".to_string(),
            "--json".to_string(),
        ])
        .expect("--version --json");
        let parsed: serde_json::Value = serde_json::from_str(&vj).unwrap();
        assert_eq!(parsed["build_id"], BUILD_ID);
        assert_eq!(parsed["src_hash"], BUILD_SRC_HASH);

        // All 11 hidden legacy aliases continue parsing
        for args in [
            vec!["maiyulao-cad", "crop", "a.dwg", "-o", "a.jpg"],
            vec!["maiyulao-cad", "pdf", "a.dwg", "-o", "a.pdf"],
            vec!["maiyulao-cad", "svg", "a.dwg", "-o", "a.svg"],
            vec!["maiyulao-cad", "tile", "a.dwg", "-o", "./tiles"],
            vec!["maiyulao-cad", "search", "a.dwg", "DOOR"],
            vec!["maiyulao-cad", "loops", "a.dwg"],
            vec!["maiyulao-cad", "stats", "a.dwg"],
            vec!["maiyulao-cad", "frames", "a.dwg"],
            vec!["maiyulao-cad", "health", "a.dwg"],
            vec!["maiyulao-cad", "batch", "./in", "-o", "./out"],
            vec!["maiyulao-cad", "catalog-search", "./cat", "TITLE"],
        ] {
            assert!(Cli::try_parse_from(args.clone()).is_ok(), "failed to parse legacy alias: {args:?}");
        }
    }

    #[test]
    fn test_v6_schema_matches_all_clap_core_flags() {
        use clap::CommandFactory;
        let top_cmd = Cli::command();
        let top_schema = schema::build_top_schema();
        let top_text = top_schema.to_string();
        assert!(top_text.contains("--allow-external-xrefs"));
        assert!(top_text.contains("--include-nonplot-layers"));
        assert!(top_text.contains("--allow-lossy-dwg"));
        assert!(top_text.contains("--gap-tol"));
        assert!(top_text.contains("--include-occluded"));

        let clap_globals: HashSet<String> = top_cmd
            .get_arguments()
            .filter(|a| a.is_global_set())
            .filter_map(|a| a.get_long().map(|l| format!("--{l}")))
            .collect();
        let spec_globals: HashSet<String> = top_schema["global_flags"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        assert_eq!(
            clap_globals, spec_globals,
            "Top-level global_flags drift between Clap AST and command_spec!"
        );

        let domain_hidden = ["axes", "cross-check", "overlay-check", "pmi"];
        for sub in top_cmd.get_subcommands() {
            let name = sub.get_name();
            if sub.is_hide_set() && !domain_hidden.contains(&name) {
                continue;
            }
            let sch = schema::build_command_schema(name)
                .unwrap_or_else(|e| panic!("missing schema for subcommand '{name}': {e}"));
            let sch_flags_map: std::collections::HashMap<String, &serde_json::Value> = sch["flags"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|f| f["name"].as_str().map(|s| (s.to_string(), f)))
                .collect();
            let sch_flags: HashSet<String> = sch_flags_map.keys().cloned().collect();
            let mut clap_flags: HashSet<String> = clap_globals.clone();
            for arg in sub.get_arguments() {
                let Some(long_name) = arg.get_long() else {
                    continue;
                };
                if matches!(long_name, "help" | "version" | "allow-external-xrefs") {
                    continue;
                }
                let flag = format!("--{long_name}");
                clap_flags.insert(flag.clone());
                assert!(
                    sch_flags.contains(&flag),
                    "CLI/Schema drift on '{name}': Clap flag '{flag}' missing from command_spec! schema={sch_flags:?}"
                );
                // Short flag & boolean-vs-value type check
                let spec_entry = sch_flags_map[&flag];
                if let Some(sh) = arg.get_short() {
                    let expected_short = format!("-{sh}");
                    assert_eq!(
                        spec_entry.get("short").and_then(|v| v.as_str()),
                        Some(expected_short.as_str()),
                        "Short flag mismatch on '{name} {flag}'"
                    );
                }
                let clap_is_bool = matches!(
                    arg.get_action(),
                    clap::ArgAction::SetTrue | clap::ArgAction::SetFalse | clap::ArgAction::Count
                );
                let spec_is_bool = spec_entry.get("type").and_then(|v| v.as_str()) == Some("bool");
                assert_eq!(
                    clap_is_bool, spec_is_bool,
                    "Bool type mismatch on '{name} {flag}': clap_is_bool={clap_is_bool}, spec={spec_entry}"
                );
                if let Some(enum_arr) = spec_entry.get("enum").and_then(|v| v.as_array()) {
                    let clap_possible: Vec<String> = arg
                        .get_possible_values()
                        .into_iter()
                        .map(|pv| pv.get_name().to_string())
                        .collect();
                    if !clap_possible.is_empty() {
                        let spec_enum: Vec<String> = enum_arr
                            .iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect();
                        for expected_val in &spec_enum {
                            assert!(
                                clap_possible.contains(expected_val),
                                "Enum value '{expected_val}' declared in schema for '{name} {flag}' is rejected by Clap value_parser={clap_possible:?}"
                            );
                        }
                    }
                }
            }
            // Reverse direction: every flag in command_spec MUST exist on the Clap subcommand!
            for sflag in &sch_flags {
                assert!(
                    clap_flags.contains(sflag),
                    "Reverse CLI/Schema drift on '{name}': command_spec flag '{sflag}' does NOT exist on Clap AST! clap={clap_flags:?}"
                );
            }
            // Positional argument bidirectional check
            let clap_pos: HashSet<String> = sub
                .get_positionals()
                .map(|a| a.get_id().as_str().to_string())
                .collect();
            let spec_pos: HashSet<String> = sch["args"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|a| a["name"].as_str().map(String::from))
                .collect();
            assert_eq!(
                clap_pos.len(),
                spec_pos.len(),
                "Positional count mismatch on '{name}': clap={clap_pos:?}, spec={spec_pos:?}"
            );
        }
    }

    #[test]
    fn test_clap_ast_matches_command_spec_1_to_1() {
        use clap::CommandFactory;
        let top_cmd = Cli::command();
        // Verify all 7 core verbs + 3 meta commands + 16 legacy aliases are registered in command_spec
        for sub in top_cmd.get_subcommands() {
            let name = sub.get_name();
            let spec = cad_plugin_api::find_command_spec(name)
                .unwrap_or_else(|| panic!("Clap subcommand '{name}' missing from cad_plugin_api::COMMAND_SPECS"));
            assert_eq!(spec.name, name);
        }
        // Verify MCP <-> CLI parity self-check from cad-plugin-api
        cad_plugin_api::verify_cli_mcp_flag_parity().expect("cad_plugin_api CLI<->MCP parity must pass");
    }

    #[test]
    fn budget_tokens_help_says_agent_fields_are_not_counted() {
        // The --help text and the schema/tools/list description are written separately and must
        // both say that the agent fields attached after pruning fall outside the budget.
        const PHRASE: &str = "doc_id and degraded_hints are added after pruning and are not counted";
        let cmd = Cli::command();
        let inspect = cmd.find_subcommand("inspect").expect("inspect subcommand");
        let arg = inspect
            .get_arguments()
            .find(|a| a.get_id() == "budget_tokens")
            .expect("budget_tokens argument");
        let help = arg.get_help().expect("budget_tokens help").to_string();
        assert!(help.contains(PHRASE), "--help: {help}");
        let spec = cad_plugin_api::find_command_spec("inspect").expect("inspect command spec");
        let description = spec
            .args
            .iter()
            .find(|a| a.name == "budget_tokens")
            .expect("budget_tokens arg spec")
            .description;
        assert!(description.contains(PHRASE), "spec: {description}");
    }

    struct FailingWriter {
        kind: std::io::ErrorKind,
        fail_after_bytes: usize,
        written: usize,
    }

    impl FailingWriter {
        fn new(kind: std::io::ErrorKind, fail_after_bytes: usize) -> Self {
            Self {
                kind,
                fail_after_bytes,
                written: 0,
            }
        }
    }

    impl Write for FailingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.written >= self.fail_after_bytes {
                return Err(std::io::Error::new(self.kind, "simulated write failure"));
            }
            let take = buf.len().min(self.fail_after_bytes - self.written);
            self.written += take;
            Ok(take)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            if self.written >= self.fail_after_bytes {
                return Err(std::io::Error::new(self.kind, "simulated flush failure"));
            }
            Ok(())
        }
    }

    #[test]
    fn test_write_json_to_ignores_broken_pipe_and_propagates_other_io_errors() {
        let large_payload = json!({
            "ok": true,
            "items": (0..800).map(|i| format!("entity-{i:04}")).collect::<Vec<_>>(),
        });
        let small_payload = json!({ "ok": true });
        for payload in [&small_payload, &large_payload] {
            for pretty in [true, false] {
                assert!(
                    write_json_to(
                        FailingWriter::new(std::io::ErrorKind::BrokenPipe, 0),
                        payload,
                        pretty
                    )
                    .is_ok(),
                    "immediate BrokenPipe should return Ok(()) (pretty={pretty})"
                );
                assert!(
                    write_json_to(
                        FailingWriter::new(std::io::ErrorKind::BrokenPipe, 32),
                        payload,
                        pretty
                    )
                    .is_ok(),
                    "mid-stream BrokenPipe should return Ok(()) (pretty={pretty})"
                );
                assert!(
                    write_json_to(
                        FailingWriter::new(std::io::ErrorKind::PermissionDenied, 0),
                        payload,
                        pretty
                    )
                    .is_err(),
                    "non-BrokenPipe IO error must propagate (pretty={pretty})"
                );
            }
        }
        assert!(write_bytes_to(FailingWriter::new(std::io::ErrorKind::BrokenPipe, 0), b"hello").is_ok());
        assert!(write_bytes_to(FailingWriter::new(std::io::ErrorKind::PermissionDenied, 0), b"hello").is_err());
    }
}
