//! Machine-readable command & parameter schema introspection for `maiyulao-cad`.

use crate::CORE_VERSION;
use serde_json::{json, Value};

fn flag(name: &str, short: Option<&str>, ty: &str, default: Option<Value>, enum_vals: Option<&[&str]>, required: bool, desc: &str) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("name".into(), json!(name));
    if let Some(s) = short {
        obj.insert("short".into(), json!(s));
    }
    obj.insert("type".into(), json!(ty));
    obj.insert("required".into(), json!(required));
    if let Some(d) = default {
        obj.insert("default".into(), d);
    }
    if let Some(ev) = enum_vals {
        obj.insert("enum".into(), json!(ev));
    }
    obj.insert("description".into(), json!(desc));
    Value::Object(obj)
}

fn arg_pos(name: &str, ty: &str, required: bool, desc: &str) -> Value {
    json!({
        "name": name,
        "type": ty,
        "required": required,
        "description": desc
    })
}

pub fn build_top_schema() -> Value {
    json!({
        "ok": true,
        "tool": "maiyulao-cad",
        "version": CORE_VERSION,
        "runtime": "pure-rust-standalone",
        "global_flags": ["--allow-external-xrefs"],
        "commands": [
            {
                "name": "inspect",
                "summary": "Inspect CAD file (title_block, design_notes, tables, frames, dims, geodata, xrefs), .dst sheet set, or batch-index a directory into a searchable catalog",
                "key_flags": ["--fields", "--max-texts", "--budget-tokens", "--include-entities", "--include-occluded", "--full", "--preview", "--grid", "-o/--out", "--recursive", "--no-recursive", "--max-files", "--context", "--save-context", "--json"],
                "output_kind": "json+optional-jpeg-or-catalog"
            },
            {
                "name": "query",
                "summary": "Unified search & spatial R*-Tree query: text/regex search (file or catalog dir), geometry filtering, block instance/ATTRIB expansion, or match-by-example (--like-bbox)",
                "key_flags": ["--text", "--regex", "--instances", "--like-bbox", "--allow-scale", "--allow-mirror", "--with-axes", "--layout", "--no-rotate", "--bbox", "--norm", "--layer", "--type", "--block", "--include-points", "--include-occluded", "--offset", "--limit", "--context", "--save-context", "--json"],
                "output_kind": "json"
            },
            {
                "name": "measure",
                "summary": "Unified engineering takeoff: block BOM counts, per-layer lengths & areas (--csv-dir), block instances (--instances), or closed polygon loops (--loops)",
                "key_flags": ["--layout", "--bbox", "--norm", "--layer", "--no-rotate", "--block", "--loops", "--min-area", "--no-vertices", "--instances", "--unit", "--scale", "--include-nonplot-layers", "--include-occluded", "--gap-tol", "--csv-dir", "--offset", "--limit", "--context", "--save-context", "--json"],
                "output_kind": "json+optional-csv"
            },
            {
                "name": "render",
                "summary": "Unified output-polymorphic CAD renderer: JPEG/PNG crops, OCG-layered vector .pdf, layer-grouped .svg, split frames (--split-frames / --export-cad-dir), or GIS/GeoJSON/GCP tiles (--tiles)",
                "key_flags": ["-o/--out", "--layout", "--bbox", "--norm", "--layer", "--no-rotate", "--theme", "--max-px", "--max-kb", "--ctb", "--grid", "--labels-json", "--split-frames", "--export-cad-dir", "--tiles", "--gcp", "--format", "--context", "--save-context", "--json"],
                "output_kind": "jpeg|pdf|svg|tiles|dwg+json"
            },
            {
                "name": "audit",
                "summary": "Unified engineering QA audit with objective hygiene findings, dimension override anomalies, leader binding, closed-loop area checks, external standards/layer-state/AutoLISP probes & pluggable domain profiles (--domain aec|mcad)",
                "key_flags": ["--layout", "--bbox", "--norm", "--layer", "--no-rotate", "--domain", "--standards", "--layer-state", "--lisp", "--with-axes", "--gap-tol", "--context", "--save-context", "--json"],
                "output_kind": "json"
            },
            {
                "name": "diff",
                "summary": "3-tier spatial/semantic revision diff between two CAD files with optional RANSAC --auto-align, --with-axes & redline PDF/JPG (-o/--out, --pdf, --jpg)",
                "key_flags": ["-o/--out", "--tol", "--auto-align", "--with-axes", "--pdf", "--jpg", "--theme", "--layout", "--no-rotate", "--json"],
                "output_kind": "json+optional-redline"
            },
            {
                "name": "annotate",
                "summary": "Non-destructively draw AI review revision clouds & callouts on a dedicated layer to a new .dxf or .dwg file",
                "key_flags": ["-o/--out", "--layout", "--no-rotate", "--note", "--notes-json", "--include-audit", "--layer", "--allow-lossy-dwg", "--json"],
                "output_kind": "dxf|dwg+json"
            },
            {
                "name": "doctor",
                "summary": "Environment & built-in pure-Rust engine self-check",
                "key_flags": ["--json"],
                "output_kind": "json"
            },
            {
                "name": "schema",
                "summary": "Machine-readable command & parameter schema introspection for AI Agents",
                "key_flags": ["[command]"],
                "output_kind": "json"
            },
            {
                "name": "mcp",
                "summary": "Start native pure-Rust JSON-RPC 2.0 stdio MCP Server (7 orthogonal core tools by default, or --profile full for all 15 legacy tools)",
                "key_flags": ["--profile"],
                "output_kind": "jsonrpc-stdio"
            }
        ],
        "legacy_aliases": [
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
            "pmi"
        ],
        "agent_invariants": [
            "Always pass --json on commands for pure machine-readable JSON on stdout (failures emit {ok:false,error_code,message,hint}).",
            "inspect --json defaults to context-safe summary_mode: entity_rows omitted, texts/dims/callout_clusters capped at 80; pass a directory to inspect to build a searchable catalog.",
            "query supports spatial RTree filters, --text <pattern> (file or catalog directory), and --instances; measure handles BOM stats and --loops; render routes by -o extension (.pdf/.svg/.jpg) or --tiles.",
            "--norm expects [0..1] fractions (u0,v0,u1,v1), NOT 0..1000; --bbox xmin,ymin,xmax,ymax accepts negative coordinates directly.",
            "Keep VLM crops <=100KB (--max-kb 100 --max-px 1200) and always check needs_oda_fallback in inspect output."
        ],
        "exit_codes": {
            "0": "Success",
            "1": "Runtime, I/O, format, or parse error",
            "2": "CLI argument / usage error"
        }
    })
}

