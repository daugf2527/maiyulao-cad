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

use _rust_core::cli_schema as schema;

use _rust_core::batch_frames::{
    batch_catalog_rs, detect_frames_rs, export_frames_unified_rs, search_catalog_rs,
    split_frames_export_rs, split_frames_export_with_shx_rs,
};
use _rust_core::health_annotate::{
    annotate_review_dxf_with_opts, compute_health_rs, ReviewAnnotation,
};
use _rust_core::mcp_stdio::run_mcp_stdio_server;
use _rust_core::pdf_export::export_pdf_impl;
use _rust_core::render::{load_font_bytes, render_file_ex, render_file_with_options, RenderOutcome};
use _rust_core::scene_ir::{
    extract_closed_loops_rs_opts, list_block_instances_rs_opts, query_scene_entities_rs_opts,
};
use _rust_core::svg_labels::{export_labels_json_rs, export_svg_rs};
use _rust_core::tiles::generate_tiles_with_shx_rs;
use _rust_core::topology::{audit_impl, diff_impl};
use _rust_core::{inspect_impl, search_file_rs, stats_impl, InspectOutput, CORE_VERSION};
use clap::{Parser, Subcommand};

#[cfg(not(target_os = "android"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

const TOP_LONG_ABOUT: &str = "\
卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD (.dwg/.dxf) engine for humans & AI Agents.
Zero Python, zero ODA, zero GUI required. Reads binary DWG (AC1009–AC1032) & DXF natively with
deterministic exit codes (0=ok, 1=runtime/parse error, 2=CLI usage error) and structured --json.";

const AGENT_AFTER_HELP: &str = "\
AI AGENT QUICKSTART (RECOMMENDED WORKFLOW):
  1. Triage & extract structured data FIRST (fast, zero image tokens):
       maiyulao-cad inspect drawing.dwg --json
     Returns: title_block, design_notes, native_tables, grid_tables (with table_title),
              stitched_tables, ole_tables, diagonal_headers, dims, geodata, xref_status,
              bbox, and needs_oda_fallback.

  2. Locate keywords, query geometry, or isolate finished sheets in multi-frame drawings:
       maiyulao-cad search drawing.dwg \"M10|DN100|DOOR\" --regex --json
         -> returns exact (x, y), handle, and suggested_bbox for each hit!
       maiyulao-cad query drawing.dwg --layer A-WALL --type LINE,ARC --json
       maiyulao-cad loops drawing.dwg --layer A-WALL --min-area 10 --json
       maiyulao-cad frames drawing.dwg --json
       maiyulao-cad crop drawing.dwg -o ./frames --split-frames --json

  3. Render ONLY what you need to inspect visually (VLM token-friendly JPEG <=100KB, SVG, or labels):
       maiyulao-cad crop drawing.dwg -o overview.jpg --grid --max-px 1200 --max-kb 100
       maiyulao-cad crop drawing.dwg -o detail.jpg --bbox -1660,-560,-460,-100 --labels-json labels.json --json
       maiyulao-cad crop drawing.dwg -o center.jpg --norm 0.35,0.35,0.65,0.65 --max-kb 100
       maiyulao-cad svg drawing.dwg -o drawing.svg --json

  4. Multi-drawing folders (50+ DWGs), health/audit, review annotation, diff, GIS tiles & MCP:
       maiyulao-cad batch ./drawings -o ./catalog --json
       maiyulao-cad catalog-search ./catalog \"TITLE\" --json
       maiyulao-cad health drawing.dwg --json
       maiyulao-cad audit drawing.dwg --json
       maiyulao-cad annotate drawing.dwg -o reviewed.dxf --note \"100,200,Check clearance\" --include-audit --json
       maiyulao-cad diff rev1.dwg rev2.dwg --jpg redline.jpg --json
       maiyulao-cad tile map.dwg -o ./tiles --min-zoom 0 --max-zoom 4 --format png --json
       maiyulao-cad mcp   # native pure-Rust JSON-RPC 2.0 stdio MCP server (15 tools)

CRITICAL RULES FOR AI AGENTS:
  * Always pass --json to get pure machine-readable JSON on stdout (errors go to stderr).
  * --norm takes [0..1] fractions (e.g. 0.2,0.1,0.6,0.5), NOT 0..1000.
  * --bbox xmin,ymin,xmax,ymax accepts negative coordinates directly (no quoting hack needed).
  * Always check `needs_oda_fallback` in `inspect --json`: if true (3D ACIS solid or proprietary
    custom objects), inform the user that full 3D/proprietary geometry requires AutoCAD/ODA.
  * For VLM context efficiency, keep --max-kb <= 100 and --max-px <= 1200.
  * Set CADPEEK_SHX_DIR or pass --shx-dir <DIR> to enable native AutoCAD .shx vector fonts.
  * Run `maiyulao-cad <SUBCOMMAND> --help` for exact flags, JSON fields, and examples.";

