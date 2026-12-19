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

use _rust_core::cli_schema as schema;
use _rust_core::doc_identity::attach_agent_fields;
use _rust_core::project_audit::ProjectAuditOptions;
use _rust_core::domains::{
    attach_axis_locations_to_json, attach_axis_locations_with_grid,
    enrich_audit_json_with_domain_filtered_returning_grid,
};

use _rust_core::batch_frames::{
    batch_catalog_rs, detect_frames_rs,
    export_frames_unified_with_cad_rs, search_catalog_rs, search_dir_or_catalog_rs,
    split_frames_export_rs, split_frames_export_with_shx_rs, FramesOutput,
};
use _rust_core::health_annotate::{audit_with_health, ReviewAnnotation};
use _rust_core::mcp_stdio::{run_mcp_stdio_with_config, validate_workspace_arg, McpServerConfig};
use _rust_core::pdf_export::export_pdf_options;
use _rust_core::render::{
    compute_robust_bbox_for_doc, load_font_bytes, render_file_ex, render_file_with_labels,
    RenderOutcome,
};
use _rust_core::scene_ir::{
    clear_scene_cache, extract_closed_loops_rs_with_all_opts,
    query_layouts_paged, QueryPage,
};
use _rust_core::svg_labels::export_svg_with_font;
use _rust_core::symbol_match::match_symbol_file_paged_rs;
use _rust_core::tiles::{generate_tiles_with_opts_and_layers_rs, parse_gcp_arg, GcpPoint};
use _rust_core::v7_bridge::{self, finalize_measure_json};
use _rust_core::{
    attach_frames_to_inspect_obj, build_layer_states, clear_cad_doc_cache, format_inspect_obj_value,
    inspect_for_output, list_target_layouts_for_all_file,
    load_cad_doc_cached, load_cad_doc_cached_with_hit, maybe_trim_heap,
    resolve_measure_layout_with_reason, search_file_rs_filtered_paged, stats_impl_with_all_opts,
    InspectOutput, BUILD_GIT_HEAD, BUILD_ID, BUILD_SRC_HASH, CORE_VERSION,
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

/// Compute the planned Rayon thread count without spawning any OS threads.
fn planned_rayon_threads() -> usize {
    if let Ok(raw) = std::env::var("RAYON_NUM_THREADS") {
        if let Ok(n) = raw.trim().parse::<usize>() {
            if n > 0 {
                return n;
            }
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

    let build_with = |stack: Option<usize>, force_single: bool| {
        let mut builder = rayon::ThreadPoolBuilder::new()
            .thread_name(|i| format!("cadpeek-rayon-{i}"));
        if let Some(sz) = stack {
            builder = builder.stack_size(sz);
        }
        if force_single {
            builder = builder.num_threads(1);
        } else if std::env::var_os("RAYON_NUM_THREADS").is_none() {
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
        "explicit" => std::env::var_os("RAYON_NUM_THREADS").is_some());
    Ok(())
}
use serde::Serialize;
use serde_json::{json, Value};
#[cfg(test)]
use std::collections::HashSet;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::ExitCode;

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
       maiyulao-cad mcp   # pure-Rust stdio MCP server (7 core tools by default; --profile full for 15 legacy)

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
    #[arg(long, conflicts_with_all = ["instances","loops","line_faces","mixed_faces","layer","block","bbox","norm","unit","scale","csv_dir"])]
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
    /// Report LINE-only faces before gap repair, hole deduction and area filters. Use --loops for details.
    #[arg(long, requires = "json", conflicts_with = "instances")]
    line_faces: bool,
    /// Compare current and source-curve faces per local partition. Does not affect quantities.
    #[arg(long, requires = "json", conflicts_with = "instances")]
    mixed_faces: bool,
    /// Skip area solving. Return grouped blocks or Model lengths for one layout.
    #[arg(long, value_parser = ["blocks", "lengths"], conflicts_with_all = [
        "source", "loops", "instances", "line_faces", "mixed_faces", "csv_dir", "gap_tol", "block",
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
  { ok, version, build_id, git_head, src_hash, runtime, rayon_threads, allocator, python_required, oda_required, engines, cjk_font_detected, identity_fastpath, cache_budgets, xref_policy, mcp, ablation }")]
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
    /// Start native pure-Rust JSON-RPC 2.0 stdio MCP Server (7 core tools by default; --profile full for 15 legacy tools)
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad mcp
  maiyulao-cad mcp --profile full
AI AGENT NOTES:
  Speaks newline-delimited JSON-RPC 2.0 or Content-Length LSP framing over stdin/stdout
  (protocolVersion 2024-11-05). Default `core` profile exposes 7 orthogonal tools:
  cad_inspect, cad_query, cad_measure, cad_render, cad_audit, cad_diff, cad_annotate.
  All 15 legacy tool names remain callable regardless of profile.")]
    Mcp {
        /// MCP tool exposure profile: core | full | aec | mcad | extended
        #[arg(long, default_value = "core", value_parser = ["core", "full", "aec", "mcad", "extended"])]
        profile: String,
        /// Optional workspace root directory permitted for MCP disk output paths
        #[arg(long)]
        workspace: Option<String>,
        /// Allow MCP tools to write output files outside input drawing directory, --workspace, and server startup working directory
        #[arg(long)]
        allow_external_output: bool,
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
AI AGENT NOTES:
  * --create takes JSON, see maiyulao-cad schema annotate for drawing_schema. The output must be new.
  * Supports both .dxf and .dwg output paths (via DxfWriter / DwgWriter).
  * Strictly refuses to overwrite the input CAD file (must specify a distinct -o .dxf/.dwg path).
  * --note is repeatable; parses the first 2 commas (`x,y,message`) so messages can contain commas.
  * --include-audit automatically adds overridden dimension anomalies from `audit`.")]
    Annotate {
        /// Path to source .dwg or .dxf file
        file: Option<String>,
        /// Create an editable Model drawing from JSON (units, layers, blocks, entities). Use - for stdin.
        #[arg(long, conflicts_with_all = ["file", "note", "notes_json", "include_audit", "layer", "layout", "no_rotate", "allow_lossy_dwg", "strict_lossless", "context", "save_context"])]
        create: Option<String>,
        /// Apply a JSON transaction to Model entities. Use - for stdin. See schema annotate.
        #[arg(long, requires = "file", conflicts_with_all = ["create", "note", "notes_json", "include_audit", "layer", "layout", "no_rotate", "allow_lossy_dwg", "strict_lossless", "context", "save_context"])]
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
        /// Explicitly allow lossy DWG version upgrade or stripping non-encodable custom records when writing .dwg
        #[arg(long)]
        allow_lossy_dwg: bool,
        /// Refuse publishing output (.dxf or .dwg) if readback detects any metadata, XDATA, handle, custom-record, or version loss
        #[arg(long)]
        strict_lossless: bool,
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

fn parse_bbox4(s: &str) -> Result<(f64, f64, f64, f64), String> {
    let parts: Vec<&str> = s.split(',').map(|x| x.trim()).collect();
    if parts.len() != 4 {
        return Err(format!("Expected 4 comma-separated numbers, got: '{s}'"));
    }
    let x0: f64 = parts[0].parse().map_err(|_| format!("Invalid float: {}", parts[0]))?;
    let y0: f64 = parts[1].parse().map_err(|_| format!("Invalid float: {}", parts[1]))?;
    let x1: f64 = parts[2].parse().map_err(|_| format!("Invalid float: {}", parts[2]))?;
    let y1: f64 = parts[3].parse().map_err(|_| format!("Invalid float: {}", parts[3]))?;
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return Err("BBox coordinates must be finite".to_string());
    }
    Ok((x0, y0, x1, y1))
}

fn validate_norm4(u0: f64, v0: f64, u1: f64, v1: f64) -> Result<(), String> {
    if !(u0.is_finite() && v0.is_finite() && u1.is_finite() && v1.is_finite())
        || !(0.0..=1.0).contains(&u0)
        || !(0.0..=1.0).contains(&v0)
        || !(0.0..=1.0).contains(&u1)
        || !(0.0..=1.0).contains(&v1)
    {
        return Err(format!(
            "InvalidBBox: --norm expects normalized [0.0..1.0] fractions, got ({u0}, {v0}, {u1}, {v1})"
        ));
    }
    if u0 == u1 || v0 == v1 {
        return Err(format!(
            "InvalidBBox: --norm expects non-degenerate [0.0..1.0] bounds with u0 != u1 and v0 != v1, got ({u0}, {v0}, {u1}, {v1})"
        ));
    }
    Ok(())
}

fn resolve_bbox_or_norm(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    bbox: Option<&str>,
    norm: Option<&str>,
) -> Result<Option<(f64, f64, f64, f64)>, String> {
    resolve_bbox_or_norm_opts(file, layout, auto_rotate, bbox, norm, false)
}

fn resolve_effective_measure_layout(file: &str, layout: &str) -> Result<String, String> {
    if !layout.is_empty() && !layout.eq_ignore_ascii_case("auto") {
        return Ok(layout.to_string());
    }
    let cached = load_cad_doc_cached(file)?;
    let layer_states = build_layer_states(&cached.doc);
    let (eff, _, _) = resolve_measure_layout_with_reason(&cached.doc, layout, &layer_states)?;
    Ok(eff)
}

fn resolve_bbox_or_norm_opts(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    bbox: Option<&str>,
    norm: Option<&str>,
    full_norm_unbounded: bool,
) -> Result<Option<(f64, f64, f64, f64)>, String> {
    if let Some(b) = bbox {
        Ok(Some(parse_bbox4(b)?))
    } else if let Some(n) = norm {
        let (u0, v0, u1, v1) = parse_bbox4(n)?;
        validate_norm4(u0, v0, u1, v1)?;
        if full_norm_unbounded
            && u0.min(u1) <= 0.0
            && v0.min(v1) <= 0.0
            && u0.max(u1) >= 1.0
            && v0.max(v1) >= 1.0
        {
            return Ok(None);
        }
        let cached = load_cad_doc_cached(file)?;
        let (xmin, ymin, xmax, ymax) =
            compute_robust_bbox_for_doc(&cached.doc, Path::new(file), layout, auto_rotate)?;
        Ok(Some(_rust_core::render::overview_window((xmin,ymin,xmax,ymax), [u0,v0,u1,v1])))
    } else {
        Ok(None)
    }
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

fn format_inspect_json(
    res: &InspectOutput,
    preview_out: Option<&RenderOutcome>,
    fields: Option<&str>,
    full: bool,
    include_entities: bool,
    max_texts: usize,
) -> Value {
    let val = format_inspect_obj_value(res, fields, full, max_texts, include_entities);
    json!({
        "inspect": val,
        "preview": preview_out,
    })
}

#[allow(clippy::too_many_arguments)]
fn inspect_all_layouts_payload(
    file: &str,
    cached: &_rust_core::CachedCadDoc,
    preview_out: Option<&RenderOutcome>,
    fields: Option<&str>,
    full: bool,
    include_entities: bool,
    include_occluded: bool,
    max_texts: usize,
    no_rotate: bool,
) -> Result<(InspectOutput, Value), String> {
    let layout_names = _rust_core::list_target_layouts_for_all(&cached.doc, &build_layer_states(&cached.doc));
    let mut primary_res: Option<InspectOutput> = None;
    let mut layouts_inspected: Vec<Value> = Vec::with_capacity(layout_names.len());
    for lay in &layout_names {
        let (res, frames) = _rust_core::inspect_for_output_scoped(
            file, cached, lay, !no_rotate, include_occluded, fields, include_entities, false,
        )?;
        let mut obj_val =
            format_inspect_obj_value(&res, fields, full, max_texts, include_entities);
        if let (Some(fr), Some(m)) = (frames.as_ref(), obj_val.as_object_mut()) {
            attach_frames_to_inspect_obj(m, fr);
        }
        if primary_res.is_none() {
            primary_res = Some(res);
        }
        layouts_inspected.push(obj_val);
    }
    let res0 = primary_res.ok_or_else(|| "EmptyFile: no inspectable layouts found".to_string())?;
    let top_obj = json!({
        "ok": true,
        "multi_layout": true,
        "active_layout": "all",
        "layout_count": layouts_inspected.len(),
        "layouts_inspected": layouts_inspected,
    });
    Ok((
        res0,
        json!({
            "inspect": top_obj,
            "preview": preview_out,
        }),
    ))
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

fn print_json_pretty<T: serde::Serialize>(val: &T) -> Result<(), String> {
    let stdout = std::io::stdout();
    let mut writer = BufWriter::new(stdout.lock());
    serde_json::to_writer_pretty(&mut writer, val).map_err(|e| format!("json serialize: {e}"))?;
    writeln!(&mut writer).map_err(|e| format!("json write newline: {e}"))?;
    writer.flush().map_err(|e| format!("json flush: {e}"))
}

fn print_json_compact<T: serde::Serialize>(val: &T) -> Result<(), String> {
    let stdout = std::io::stdout();
    let mut writer = BufWriter::new(stdout.lock());
    serde_json::to_writer(&mut writer, val).map_err(|e| format!("json serialize: {e}"))?;
    writeln!(&mut writer).map_err(|e| format!("json write newline: {e}"))?;
    writer.flush().map_err(|e| format!("json flush: {e}"))
}

fn print_inspect_full_streaming(
    res: &InspectOutput,
    preview_out: Option<&RenderOutcome>,
    frames_out: Option<&FramesOutput>,
    extra_inner: serde_json::Map<String, Value>,
) -> Result<(), String> {
    #[derive(Serialize)]
    struct FramesSection {
        frame_count: usize,
        total_frames_detected: usize,
        frames_truncated: bool,
        frames: Value,
    }

    #[derive(Serialize)]
    struct InspectFullInner<'a> {
        #[serde(flatten)]
        base: &'a InspectOutput,
        summary_mode: bool,
        texts_total: usize,
        texts_truncated: bool,
        dims_total: usize,
        dims_truncated: bool,
        callout_clusters_total: usize,
        callout_clusters_truncated: bool,
        entity_rows_total: usize,
        entity_rows_omitted: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        multi_frame: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        frames: Option<FramesSection>,
        #[serde(skip_serializing_if = "Option::is_none")]
        sub_views: Option<Value>,
        #[serde(flatten)]
        extra: serde_json::Map<String, Value>,
    }

    // Typed streaming output cannot go through attach_agent_fields: the inner doc_id comes
    // from the InspectOutput field and the envelope mirrors it first, as attach places it.
    #[derive(Serialize)]
    struct InspectFullEnvelope<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        doc_id: Option<&'a str>,
        inspect: InspectFullInner<'a>,
        preview: Option<&'a RenderOutcome>,
        #[serde(skip_serializing_if = "Option::is_none")]
        elicitation: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        context_applied: Option<Value>,
    }

    let top_elicitation = extra_inner.get("elicitation").cloned();
    let top_context_applied = extra_inner.get("context_applied").cloned();
    let inner = InspectFullInner {
        base: res,
        summary_mode: false,
        texts_total: res.texts.len(),
        texts_truncated: false,
        dims_total: res.dims.len(),
        dims_truncated: false,
        callout_clusters_total: res.callout_clusters.len(),
        callout_clusters_truncated: false,
        entity_rows_total: res.entity_rows_total,
        entity_rows_omitted: true,
        multi_frame: frames_out.map(|fr| fr.frame_count > 1),
        frames: frames_out.map(|fr| FramesSection {
            frame_count: fr.frame_count,
            total_frames_detected: fr.total_frames_detected,
            frames_truncated: fr.frames_truncated,
            frames: serde_json::to_value(&fr.frames).unwrap_or(Value::Null),
        }),
        sub_views: frames_out
            .filter(|fr| !fr.sub_views.is_empty())
            .and_then(|fr| serde_json::to_value(&fr.sub_views).ok()),
        extra: extra_inner,
    };
    let env = InspectFullEnvelope {
        doc_id: res.doc_id.as_deref(),
        inspect: inner,
        preview: preview_out,
        elicitation: top_elicitation,
        context_applied: top_context_applied,
    };
    print_json_pretty(&env)
}

/// Write `snapshot_version` and the query enrichment; returns this request's `doc_id`
/// (`None` for a directory). The cursor check reuses the identity the request recorded
/// while loading the scene.
fn finalize_query_json(
    val: &mut Value,
    file: &str,
    instances: bool,
    source_file: Option<&Path>,
    pack: &cad_plugin_api::RulePack,
    expected: Option<&str>,
) -> Result<Option<String>, String> {
    if Path::new(file).is_dir() {
        return Ok(None);
    }
    let doc_id = _rust_core::verify_request_snapshot_version(Path::new(file), expected)?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("snapshot_version".into(), json!(doc_id));
    }
    if let Some(qe) = _rust_core::scene_ir::peek_cached_query_enrich_for_file(file) {
        v7_bridge::enrich_query_response_from_cache(val, &qe, instances, source_file, pack);
    } else if let Ok(cached) = load_cad_doc_cached(file) {
        v7_bridge::enrich_response(val, VerbKind::Query, &cached.doc, instances, source_file, pack);
    }
    Ok(Some(doc_id))
}

// Enrich the summary as before, but stream the original rows at the existing
// key position. Neither the JSON tree nor the context snapshot owns the rows.
struct ResponseRows<'a, T> {
    summary: &'a serde_json::Map<String, Value>,
    field: &'static str,
    rows: &'a [T],
}

impl<T: serde::Serialize> serde::Serialize for ResponseRows<'_, T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.summary.len()))?;
        for (key, value) in self.summary {
            if key == self.field || (self.field == "entities" && key == "hits") {
                map.serialize_entry(key, self.rows)?;
            } else {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

#[allow(clippy::too_many_arguments)]
fn print_query_page<T: serde::Serialize>(
    metadata: &impl serde::Serialize,
    rows: &[T],
    field: &'static str,
    pattern: Option<&str>,
    axes: Option<(&str, bool)>,
    block_defs: Option<Vec<Value>>,
    file: &str,
    source_file: Option<&Path>,
    pack: &cad_plugin_api::RulePack,
    expected: Option<&str>,
) -> Result<(), String> {
    let mut val = serde_json::to_value(metadata).map_err(|e| e.to_string())?;
    if let Some(blocks) = block_defs {
        if let Some(obj) = val.as_object_mut() {
            obj.insert("blocks".into(), Value::Array(blocks));
        }
    }
    if let Some(pattern) = pattern {
        val["query"] = json!(pattern);
        val["hit_count"] = val["total"].clone();
        val["returned_hits"] = val["returned"].clone();
        val["hits"] = json!([]);
    }
    // Axis annotations mutate individual rows. Preserve the original hits
    // alias before annotating the entities in this mode.
    if let Some((layout, rotate)) = axes {
        val[field] = serde_json::to_value(rows).map_err(|e| e.to_string())?;
        if pattern.is_some() {
            val["hits"] = val[field].clone();
        }
        attach_axis_locations_to_json(&mut val, file, layout, rotate)?;
    }
    let doc_id = finalize_query_json(&mut val, file, field == "instances", source_file, pack, expected)?;
    attach_agent_fields(&mut val, doc_id.as_deref());
    if axes.is_some() {
        return print_json_pretty(&val);
    }
    let summary = val.as_object().ok_or("missing query summary")?;
    print_json_pretty(&ResponseRows { summary, field, rows })
}

fn finalize_render_json(
    val: &mut Value,
    file: &str,
    v7_ctx: Option<(Option<&Path>, &cad_plugin_api::RulePack, bool)>,
) -> Result<(), String> {
    let Some((source_file, pack, save_context)) = v7_ctx else {
        attach_agent_fields(val, _rust_core::request_doc_id_or_derive(file).as_deref());
        return Ok(());
    };
    let saved_path = if save_context {
        Some(v7_bridge::persist_rule_pack_context(Path::new(file), pack)?)
    } else {
        None
    };
    let eff_source = saved_path.as_deref().or(source_file);
    if let Ok(cached) = load_cad_doc_cached(file) {
        v7_bridge::enrich_response(val, VerbKind::Render, &cached.doc, false, eff_source, pack);
    }
    attach_agent_fields(val, _rust_core::request_doc_id_or_derive(file).as_deref());
    Ok(())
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
    }
    obj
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

#[allow(clippy::too_many_arguments)]
fn execute_stats_cmd(
    file: &str,
    layout: &str,
    no_rotate: bool,
    layer: Option<&str>,
    bb: Option<(f64, f64, f64, f64)>,
    unit: Option<&str>,
    scale: Option<f64>,
    csv_dir: Option<&str>,
    include_nonplot_layers: bool,
    gap_tol: Option<f64>,
    include_occluded: bool,
    json: bool,
) -> Result<(), String> {
    let res = stats_impl_with_all_opts(
        file,
        layout,
        !no_rotate,
        layer,
        bb,
        unit,
        scale,
        include_nonplot_layers,
        gap_tol,
        include_occluded,
    )?;
    if let Some(dir) = csv_dir {
        _rust_core::batch_frames::write_stats_csv(Path::new(dir), &res)?;
    }
    if json {
        print_json_pretty(&res)?;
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

#[allow(clippy::too_many_arguments)]
fn execute_loops_cmd(
    file: &str,
    layout: &str,
    no_rotate: bool,
    layers: &[String],
    bb: Option<[f64; 4]>,
    min_area: f64,
    no_vertices: bool,
    limit: usize,
    unit: Option<&str>,
    scale: Option<f64>,
    include_nonplot_layers: bool,
    gap_tol: Option<f64>,
    include_occluded: bool,
    json: bool,
) -> Result<(), String> {
    let res = extract_closed_loops_rs_with_all_opts(
        file,
        layout,
        !no_rotate,
        layers,
        bb,
        min_area,
        !no_vertices,
        limit,
        unit,
        scale,
        include_nonplot_layers,
        gap_tol,
        include_occluded,
    )?;
    if json {
        print_json_pretty(&res)?;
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

#[allow(clippy::too_many_arguments)]
fn execute_crop_cmd(
    file: &str,
    out: &str,
    bbox: Option<&str>,
    norm: Option<&str>,
    layout: &str,
    no_rotate: bool,
    theme: &str,
    max_px: u32,
    max_kb: usize,
    ctb: Option<&str>,
    grid: bool,
    font: Option<&str>,
    split_frames: bool,
    shx_dir: Option<&str>,
    labels_json: Option<&str>,
    layers: Option<&[String]>,
    json: bool,
    v7_ctx: Option<(Option<&Path>, &cad_plugin_api::RulePack, bool)>,
) -> Result<(), String> {
    if split_frames {
        let res = split_frames_export_with_shx_rs(
            file,
            out,
            layout,
            !no_rotate,
            theme,
            max_px,
            max_kb,
            false,
            ctb,
            font,
            grid,
            shx_dir,
        )?;
        if json {
            let mut val = serde_json::to_value(&res)
                .map_err(|e| format!("Failed serializing split-frames result: {e}"))?;
            finalize_render_json(&mut val, file, v7_ctx)?;
            print_json_pretty(&val)?;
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
        return Ok(());
    }
    let resolved_bbox = resolve_bbox_or_norm(file, layout, !no_rotate, bbox, norm)?;
    let (res, labels_out) = render_file_with_labels(
        file,
        out,
        layout,
        !no_rotate,
        theme,
        resolved_bbox,
        max_px,
        max_kb,
        font,
        ctb,
        grid,
        &[],
        shx_dir,
        layers,
        labels_json,
    )?;
    if json {
        let mut val = serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing crop result: {e}"))?;
        if let Some(ref lo) = labels_out {
            if let Some(obj) = val.as_object_mut() {
                obj.insert(
                    "labels_json".into(),
                    json!({
                        "out_json_path": lo.out_json_path,
                        "label_count": lo.label_count,
                        "image_width": lo.image_width,
                        "image_height": lo.image_height,
                    }),
                );
            }
        }
        finalize_render_json(&mut val, file, v7_ctx)?;
        print_json_pretty(&val)?;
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
            println!("Labels JSON  : {} ({} labels)", lo.out_json_path, lo.label_count);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn execute_pdf_cmd(
    file: &str,
    out: &str,
    layout: &str,
    no_rotate: bool,
    theme: &str,
    bbox: Option<&str>,
    norm: Option<&str>,
    ctb: Option<&str>,
    grid: bool,
    font: Option<&str>,
    split_frames: bool,
    layers: Option<&[String]>,
    plot: bool,
    stb_layers: Option<&str>,
    json: bool,
    v7_ctx: Option<(Option<&Path>, &cad_plugin_api::RulePack, bool)>,
) -> Result<(), String> {
    if split_frames {
        let res = split_frames_export_rs(
            file, out, layout, !no_rotate, theme, 1200, 150, true, ctb, font, grid,
        )?;
        if json {
            let mut val = serde_json::to_value(&res)
                .map_err(|e| format!("Failed serializing split-frames PDF: {e}"))?;
            finalize_render_json(&mut val, file, v7_ctx)?;
            print_json_pretty(&val)?;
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
        return Ok(());
    }
    let bb = resolve_bbox_or_norm(file, layout, !no_rotate, bbox, norm)?;
    let res = export_pdf_options(
        file, out, layout, !no_rotate, theme, bb, font, ctb, grid, layers, plot, stb_layers,
    )?;
    if json {
        let mut val = serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing PDF result: {e}"))?;
        finalize_render_json(&mut val, file, v7_ctx)?;
        print_json_pretty(&val)?;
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
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn execute_svg_cmd(
    file: &str,
    out: &str,
    bbox: Option<&str>,
    norm: Option<&str>,
    layout: &str,
    no_rotate: bool,
    theme: &str,
    max_px: u32,
    ctb: Option<&str>,
    font: Option<&str>,
    layers: Option<&[String]>,
    json: bool,
    v7_ctx: Option<(Option<&Path>, &cad_plugin_api::RulePack, bool)>,
) -> Result<(), String> {
    let resolved_bbox = resolve_bbox_or_norm(file, layout, !no_rotate, bbox, norm)?;
    let res = export_svg_with_font(
        file,
        out,
        layout,
        !no_rotate,
        theme,
        resolved_bbox,
        max_px,
        ctb,
        layers,
        font,
    )?;
    if json {
        let mut val = serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing SVG result: {e}"))?;
        finalize_render_json(&mut val, file, v7_ctx)?;
        print_json_pretty(&val)?;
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

#[allow(clippy::too_many_arguments)]
fn execute_match_symbol_cmd(
    file: &str,
    sample_bbox_str: &str,
    layout: &str,
    no_rotate: bool,
    layers: &[String],
    min_score: f64,
    allow_scale: bool,
    allow_mirror: bool,
    offset: usize,
    limit: usize,
    json: bool,
) -> Result<(), String> {
    let (x0, y0, x1, y1) = parse_bbox4(sample_bbox_str)?;
    let res = match_symbol_file_paged_rs(
        file,
        [x0, y0, x1, y1],
        layout,
        !no_rotate,
        min_score,
        allow_scale,
        allow_mirror,
        layers,
        offset,
        limit,
    )?
    .outcome;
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

#[allow(clippy::too_many_arguments)]
fn execute_tile_cmd(
    file: &str,
    out: &str,
    layout: &str,
    no_rotate: bool,
    theme: &str,
    min_zoom: u32,
    max_zoom: u32,
    tile_size: u32,
    format: &str,
    epsg: Option<u32>,
    gcp_args: &[String],
    ctb: Option<&str>,
    font: Option<&str>,
    shx_dir: Option<&str>,
    layers: Option<&[String]>,
    json: bool,
    v7_ctx: Option<(Option<&Path>, &cad_plugin_api::RulePack, bool)>,
) -> Result<(), String> {
    let mut gcps: Vec<GcpPoint> = Vec::with_capacity(gcp_args.len());
    for raw in gcp_args {
        gcps.push(parse_gcp_arg(raw)?);
    }
    let res = generate_tiles_with_opts_and_layers_rs(
        file,
        out,
        layout,
        !no_rotate,
        theme,
        min_zoom,
        max_zoom,
        tile_size,
        format,
        epsg,
        font,
        ctb,
        shx_dir,
        &gcps,
        layers,
    )?;
    if json {
        let mut val = serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing tile result: {e}"))?;
        finalize_render_json(&mut val, file, v7_ctx)?;
        print_json_pretty(&val)?;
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

fn run() -> Result<(), String> {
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
                    Ok(s) => println!("{s}"),
                    Err(_) => println!(
                        "{{\"ok\":false,\"error_code\":\"INVALID_ARGS\",\"message\":\"Invalid CLI arguments\",\"hint\":\"Run `maiyulao-cad --help` for usage.\"}}"
                    ),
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
    if !matches!(cli.command, Commands::Doctor { .. } | Commands::Schema { .. }) {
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
            }
        }
        Commands::Inspect(args) => _rust_core::with_request_snapshot(&args.file.clone(), || -> Result<(), String> {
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
            let (source_file, pack) =
                v7_bridge::resolve_rule_pack_readonly(Path::new(&file), context.as_deref())?;
            let _rule_pack_guard = v7_bridge::enter_active_rule_pack(&pack);
            if v7_bridge::is_dst_path(Path::new(&file)) {
                let mut val = v7_bridge::inspect_dst_path(Path::new(&file))?;
                if let Some(ctx_v) =
                    v7_bridge::build_context_applied_json(source_file.as_deref(), &pack)
                {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("context_applied".into(), ctx_v);
                    }
                }
                v7_bridge::finalize_saved_context_in_json(
                    Path::new(&file),
                    &pack,
                    save_context,
                    Some(&mut val),
                )?;
                if json {
                    attach_agent_fields(&mut val, None);
                    print_json_pretty(&val)?;
                } else {
                    let sheets_n = val
                        .pointer("/project_graph/sheets")
                        .and_then(Value::as_array)
                        .map(|a| a.len())
                        .unwrap_or(0);
                    println!("Sheet Set (.dst): {} (sheets={})", file, sheets_n);
                }
            } else if Path::new(&file).is_dir() {
                let effective_recursive = recursive && !no_recursive;
                let default_out = Path::new(&file)
                    .join(".cadpeek_catalog")
                    .to_string_lossy()
                    .into_owned();
                let out_dir = out.as_deref().unwrap_or(&default_out);
                if json {
                    let t0 = std::time::Instant::now();
                    let mut res = _rust_core::batch_frames::inspect_directory_rs(
                        &file,
                        out_dir,
                        effective_recursive,
                        &layout,
                        !no_rotate,
                        max_files,
                    )?;
                    res.elapsed_ms = Some(t0.elapsed().as_millis() as u64);
                    let mut val = serde_json::to_value(&res)
                        .map_err(|e| format!("Failed serializing batch catalog: {e}"))?;
                    if let Some(ctx_v) =
                        v7_bridge::build_context_applied_json(source_file.as_deref(), &pack)
                    {
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("context_applied".into(), ctx_v);
                        }
                    }
                    v7_bridge::finalize_saved_context_in_json(
                        Path::new(&file),
                        &pack,
                        save_context,
                        Some(&mut val),
                    )?;
                    attach_agent_fields(&mut val, None);
                    print_json_pretty(&val)?;
                } else {
                    execute_batch_cmd(
                        &file,
                        out_dir,
                        effective_recursive,
                        &layout,
                        no_rotate,
                        max_files,
                        false,
                    )?;
                    v7_bridge::finalize_saved_context_in_json(
                        Path::new(&file),
                        &pack,
                        save_context,
                        None,
                    )?;
                }
            } else if layout.eq_ignore_ascii_case("all") {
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
                let (res, mut val) = inspect_all_layouts_payload(
                    &file,
                    &cached,
                    preview_out.as_ref(),
                    fields.as_deref(),
                    full,
                    include_entities,
                    include_occluded,
                    max_texts,
                    no_rotate,
                )?;
                let fields_set = v7_bridge::parse_fields_set(fields.as_deref());
                if json {
                    {
                        let snap = v7_bridge::summary_inputs(&val);
                        if let Some(ins_obj) = val.get_mut("inspect").and_then(|v| v.as_object_mut()) {
                            v7_bridge::attach_inspect_native_enrichments_with_opts(
                                ins_obj,
                                &cached.doc,
                                res.texts.len(),
                                fields_set.as_ref(),
                                Some(Path::new(&file)),
                                sheet_set.as_deref().map(Path::new),
                            );
                            v7_bridge::attach_elicitation_and_context(
                                ins_obj,
                                VerbKind::Inspect,
                                &cached.doc,
                                Some(&snap),
                                None,
                                source_file.as_deref(),
                                &pack,
                                fields_set.as_ref(),
                            );
                        }
                    }
                }
                if let Some(bt) = budget_tokens {
                    if let Some(ins_obj) = val.get_mut("inspect").and_then(|v| v.as_object_mut()) {
                        _rust_core::apply_multi_layout_inspect_token_budget(ins_obj, bt, &file);
                    }
                }
                v7_bridge::finalize_saved_context_in_json(
                    Path::new(&file),
                    &pack,
                    save_context,
                    Some(&mut val),
                )?;
                if json {
                    let doc_id = _rust_core::request_doc_id_or_derive(&file);
                    if let Some(ins_val) = val.get_mut("inspect") {
                        attach_agent_fields(ins_val, doc_id.as_deref());
                    }
                    attach_agent_fields(&mut val, doc_id.as_deref());
                    if full || fields.is_some() {
                        print_json_pretty(&val)?;
                    } else {
                        print_json_compact(&val)?;
                    }
                } else {
                    let lc = val
                        .get("inspect")
                        .and_then(|v| v.get("layout_count"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(1);
                    println!("File         : {} (multi_layout=all, layouts={})", file, lc);
                    println!("Primary      : {} (visible={})", res.active_layout, res.visible_entities);
                }
            } else {
                let (cached, _) = load_cad_doc_cached_with_hit(&file)?;
                let (mut res, frames_out) = inspect_for_output(
                    &file, &cached, &layout, !no_rotate, include_occluded,
                    fields.as_deref(), include_entities,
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
                let saved_source = if save_context {
                    Some(v7_bridge::persist_rule_pack_context(Path::new(&file), &pack)?)
                } else {
                    None
                };
                let eff_source_file = saved_source.as_deref().or(source_file.as_deref());
                let fields_set = v7_bridge::parse_fields_set(fields.as_deref());
                let mut v7_extra = serde_json::Map::new();
                if json {
                    let frames_brief = frames_out.as_ref().map(|fr| {
                        fr.frames
                            .iter()
                            .enumerate()
                            .map(|(i, f)| cad_plugin_api::FrameSummaryBrief {
                                frame_id: f
                                    .drawing_no
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("frame_{}", i + 1)),
                                bbox: f.bbox,
                                title_hint: f
                                    .drawing_title
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                    .map(str::to_string),
                            })
                            .collect::<Vec<_>>()
                    });
                    let mut summary_hint = serde_json::Map::new();
                    if let Some(ref bb) = res.bbox {
                        summary_hint.insert(
                            "sheet_bbox".into(),
                            json!([bb.xmin, bb.ymin, bb.xmax, bb.ymax]),
                        );
                    }
                    summary_hint.insert("missing_shx_fonts".into(), json!(res.missing_shx_fonts));
                    if let Ok(xs) = serde_json::to_value(&res.xref_status) {
                        summary_hint.insert("xref_status".into(), xs);
                    }
                    let summary_val = Value::Object(summary_hint);
                    v7_bridge::attach_inspect_native_enrichments_with_opts(
                        &mut v7_extra,
                        &cached.doc,
                        res.texts.len(),
                        fields_set.as_ref(),
                        Some(Path::new(&file)),
                        sheet_set.as_deref().map(Path::new),
                    );
                    v7_bridge::attach_elicitation_and_context(
                        &mut v7_extra,
                        VerbKind::Inspect,
                        &cached.doc,
                        Some(&summary_val),
                        frames_brief,
                        eff_source_file,
                        &pack,
                        fields_set.as_ref(),
                    );
                }
                drop(cached);
                clear_cad_doc_cache();
                clear_scene_cache();
                maybe_trim_heap(100_000);
                if json {
                    if full && fields.is_none() && !include_entities && budget_tokens.is_none() {
                        // The typed streaming output bypasses attach_agent_fields, so its hints
                        // come from the final reasons here; the Value path leaves the field empty.
                        res.degraded_hints = _rust_core::agent_hints::degraded_hints(
                            &res.degraded_reasons.iter().cloned().map(Value::String).collect::<Vec<_>>(),
                        );
                        print_inspect_full_streaming(
                            &res,
                            preview_out.as_ref(),
                            frames_out.as_ref(),
                            v7_extra,
                        )?;
                    } else {
                        let mut val = format_inspect_json(
                            &res,
                            preview_out.as_ref(),
                            fields.as_deref(),
                            full,
                            include_entities,
                            max_texts,
                        );
                        if let Some(ref fr) = frames_out {
                            if let Some(ins_obj) = val.get_mut("inspect").and_then(|v| v.as_object_mut())
                            {
                                attach_frames_to_inspect_obj(ins_obj, fr);
                            }
                        }
                        let top_elicit = if budget_tokens.is_none() && fields_set.is_none() {
                            v7_extra.get("elicitation").cloned()
                        } else {
                            None
                        };
                        let top_ctx = if budget_tokens.is_none() && fields_set.is_none() {
                            v7_extra.get("context_applied").cloned()
                        } else {
                            None
                        };
                        if let Some(ins_obj) = val.get_mut("inspect").and_then(|v| v.as_object_mut())
                        {
                            for (k, v) in v7_extra {
                                ins_obj.insert(k, v);
                            }
                        }
                        if let Some(bt) = budget_tokens {
                            if let Some(ins_obj) = val.get_mut("inspect").and_then(|v| v.as_object_mut())
                            {
                                _rust_core::apply_inspect_token_budget(ins_obj, bt, &file);
                            }
                        }
                        if let Some(top_obj) = val.as_object_mut() {
                            if let Some(el) = top_elicit {
                                top_obj.insert("elicitation".into(), el);
                            }
                            if let Some(ca) = top_ctx {
                                top_obj.insert("context_applied".into(), ca);
                            }
                        }
                        let doc_id = _rust_core::request_doc_id_or_derive(&file);
                        if let Some(ins_val) = val.get_mut("inspect") {
                            attach_agent_fields(ins_val, doc_id.as_deref());
                        }
                        attach_agent_fields(&mut val, doc_id.as_deref());
                        if full || fields.is_some() {
                            print_json_pretty(&val)?;
                        } else {
                            print_json_compact(&val)?;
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
        } => _rust_core::with_request_snapshot(&file, || -> Result<(), String> {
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
                return print_json_pretty(&res);
            }
            let instances = _rust_core::scene_ir::instance_mode(&kinds, instances, group_by.as_deref())?;
            if include_blocks && (!instances || count_only || group_by.is_some()) {
                return Err(
                    "InvalidArgs: --include-blocks requires --instances (without --count-only or --group-by)"
                        .into(),
                );
            }
            if count_only || group_by.is_some() {
                if source.is_some() || text.is_some() || like_bbox.is_some() || offset != 0 {
                    return Err("InvalidArgs: counts cannot combine with text, source, like_bbox or offset".into());
                }
                let bb = resolve_bbox_or_norm_opts(&file,&layout,!no_rotate,bbox.as_deref(),norm.as_deref(),true)?
                    .map(|(x,y,u,v)| [x,y,u,v]);
                let mut counts = QueryPage::counts(&file,&layout,!no_rotate,bb,&parse_csv_list(&layer),&kinds,
                    block.as_deref(),instances,include_occluded,group_by.as_deref())?;
                let doc_id = _rust_core::verify_request_snapshot_version(Path::new(&file), snapshot_version.as_deref())?;
                if let Some(obj) = counts.as_object_mut() {
                    obj.insert("snapshot_version".into(), json!(doc_id));
                }
                attach_agent_fields(&mut counts, Some(&doc_id));
                return print_json_pretty(&counts);
            }
            if let Some(id) = source {
                use _rust_core::scene_ir::source::{run, Action};
                let mut result = run(&file, &layout, !no_rotate, &id, Action::Query { offset, limit })?;
                let doc_id = _rust_core::verify_request_snapshot_version(Path::new(&file), snapshot_version.as_deref())?;
                attach_agent_fields(&mut result, Some(&doc_id));
                return print_json_pretty(&result);
            }
            // Text output has no JSON finalization step, so an explicit cursor binding is
            // still checked before any work.
            if !json && snapshot_version.is_some() && !Path::new(&file).is_dir() {
                _rust_core::verify_request_snapshot_version(Path::new(&file), snapshot_version.as_deref())?;
            }
            let (source_file, pack) =
                v7_bridge::resolve_rule_pack_readonly(Path::new(&file), context.as_deref())?;
            let _rule_pack_guard = v7_bridge::enter_active_rule_pack(&pack);
            if like_bbox.is_some() && (text.is_some() || instances || block.is_some()) {
                return Err(
                    "InvalidArgs: `--like-bbox` cannot be combined with `--text`, `--instances`, or `--block`"
                        .to_string(),
                );
            }
            if instances && text.is_some() {
                return Err(
                    "InvalidArgs: `--instances` cannot be combined with `--text`; omit `--instances` to filter entities by both `--block` and `--text`"
                        .to_string(),
                );
            }
            if let Some(ref sample_bb) = like_bbox {
                let layers = parse_csv_list(&layer);
                if json {
                    let (x0, y0, x1, y1) = parse_bbox4(sample_bb)?;
                    let res = match_symbol_file_paged_rs(
                        &file,
                        [x0, y0, x1, y1],
                        &layout,
                        !no_rotate,
                        min_score,
                        allow_scale,
                        allow_mirror,
                        &layers,
                        offset,
                        limit,
                    )?;
                    let mut val = serde_json::to_value(&res)
                        .map_err(|e| format!("Failed serializing symbol match: {e}"))?;
                    if with_axes {
                        attach_axis_locations_to_json(&mut val, &file, &layout, !no_rotate)?;
                    }
                    let doc_id = finalize_query_json(&mut val, &file, false, source_file.as_deref(), &pack, snapshot_version.as_deref())?;
                    v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, Some(&mut val))?;
                    attach_agent_fields(&mut val, doc_id.as_deref());
                    print_json_pretty(&val)?;
                } else {
                    execute_match_symbol_cmd(
                        &file,
                        sample_bb,
                        &layout,
                        no_rotate,
                        &layers,
                        min_score,
                        allow_scale,
                        allow_mirror,
                        offset,
                        limit,
                        false,
                    )?;
                    v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, None)?;
                }
            } else if let Some(ref pattern) = text {
                let layers = parse_csv_list(&layer);
                let etypes = parse_csv_list(&entity_type);
                let eff_limit = if limit == 0 { 0 } else { limit.max(1) };
                if Path::new(&file).is_dir() {
                    if block.is_some() || bbox.is_some() || norm.is_some() || !layers.is_empty() || !etypes.is_empty() {
                        return Err(
                            "InvalidArgs: directory catalog `--text` search does not accept `--block`, `--bbox`, `--norm`, `--layer`, or `--type`"
                                .to_string(),
                        );
                    }
                    let res = _rust_core::batch_frames::search_dir_or_catalog_paged_rs(
                        &file,
                        pattern,
                        regex,
                        &layout,
                        !no_rotate,
                        offset,
                        eff_limit,
                    )?;
                    v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, None)?;
                    if json {
                        let mut val = serde_json::to_value(&res)
                            .map_err(|e| format!("Failed serializing catalog search result: {e}"))?;
                        attach_agent_fields(&mut val, None);
                        print_json_pretty(&val)?;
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
                    // identical `SceneEntityOut` schema with or without `block`, honoring `--include-occluded`.
                    let layout_names = list_target_layouts_for_all_file(&file)?;
                    let mut val = query_layouts_paged(
                        &file, &layout_names, !no_rotate, &layers, &etypes, block.as_deref(),
                        Some((pattern.as_str(), regex)), false, include_points, include_occluded, offset, eff_limit,
                        |lay| {
                            Ok(resolve_bbox_or_norm_opts(
                                &file, lay, !no_rotate, bbox.as_deref(), norm.as_deref(), true,
                            )?.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]))
                        },
                    )?;
                    if with_axes {
                        _rust_core::domains::attach_axis_locations_for_layout_or_all(
                            &mut val,
                            &file,
                            "all",
                            !no_rotate,
                        );
                    }
                    if json {
                        let doc_id = finalize_query_json(&mut val, &file, false, source_file.as_deref(), &pack, snapshot_version.as_deref())?;
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, Some(&mut val))?;
                        attach_agent_fields(&mut val, doc_id.as_deref());
                        print_json_pretty(&val)?;
                    } else {
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, None)?;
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
                    let page = QueryPage::load(&file, &layout, !no_rotate, bb, &layers, &etypes,
                        block.as_deref(), Some((pattern.as_str(), regex)), false, offset, eff_limit)?;
                    let mut res = page.entities(include_points, include_occluded)?;
                    let saved = if save_context {
                        Some(v7_bridge::persist_rule_pack_context(Path::new(&file), &pack)?)
                    } else {
                        None
                    };
                    let eff_src = saved.as_deref().or(source_file.as_deref());
                    if json {
                        let rows = std::mem::take(&mut res.entities);
                        print_query_page(
                            &res, &rows, "entities", Some(pattern), with_axes.then_some((&layout, !no_rotate)),
                            None, &file, eff_src, &pack, snapshot_version.as_deref(),
                        )?;
                    } else {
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
                let layout_names = list_target_layouts_for_all_file(&file)?;
                let layers = parse_csv_list(&layer);
                let mut val = query_layouts_paged(
                    &file, &layout_names, !no_rotate, &layers, if instances { &[] } else { &kinds },
                    block.as_deref(), None, instances, include_points, include_occluded, offset, limit,
                    |lay| {
                        Ok(resolve_bbox_or_norm_opts(
                            &file, lay, !no_rotate, bbox.as_deref(), norm.as_deref(), true,
                        )?.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]))
                    },
                )?;
                if with_axes {
                    _rust_core::domains::attach_axis_locations_for_layout_or_all(
                        &mut val,
                        &file,
                        "all",
                        !no_rotate,
                    );
                }
                if json {
                    if instances && include_blocks {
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
                        if let Ok(cached) = load_cad_doc_cached(&file) {
                            if let Some(obj) = val.as_object_mut() {
                                v7_bridge::attach_query_instances_blocks(
                                    obj,
                                    &cached.doc,
                                    &ref_names,
                                );
                            }
                        }
                    }
                    let doc_id = finalize_query_json(&mut val, &file, instances, source_file.as_deref(), &pack, snapshot_version.as_deref())?;
                    v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, Some(&mut val))?;
                    attach_agent_fields(&mut val, doc_id.as_deref());
                    print_json_pretty(&val)?;
                } else {
                    v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, None)?;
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
                        let page = QueryPage::load(&file, &layout, !no_rotate, bb, &layers, &[],
                            block.as_deref(), None, true, offset, limit)?;
                        let mut res = page.instances()?;
                        let saved = if save_context {
                            Some(v7_bridge::persist_rule_pack_context(Path::new(&file), &pack)?)
                        } else {
                            None
                        };
                        let eff_src = saved.as_deref().or(source_file.as_deref());
                        let rows = std::mem::take(&mut res.instances);
                        let block_defs = if include_blocks {
                            let ref_names: Vec<String> = rows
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
                                v7_bridge::extract_referenced_block_definitions(
                                    &cached.doc,
                                    &ref_names,
                                )
                            })
                        } else {
                            None
                        };
                        print_query_page(
                            &res, &rows, "instances", None, with_axes.then_some((&layout, !no_rotate)),
                            block_defs, &file, eff_src, &pack, snapshot_version.as_deref(),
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
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, None)?;
                    }
                } else {
                    let etypes = parse_csv_list(&entity_type);
                    let page = QueryPage::load(&file, &layout, !no_rotate, bb, &layers, &etypes,
                        block.as_deref(), None, false, offset, limit)?;
                    let mut res = page.entities(include_points, include_occluded)?;
                    let saved = if save_context {
                        Some(v7_bridge::persist_rule_pack_context(Path::new(&file), &pack)?)
                    } else {
                        None
                    };
                    let eff_src = saved.as_deref().or(source_file.as_deref());
                    if json {
                        let rows = std::mem::take(&mut res.entities);
                        print_query_page(
                            &res, &rows, "entities", None, with_axes.then_some((&layout, !no_rotate)),
                            None, &file, eff_src, &pack, snapshot_version.as_deref(),
                        )?;
                    } else {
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
            execute_match_symbol_cmd(
                &file,
                &sample_bbox,
                &layout,
                no_rotate,
                &layers,
                min_score,
                allow_scale,
                allow_mirror,
                0,
                limit,
                json,
            )?;
        }
        Commands::Measure(boxed) => _rust_core::with_measure_snapshot(&boxed.file.clone(), || -> Result<(), String> {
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
            _rust_core::command_dispatch::validate_stats_csv_mode(
                csv_dir.is_some(),
                &layout,
                !loops && !instances,
            )?;
            if let Some(id) = source {
                use _rust_core::scene_ir::source::{run, Action};
                let mut val = run(&file, &layout, !no_rotate, &id, Action::Measure)?;
                attach_agent_fields(&mut val, _rust_core::request_doc_id_or_derive(&file).as_deref());
                return print_json_pretty(&val);
            }
            if only.is_some() && layout.eq_ignore_ascii_case("all") {
                return Err("InvalidArgs: --only requires one layout".into());
            }
            if (line_faces || mixed_faces) && (instances || layout.eq_ignore_ascii_case("all")) {
                return Err("InvalidArgs: face reports require a single layout without instances".into());
            }
            let (source_file, pack) =
                v7_bridge::resolve_rule_pack_readonly(Path::new(&file), context.as_deref())?;
            let _rule_pack_guard = v7_bridge::enter_active_rule_pack(&pack);
            let (eff_unit, eff_scale, unit_from_context) =
                v7_bridge::resolve_measure_priors(unit.as_deref(), scale, &pack);
            if layout.eq_ignore_ascii_case("all") {
                let layout_names = list_target_layouts_for_all_file(&file)?;
                let layers = parse_csv_list(&layer);
                let layer_csv = (!layers.is_empty()).then(|| layers.join(","));
                let mut layouts_data: Vec<Value> = Vec::with_capacity(layout_names.len());
                let mut layout_loops = Vec::new();
                let mut agg = _rust_core::command_dispatch::MultiLayoutMeasureAggregator::new(loops);
                if instances && !loops {
                    let mut val = query_layouts_paged(
                        &file, &layout_names, !no_rotate, &layers, &[], block.as_deref(),
                        None, true, false, false, offset, limit,
                        |lay| {
                            Ok(resolve_bbox_or_norm_opts(
                                &file, lay, !no_rotate, bbox.as_deref(), norm.as_deref(), true,
                            )?.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]))
                        },
                    )?;
                    if json {
                        finalize_measure_json(
                            &mut val,
                            &file,
                            unit_from_context,
                            source_file.as_deref(),
                            &pack,
                        )?;
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, Some(&mut val))?;
                        attach_agent_fields(&mut val, _rust_core::request_doc_id_or_derive(&file).as_deref());
                        print_json_pretty(&val)?;
                    } else {
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, None)?;
                        println!(
                            "Measure Instances Layout: all ({} layouts) | total={} offset={} returned={}",
                            layout_names.len(), val["total"], val["offset"], val["returned"]
                        );
                    }
                } else {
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
                        if loops {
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
                            agg.push_layout(lay, res.total_net_area, None);
                            if json {
                                layout_loops.push(std::mem::take(&mut res.loops));
                                layouts_data.push(serde_json::to_value(res).map_err(|e| e.to_string())?);
                            }
                        } else {
                            let res = stats_impl_with_all_opts(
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
                            agg.push_layout(lay, res.total_net_area, Some(res.total_linear_length));
                            if json {
                                layouts_data.push(serde_json::to_value(res).map_err(|e| e.to_string())?);
                            }
                        }
                    }
                    let (summary_net_area, _) = agg.resolved_net_area();
                    let (summary_linear_len, _) = agg.resolved_linear_length();
                    let mut val = agg.into_json(Vec::new());
                    if json {
                        val["layouts_data"] = Value::Array(layouts_data);
                        finalize_measure_json(
                            &mut val,
                            &file,
                            unit_from_context,
                            source_file.as_deref(),
                            &pack,
                        )?;
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, Some(&mut val))?;
                        attach_agent_fields(&mut val, _rust_core::request_doc_id_or_derive(&file).as_deref());
                        if loops {
                            let summary = val.as_object().ok_or("missing measure summary")?;
                            let layouts = val["layouts_data"].as_array()
                                .filter(|v| v.len() == layout_loops.len())
                                .ok_or("layout count mismatch")?;
                            let views = layouts.iter().zip(&layout_loops)
                                .map(|(layout, rows)| {
                                    let summary = layout.as_object().filter(|v| v.contains_key("loops"))
                                        .ok_or("missing loop summary")?;
                                    Ok::<_, &str>(ResponseRows { summary, field: "loops", rows })
                                }).collect::<Result<Vec<_>, _>>()?;
                            print_json_pretty(&ResponseRows { summary, field: "layouts_data", rows: &views })?;
                        } else {
                            print_json_pretty(&val)?;
                        }
                    } else {
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, None)?;
                        println!(
                            "Measure Layout: all ({} layouts) | total_linear_length={:?} | total_net_area={:?}",
                            layout_names.len(),
                            summary_linear_len,
                            summary_net_area
                        );
                    }
                }
            } else {
                let (norm_layout, layout_selection_reason): (String, Option<String>) =
                    if layout.eq_ignore_ascii_case("auto") {
                        let cached = load_cad_doc_cached(&file)?;
                        let ls = _rust_core::build_layer_states(&cached.doc);
                        let (resolved, reason, _) =
                            _rust_core::resolve_measure_layout_with_reason(&cached.doc, &layout, &ls)?;
                        (resolved, Some(reason))
                    } else {
                        (layout.clone(), None)
                    };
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
                    && !mixed_faces && !instances && only.is_none() && measure_cache::enabled()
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
                    return std::io::stdout().lock().write_all(&bytes).map_err(|e| e.to_string());
                }
                if let Some(mode) = only.as_deref() {
                    let mut val = _rust_core::measure_only(
                        &file, &layout, !no_rotate, &layers, bb, eff_unit, eff_scale,
                        include_nonplot_layers, include_occluded, mode,
                    )?;
                    if json {
                        finalize_measure_json(&mut val, &file, unit_from_context, source_file.as_deref(), &pack)?;
                    }
                    v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, Some(&mut val))?;
                    attach_agent_fields(&mut val, _rust_core::request_doc_id_or_derive(&file).as_deref());
                    return print_json_pretty(&val);
                }
                let attach_faces = |val: &mut Value, active: &str| -> Result<(), String> {
                    if line_faces || mixed_faces {
                        use _rust_core::scene_ir::{line_faces, mixed_faces, load_or_build_scene_with_rotate};
                        let scene = load_or_build_scene_with_rotate(&file, active, !no_rotate)?;
                        let opts = line_faces::Options {
                            include_nonplot_layers, include_occluded, details: loops,
                            no_vertices, offset, limit,
                        };
                        if line_faces {
                            val["line_faces"] = line_faces::report(&scene, &layers, bb_arr, &opts)?;
                        }
                        if mixed_faces {
                            val["mixed_faces"] = mixed_faces::report(&scene, &layers, bb_arr, &opts)?;
                        }
                    }
                    Ok(())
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
                        let rows = std::mem::take(&mut res.loops);
                        let mut val = serde_json::to_value(&res)
                            .map_err(|e| format!("Failed serializing loops result: {e}"))?;
                        finalize_measure_json(
                            &mut val,
                            &file,
                            unit_from_context,
                            source_file.as_deref(),
                            &pack,
                        )?;
                        attach_faces(&mut val, &res.active_layout)?;
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, Some(&mut val))?;
                        attach_agent_fields(&mut val, _rust_core::request_doc_id_or_derive(&file).as_deref());
                        let summary = val.as_object().filter(|v| v.contains_key("loops"))
                            .ok_or("missing loop summary")?;
                        measure_cache::output(cache, &val, &ResponseRows { summary, field: "loops", rows: &rows })?;
                    } else {
                        execute_loops_cmd(
                            &file,
                            &layout,
                            no_rotate,
                            &layers,
                            bb_arr,
                            min_area,
                            no_vertices,
                            limit,
                            eff_unit,
                            eff_scale,
                            include_nonplot_layers,
                            gap_tol,
                            include_occluded,
                            false,
                        )?;
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, None)?;
                    }
                } else if instances {
                    if json {
                        let page = QueryPage::load(&file, &norm_layout, !no_rotate, bb_arr, &layers, &[],
                            block.as_deref(), None, true, offset, limit)?;
                        let res = page.instances()?;
                        let mut val = serde_json::to_value(&res)
                            .map_err(|e| format!("Failed serializing instances result: {e}"))?;
                        if let (Some(reason), Some(obj)) = (layout_selection_reason, val.as_object_mut()) {
                            obj.insert("layout_selection_reason".into(), json!(reason));
                        }
                        finalize_measure_json(
                            &mut val,
                            &file,
                            unit_from_context,
                            source_file.as_deref(),
                            &pack,
                        )?;
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, Some(&mut val))?;
                        attach_agent_fields(&mut val, _rust_core::request_doc_id_or_derive(&file).as_deref());
                        print_json_pretty(&val)?;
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
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, None)?;
                    }
                } else {
                    let layer_csv = (!layers.is_empty()).then(|| layers.join(","));
                    if json {
                        let res = stats_impl_with_all_opts(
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
                        let mut val = serde_json::to_value(&res)
                            .map_err(|e| format!("Failed serializing stats result: {e}"))?;
                        finalize_measure_json(
                            &mut val,
                            &file,
                            unit_from_context,
                            source_file.as_deref(),
                            &pack,
                        )?;
                        attach_faces(&mut val, &res.active_layout)?;
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, Some(&mut val))?;
                        attach_agent_fields(&mut val, _rust_core::request_doc_id_or_derive(&file).as_deref());
                        measure_cache::output(cache, &val, &val)?;
                    } else {
                        execute_stats_cmd(
                            &file,
                            &layout,
                            no_rotate,
                            layer_csv.as_deref(),
                            bb,
                            eff_unit,
                            eff_scale,
                            csv_dir.as_deref(),
                            include_nonplot_layers,
                            gap_tol,
                            include_occluded,
                            false,
                        )?;
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, None)?;
                    }
                }
            }
            Ok(())
        })?,
        Commands::Render(boxed) => _rust_core::with_request_snapshot(&boxed.file.clone(), || -> Result<(), String> {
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
                context,
                save_context,
                json,
            } = *boxed;
            if plot && !out.to_ascii_lowercase().ends_with(".pdf") {
                return Err("InvalidArgs: plot requires PDF output".into());
            }
            if let Some(id) = source {
                use _rust_core::scene_ir::source::{run, Action};
                let mut val = run(&file, &layout, !no_rotate, &id, Action::Render { out: &out, max_px })?;
                attach_agent_fields(&mut val, _rust_core::request_doc_id_or_derive(&file).as_deref());
                return print_json_pretty(&val);
            }
            let (source_file, pack) =
                v7_bridge::resolve_rule_pack_readonly(Path::new(&file), context.as_deref())?;
            let _rule_pack_guard = v7_bridge::enter_active_rule_pack(&pack);
            let v7_ctx = Some((source_file.as_deref(), &pack, save_context));
            let layers = parse_csv_list(&layer);
            let layers_opt = (!layers.is_empty()).then_some(layers.as_slice());
            if preview {
                let res = _rust_core::rich_ir::explode_bridge::extract_dwg_preview_file(&file, &out)?;
                if json {
                    let mut val = serde_json::to_value(&res)
                        .map_err(|e| format!("Failed serializing preview outcome: {e}"))?;
                    finalize_render_json(&mut val, &file, v7_ctx)?;
                    print_json_pretty(&val)?;
                } else {
                    println!("Preview extracted [{}]: {} ({:.2} KB)", res.format, res.out_path, res.size_kb);
                }
            } else if tiles {
                execute_tile_cmd(
                    &file,
                    &out,
                    &layout,
                    no_rotate,
                    &theme,
                    min_zoom,
                    max_zoom,
                    tile_size,
                    format.as_deref().unwrap_or("png"),
                    epsg,
                    &gcp,
                    ctb.as_deref(),
                    font.as_deref(),
                    shx_dir.as_deref(),
                    layers_opt,
                    json,
                    v7_ctx,
                )?;
            } else if export_cad_dir.is_some() {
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
                    let mut val = serde_json::to_value(&res)
                        .map_err(|e| format!("Failed serializing split-frames CAD: {e}"))?;
                    finalize_render_json(&mut val, &file, v7_ctx)?;
                    print_json_pretty(&val)?;
                } else {
                    println!(
                        "SplitFrames CAD [{}]: {} frames -> {:?}",
                        res.active_layout, res.frame_count, export_cad_dir
                    );
                }
            } else if split_frames {
                let ext = Path::new(&out)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase());
                if matches!(ext.as_deref(), Some("pdf" | "jpg" | "jpeg" | "png" | "svg" | "glb")) {
                    return Err(format!(
                        "InvalidArgs: --split-frames expects --out (-o) to be an output directory, not a file path '{out}'; use '-o <dir> --split-frames --format pdf' for per-frame PDFs and <dir>/frames_all.pdf"
                    ));
                }
                let export_pdf = match format.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
                    None | Some("jpg") | Some("jpeg") => false,
                    Some("pdf") => true,
                    Some(other) => {
                        return Err(format!(
                            "InvalidFormat: --split-frames supports --format jpg|jpeg|pdf (got '{other}')"
                        ));
                    }
                };
                let res = split_frames_export_with_shx_rs(
                    &file,
                    &out,
                    &layout,
                    !no_rotate,
                    &theme,
                    max_px,
                    max_kb,
                    export_pdf,
                    ctb.as_deref(),
                    font.as_deref(),
                    grid,
                    shx_dir.as_deref(),
                )?;
                if json {
                    let mut val = serde_json::to_value(&res)
                        .map_err(|e| format!("Failed serializing split-frames result: {e}"))?;
                    finalize_render_json(&mut val, &file, v7_ctx)?;
                    print_json_pretty(&val)?;
                } else if export_pdf {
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
            } else {
                let ext = Path::new(&out)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase());
                if format.is_some() && matches!(ext.as_deref(), Some("pdf" | "svg" | "glb")) {
                    return Err(
                        "InvalidFormat: --format (png/jpg/jpeg) only applies to raster render output; omit it for .pdf/.svg/.glb"
                            .to_string(),
                    );
                }
                match ext.as_deref() {
                    Some("glb") => {
                        let res = _rust_core::rich_ir::explode_bridge::export_document_glb_file(
                            &file,
                            &out,
                            chord_tol,
                            None,
                        )?;
                        if json {
                            let mut val = serde_json::to_value(&res)
                                .map_err(|e| format!("Failed serializing GLB outcome: {e}"))?;
                            finalize_render_json(&mut val, &file, v7_ctx)?;
                            print_json_pretty(&val)?;
                        } else {
                            println!(
                                "GLB exported: {} ({:.2} KB, {} tris, {} verts, unit={})",
                                res.out_path, res.size_kb, res.triangle_count, res.vertex_count, res.source_unit
                            );
                        }
                    }
                    Some("pdf") => execute_pdf_cmd(
                        &file,
                        &out,
                        &layout,
                        no_rotate,
                        &theme,
                        bbox.as_deref(),
                        norm.as_deref(),
                        ctb.as_deref(),
                        grid,
                        font.as_deref(),
                        split_frames,
                        layers_opt,
                        plot,
                        stb_layers.as_deref(),
                        json,
                        v7_ctx,
                    )?,
                    Some("svg") => execute_svg_cmd(
                        &file,
                        &out,
                        bbox.as_deref(),
                        norm.as_deref(),
                        &layout,
                        no_rotate,
                        &theme,
                        max_px,
                        ctb.as_deref(),
                        font.as_deref(),
                        layers_opt,
                        json,
                        v7_ctx,
                    )?,
                    _ => execute_crop_cmd(
                        &file,
                        &_rust_core::render::resolve_raster_out_path(&out, format.as_deref())?,
                        bbox.as_deref(),
                        norm.as_deref(),
                        &layout,
                        no_rotate,
                        &theme,
                        max_px,
                        max_kb,
                        ctb.as_deref(),
                        grid,
                        font.as_deref(),
                        split_frames,
                        shx_dir.as_deref(),
                        labels_json.as_deref(),
                        layers_opt,
                        json,
                        v7_ctx,
                    )?,
                }
            }
            if !json && save_context {
                v7_bridge::persist_rule_pack_context(Path::new(&file), &pack)?;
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
                &file,
                &layout,
                no_rotate,
                &layers,
                bb,
                min_area,
                no_vertices,
                limit,
                None,
                None,
                false,
                gap_tol,
                false,
                json,
            )?;
        }
        Commands::Crop(boxed) => _rust_core::with_request_snapshot(&boxed.file.clone(), || -> Result<(), String> {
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
                &file,
                &out,
                bbox.as_deref(),
                norm.as_deref(),
                &layout,
                no_rotate,
                &theme,
                max_px,
                max_kb,
                ctb.as_deref(),
                grid,
                font.as_deref(),
                split_frames,
                shx_dir.as_deref(),
                labels_json.as_deref(),
                None,
                json,
                None,
            )?;
            Ok(())
        })?,
        Commands::Pdf(args) => _rust_core::with_request_snapshot(&args.file.clone(), || -> Result<(), String> {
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
                &file,
                &out,
                &layout,
                no_rotate,
                &theme,
                bbox.as_deref(),
                None,
                ctb.as_deref(),
                grid,
                font.as_deref(),
                split_frames,
                None,
                false,
                None,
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
                    &file,
                    &layout,
                    no_rotate,
                    layer.as_deref(),
                    bb,
                    None,
                    None,
                    csv_dir.as_deref(),
                    false,
                    None,
                    false,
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
        } => _rust_core::with_request_snapshot(&file, || -> Result<(), String> {
            if line_faces && (layout.eq_ignore_ascii_case("all") || Path::new(&file).is_dir()
                || v7_bridge::is_dst_path(Path::new(&file))) {
                return Err("InvalidArgs: --line-faces requires one drawing and a single layout".into());
            }
            let (source_file, pack) =
                v7_bridge::resolve_rule_pack_readonly(Path::new(&file), context.as_deref())?;
            let _rule_pack_guard = v7_bridge::enter_active_rule_pack(&pack);
            if Path::new(&file).is_dir() || v7_bridge::is_dst_path(Path::new(&file)) {
                let opts = ProjectAuditOptions { recursive: recursive && !no_recursive, max_files };
                let mut val = v7_bridge::audit_project_graph_path(Path::new(&file), &opts)?;
                if let Some(ctx_v) =
                    v7_bridge::build_context_applied_json(source_file.as_deref(), &pack)
                {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("context_applied".into(), ctx_v);
                    }
                }
                v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, Some(&mut val))?;
                if json {
                    attach_agent_fields(&mut val, None);
                    print_json_pretty(&val)?;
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
                let eff_domain = v7_bridge::resolve_audit_domain(&domain, &pack).to_string();
                let layers = parse_csv_list(&layer);
                if layout.eq_ignore_ascii_case("all") {
                    let layout_names = list_target_layouts_for_all_file(&file)?;
                    let mut layouts_data: Vec<Value> = Vec::with_capacity(layout_names.len());
                    let mut total_dims = 0usize;
                    let mut total_anomalies = 0usize;
                    let mut total_anchor_anomalies = 0usize;
                    let mut total_chain_anomalies = 0usize;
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
                        let health_val = serde_json::to_value(&health)
                            .map_err(|e| format!("Failed serializing health result: {e}"))?;
                        let mut val = serde_json::to_value(&res)
                            .map_err(|e| format!("Failed serializing audit result: {e}"))?;
                        let mut aec_grid = None;
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("domain".into(), json!(eff_domain));
                            obj.insert("health".into(), health_val);
                            aec_grid = enrich_audit_json_with_domain_filtered_returning_grid(
                                obj, &file, lay, !no_rotate, &eff_domain, bbox_arr, &layers,
                            )?;
                        }
                        if with_axes {
                            if let Some(ref grid) = aec_grid {
                                attach_axis_locations_with_grid(&mut val, grid);
                            } else {
                                attach_axis_locations_to_json(&mut val, &file, lay, !no_rotate)?;
                            }
                        }
                        layouts_data.push(val);
                    }
                    let mut out_val = json!({
                        "ok": true,
                        "multi_layout": true,
                        "active_layout": "all",
                        "layout_count": layouts_data.len(),
                        "domain": eff_domain,
                        "total_dims": total_dims,
                        "dim_anomalies_total": total_anomalies,
                        "dim_anchor_anomalies_total": total_anchor_anomalies,
                        "dim_chain_anomalies_total": total_chain_anomalies,
                        "layouts_data": layouts_data,
                    });
                    let cached = load_cad_doc_cached(&file)?;
                    let snap = out_val.clone();
                    if let Some(obj) = out_val.as_object_mut() {
                        v7_bridge::attach_audit_native_enrichments_with_plugin(
                            obj,
                            &cached.doc,
                            Some(Path::new(&file)),
                            standards.as_deref(),
                            layer_state.as_deref(),
                            lisp.as_deref(),
                            accore_plugin.as_deref(),
                        )?;
                        if json {
                            v7_bridge::attach_elicitation_and_context(
                                obj,
                                VerbKind::Audit,
                                &cached.doc,
                                Some(&snap),
                                None,
                                source_file.as_deref(),
                                &pack,
                                None,
                            );
                        }
                    }
                    v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, Some(&mut out_val))?;
                    if json {
                        attach_agent_fields(&mut out_val, _rust_core::request_doc_id_or_derive(&file).as_deref());
                        print_json_pretty(&out_val)?;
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
                        if let Some(sa) = out_val.get("standards_audit") {
                            println!("  [STANDARDS] {sa}");
                        }
                        if let Some(ls) = out_val.get("layer_state_audit") {
                            println!("  [LAYER-STATE] {ls}");
                        }
                        if let Some(lp) = out_val.get("lisp_probe") {
                            println!("  [LISP] {lp}");
                        }
                        if let Some(ap) = out_val.get("accore_plugin") {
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
                        let health_val = serde_json::to_value(&health)
                            .map_err(|e| format!("Failed serializing health result: {e}"))?;
                        let mut val = serde_json::to_value(&res)
                            .map_err(|e| format!("Failed serializing audit result: {e}"))?;
                        let mut aec_grid = None;
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("domain".into(), json!(eff_domain));
                            obj.insert("health".into(), health_val);
                            aec_grid = enrich_audit_json_with_domain_filtered_returning_grid(
                                obj,
                                &file,
                                &eff_audit_layout,
                                !no_rotate,
                                &eff_domain,
                                bbox_arr,
                                &layers,
                            )?;
                            let cached = load_cad_doc_cached(&file)?;
                            v7_bridge::attach_audit_native_enrichments_with_plugin(
                                obj,
                                &cached.doc,
                                Some(Path::new(&file)),
                                standards.as_deref(),
                                layer_state.as_deref(),
                                lisp.as_deref(),
                                accore_plugin.as_deref(),
                            )?;
                            if json {
                                let snap = Value::Object(obj.clone());
                                v7_bridge::attach_elicitation_and_context(
                                    obj,
                                    VerbKind::Audit,
                                    &cached.doc,
                                    Some(&snap),
                                    None,
                                    source_file.as_deref(),
                                    &pack,
                                    None,
                                );
                            }
                        }
                        if json {
                            if with_axes {
                                if let Some(ref grid) = aec_grid {
                                    attach_axis_locations_with_grid(&mut val, grid);
                                } else {
                                    attach_axis_locations_to_json(
                                        &mut val,
                                        &file,
                                        &eff_audit_layout,
                                        !no_rotate,
                                    )?;
                                }
                            }
                            if line_faces {
                                use _rust_core::scene_ir::{line_faces, load_or_build_scene_with_rotate};
                                let scene = load_or_build_scene_with_rotate(&file, &eff_audit_layout, !no_rotate)?;
                                val["line_faces"] = line_faces::report(&scene, &layers, bbox_arr, &Default::default())?;
                            }
                            v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, Some(&mut val))?;
                            attach_agent_fields(&mut val, _rust_core::request_doc_id_or_derive(&file).as_deref());
                            print_json_pretty(&val)?;
                        } else {
                            v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, None)?;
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
                            if let Some(sa) = val.get("standards_audit") {
                                println!("  [STANDARDS] {sa}");
                            }
                            if let Some(ls) = val.get("layer_state_audit") {
                                println!("  [LAYER-STATE] {ls}");
                            }
                            if let Some(lp) = val.get("lisp_probe") {
                                println!("  [LISP] {lp}");
                            }
                            if let Some(ap) = val.get("accore_plugin") {
                                println!("  [ACCORE] {ap}");
                            }
                        }
                    } else {
                        v7_bridge::finalize_saved_context_in_json(Path::new(&file), &pack, save_context, None)?;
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
            execute_tile_cmd(
                &file,
                &out,
                &layout,
                no_rotate,
                &theme,
                min_zoom,
                max_zoom,
                tile_size,
                &format,
                epsg,
                &gcp,
                ctb.as_deref(),
                font.as_deref(),
                shx_dir.as_deref(),
                None,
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
        Commands::Svg(args) => _rust_core::with_request_snapshot(&args.file.clone(), || -> Result<(), String> {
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
                &file,
                &out,
                bbox.as_deref(),
                norm.as_deref(),
                &layout,
                no_rotate,
                &theme,
                max_px,
                ctb.as_deref(),
                None,
                None,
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
                    "Annotated DXF -> {} (layer={}, added={}, audit_anomalies={})",
                    res.out_dxf_path,
                    res.layer,
                    res.annotations_added,
                    res.audit_anomalies_added
                );
            }
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let want_json = std::env::args().any(|a| a == "--json");
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let classified = _rust_core::error_classify::classify_error_message(&e);
            let error_code = classified.code;
            let hint = classified.hint;
            if want_json {
                let envelope = json!({
                    "ok": false,
                    "error_code": error_code,
                    "message": e,
                    "hint": hint,
                });
                match serde_json::to_string_pretty(&envelope) {
                    Ok(s) => println!("{s}"),
                    Err(ser_err) => eprintln!("error [{error_code}]: {e} (json serialize failed: {ser_err})"),
                }
                eprintln!("error [{error_code}]: {e}");
            } else {
                eprintln!("error: {e}");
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
        assert_eq!(cmds.len(), 10);
        let top_names: Vec<&str> = cmds.iter().filter_map(|c| c["name"].as_str()).collect();
        assert_eq!(
            top_names,
            vec![
                "inspect", "query", "measure", "render", "audit", "diff", "annotate", "doctor",
                "schema", "mcp",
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
            .as_deref()
            .is_some_and(|m| m.contains("--norm expects normalized [0.0..1.0] fractions")));
        assert_eq!(
            classify_error(err_range.as_deref().unwrap_or("")).0,
            "INVALID_BBOX"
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
                "annotate", "audit", "diff", "doctor", "inspect", "mcp", "measure", "query",
                "render", "schema",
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
}