pub fn build_command_schema(cmd: &str) -> Result<Value, String> {
    let key = cmd.trim().to_ascii_lowercase();
    let detail = match key.as_str() {
        "doctor" => json!({
            "command": "doctor",
            "summary": "Environment & built-in pure-Rust engine self-check",
            "args": [],
            "flags": [
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "version", "runtime", "allocator", "python_required", "oda_required", "engines", "cjk_font_detected"],
            "examples": ["maiyulao-cad doctor --json"]
        }),
        "inspect" => json!({
            "command": "inspect",
            "summary": "Inspect CAD file (title_block, design_notes, tables, frames, dims, geodata, xrefs) or batch-index a directory into a searchable catalog",
            "args": [arg_pos("path", "path", true, "Path to .dwg/.dxf file or directory of drawings")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name ('auto', 'Model', or PaperSpace name)"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--preview", None, "path", None, None, false, "Optional path to simultaneously render an overview JPEG (file mode)"),
                flag("--theme", None, "string", Some(json!("color")), Some(&["color", "dark", "bw"]), false, "Color theme for --preview"),
                flag("--ctb", None, "path", None, None, false, "Optional AutoCAD .ctb plot-style file for --preview"),
                flag("--grid", None, "bool", Some(json!(false)), None, false, "Overlay CAD world coordinate ruler grid on --preview"),
                flag("--max-px", None, "integer", Some(json!(980)), None, false, "Max image edge in pixels for --preview"),
                flag("--max-kb", None, "integer", Some(json!(98)), None, false, "Target max JPEG file size in KB for --preview"),
                flag("--fields", None, "csv", None, None, false, "Comma-separated top-level inspect fields to project"),
                flag("--full", None, "bool", Some(json!(false)), None, false, "Include full unfiltered texts, dims & callout_clusters (entity_rows still requires --include-entities)"),
                flag("--include-entities", None, "bool", Some(json!(false)), None, false, "Include entity_rows (omitted by default even in --full mode)"),
                flag("--include-occluded", None, "bool", Some(json!(false)), None, false, "Include texts occluded behind higher-draw-order WIPEOUT masks"),
                flag("--max-texts", None, "integer", Some(json!(80)), None, false, "Cap texts, dims & callout_clusters in summary mode"),
                flag("--budget-tokens", None, "integer", None, None, false, "Optional approximate token budget for --json inspect output (prunes lower-priority arrays with retrieval_hints)"),
                flag("--out", Some("-o"), "path", None, None, false, "Catalog output directory when <path> is a directory (default: <path>/.cadpeek_catalog)"),
                flag("--recursive", None, "bool", Some(json!(true)), None, false, "Recursively scan subdirectories when <path> is a directory"),
                flag("--no-recursive", None, "bool", Some(json!(false)), None, false, "Disable recursive subdirectory scanning in directory mode"),
                flag("--max-files", None, "integer", None, None, false, "Optional max number of files to process in directory mode"),
                flag("--context", None, "json|path", None, None, false, "Inline ProjectContext JSON or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)"),
                flag("--save-context", None, "bool", Some(json!(false)), None, false, "Atomically merge and persist answered --context fields into <drawing_dir>/.maiyulao-context.toml"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": [
                "inspect", "preview",
                "inspect.ok", "inspect.probe", "inspect.active_layout", "inspect.bbox",
                "inspect.sheet_bbox", "inspect.extents_bbox", "inspect.bbox_outliers_excluded",
                "inspect.title_block",
                "inspect.design_notes", "inspect.native_tables", "inspect.grid_tables", "inspect.frames",
                "inspect.texts", "inspect.dims", "inspect.geodata", "inspect.xref_status",
                "inspect.needs_oda_fallback", "inspect.summary_mode", "inspect.texts_total",
                "inspect.texts_truncated", "inspect.dims_total", "inspect.dims_truncated",
                "inspect.entity_rows_total", "inspect.entity_rows_omitted", "inspect.hint"
            ],
            "examples": [
                "maiyulao-cad inspect drawing.dwg --json",
                "maiyulao-cad inspect drawing.dwg --fields title_block,grid_tables,design_notes,frames,bbox --json",
                "maiyulao-cad inspect drawing.dwg --preview overview.jpg --grid --max-kb 98 --json",
                "maiyulao-cad inspect ./drawings -o ./catalog --json"
            ]
        }),
        "search" => json!({
            "command": "search",
            "summary": "Search text, MTEXT, MULTILEADER, DIMENSION, tables & design notes with CAD coordinates",
            "args": [
                arg_pos("file", "path", true, "Path to .dwg or .dxf file"),
                arg_pos("pattern", "string", true, "Substring (case-insensitive) or regex pattern (with --regex)")
            ],
            "flags": [
                flag("--regex", None, "bool", Some(json!(false)), None, false, "Interpret PATTERN as a regular expression"),
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--limit", None, "integer", Some(json!(100)), None, false, "Maximum number of hits to return"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "query", "active_layout", "hit_count", "returned_hits", "truncated", "hits"],
            "examples": ["maiyulao-cad search drawing.dwg \"M10|DN100|DOOR\" --regex --json"]
        }),
        "query" => json!({
            "command": "query",
            "summary": "Unified search & spatial RTree query: text/regex search (file or catalog dir), geometry filtering, or block instance/ATTRIB expansion",
            "args": [arg_pos("path", "path", true, "Path to .dwg/.dxf file (or catalog/drawing directory when --text is set)")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--bbox", None, "string", None, None, false, "Optional CAD world bbox: xmin,ymin,xmax,ymax"),
                flag("--norm", None, "string", None, None, false, "Optional normalized bbox in [0..1]: u0,v0,u1,v1"),
                flag("--layer", None, "csv", None, None, false, "Comma-separated layer filter (e.g. A-WALL,A-DOOR)"),
                flag("--type", None, "csv", None, None, false, "Comma-separated entity type filter (e.g. LINE,ARC,INSERT, or ANY_TEXT)"),
                flag("--block", None, "string", None, None, false, "Filter entities or block instances by block name"),
                flag("--include-points", None, "bool", Some(json!(false)), None, false, "Include full geometry vertex coordinates on each entity"),
                flag("--include-occluded", None, "bool", Some(json!(false)), None, false, "Include entities occluded behind higher-draw-order WIPEOUT masks"),
                flag("--text", None, "string", None, None, false, "Text or regex pattern to search texts, tables & notes (or catalog directory)"),
                flag("--regex", None, "bool", Some(json!(false)), None, false, "Interpret --text pattern as a regular expression"),
                flag("--instances", None, "bool", Some(json!(false)), None, false, "Expand INSERT/MINSERT block instances with coordinates, rotation & ATTRIBs"),
                flag("--like-bbox", None, "string", None, None, false, "Match-by-example template bbox (xmin,ymin,xmax,ymax) to find all similar exploded symbols"),
                flag("--min-score", None, "number", Some(json!(0.85)), None, false, "Minimum geometric similarity score in [0..1] for --like-bbox"),
                flag("--allow-scale", None, "bool", Some(json!(false)), None, false, "Allow scaled copies (0.5x..2.0x) when matching --like-bbox"),
                flag("--allow-mirror", None, "bool", Some(json!(false)), None, false, "Allow mirrored copies when matching --like-bbox"),
                flag("--with-axes", None, "bool", Some(json!(false)), None, false, "Attach structural axis grid coordinates (e.g. '2-3轴交B-C轴') to every item"),
                flag("--offset", None, "integer", Some(json!(0)), None, false, "Zero-based cursor offset for pagination"),
                flag("--limit", None, "integer", Some(json!(200)), None, false, "Maximum number of items to return (0 = unlimited for geometry/instances)"),
                flag("--context", None, "json|path", None, None, false, "Inline ProjectContext JSON or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)"),
                flag("--save-context", None, "bool", Some(json!(false)), None, false, "Atomically merge and persist answered --context fields into <drawing_dir>/.maiyulao-context.toml"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "active_layout", "units", "total", "offset", "returned", "truncated", "next_offset", "entities", "hits", "instances", "results", "template", "total_matches", "matches"],
            "examples": [
                "maiyulao-cad query drawing.dwg --layer A-WALL --type LINE,ARC --json",
                "maiyulao-cad query drawing.dwg --bbox -100,-100,500,500 --include-points --json",
                "maiyulao-cad query drawing.dwg --text \"M10|DN100\" --regex --json",
                "maiyulao-cad query ./drawings --text \"TITLE\" --json",
                "maiyulao-cad query drawing.dwg --instances --layer A-DOOR --json"
            ]
        }),
        "measure" => json!({
            "command": "measure",
            "summary": "Unified engineering takeoff: block BOM counts, per-layer lengths & closed areas (--csv-dir), block instances (--instances), or closed polygon loops (--loops)",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--bbox", None, "string", None, None, false, "Optional CAD world bbox: xmin,ymin,xmax,ymax"),
                flag("--norm", None, "string", None, None, false, "Optional normalized bbox in [0..1]: u0,v0,u1,v1"),
                flag("--layer", None, "csv", None, None, false, "Comma-separated layer filter (e.g. A-WALL,A-AREA)"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--block", None, "string", None, None, false, "Filter --instances output by block name substring"),
                flag("--loops", None, "bool", Some(json!(false)), None, false, "Extract individual closed planar polygon loops with area_m2 and contained_texts"),
                flag("--min-area", None, "number", Some(json!(0.0)), None, false, "Minimum polygon area in CAD squared units (when --loops is set)"),
                flag("--no-vertices", None, "bool", Some(json!(false)), None, false, "Omit polygon vertex coordinates from --loops output"),
                flag("--instances", None, "bool", Some(json!(false)), None, false, "Emit full per-INSERT/MINSERT coordinates, rotation, scale, handle & attributes"),
                flag("--unit", None, "string", Some(json!("auto")), None, false, "Explicit unit override (auto|mm|cm|m|in|ft)"),
                flag("--scale", None, "number", None, None, false, "Linear scale multiplier (e.g. 20 for 1:20 detail views)"),
                flag("--include-nonplot-layers", None, "bool", Some(json!(false)), None, false, "Include non-plotting layers (Defpoints / Layer.plot=false) in area/loop calculations"),
                flag("--include-occluded", None, "bool", Some(json!(false)), None, false, "Include entities occluded behind higher-draw-order WIPEOUT masks in area/length/loop calculations"),
                flag("--gap-tol", None, "number", None, None, false, "Optional endpoint snapping tolerance in CAD world units to close small open-segment drafting gaps"),
                flag("--csv-dir", None, "path", None, None, false, "Optional directory to export blocks.csv & layers.csv"),
                flag("--offset", None, "integer", Some(json!(0)), None, false, "Zero-based cursor offset for pagination (with --instances)"),
                flag("--limit", None, "integer", Some(json!(200)), None, false, "Max loops or instances to return (0 = unlimited)"),
                flag("--context", None, "json|path", None, None, false, "Inline ProjectContext JSON or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)"),
                flag("--save-context", None, "bool", Some(json!(false)), None, false, "Atomically merge and persist answered --context fields into <drawing_dir>/.maiyulao-context.toml"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "active_layout", "ucs_deg", "total_visible_entities", "total_inserts", "total_linear_length", "total_closed_area", "by_block", "by_layer", "total_net_area", "total_net_area_m2", "loops", "instances"],
            "examples": [
                "maiyulao-cad measure drawing.dwg --csv-dir ./bom_csv --json",
                "maiyulao-cad measure drawing.dwg --loops --layer A-AREA --min-area 10 --json",
                "maiyulao-cad measure drawing.dwg --instances --block DOOR --json"
            ]
        }),
        "render" => json!({
            "command": "render",
            "summary": "Unified output-polymorphic CAD renderer: JPEG/PNG crops, vector .pdf, layer-grouped .svg, split frames (--split-frames), or tiles (--tiles)",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--out", Some("-o"), "path", None, None, true, "Output path (.jpg/.png/.pdf/.svg, or directory when --split-frames or --tiles is set)"),
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name ('auto', 'all' for multi-page PDF, 'Model', or PaperSpace name)"),
                flag("--bbox", None, "string", None, None, false, "CAD world bbox: xmin,ymin,xmax,ymax"),
                flag("--norm", None, "string", None, None, false, "Normalized bbox in [0..1]: u0,v0,u1,v1"),
                flag("--layer", None, "csv", None, None, false, "Optional layer filter"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--theme", None, "string", Some(json!("color")), Some(&["color", "dark", "bw"]), false, "Color theme"),
                flag("--max-px", None, "integer", Some(json!(1200)), None, false, "Max output edge in pixels (8..4096)"),
                flag("--max-kb", None, "integer", Some(json!(100)), None, false, "Target max JPEG size in KB (use <=100 for VLM)"),
                flag("--ctb", None, "path", None, None, false, "Optional AutoCAD .ctb plot-style file"),
                flag("--grid", None, "bool", Some(json!(false)), None, false, "Overlay CAD world coordinate ruler grid"),
                flag("--font", None, "path", None, None, false, "Optional explicit TTF/TTC/OTF CJK font file path"),
                flag("--shx-dir", None, "path", None, None, false, "Directory containing AutoCAD .shx fonts"),
                flag("--labels-json", None, "path", None, None, false, "Export grounded pixel/world bounding boxes for visible text/labels to JSON (raster mode)"),
                flag("--split-frames", None, "bool", Some(json!(false)), None, false, "Auto-detect all drawing frames and export per-frame JPEG or PDF"),
                flag("--export-cad-dir", None, "path", None, None, false, "Optional directory to physically split detected frames into standalone .dwg or .dxf files"),
                flag("--cad-format", None, "string", Some(json!("dwg")), Some(&["dwg", "dxf"]), false, "Format for --export-cad-dir (dwg or dxf)"),
                flag("--tiles", None, "bool", Some(json!(false)), None, false, "Generate multi-zoom Slippy XYZ or Deep-Zoom tile pyramid into -o directory"),
                flag("--min-zoom", None, "integer", Some(json!(0)), None, false, "Minimum zoom level (when --tiles is set)"),
                flag("--max-zoom", None, "integer", Some(json!(4)), None, false, "Maximum zoom level (when --tiles is set)"),
                flag("--tile-size", None, "integer", Some(json!(256)), None, false, "Tile width/height in pixels (when --tiles is set)"),
                flag("--format", None, "string", Some(json!("png")), Some(&["png", "jpg", "geojson"]), false, "Tile output format (when --tiles is set)"),
                flag("--epsg", None, "integer", None, None, false, "Optional EPSG code override (when --tiles is set)"),
                flag("--gcp", None, "string[]", None, None, false, "Repeatable Ground Control Point 'cad_x,cad_y,lon,lat' (>=2 for 4-param satellite overlay)"),
                flag("--context", None, "json|path", None, None, false, "Inline ProjectContext JSON or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)"),
                flag("--save-context", None, "bool", Some(json!(false)), None, false, "Atomically merge and persist answered --context fields into <drawing_dir>/.maiyulao-context.toml"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON metadata")
            ],
            "json_output_keys": ["ok", "out_path", "width", "height", "size_kb", "layout", "bbox", "total_pages", "elements_written", "tile_count", "labels_json"],
            "examples": [
                "maiyulao-cad render drawing.dwg -o overview.jpg --grid --max-px 1200 --max-kb 100 --json",
                "maiyulao-cad render drawing.dwg -o drawing.pdf --layout all --json",
                "maiyulao-cad render drawing.dwg -o drawing.svg --theme dark --json",
                "maiyulao-cad render map.dwg -o ./tiles --tiles --min-zoom 0 --max-zoom 4 --json"
            ]
        }),
        "loops" => json!({
            "command": "loops",
            "summary": "Extract closed planar polygon loops with exact area, $INSUNITS m2 conversion & contained text labels",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--layer", None, "csv", None, None, false, "Comma-separated layer filter (e.g. A-WALL,A-AREA)"),
                flag("--bbox", None, "string", None, None, false, "Optional CAD world bbox: xmin,ymin,xmax,ymax"),
                flag("--min-area", None, "number", Some(json!(0.0)), None, false, "Minimum polygon area in CAD squared units"),
                flag("--no-vertices", None, "bool", Some(json!(false)), None, false, "Omit polygon vertex coordinates from output"),
                flag("--gap-tol", None, "number", None, None, false, "Optional endpoint snapping tolerance in CAD world units to close small open-segment drafting gaps"),
                flag("--limit", None, "integer", Some(json!(200)), None, false, "Maximum number of loops to return (0 = unlimited)"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "active_layout", "units", "total", "returned", "truncated", "total_net_area", "total_net_area_m2", "loops"],
            "examples": [
                "maiyulao-cad loops drawing.dwg --layer A-WALL --min-area 10 --json",
                "maiyulao-cad loops drawing.dwg --bbox 0,0,1000,1000 --no-vertices --json"
            ]
        }),
        "crop" => json!({
            "command": "crop",
            "summary": "Render full drawing, cropped region (--bbox/--norm), or split frames (--split-frames) to JPEG",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--out", Some("-o"), "path", None, None, true, "Output JPEG path (or output directory when --split-frames is set)"),
                flag("--bbox", None, "string", None, None, false, "CAD world bbox: xmin,ymin,xmax,ymax"),
                flag("--norm", None, "string", None, None, false, "Normalized bbox in [0..1]: u0,v0,u1,v1"),
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--theme", None, "string", Some(json!("color")), Some(&["color", "dark", "bw"]), false, "Color theme"),
                flag("--max-px", None, "integer", Some(json!(1200)), None, false, "Max output edge in pixels (8..4096)"),
                flag("--max-kb", None, "integer", Some(json!(100)), None, false, "Target max JPEG size in KB (use <=100 for VLM)"),
                flag("--ctb", None, "path", None, None, false, "Optional AutoCAD .ctb plot-style file"),
                flag("--grid", None, "bool", Some(json!(false)), None, false, "Overlay CAD world coordinate ruler grid"),
                flag("--font", None, "path", None, None, false, "Optional explicit TTF/TTC/OTF CJK font file path"),
                flag("--split-frames", None, "bool", Some(json!(false)), None, false, "Auto-detect all drawing frames and export one JPEG per frame"),
                flag("--shx-dir", None, "path", None, None, false, "Directory containing AutoCAD .shx fonts"),
                flag("--labels-json", None, "path", None, None, false, "Export grounded pixel/world bounding boxes for visible text/labels to JSON"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON metadata")
            ],
            "json_output_keys": ["ok", "out_path", "width", "height", "size_kb", "layout", "bbox", "drawn_primitives", "text_drawn", "labels_json"],
            "examples": [
                "maiyulao-cad crop drawing.dwg -o full.jpg --grid --max-px 1200 --max-kb 100 --json",
                "maiyulao-cad crop drawing.dwg -o detail.jpg --bbox -1660,-560,-460,-100 --labels-json labels.json --max-kb 100 --json",
                "maiyulao-cad crop drawing.dwg -o center.jpg --norm 0.35,0.35,0.65,0.65 --max-kb 100 --json"
            ]
        }),
        "pdf" => json!({
            "command": "pdf",
            "summary": "Export pure-Rust vector PDF (supports --layout all, --split-frames & CJK font subsetting)",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--out", Some("-o"), "path", None, None, true, "Output PDF path (or directory when --split-frames is set)"),
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name ('auto', 'all', 'Model', or PaperSpace name)"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--theme", None, "string", Some(json!("color")), Some(&["color", "dark", "bw"]), false, "Color theme"),
                flag("--bbox", None, "string", None, None, false, "CAD world bbox: xmin,ymin,xmax,ymax"),
                flag("--ctb", None, "path", None, None, false, "Optional AutoCAD .ctb plot-style file"),
                flag("--grid", None, "bool", Some(json!(false)), None, false, "Overlay CAD world coordinate ruler grid"),
                flag("--font", None, "path", None, None, false, "Optional explicit TTF/TTC/OTF CJK font file path"),
                flag("--split-frames", None, "bool", Some(json!(false)), None, false, "Auto-detect all frames and export per-frame PDFs"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON metadata")
            ],
            "json_output_keys": ["ok", "out_path", "total_pages", "size_kb", "pages"],
            "examples": ["maiyulao-cad pdf drawing.dwg -o drawing.pdf --layout all --json"]
        }),
        "frames" => json!({
            "command": "frames",
            "summary": "Detect multi-frame drawing sheets and optionally batch-export JPGs / multi-page PDF",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--export-dir", None, "path", None, None, false, "Optional directory to export one JPEG per detected frame"),
                flag("--export-pdf", None, "path", None, None, false, "Optional path to export a multi-page vector PDF"),
                flag("--export-cad-dir", None, "path", None, None, false, "Optional directory to physically split detected frames into standalone .dwg or .dxf files"),
                flag("--cad-format", None, "string", Some(json!("dwg")), Some(&["dwg", "dxf"]), false, "Format for --export-cad-dir (dwg or dxf)"),
                flag("--theme", None, "string", Some(json!("color")), Some(&["color", "dark", "bw"]), false, "Color theme"),
                flag("--max-px", None, "integer", Some(json!(980)), None, false, "Max edge in pixels for exported frame JPEGs"),
                flag("--max-kb", None, "integer", Some(json!(98)), None, false, "Target max KB for exported frame JPEGs"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "file", "active_layout", "ucs_deg", "frame_count", "total_frames_detected", "frames_truncated", "frames", "out_dir", "frames_json_path", "combined_pdf_path", "items"],
            "examples": ["maiyulao-cad frames drawing.dwg --json"]
        }),
        "stats" => json!({
            "command": "stats",
            "summary": "Compute block BOM counts, per-layer lengths & closed areas, or full per-INSERT/MINSERT instances",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--layer", None, "string", None, None, false, "Filter statistics or instances to a specific layer name"),
                flag("--bbox", None, "string", None, None, false, "Optional CAD world bbox filter: xmin,ymin,xmax,ymax"),
                flag("--instances", None, "bool", Some(json!(false)), None, false, "Emit full per-INSERT/MINSERT coordinates, rotation, scale, handle & attributes"),
                flag("--block", None, "string", None, None, false, "Filter --instances output by block name substring"),
                flag("--limit", None, "integer", Some(json!(500)), None, false, "Max block instances to return when --instances is set"),
                flag("--csv-dir", None, "path", None, None, false, "Optional directory to export blocks.csv & layers.csv"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["probe", "active_layout", "ucs_deg", "total_visible_entities", "total_inserts", "total_linear_length", "total_closed_area", "by_block", "by_layer", "ok", "units", "total", "returned", "truncated", "instances"],
            "examples": [
                "maiyulao-cad stats drawing.dwg --csv-dir ./bom_csv --json",
                "maiyulao-cad stats drawing.dwg --instances --layer A-DOOR --json"
            ]
        }),
        "audit" => json!({
            "command": "audit",
            "summary": "Engineering QA audit with objective hygiene findings, dimension override anomalies, rstar leader binding & i_overlay closed-loop areas",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--bbox", None, "string", None, None, false, "Optional CAD world bbox: xmin,ymin,xmax,ymax"),
                flag("--norm", None, "string", None, None, false, "Optional normalized bbox in [0..1]: u0,v0,u1,v1"),
                flag("--layer", None, "csv", None, None, false, "Optional comma-separated layer filter"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--domain", None, "string", Some(json!("core")), Some(&["core", "aec", "mcad"]), false, "Audit rule domain profile"),
                flag("--standards", None, "path", None, None, false, "External engineering standards pack (.dws, .dwt, or .toml) for CHECKSTANDARDS compliance audit"),
                flag("--layer-state", None, "path", None, None, false, "External AutoCAD .las layer-state file to validate drawing layer properties against"),
                flag("--lisp", None, "string", None, None, false, "Read-only step-budgeted AutoLISP probe expression (e.g. '(sslength (ssget \"X\"))')"),
                flag("--with-axes", None, "bool", Some(json!(false)), None, false, "Attach structural axis grid coordinates to every anomaly & area check"),
                flag("--gap-tol", None, "number", None, None, false, "Optional endpoint snapping tolerance in CAD world units to close small drafting gaps"),
                flag("--context", None, "json|path", None, None, false, "Inline ProjectContext JSON or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)"),
                flag("--save-context", None, "bool", Some(json!(false)), None, false, "Atomically merge and persist answered --context fields into <drawing_dir>/.maiyulao-context.toml"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "domain", "active_layout", "total_dims", "dim_anomalies", "leader_bindings", "open_segments_processed", "stitched_open_cycles", "overlay_shapes_count", "total_net_area_cad", "area_checks", "health", "aec", "mcad"],
            "examples": ["maiyulao-cad audit drawing.dwg --json"]
        }),
        "diff" => json!({
            "command": "diff",
            "summary": "3-tier spatial/semantic revision diff between two CAD files with optional redline PDF/JPG (-o/--out, --pdf, --jpg)",
            "args": [
                arg_pos("file_a", "path", true, "Baseline (old) .dwg or .dxf file"),
                arg_pos("file_b", "path", true, "Revised (new) .dwg or .dxf file")
            ],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--tol", None, "number", None, None, false, "Spatial matching tolerance in CAD world units (default: adaptive from drawing scale)"),
                flag("--auto-align", None, "bool", Some(json!(false)), None, false, "Auto-align shifted, rotated, or rescaled drawings via 2D similarity RANSAC before diffing"),
                flag("--with-axes", None, "bool", Some(json!(false)), None, false, "Attach structural axis grid coordinates (from revised drawing B) to every diff change"),
                flag("--out", Some("-o"), "path", None, None, false, "Optional redline output path (auto-routed by .pdf or .jpg/.jpeg extension)"),
                flag("--pdf", None, "path", None, None, false, "Optional redline vector PDF output path"),
                flag("--jpg", None, "path", None, None, false, "Optional redline JPEG output path"),
                flag("--theme", None, "string", Some(json!("color")), Some(&["color", "dark", "bw"]), false, "Color theme for redline output"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON diff summary")
            ],
            "json_output_keys": ["ok", "layout", "total_a", "total_b", "unchanged", "added", "removed", "modified", "changes", "redline_pdf", "redline_jpg", "alignment"],
            "examples": [
                "maiyulao-cad diff v1.dwg v2.dwg -o redline.jpg --json",
                "maiyulao-cad diff v1.dwg v2.dwg --jpg redline.jpg --pdf redline.pdf --json"
            ]
        }),
        "tile" => json!({
            "command": "tile",
            "summary": "Generate multi-zoom Slippy XYZ or Deep-Zoom tile pyramid + self-contained Leaflet viewer",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--out", Some("-o"), "path", None, None, true, "Output directory for tile pyramid, tilemap.json & index.html"),
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--theme", None, "string", Some(json!("color")), Some(&["color", "dark", "bw"]), false, "Color theme"),
                flag("--min-zoom", None, "integer", Some(json!(0)), None, false, "Minimum zoom level (inclusive)"),
                flag("--max-zoom", None, "integer", Some(json!(4)), None, false, "Maximum zoom level (inclusive)"),
                flag("--tile-size", None, "integer", Some(json!(256)), None, false, "Tile width/height in pixels (128..1024)"),
                flag("--format", None, "string", Some(json!("png")), Some(&["png", "jpg", "geojson"]), false, "Tile output format"),
                flag("--epsg", None, "integer", None, None, false, "Optional EPSG code override"),
                flag("--gcp", None, "string[]", None, None, false, "Repeatable Ground Control Point 'cad_x,cad_y,lon,lat' (>=2 for 4-param satellite overlay)"),
                flag("--ctb", None, "path", None, None, false, "Optional AutoCAD .ctb plot-style file"),
                flag("--font", None, "path", None, None, false, "Optional explicit TTF/TTC/OTF CJK font file path"),
                flag("--shx-dir", None, "path", None, None, false, "Directory containing AutoCAD .shx fonts"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON summary")
            ],
            "json_output_keys": ["ok", "out_dir", "tilemap_path", "index_html_path", "mode", "tile_count", "skipped_empty_tiles", "bounds", "cad_bbox", "wgs84_bbox", "epsg", "indexed_entities", "indexed_labels", "elapsed_ms", "gcp_fit", "geojson_path", "feature_count"],
            "examples": ["maiyulao-cad tile map.dwg -o ./tiles --min-zoom 0 --max-zoom 4 --format png --json"]
        }),
        "batch" => json!({
            "command": "batch",
            "summary": "Batch-inspect a folder of DWG/DXF drawings in parallel and build a searchable catalog",
            "args": [arg_pos("input_dir", "path", true, "Input directory containing .dwg / .dxf files")],
            "flags": [
                flag("--out", Some("-o"), "path", None, None, true, "Output catalog directory"),
                flag("--recursive", None, "bool", Some(json!(true)), None, false, "Recursively scan subdirectories (default: true)"),
                flag("--no-recursive", None, "bool", Some(json!(false)), None, false, "Disable recursive subdirectory scanning"),
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name per drawing"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--max-files", None, "integer", None, None, false, "Optional max number of files to process"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON summary")
            ],
            "json_output_keys": ["ok", "out_dir", "total_files", "succeeded", "failed", "catalog_json_path", "catalog_csv_path", "catalog_jsonl_path", "elapsed_ms"],
            "examples": ["maiyulao-cad batch ./drawings -o ./catalog --recursive --json"]
        }),
        "catalog-search" => json!({
            "command": "catalog-search",
            "summary": "Search across a batch-indexed CAD catalog directory (title blocks, tables, notes, texts)",
            "args": [
                arg_pos("catalog_dir", "path", true, "Catalog directory previously generated by batch"),
                arg_pos("query", "string", true, "Substring (case-insensitive) or regex pattern")
            ],
            "flags": [
                flag("--regex", None, "bool", Some(json!(false)), None, false, "Interpret QUERY as a regular expression"),
                flag("--limit", None, "integer", Some(json!(50)), None, false, "Maximum number of matching drawings to return"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "query", "total_hits", "matched_drawings", "total_drawings_searched", "results"],
            "examples": ["maiyulao-cad catalog-search ./catalog \"TITLE\" --json"]
        }),
        "schema" => json!({
            "command": "schema",
            "summary": "Machine-readable command & parameter schema introspection for AI Agents",
            "args": [arg_pos("command", "string", false, "Optional subcommand name (core primitive or legacy alias)")],
            "flags": [
                flag("--json", None, "bool", Some(json!(false)), None, false, "No-op compatibility flag (schema always outputs JSON)")
            ],
            "json_output_keys": ["ok", "tool", "version", "commands", "legacy_aliases", "agent_invariants", "exit_codes"],
            "examples": ["maiyulao-cad schema", "maiyulao-cad schema render", "maiyulao-cad schema measure"]
        }),
        "mcp" => json!({
            "command": "mcp",
            "summary": "Start native pure-Rust JSON-RPC 2.0 stdio MCP Server (7 orthogonal core tools by default; --profile full exposes all 15 legacy tools)",
            "args": [],
            "flags": [
                flag("--profile", None, "string", Some(json!("core")), Some(&["core", "full", "aec", "mcad"]), false, "MCP tool exposure profile (all 7 core + 15 legacy tools remain callable regardless of profile)")
            ],
            "mcp_tools": [
                "cad_inspect", "cad_query", "cad_measure", "cad_render",
                "cad_audit", "cad_diff", "cad_annotate"
            ],
            "mcp_legacy_tools": [
                "cad_inspect", "cad_search", "cad_query", "cad_stats", "cad_loops",
                "cad_crop", "cad_svg", "cad_pdf", "cad_frames", "cad_audit",
                "cad_health", "cad_annotate", "cad_diff", "cad_tile", "cad_batch"
            ],
            "examples": ["maiyulao-cad mcp", "maiyulao-cad mcp --profile full"]
        }),
        "svg" => json!({
            "command": "svg",
            "summary": "Export pure-Rust layer-grouped vector SVG (supports --bbox/--norm, themes & .ctb)",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--out", Some("-o"), "path", None, None, true, "Output SVG file path"),
                flag("--bbox", None, "string", None, None, false, "CAD world bbox: xmin,ymin,xmax,ymax"),
                flag("--norm", None, "string", None, None, false, "Normalized bbox in [0..1]: u0,v0,u1,v1"),
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--theme", None, "string", Some(json!("color")), Some(&["color", "dark", "bw"]), false, "Color theme"),
                flag("--max-px", None, "integer", Some(json!(1600)), None, false, "Max output viewport edge in SVG pixels (8..4096)"),
                flag("--ctb", None, "path", None, None, false, "Optional AutoCAD .ctb plot-style file"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON metadata")
            ],
            "json_output_keys": ["ok", "out_path", "layout", "width", "height", "size_kb", "elements_written", "text_elements", "bbox"],
            "examples": [
                "maiyulao-cad svg drawing.dwg -o drawing.svg --json",
                "maiyulao-cad svg drawing.dwg -o detail.svg --bbox -1660,-560,-460,-100 --theme dark --json"
            ]
        }),
        "health" => json!({
            "command": "health",
            "summary": "Report objective CAD drawing engineering hygiene findings and advisories",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON health report")
            ],
            "json_output_keys": ["ok", "file", "layout", "status", "finding_count", "critical_count", "warning_count", "info_count", "visible_entities", "text_count", "table_count", "needs_oda_fallback", "findings", "summary"],
            "examples": ["maiyulao-cad health drawing.dwg --json"]
        }),
        "annotate" => json!({
            "command": "annotate",
            "summary": "Non-destructively draw AI review revision clouds & callouts on a dedicated layer to a new .dxf or .dwg file",
            "args": [arg_pos("file", "path", true, "Path to source .dwg or .dxf file")],
            "flags": [
                flag("--out", Some("-o"), "path", None, None, true, "Output .dxf or .dwg file path (must differ from input file)"),
                flag("--note", None, "string[]", None, None, false, "Repeatable review callout: \"x,y,message\" (commas allowed in message)"),
                flag("--notes-json", None, "path", None, None, false, "Optional JSON file containing [{x,y,message,radius?,severity?}]"),
                flag("--include-audit", None, "bool", Some(json!(false)), None, false, "Automatically include overridden dimension anomalies from audit"),
                flag("--layer", None, "string", Some(json!("AI_REVIEW_NOTES")), None, false, "Target DXF/DWG layer for AI review annotations"),
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name ('auto', 'Model', or PaperSpace name)"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization (write notes directly in raw WCS)"),
                flag("--allow-lossy-dwg", None, "bool", Some(json!(false)), None, false, "Explicitly allow lossy DWG version upgrade or stripping non-encodable custom records when writing .dwg"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON metadata")
            ],
            "json_output_keys": ["ok", "input_path", "out_dxf_path", "layer", "annotations_added", "audit_anomalies_added"],
            "examples": [
                "maiyulao-cad annotate drawing.dwg -o reviewed.dxf --note \"1200,850,Check beam depth, verify stirrups\" --json",
                "maiyulao-cad annotate drawing.dwg -o reviewed.dwg --notes-json notes.json --include-audit --json"
            ]
        }),
        "match-symbol" => json!({
            "command": "match-symbol",
            "summary": "Legacy alias for `query --like-bbox`: find all rotated/mirrored/scaled copies of an exploded geometric symbol",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--sample-bbox", None, "string", None, None, true, "Example symbol bbox: xmin,ymin,xmax,ymax"),
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--layer", None, "csv", None, None, false, "Comma-separated layer filter"),
                flag("--min-score", None, "number", Some(json!(0.85)), None, false, "Minimum geometric similarity score [0..1]"),
                flag("--allow-scale", None, "bool", Some(json!(false)), None, false, "Allow scaled copies (0.5x..2.0x)"),
                flag("--allow-mirror", None, "bool", Some(json!(false)), None, false, "Allow mirrored copies"),
                flag("--limit", None, "integer", Some(json!(200)), None, false, "Maximum matches to return (0 = unlimited)"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "layout", "template", "min_score", "allow_scale", "allow_mirror", "total_matches", "returned", "truncated", "matches"],
            "examples": ["maiyulao-cad query drawing.dwg --like-bbox 40,40,65,65 --allow-scale --allow-mirror --json"]
        }),
        "axes" => json!({
            "command": "axes",
            "summary": "[AEC Domain] Extract structural axis grid (1..N, A..Z) and optionally locate a CAD point",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation"),
                flag("--locate", None, "string", None, None, false, "Optional CAD point 'x,y' to locate on the axis grid"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "layout", "x_axes", "y_axes", "intersections", "span_bbox", "located"],
            "examples": ["maiyulao-cad axes plan.dwg --locate 7200,4600 --json"]
        }),
        "cross-check" => json!({
            "command": "cross-check",
            "summary": "[AEC Domain] Automatically reconcile Door/Window/Equipment schedules against plan occurrences",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "file", "layout", "schedule_tables_found", "items_checked", "matched", "plan_missing", "plan_extra", "items"],
            "examples": ["maiyulao-cad cross-check arch.dwg --json"]
        }),
        "overlay-check" => json!({
            "command": "overlay-check",
            "summary": "[AEC Domain] Align 2..N discipline drawings by shared axis grid intersections and detect spatial clashes",
            "args": [arg_pos("files", "path[]", true, "Two or more .dwg/.dxf files (first is master reference)")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation"),
                flag("--base-layer", None, "csv", None, None, false, "Layer filter for base drawing"),
                flag("--other-layer", None, "csv", None, None, false, "Layer filter for secondary drawings"),
                flag("--clash-tol", None, "number", Some(json!(0.0)), None, false, "Spatial clash tolerance in base CAD units"),
                flag("--limit", None, "integer", Some(json!(200)), None, false, "Maximum clashes to return"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "base_file", "base_axes", "alignments", "total_clashes", "clashes_truncated", "clashes"],
            "examples": ["maiyulao-cad overlay-check arch.dwg mep.dwg --base-layer S-BEAM --other-layer M-DUCT --json"]
        }),
        "pmi" => json!({
            "command": "pmi",
            "summary": "[MCAD Domain] Extract GD&T feature control frames, GB/T 1800 / ISO 286 fits, threads, chamfers & roughness",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "file", "layout", "gdt_count", "iso286_count", "thread_count", "chamfer_count", "roughness_count", "gdt_frames", "iso286_fits", "threads", "chamfers", "roughness"],
            "examples": ["maiyulao-cad pmi shaft.dwg --json"]
        }),
        other => {
            return Err(format!(
                "Unknown command '{other}' for schema. Run `maiyulao-cad schema` to list all commands."
            ));
        }
    };

    let mut obj = detail.as_object().cloned().unwrap_or_default();
    obj.insert("ok".into(), json!(true));
    obj.insert("tool".into(), json!("maiyulao-cad"));
    obj.insert("version".into(), json!(CORE_VERSION));
    Ok(Value::Object(obj))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flag_names(cmd: &str) -> Vec<String> {
        let s = build_command_schema(cmd).unwrap();
        s["flags"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["name"].as_str().map(String::from))
            .collect()
    }

    #[test]
    fn test_schema_includes_no_rotate_and_layout_flags() {
        let q = flag_names("query");
        assert!(q.contains(&"--no-rotate".to_string()), "query schema missing --no-rotate: {q:?}");
        assert!(q.contains(&"--text".to_string()));
        assert!(q.contains(&"--instances".to_string()));
        assert!(q.contains(&"--norm".to_string()));
        assert!(q.contains(&"--like-bbox".to_string()));
        let l = flag_names("loops");
        assert!(l.contains(&"--no-rotate".to_string()), "loops schema missing --no-rotate: {l:?}");
        let a = flag_names("annotate");
        assert!(a.contains(&"--layout".to_string()), "annotate schema missing --layout: {a:?}");
        assert!(a.contains(&"--no-rotate".to_string()), "annotate schema missing --no-rotate: {a:?}");
        let m = flag_names("measure");
        assert!(m.contains(&"--loops".to_string()));
        assert!(m.contains(&"--instances".to_string()));
        assert!(m.contains(&"--csv-dir".to_string()));
        let r = flag_names("render");
        assert!(r.contains(&"--out".to_string()));
        assert!(r.contains(&"--tiles".to_string()));
        assert!(r.contains(&"--split-frames".to_string()));
        assert!(r.contains(&"--gcp".to_string()));
        assert!(r.contains(&"--export-cad-dir".to_string()));
        let d = flag_names("diff");
        assert!(d.contains(&"--auto-align".to_string()));
        let top = build_top_schema();
        assert_eq!(top["commands"].as_array().unwrap().len(), 10);
        assert_eq!(top["legacy_aliases"].as_array().unwrap().len(), 16);
    }
}