#[derive(Parser)]
#[command(
    name = "maiyulao-cad",
    version = CORE_VERSION,
    about = "卖鱼佬看图王 (Maiyulao CAD) — Pure-Rust standalone CAD DWG/DXF CLI for humans & AI Agents (zero Python/ODA)",
    long_about = TOP_LONG_ABOUT,
    after_long_help = AGENT_AFTER_HELP
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Environment & built-in pure-Rust engine self-check
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad doctor --json
JSON OUTPUT:
  { ok, version, runtime, python_required, oda_required, engines, cjk_font_detected }")]
    Doctor {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Inspect CAD structure, texts, dims, tables, title_block, design_notes, geodata & xrefs
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad inspect drawing.dwg --json
  maiyulao-cad inspect drawing.dwg --preview overview.jpg --grid --max-kb 98 --json
AI AGENT NOTES:
  Start here on any unseen drawing. Inspects title_block, design_notes, native_tables,
  grid_tables (with table_title & merged cells), stitched_tables, ole_tables, diagonal_headers,
  dims, geodata (AcDbGeoData EPSG), xref_status, bbox, and needs_oda_fallback.")]
    Inspect {
        /// Path to .dwg or .dxf file
        file: String,
        /// Layout name ('auto' picks richest layout, or 'Model' / PaperSpace name)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Optional path to simultaneously render an overview JPEG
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
        /// Optional comma-separated top-level inspect fields (e.g. title_block,grid_tables,bbox)
        #[arg(long)]
        fields: Option<String>,
        /// Include full unfiltered entity_rows, texts, text_rows, and dims in --json output
        #[arg(long)]
        full: bool,
        /// Include entity_rows in compact summary --json output (omitted by default)
        #[arg(long)]
        include_entities: bool,
        /// Max items for texts, text_rows, and dims in default summary --json mode
        #[arg(long, default_value_t = 150)]
        max_texts: usize,
        /// Output machine-readable JSON (recommended for AI Agents)
        #[arg(long)]
        json: bool,
    },
    /// Search text, MTEXT, MULTILEADER, DIMENSION, tables & design notes with CAD coordinates
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad search drawing.dwg \"TITLE\" --json
  maiyulao-cad search drawing.dwg \"M10|DN100|DOOR\" --regex --json
AI AGENT NOTES:
  Each hit includes `handle` (when available) and `suggested_bbox: [xmin, ymin, xmax, ymax]`
  which you can pass directly to `maiyulao-cad crop drawing.dwg -o hit.jpg --bbox xmin,ymin,xmax,ymax`!")]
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
    /// Spatial RTree query for normalized CAD entities by bbox, layer, entity type & block name
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad query drawing.dwg --layer A-WALL --type LINE,ARC --json
  maiyulao-cad query drawing.dwg --bbox -100,-100,500,500 --include-points --json
AI AGENT NOTES:
  Queries the normalized 2D scene IR using an R*-Tree spatial index. Accepts negative --bbox
  coordinates directly and returns exact lengths, areas, handles, and optional vertex points.")]
    Query {
        /// Path to .dwg or .dxf file
        file: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Optional CAD world bbox: xmin,ymin,xmax,ymax (negative values supported)
        #[arg(long, allow_hyphen_values = true)]
        bbox: Option<String>,
        /// Comma-separated layer filter (e.g. A-WALL,A-DOOR)
        #[arg(long)]
        layer: Vec<String>,
        /// Comma-separated entity type filter (e.g. LINE,ARC,INSERT)
        #[arg(long = "type")]
        entity_type: Vec<String>,
        /// Filter entities inside a named block reference
        #[arg(long)]
        block: Option<String>,
        /// Include full vertex coordinates on each returned entity
        #[arg(long)]
        include_points: bool,
        /// Maximum number of entities to return (0 = unlimited)
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Extract closed planar polygon loops with exact area, $INSUNITS m2 conversion & contained text
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad loops drawing.dwg --layer A-WALL --min-area 10.0 --json
  maiyulao-cad loops drawing.dwg --bbox 0,0,1000,1000 --no-vertices --json
AI AGENT NOTES:
  Uses i_overlay + noded open-segment cycle extraction with exact point-in-polygon
  text containment and $INSUNITS-derived square-meter conversion.")]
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
        /// Maximum number of loops to return (0 = unlimited)
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Render full drawing, cropped region (--bbox/--norm), or split frames (--split-frames) to JPEG
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad crop drawing.dwg -o full.jpg --grid --max-px 1200 --max-kb 100
  maiyulao-cad crop drawing.dwg -o detail.jpg --bbox -1660,-560,-460,-100 --labels-json labels.json --json
  maiyulao-cad crop drawing.dwg -o center.jpg --norm 0.35,0.35,0.65,0.65 --max-kb 100
  maiyulao-cad crop multi.dwg -o ./frames_dir --split-frames --json
AI AGENT NOTES:
  * --norm expects [0..1] fractions (u0,v0,u1,v1), NOT 0..1000.
  * --bbox accepts negative coordinates directly without extra flags.
  * --labels-json exports exact pixel_bbox & norm_bbox for every visible label in the rendered crop.
  * When --split-frames is set, -o is treated as an output DIRECTORY and each detected
    drawing frame is rendered separately (ignoring stray draft terrain outside frames).")]
    Crop {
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
    },
    /// Export pure-Rust vector PDF (supports --layout all, --split-frames & CJK font subsetting)
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad pdf drawing.dwg -o drawing.pdf --layout all --json
  maiyulao-cad pdf multi.dwg -o ./frames_pdf --split-frames --json
AI AGENT NOTES:
  Produces searchable vector PDF with embedded CJK font subsetting (no ODA/LibreOffice).
  When --split-frames is set, -o is treated as an output DIRECTORY.")]
    Pdf {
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
    },
    /// Detect multi-frame drawing sheets and optionally batch-export JPGs / multi-page PDF
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad frames drawing.dwg --json
  maiyulao-cad frames drawing.dwg --export-dir ./sheets --export-pdf sheets.pdf --json
AI AGENT NOTES:
  Use before `crop` on ModelSpace drawings that pack multiple sheets side-by-side or mix
  draft terrain with a finished framed drawing. Returns each frame's exact bbox & title_block.")]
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
    #[command(after_long_help = "\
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
        /// Optional directory to export BOM & layer length CSV tables
        #[arg(long)]
        csv_dir: Option<String>,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Engineering audit: dimension override anomalies, rstar leader binding & i_overlay closed-loop areas
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad audit drawing.dwg --json
AI AGENT NOTES:
  Flags tampered/overridden dimensions (where displayed text disagrees with true CAD geometry),
  binds callout leaders to nearby geometry, and computes closed-loop polygon areas.")]
    Audit {
        /// Path to .dwg or .dxf file
        file: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// 3-tier spatial/semantic revision diff between two CAD files with optional redline PDF/JPG
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad diff rev_old.dwg rev_new.dwg --jpg redline.jpg --pdf redline.pdf --json
AI AGENT NOTES:
  Compares geometry, text/notes, and dimensions between two revisions and draws revcloud
  highlights directly onto --jpg / --pdf.")]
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
        /// Spatial matching tolerance in CAD world units
        #[arg(long, default_value_t = 5.0)]
        tol: f64,
        /// Optional redline vector PDF output path
        #[arg(long)]
        pdf: Option<String>,
        /// Optional redline JPEG output path
        #[arg(long)]
        jpg: Option<String>,
        /// Output machine-readable JSON diff summary
        #[arg(long)]
        json: bool,
    },
    /// Generate multi-zoom Slippy XYZ or Deep-Zoom tile pyramid + self-contained Leaflet viewer
    #[command(after_long_help = "\
EXAMPLES:
  # Local Deep-Zoom pyramid for giant city/engineering DWG:
  maiyulao-cad tile shanghai.dwg -o ./tiles_sh --min-zoom 0 --max-zoom 4 --format png --json
  # Geo-referenced Slippy XYZ overlay (auto-reads AcDbGeoData or accepts --epsg 3301/4490/4526):
  maiyulao-cad tile map.dwg -o ./tiles_geo --epsg 3301 --min-zoom 6 --max-zoom 10 --format png --json
OUTPUT FILES:
  <OUT>/{z}/{x}/{y}.{png|jpg}, <OUT>/tilemap.json, and <OUT>/index.html (Leaflet viewer).")]
    Tile {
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
        /// Tile image format: png (transparent for geo overlays) | jpg
        #[arg(long, default_value = "png")]
        format: String,
        /// Optional EPSG code override (e.g. 4490, 4326, 3857, 3301, 27700, 4525..4554)
        #[arg(long)]
        epsg: Option<u32>,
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
    },
    /// Batch-inspect a folder of DWG/DXF drawings in parallel and build a searchable catalog
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad batch ./project_drawings -o ./catalog --recursive --json
OUTPUT FILES:
  * <OUT>/catalog.json         — Full structured metadata per drawing
  * <OUT>/catalog_summary.csv  — UTF-8 BOM Excel-ready drawing register (图号/图名/签审/表数)
  * <OUT>/catalog_search.jsonl — Full-text corpus for instant `catalog-search`")]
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
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad catalog-search ./catalog \"TITLE\" --json
  maiyulao-cad catalog-search ./catalog \"M10|DN100|DOOR\" --regex --limit 30 --json
AI AGENT NOTES:
  Run after `maiyulao-cad batch` to find which drawing(s) in a 50-drawing folder define a
  specific spec, material grade, or table parameter before zooming into that single file.")]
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
  maiyulao-cad schema crop")]
    Schema {
        /// Optional subcommand name (e.g. inspect, search, crop, pdf, svg, health, annotate, mcp)
        command: Option<String>,
        /// Compatibility flag (schema always outputs JSON)
        #[arg(long)]
        json: bool,
    },
    /// Start native pure-Rust JSON-RPC 2.0 stdio MCP Server (15 consolidated tools, zero Python)
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad mcp
AI AGENT NOTES:
  Speaks newline-delimited JSON-RPC 2.0 or Content-Length LSP framing over stdin/stdout
  (protocolVersion 2024-11-05) with 15 consolidated tools: cad_inspect, cad_search, cad_query,
  cad_stats, cad_loops, cad_crop, cad_svg, cad_pdf, cad_frames, cad_audit, cad_health,
  cad_annotate, cad_diff, cad_tile, and cad_batch. Zero Python or ODA required.")]
    Mcp,
    /// Export pure-Rust layer-grouped vector SVG (supports --bbox/--norm, themes & .ctb)
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad svg drawing.dwg -o drawing.svg --json
  maiyulao-cad svg drawing.dwg -o detail.svg --bbox -1660,-560,-460,-100 --theme dark --json
  maiyulao-cad svg drawing.dwg -o center.svg --norm 0.25,0.25,0.75,0.75 --max-px 1600 --json
AI AGENT NOTES:
  Produces clean <g data-layer=\"...\"> grouped vector SVG with XML-escaped text and
  PaperSpace VIEWPORT clipping, matching `crop` viewport projection math 1:1.")]
    Svg {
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
    },
    /// Compute 0-100 CAD drawing engineering hygiene score & A-F grade with diagnostics
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad health drawing.dwg --json
  maiyulao-cad health drawing.dwg --layout Model --json
AI AGENT NOTES:
  Evaluates empty layouts, overridden dimensions, missing XREFs/images, 3D/proprietary
  ODA fallback risk, missing title block/design notes, and heavy layer-0 placement.")]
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
    /// Non-destructively draw AI review revision clouds & callouts on a dedicated DXF layer
    #[command(after_long_help = "\
EXAMPLES:
  maiyulao-cad annotate drawing.dwg -o reviewed.dxf --note \"1200,850,Check beam depth, verify stirrups\" --json
  maiyulao-cad annotate drawing.dwg -o reviewed.dxf --notes-json notes.json --include-audit --json
AI AGENT NOTES:
  * Strictly refuses to overwrite the input CAD file (must specify a distinct -o .dxf path).
  * --note is repeatable; parses the first 2 commas (`x,y,message`) so messages can contain commas.
  * --include-audit automatically adds overridden dimension anomalies from `audit`.")]
    Annotate {
        /// Path to source .dwg or .dxf file
        file: String,
        /// Output .dxf file path (must differ from input file)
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
        /// Target DXF layer for AI review clouds, leaders, and callouts
        #[arg(long, default_value = "AI_REVIEW_NOTES")]
        layer: String,
        /// Layout name (default: auto)
        #[arg(long, default_value = "auto")]
        layout: String,
        /// Disable automatic UCS rotation normalization
        #[arg(long)]
        no_rotate: bool,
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
    if let Some(b) = bbox {
        Ok(Some(parse_bbox4(b)?))
    } else if let Some(n) = norm {
        let (u0, v0, u1, v1) = parse_bbox4(n)?;
        validate_norm4(u0, v0, u1, v1)?;
        let ins = inspect_impl(file, layout, auto_rotate)?;
        let bb = ins
            .bbox
            .ok_or_else(|| "Cannot compute --norm on empty drawing".to_string())?;
        Ok(Some((
            bb.xmin + bb.width * u0.min(u1),
            bb.ymax - bb.height * v0.max(v1),
            bb.xmin + bb.width * u0.max(u1),
            bb.ymax - bb.height * v0.min(v1),
        )))
    } else {
        Ok(None)
    }
}

fn parse_review_note_arg(raw: &str) -> Result<ReviewAnnotation, String> {
    let mut parts = raw.splitn(3, ',');
    let x_s = parts
        .next()
        .ok_or_else(|| format!("Invalid --note '{raw}': expected 'x,y,message'"))?
        .trim();
    let y_s = parts
        .next()
        .ok_or_else(|| format!("Invalid --note '{raw}': expected 'x,y,message'"))?
        .trim();
    let msg_s = parts
        .next()
        .ok_or_else(|| format!("Invalid --note '{raw}': expected 'x,y,message'"))?
        .trim();
    if msg_s.is_empty() {
        return Err(format!("Invalid --note '{raw}': message must not be empty"));
    }
    let x: f64 = x_s
        .parse()
        .map_err(|_| format!("Invalid --note '{raw}': invalid x coordinate '{x_s}'"))?;
    let y: f64 = y_s
        .parse()
        .map_err(|_| format!("Invalid --note '{raw}': invalid y coordinate '{y_s}'"))?;
    if !x.is_finite() || !y.is_finite() {
        return Err(format!("Invalid --note '{raw}': coordinates must be finite"));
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
        .map_err(|e| format!("Invalid notes JSON '{path}': {e}"))?;
    let arr_val = if val.is_array() {
        val
    } else if let Some(n) = val.get("notes").filter(|v| v.is_array()) {
        n.clone()
    } else if let Some(a) = val.get("annotations").filter(|v| v.is_array()) {
        a.clone()
    } else {
        return Err(format!(
            "Invalid notes JSON '{path}': expected JSON array or object with 'notes' array"
        ));
    };
    serde_json::from_value::<Vec<ReviewAnnotation>>(arr_val)
        .map_err(|e| format!("Invalid notes JSON schema '{path}': {e}"))
}

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn parse_csv_list(items: &[String]) -> Vec<String> {
    items
        .iter()
        .flat_map(|s| s.split(','))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn truncate_json_array(val: Option<&mut Value>, cap: usize) -> (usize, bool) {
    let Some(Value::Array(arr)) = val else {
        return (0, false);
    };
    let total = arr.len();
    if total > cap {
        arr.truncate(cap);
        (total, true)
    } else {
        (total, false)
    }
}

fn cap_text_rows_byte_budget(val: Option<&mut Value>, max_bytes: usize) -> bool {
    let Some(Value::Array(arr)) = val else {
        return false;
    };
    if arr.is_empty() {
        return false;
    }
    let current_bytes = serde_json::to_string_pretty(arr).map(|s| s.len()).unwrap_or(0);
    if current_bytes <= max_bytes {
        return false;
    }
    let mut kept = 0usize;
    let mut acc_bytes = 4usize;
    for item in arr.iter() {
        let item_len = serde_json::to_string_pretty(item).map(|s| s.len() + 4).unwrap_or(64);
        if kept > 0 && acc_bytes + item_len > max_bytes {
            break;
        }
        acc_bytes += item_len;
        kept += 1;
    }
    arr.truncate(kept.max(1));
    true
}

fn format_inspect_json(
    res: &InspectOutput,
    preview_out: Option<&RenderOutcome>,
    fields: Option<&str>,
    full: bool,
    include_entities: bool,
    max_texts: usize,
) -> Value {
    if full && fields.is_none() {
        return json!({
            "inspect": res,
            "preview": preview_out,
        });
    }

    let mut val = serde_json::to_value(res).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ok".into(), Value::Bool(true));
        if !full {
            let entity_rows_total = res.entity_rows.len();
            let entity_rows_omitted = !include_entities;
            if entity_rows_omitted {
                obj.remove("entity_rows");
            }
            let (texts_total, texts_truncated) =
                truncate_json_array(obj.get_mut("texts"), max_texts);
            let (dims_total, dims_truncated) =
                truncate_json_array(obj.get_mut("dims"), max_texts);
            let (text_rows_total, mut text_rows_truncated) =
                truncate_json_array(obj.get_mut("text_rows"), max_texts);
            if max_texts <= 150 && cap_text_rows_byte_budget(obj.get_mut("text_rows"), 24_000) {
                text_rows_truncated = true;
            }

            obj.insert("summary_mode".into(), Value::Bool(true));
            obj.insert("texts_total".into(), json!(texts_total));
            obj.insert("texts_truncated".into(), json!(texts_truncated));
            obj.insert("dims_total".into(), json!(dims_total));
            obj.insert("dims_truncated".into(), json!(dims_truncated));
            obj.insert("text_rows_total".into(), json!(text_rows_total));
            obj.insert("text_rows_truncated".into(), json!(text_rows_truncated));
            obj.insert("entity_rows_total".into(), json!(entity_rows_total));
            obj.insert("entity_rows_omitted".into(), json!(entity_rows_omitted));
            obj.insert(
                "hint".into(),
                json!("Use --full, --include-entities, --max-texts N, --fields ..., or `search` for targeted lookups."),
            );
        }

        if let Some(csv) = fields {
            let wanted: HashSet<&str> = csv
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            if !wanted.is_empty() {
                obj.retain(|k, _| {
                    k == "ok"
                        || k.ends_with("_truncated")
                        || k.ends_with("_total")
                        || wanted.contains(k.as_str())
                });
            }
        }
    }

    json!({
        "inspect": val,
        "preview": preview_out,
    })
}

fn classify_error(msg: &str) -> (&'static str, &'static str) {
    let low = msg.to_ascii_lowercase();
    if msg.contains("FileNotFound")
        || low.contains("does not exist")
        || low.contains("no such file")
        || low.contains("not found:")
    {
        (
            "FILE_NOT_FOUND",
            "Verify the input file or directory path exists and is readable.",
        )
    } else if msg.contains("InvalidBBox")
        || msg.contains("--norm expects")
        || msg.contains("Expected 4 comma-separated numbers")
        || msg.contains("Invalid float:")
        || msg.contains("BBox coordinates must be finite")
    {
        (
            "INVALID_BBOX",
            "Pass --bbox xmin,ymin,xmax,ymax or --norm u0,v0,u1,v1 in [0..1]",
        )
    } else if msg.contains("EmptyFile")
        || low.contains("empty drawing")
        || low.contains("no drawable bounding box")
        || low.contains("no layouts found")
        || low.contains("no non-empty layouts")
    {
        (
            "EMPTY_DRAWING",
            "The file is empty or contains no drawable entities/layouts; check --layout or file size.",
        )
    } else if msg.contains("Unsupported extension")
        || msg.contains("UnsupportedTileFormat")
        || msg.contains("UnsupportedEPSG")
        || msg.contains("Unsupported SHX")
        || low.contains("unsupported")
    {
        (
            "UNSUPPORTED_FORMAT",
            "Supported CAD inputs are .dwg (AC1009-AC1032) and .dxf; tile formats are png or jpg.",
        )
    } else if msg.contains("DwgReadError")
        || msg.contains("DxfReadError")
        || msg.contains("acadrust panicked")
        || msg.contains("Invalid regex")
        || low.contains("parse")
    {
        (
            "PARSE_ERROR",
            "Check file integrity, DWG/DXF header, or regex syntax; run `maiyulao-cad doctor --json` if needed.",
        )
    } else {
        (
            "RUNTIME_ERROR",
            "Inspect the error message or run `maiyulao-cad schema` / `maiyulao-cad doctor --json` for valid options.",
        )
    }
}

fn print_json_pretty<T: serde::Serialize>(val: &T) -> Result<(), String> {
    let s = serde_json::to_string_pretty(val).map_err(|e| format!("json serialize: {e}"))?;
    println!("{s}");
    Ok(())
}

fn print_json_compact<T: serde::Serialize>(val: &T) -> Result<(), String> {
    let s = serde_json::to_string(val).map_err(|e| format!("json serialize: {e}"))?;
    println!("{s}");
    Ok(())
}

fn build_doctor_json() -> Value {
    let font_ok = load_font_bytes(None).is_some();
    let allocator = if cfg!(not(target_os = "android")) {
        "mimalloc"
    } else {
        "system"
    };
    serde_json::json!({
        "ok": true,
        "version": CORE_VERSION,
        "runtime": "pure-rust-standalone",
        "allocator": allocator,
        "python_required": false,
        "oda_required": false,
        "engines": {
            "parser": "acadrust 0.6.9",
            "rasterizer": "tiny-skia 0.11 + fontdue 0.9",
            "vector_pdf": "krilla 0.8 (CJK subsetting + ToUnicode)",
            "topology": "i_overlay 9.2 + planar half-edge",
            "spatial_index": "rstar 0.14",
            "ctb_parser": "native flate2"
        },
        "cjk_font_detected": font_ok
    })
}

fn run() -> Result<(), String> {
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
    match cli.command {
        Commands::Doctor { json } => {
            let obj = build_doctor_json();
            if json {
                print_json_pretty(&obj)?;
            } else {
                let font_ok = obj["cjk_font_detected"].as_bool().unwrap_or(false);
                let allocator = obj["allocator"].as_str().unwrap_or("system");
                println!("cadpeek-rs {}", CORE_VERSION);
                println!("Runtime     : Pure-Rust standalone (ZERO Python / ZERO ODA / ZERO PyMuPDF)");
                println!("Allocator   : {}", allocator);
                println!("Parser      : acadrust 0.6.9 (native binary DWG AC1009..AC1032 + DXF)");
                println!("Rasterizer  : tiny-skia 0.11 + fontdue 0.9 (PaperSpace VIEWPORT + CTB + Grid)");
                println!("Vector PDF  : krilla 0.8 (multi-page + CJK font subsetting + searchable text)");
                println!("Topology    : i_overlay 9.2 + rstar 0.14 (unbounded segment stitching)");
                println!("CJK Font    : {}", if font_ok { "OK (detected)" } else { "MISSING (install fonts-noto-cjk)" });
            }
        }
        Commands::Inspect {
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
            max_texts,
            json,
        } => {
            let res = inspect_impl(&file, &layout, !no_rotate)?;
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
            if json {
                let val = format_inspect_json(
                    &res,
                    preview_out.as_ref(),
                    fields.as_deref(),
                    full,
                    include_entities,
                    max_texts,
                );
                if full || fields.is_some() {
                    print_json_pretty(&val)?;
                } else {
                    print_json_compact(&val)?;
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
                if res.layouts.len() > 1 {
                    let names: Vec<String> = res
                        .layouts
                        .iter()
                        .map(|l| format!("{}({})", l.name, l.entities))
                        .collect();
                    println!("Layouts      : {}", names.join(", "));
                }
                if res.probe.tianzheng_suspected {
                    println!("WARNING      : Tianzheng markers detected: {:?}", res.probe.tianzheng_markers);
                }
                if let Some(po) = preview_out {
                    println!(
                        "Preview JPG  : {} ({}x{}, {:.1} KB, drawn={})",
                        po.out_path, po.width, po.height, po.size_kb, po.drawn_primitives
                    );
                }
            }
        }
        Commands::Search {
            file,
            pattern,
            regex,
            layout,
            no_rotate,
            limit,
            json,
        } => {
            let out = search_file_rs(&file, &pattern, regex, &layout, !no_rotate, limit)?;
            if json {
                print_json_pretty(&out)?;
            } else {
                println!(
                    "Layout: {} | Hits: {} (returned {}, truncated={})",
                    out.active_layout, out.hit_count, out.returned_hits, out.truncated
                );
                for (i, h) in out.hits.iter().take(50).enumerate() {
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
        }
        Commands::Query {
            file,
            layout,
            no_rotate,
            bbox,
            layer,
            entity_type,
            block,
            include_points,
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
            let etypes = parse_csv_list(&entity_type);
            let res = query_scene_entities_rs_opts(
                &file,
                &layout,
                !no_rotate,
                bb,
                &layers,
                &etypes,
                block.as_deref(),
                include_points,
                limit,
            )?;
            if json {
                print_json_pretty(&res)?;
            } else {
                println!(
                    "Layout: {} | Units: {} | Matched: {} (returned={}, truncated={})",
                    res.active_layout, res.units.name, res.total, res.returned, res.truncated
                );
                for (i, ent) in res.entities.iter().take(50).enumerate() {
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
        Commands::Loops {
            file,
            layout,
            no_rotate,
            layer,
            bbox,
            min_area,
            no_vertices,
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
            let res = extract_closed_loops_rs_opts(
                &file,
                &layout,
                !no_rotate,
                &layers,
                bb,
                min_area,
                !no_vertices,
                limit,
            )?;
            if json {
                print_json_pretty(&res)?;
            } else {
                println!(
                    "Layout: {} | Loops: {} (returned={}, truncated={}) | Net Area: {:.2} ({:?} m2)",
                    res.active_layout,
                    res.total,
                    res.returned,
                    res.truncated,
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
        }
        Commands::Crop {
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
        } => {
            if split_frames {
                let res = split_frames_export_with_shx_rs(
                    &file,
                    &out,
                    &layout,
                    !no_rotate,
                    &theme,
                    max_px,
                    max_kb,
                    false,
                    ctb.as_deref(),
                    font.as_deref(),
                    grid,
                    shx_dir.as_deref(),
                )?;
                if json {
                    print_json_pretty(&res)?;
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
                let resolved_bbox = resolve_bbox_or_norm(
                    &file,
                    &layout,
                    !no_rotate,
                    bbox.as_deref(),
                    norm.as_deref(),
                )?;
                let res = render_file_with_options(
                    &file,
                    &out,
                    &layout,
                    !no_rotate,
                    &theme,
                    resolved_bbox,
                    max_px,
                    max_kb,
                    font.as_deref(),
                    ctb.as_deref(),
                    grid,
                    &[],
                    shx_dir.as_deref(),
                )?;
                let labels_out = if let Some(ref lp) = labels_json {
                    Some(export_labels_json_rs(
                        &file,
                        lp,
                        &layout,
                        !no_rotate,
                        resolved_bbox,
                        res.width,
                        res.height,
                        res.bbox,
                    )?)
                } else {
                    None
                };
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
                        println!(
                            "Labels JSON  : {} ({} labels)",
                            lo.out_json_path, lo.label_count
                        );
                    }
                }
            }
        }
        Commands::Pdf {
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
        } => {
            if split_frames {
                let res = split_frames_export_rs(
                    &file,
                    &out,
                    &layout,
                    !no_rotate,
                    &theme,
                    1200,
                    150,
                    true,
                    ctb.as_deref(),
                    font.as_deref(),
                    grid,
                )?;
                if json {
                    print_json_pretty(&res)?;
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
            } else {
                let bb = match bbox {
                    Some(ref s) => Some(parse_bbox4(s)?),
                    None => None,
                };
                let res = export_pdf_impl(
                    &file,
                    &out,
                    &layout,
                    !no_rotate,
                    &theme,
                    bb,
                    font.as_deref(),
                    ctb.as_deref(),
                    grid,
                )?;
                if json {
                    print_json_pretty(&res)?;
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
        Commands::Frames {
            file,
            layout,
            no_rotate,
            export_dir,
            export_pdf,
            theme,
            max_px,
            max_kb,
            json,
        } => {
            if export_dir.is_none() && export_pdf.is_none() {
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
                let res = export_frames_unified_rs(
                    &file,
                    &layout,
                    !no_rotate,
                    export_dir.as_deref(),
                    export_pdf.as_deref(),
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
            let bb = match bbox {
                Some(ref s) => Some(parse_bbox4(s)?),
                None => None,
            };
            if instances {
                let bb_arr = bb.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
                let res = list_block_instances_rs_opts(
                    &file,
                    &layout,
                    !no_rotate,
                    block.as_deref(),
                    bb_arr,
                    layer.as_deref(),
                    limit,
                )?;
                if json {
                    print_json_pretty(&res)?;
                } else {
                    println!(
                        "Layout: {} | Instances: {} (returned={}, truncated={})",
                        res.active_layout, res.total, res.returned, res.truncated
                    );
                    for (i, inst) in res.instances.iter().take(50).enumerate() {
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
            } else {
                let res = stats_impl(&file, &layout, !no_rotate, layer.as_deref(), bb)?;
                if let Some(ref dir) = csv_dir {
                    let d = Path::new(dir);
                    fs::create_dir_all(d).map_err(|e| format!("Failed creating csv-dir: {e}"))?;
                    let mut b_csv = String::from("\u{feff}block,count,dynamic_count,layers\n");
                    for b in &res.by_block {
                        b_csv.push_str(&format!(
                            "{},{},{},{}\n",
                            csv_escape(&b.block),
                            b.count,
                            b.dynamic_count,
                            csv_escape(&b.layers.join(";"))
                        ));
                    }
                    fs::write(d.join("blocks.csv"), b_csv)
                        .map_err(|e| format!("Failed writing blocks.csv: {e}"))?;

                    let mut l_csv =
                        String::from("\u{feff}layer,entity_count,total_length,closed_area\n");
                    for l in &res.by_layer {
                        l_csv.push_str(&format!(
                            "{},{},{:.3},{:.3}\n",
                            csv_escape(&l.layer),
                            l.entity_count,
                            l.total_length,
                            l.closed_area
                        ));
                    }
                    fs::write(d.join("layers.csv"), l_csv)
                        .map_err(|e| format!("Failed writing layers.csv: {e}"))?;
                }
                if json {
                    print_json_pretty(&res)?;
                } else {
                    println!(
                        "Layout: {} | Visible: {} | Inserts: {} | Length: {:.2} | Closed Area: {:.2}",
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
                        println!(
                            "  {:30} ents={:<6} len={:<12.2} area={:.2}",
                            l.layer, l.entity_count, l.total_length, l.closed_area
                        );
                    }
                }
            }
        }
        Commands::Audit {
            file,
            layout,
            no_rotate,
            json,
        } => {
            let res = audit_impl(&file, &layout, !no_rotate)?;
            if json {
                print_json_pretty(&res)?;
            } else {
                println!(
                    "Audit Layout: {} | Dims: {} (anomalies: {}) | Leaders bound: {}",
                    res.active_layout,
                    res.total_dims,
                    res.dim_anomalies.len(),
                    res.leader_bindings.len()
                );
                println!(
                    "Topology    : {} open segments -> {} stitched cycles | i_overlay shapes: {} | net area: {:.2}",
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
                for ac in res.area_checks.iter().take(10) {
                    println!(
                        "  [AREA {}] claimed={:.2} m2 matched={:?} diff={:?}% ({})",
                        ac.status, ac.claimed_m2, ac.matched_loop_area_m2, ac.rel_diff_pct, ac.text
                    );
                }
            }
        }
        Commands::Diff {
            file_a,
            file_b,
            layout,
            no_rotate,
            tol,
            pdf,
            jpg,
            json,
        } => {
            let res = diff_impl(
                &file_a,
                &file_b,
                &layout,
                !no_rotate,
                tol,
                pdf.as_deref(),
                jpg.as_deref(),
            )?;
            if json {
                print_json_pretty(&res)?;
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
        Commands::Tile {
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
            ctb,
            font,
            shx_dir,
            json,
        } => {
            let res = generate_tiles_with_shx_rs(
                &file,
                &out,
                &layout,
                !no_rotate,
                &theme,
                min_zoom,
                max_zoom,
                tile_size,
                &format,
                epsg,
                font.as_deref(),
                ctb.as_deref(),
                shx_dir.as_deref(),
            )?;
            if json {
                print_json_pretty(&res)?;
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
                println!("Viewer: {}", res.index_html_path);
            }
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
            let res = batch_catalog_rs(
                &input_dir,
                &out,
                effective_recursive,
                &layout,
                !no_rotate,
                max_files,
            )?;
            if json {
                print_json_pretty(&res)?;
            } else {
                println!(
                    "Batch Catalog -> {} (files={}, ok={}, err={}, {} ms)",
                    res.out_dir, res.total_files, res.succeeded, res.failed, res.elapsed_ms
                );
                println!("  JSON  : {}", res.catalog_json_path);
                println!("  CSV   : {}", res.catalog_csv_path);
                println!("  JSONL : {}", res.catalog_jsonl_path);
            }
        }
        Commands::CatalogSearch {
            catalog_dir,
            query,
            regex,
            limit,
            json,
        } => {
            let res = search_catalog_rs(&catalog_dir, &query, regex, limit)?;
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
        }
        Commands::Schema { command, json: _ } => {
            let val = match command {
                Some(ref cmd) => schema::build_command_schema(cmd)?,
                None => schema::build_top_schema(),
            };
            print_json_pretty(&val)?;
        }
        Commands::Mcp => {
            run_mcp_stdio_server()?;
        }
        Commands::Svg {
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
        } => {
            let resolved_bbox = resolve_bbox_or_norm(
                &file,
                &layout,
                !no_rotate,
                bbox.as_deref(),
                norm.as_deref(),
            )?;
            let res = export_svg_rs(
                &file,
                &out,
                &layout,
                !no_rotate,
                &theme,
                resolved_bbox,
                max_px,
                ctb.as_deref(),
            )?;
            if json {
                print_json_pretty(&res)?;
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
        }
        Commands::Health {
            file,
            layout,
            no_rotate,
            json,
        } => {
            let res = compute_health_rs(&file, &layout, !no_rotate)?;
            if json {
                print_json_pretty(&res)?;
            } else {
                println!(
                    "Health [{}]: {}/100 (Grade {}) | visible={}, texts={}, tables={}, oda_fallback={}",
                    res.layout,
                    res.score,
                    res.grade,
                    res.visible_entities,
                    res.text_count,
                    res.table_count,
                    res.needs_oda_fallback
                );
                for f in &res.findings {
                    println!(
                        "  [{} | {} | -{}] {} -> {}",
                        f.severity, f.code, f.deduction, f.message, f.recommendation
                    );
                }
            }
        }
        Commands::Annotate {
            file,
            out,
            note,
            notes_json,
            include_audit,
            layer,
            layout,
            no_rotate,
            json,
        } => {
            let mut all_notes: Vec<ReviewAnnotation> = Vec::new();
            if let Some(ref np) = notes_json {
                all_notes.extend(parse_notes_json_file(np)?);
            }
            for raw_note in &note {
                all_notes.push(parse_review_note_arg(raw_note)?);
            }
            let res = annotate_review_dxf_with_opts(
                &file,
                &out,
                &all_notes,
                include_audit,
                Some(&layer),
                &layout,
                !no_rotate,
            )?;
            if json {
                print_json_pretty(&res)?;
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
            let (error_code, hint) = classify_error(&e);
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
            if error_code == "INVALID_BBOX" {
                ExitCode::from(2)
            } else {
                ExitCode::from(1)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_classify_error_codes() {
        assert_eq!(classify_error("FileNotFound: /tmp/a.dwg").0, "FILE_NOT_FOUND");
        assert_eq!(classify_error("Expected 4 comma-separated numbers, got: '1,2'").0, "INVALID_BBOX");
        assert_eq!(classify_error("EmptyFile: /tmp/empty.dwg").0, "EMPTY_DRAWING");
        assert_eq!(classify_error("Unsupported extension: .txt").0, "UNSUPPORTED_FORMAT");
        assert_eq!(classify_error("Invalid regex: unclosed group").0, "PARSE_ERROR");
        assert_eq!(classify_error("something unexpected").0, "RUNTIME_ERROR");
    }

    #[test]
    fn test_schema_builders_cover_commands() {
        let top = schema::build_top_schema();
        let cmds = top["commands"].as_array().unwrap();
        assert_eq!(cmds.len(), 19);
        for name in [
            "doctor",
            "inspect",
            "search",
            "query",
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
            Commands::Crop { max_kb, .. } => assert_eq!(max_kb, 100),
            _ => panic!("expected Crop"),
        }
    }

    #[test]
    fn test_format_inspect_json_preserves_dims_and_safety_flags_with_fields() {
        use _rust_core::{BBoxDict, DimItem, ProbeInfo};
        use std::collections::HashMap;
        let out = InspectOutput {
            probe: ProbeInfo {
                version_code: None,
                tianzheng_suspected: false,
                tianzheng_markers: Vec::new(),
                file_size_bytes: 10,
                skipped_records: 0,
                recovered_errors: 0,
                unknown_entities: 0,
                extended_entities: 0,
                diag_count: 0,
            },
            active_layout: "Model".to_string(),
            raw_layout: "Model".to_string(),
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
            layouts: Vec::new(),
            rich_other_layouts: Vec::new(),
            entity_types: HashMap::new(),
            layers_counts: HashMap::new(),
            aci_counts: HashMap::new(),
            texts: Vec::new(),
            text_rows: Vec::new(),
            vertical_labels: Vec::new(),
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
            has_3d: HashMap::new(),
            needs_oda_fallback: false,
            oda_fallback_reason: None,
            warning_counts: HashMap::new(),
            warning_samples: HashMap::new(),
            entity_rows: Vec::new(),
            geodata: None,
            diagonal_headers: Vec::new(),
            stitched_tables: Vec::new(),
            ole_tables: Vec::new(),
            xref_status: Vec::new(),
            missing_shx_fonts: Vec::new(),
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
        let expected = if cfg!(not(target_os = "android")) {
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
                command: Commands::Query { no_rotate: true, .. }
            })
        ));

        let lp = Cli::try_parse_from(["maiyulao-cad", "loops", "a.dwg", "--no-rotate"]);
        assert!(matches!(
            lp,
            Ok(Cli {
                command: Commands::Loops { no_rotate: true, .. }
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
                command: Commands::Annotate { layout, no_rotate: true, .. }
            }) if layout == "Layout1"
        ));
    }
}
