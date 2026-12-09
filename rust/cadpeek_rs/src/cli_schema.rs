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
        "commands": [
            {
                "name": "doctor",
                "summary": "Environment & built-in pure-Rust engine self-check",
                "key_flags": ["--json"],
                "output_kind": "json"
            },
            {
                "name": "inspect",
                "summary": "Inspect CAD structure, title_block, design_notes, tables, dims, geodata & xrefs (context-safe summary by default)",
                "key_flags": ["--fields", "--max-texts", "--include-entities", "--full", "--preview", "--grid", "--json"],
                "output_kind": "json+optional-jpeg"
            },
            {
                "name": "search",
                "summary": "Search text, MTEXT, MULTILEADER, DIMENSION, tables & design notes with CAD coordinates and suggested_bbox",
                "key_flags": ["--regex", "--layout", "--no-rotate", "--limit", "--json"],
                "output_kind": "json"
            },
            {
                "name": "query",
                "summary": "Spatial RTree query for normalized CAD entities by bbox, layer, entity type & block name",
                "key_flags": ["--layout", "--no-rotate", "--bbox", "--layer", "--type", "--block", "--include-points", "--limit", "--json"],
                "output_kind": "json"
            },
            {
                "name": "loops",
                "summary": "Extract closed planar polygon loops with exact area, $INSUNITS m2 conversion & contained text labels",
                "key_flags": ["--layout", "--no-rotate", "--layer", "--bbox", "--min-area", "--no-vertices", "--limit", "--json"],
                "output_kind": "json"
            },
            {
                "name": "crop",
                "summary": "Render full drawing, cropped region (--bbox/--norm), or split frames (--split-frames) to JPEG",
                "key_flags": ["-o/--out", "--bbox", "--norm", "--grid", "--max-px", "--max-kb", "--theme", "--split-frames", "--labels-json", "--json"],
                "output_kind": "jpeg+json"
            },
            {
                "name": "pdf",
                "summary": "Export pure-Rust searchable vector PDF with CJK font subsetting (--layout all, --split-frames)",
                "key_flags": ["-o/--out", "--layout", "--bbox", "--grid", "--theme", "--ctb", "--split-frames", "--json"],
                "output_kind": "pdf+json"
            },
            {
                "name": "frames",
                "summary": "Detect multi-frame drawing sheets and optionally batch-export JPGs / multi-page PDF",
                "key_flags": ["--export-dir", "--export-pdf", "--max-px", "--max-kb", "--json"],
                "output_kind": "json+optional-assets"
            },
            {
                "name": "stats",
                "summary": "Compute block BOM counts, per-layer lengths & closed areas, or full per-INSERT/MINSERT instances",
                "key_flags": ["--instances", "--block", "--layer", "--bbox", "--limit", "--csv-dir", "--json"],
                "output_kind": "json+optional-csv"
            },
            {
                "name": "audit",
                "summary": "Engineering audit: dimension override anomalies, rstar leader binding & i_overlay closed-loop areas",
                "key_flags": ["--layout", "--no-rotate", "--json"],
                "output_kind": "json"
            },
            {
                "name": "diff",
                "summary": "3-tier spatial/semantic revision diff between two CAD files with optional redline PDF/JPG",
                "key_flags": ["--tol", "--pdf", "--jpg", "--json"],
                "output_kind": "json+optional-redline"
            },
            {
                "name": "tile",
                "summary": "Generate multi-zoom Slippy XYZ or Deep-Zoom tile pyramid, per-tile label index & Leaflet viewer",
                "key_flags": ["-o/--out", "--min-zoom", "--max-zoom", "--tile-size", "--format", "--epsg", "--json"],
                "output_kind": "tiles+tilemap.json"
            },
            {
                "name": "batch",
                "summary": "Batch-inspect a folder of DWG/DXF drawings in parallel and build a searchable catalog",
                "key_flags": ["-o/--out", "--recursive", "--no-recursive", "--max-files", "--json"],
                "output_kind": "catalog-files+json"
            },
            {
                "name": "catalog-search",
                "summary": "Search across a batch-indexed CAD catalog directory (title blocks, tables, notes, texts)",
                "key_flags": ["--regex", "--limit", "--json"],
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
                "summary": "Start native pure-Rust JSON-RPC 2.0 stdio MCP Server (15 consolidated tools, zero Python)",
                "key_flags": [],
                "output_kind": "jsonrpc-stdio"
            },
            {
                "name": "svg",
                "summary": "Export pure-Rust layer-grouped vector SVG (supports --bbox/--norm, themes & .ctb)",
                "key_flags": ["-o/--out", "--bbox", "--norm", "--theme", "--max-px", "--ctb", "--json"],
                "output_kind": "svg+json"
            },
            {
                "name": "health",
                "summary": "Compute 0-100 CAD drawing engineering hygiene score & A-F grade with diagnostics",
                "key_flags": ["--layout", "--no-rotate", "--json"],
                "output_kind": "json"
            },
            {
                "name": "annotate",
                "summary": "Non-destructively draw AI review revision clouds & callouts on a dedicated DXF layer",
                "key_flags": ["-o/--out", "--layout", "--no-rotate", "--note", "--notes-json", "--include-audit", "--layer", "--json"],
                "output_kind": "dxf+json"
            }
        ],
        "agent_invariants": [
            "Always pass --json on commands for pure machine-readable JSON on stdout (failures emit {ok:false,error_code,message,hint}).",
            "inspect --json defaults to context-safe summary_mode: entity_rows omitted, texts/text_rows/dims capped at 150; use --fields, --max-texts, --include-entities, or --full when deeper data is needed.",
            "--norm expects [0..1] fractions (u0,v0,u1,v1), NOT 0..1000.",
            "--bbox xmin,ymin,xmax,ymax accepts negative coordinates directly without extra quoting.",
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
            "summary": "Inspect CAD structure, texts, dims, tables, title_block, design_notes, geodata & xrefs",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name ('auto', 'Model', or PaperSpace name)"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--preview", None, "path", None, None, false, "Optional path to simultaneously render an overview JPEG"),
                flag("--theme", None, "string", Some(json!("color")), Some(&["color", "dark", "bw"]), false, "Color theme for --preview"),
                flag("--ctb", None, "path", None, None, false, "Optional AutoCAD .ctb plot-style file for --preview"),
                flag("--grid", None, "bool", Some(json!(false)), None, false, "Overlay CAD world coordinate ruler grid on --preview"),
                flag("--max-px", None, "integer", Some(json!(980)), None, false, "Max image edge in pixels for --preview"),
                flag("--max-kb", None, "integer", Some(json!(98)), None, false, "Target max JPEG file size in KB for --preview"),
                flag("--fields", None, "csv", None, None, false, "Comma-separated top-level inspect fields to project"),
                flag("--full", None, "bool", Some(json!(false)), None, false, "Include full unfiltered entity_rows, texts, text_rows & dims"),
                flag("--include-entities", None, "bool", Some(json!(false)), None, false, "Include entity_rows in summary mode"),
                flag("--max-texts", None, "integer", Some(json!(150)), None, false, "Cap texts, text_rows & dims in summary mode"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": [
                "inspect", "preview",
                "inspect.ok", "inspect.probe", "inspect.active_layout", "inspect.bbox", "inspect.title_block",
                "inspect.design_notes", "inspect.native_tables", "inspect.grid_tables",
                "inspect.texts", "inspect.dims", "inspect.geodata", "inspect.xref_status",
                "inspect.needs_oda_fallback", "inspect.summary_mode", "inspect.texts_total",
                "inspect.texts_truncated", "inspect.dims_total", "inspect.dims_truncated",
                "inspect.text_rows_total", "inspect.text_rows_truncated",
                "inspect.entity_rows_total", "inspect.hint"
            ],
            "examples": [
                "maiyulao-cad inspect drawing.dwg --json",
                "maiyulao-cad inspect drawing.dwg --fields title_block,grid_tables,design_notes,bbox --json",
                "maiyulao-cad inspect drawing.dwg --preview overview.jpg --grid --max-kb 98 --json"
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
            "summary": "Spatial RTree query for normalized CAD entities by bbox, layer, entity type & block name",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--bbox", None, "string", None, None, false, "Optional CAD world bbox: xmin,ymin,xmax,ymax"),
                flag("--layer", None, "csv", None, None, false, "Comma-separated layer filter (e.g. A-WALL,A-DOOR)"),
                flag("--type", None, "csv", None, None, false, "Comma-separated entity type filter (e.g. LINE,ARC,INSERT)"),
                flag("--block", None, "string", None, None, false, "Filter entities inside a named block reference"),
                flag("--include-points", None, "bool", Some(json!(false)), None, false, "Include full geometry vertex coordinates on each entity"),
                flag("--limit", None, "integer", Some(json!(200)), None, false, "Maximum number of entities to return (0 = unlimited)"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "active_layout", "units", "missing_shx_fonts", "total", "returned", "truncated", "entities"],
            "examples": [
                "maiyulao-cad query drawing.dwg --layer A-WALL --type LINE,ARC --json",
                "maiyulao-cad query drawing.dwg --bbox -100,-100,500,500 --include-points --json"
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
            "summary": "Engineering audit: dimension override anomalies, rstar leader binding & i_overlay closed-loop areas",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON")
            ],
            "json_output_keys": ["ok", "active_layout", "total_dims", "dim_anomalies", "leader_bindings", "open_segments_processed", "stitched_open_cycles", "overlay_shapes_count", "total_net_area_cad", "area_checks"],
            "examples": ["maiyulao-cad audit drawing.dwg --json"]
        }),
        "diff" => json!({
            "command": "diff",
            "summary": "3-tier spatial/semantic revision diff between two CAD files with optional redline PDF/JPG",
            "args": [
                arg_pos("file_a", "path", true, "Baseline (old) .dwg or .dxf file"),
                arg_pos("file_b", "path", true, "Revised (new) .dwg or .dxf file")
            ],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--tol", None, "number", Some(json!(5.0)), None, false, "Spatial matching tolerance in CAD world units"),
                flag("--pdf", None, "path", None, None, false, "Optional redline vector PDF output path"),
                flag("--jpg", None, "path", None, None, false, "Optional redline JPEG output path"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON diff summary")
            ],
            "json_output_keys": ["ok", "layout", "total_a", "total_b", "unchanged", "added", "removed", "modified", "changes", "redline_pdf", "redline_jpg"],
            "examples": ["maiyulao-cad diff v1.dwg v2.dwg --jpg redline.jpg --pdf redline.pdf --json"]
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
                flag("--format", None, "string", Some(json!("png")), Some(&["png", "jpg"]), false, "Tile image format"),
                flag("--epsg", None, "integer", None, None, false, "Optional EPSG code override"),
                flag("--ctb", None, "path", None, None, false, "Optional AutoCAD .ctb plot-style file"),
                flag("--font", None, "path", None, None, false, "Optional explicit TTF/TTC/OTF CJK font file path"),
                flag("--shx-dir", None, "path", None, None, false, "Directory containing AutoCAD .shx fonts"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON summary")
            ],
            "json_output_keys": ["ok", "out_dir", "tilemap_path", "index_html_path", "mode", "tile_count", "skipped_empty_tiles", "bounds", "cad_bbox", "wgs84_bbox", "epsg", "indexed_entities", "indexed_labels", "elapsed_ms"],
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
            "args": [arg_pos("command", "string", false, "Optional subcommand name")],
            "flags": [
                flag("--json", None, "bool", Some(json!(false)), None, false, "No-op compatibility flag (schema always outputs JSON)")
            ],
            "json_output_keys": ["ok", "tool", "version", "commands", "agent_invariants", "exit_codes"],
            "examples": ["maiyulao-cad schema", "maiyulao-cad schema crop"]
        }),
        "mcp" => json!({
            "command": "mcp",
            "summary": "Start native pure-Rust JSON-RPC 2.0 stdio MCP Server (15 consolidated tools, zero Python)",
            "args": [],
            "flags": [],
            "mcp_tools": [
                "cad_inspect", "cad_search", "cad_query", "cad_stats", "cad_loops",
                "cad_crop", "cad_svg", "cad_pdf", "cad_frames", "cad_audit",
                "cad_health", "cad_annotate", "cad_diff", "cad_tile", "cad_batch"
            ],
            "examples": ["maiyulao-cad mcp"]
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
            "summary": "Compute 0-100 CAD drawing engineering hygiene score & A-F grade with diagnostics",
            "args": [arg_pos("file", "path", true, "Path to .dwg or .dxf file")],
            "flags": [
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON health report")
            ],
            "json_output_keys": ["ok", "file", "layout", "score", "grade", "visible_entities", "text_count", "table_count", "needs_oda_fallback", "findings", "summary"],
            "examples": ["maiyulao-cad health drawing.dwg --json"]
        }),
        "annotate" => json!({
            "command": "annotate",
            "summary": "Non-destructively draw AI review revision clouds & callouts on a dedicated DXF layer",
            "args": [arg_pos("file", "path", true, "Path to source .dwg or .dxf file")],
            "flags": [
                flag("--out", Some("-o"), "path", None, None, true, "Output .dxf file path (must differ from input file)"),
                flag("--note", None, "string[]", None, None, false, "Repeatable review callout: \"x,y,message\" (commas allowed in message)"),
                flag("--notes-json", None, "path", None, None, false, "Optional JSON file containing [{x,y,message,radius?,severity?}]"),
                flag("--include-audit", None, "bool", Some(json!(false)), None, false, "Automatically include overridden dimension anomalies from audit"),
                flag("--layer", None, "string", Some(json!("AI_REVIEW_NOTES")), None, false, "Target DXF layer for AI review annotations"),
                flag("--layout", None, "string", Some(json!("auto")), None, false, "Layout name ('auto', 'Model', or PaperSpace name)"),
                flag("--no-rotate", None, "bool", Some(json!(false)), None, false, "Disable automatic UCS rotation normalization (write notes directly in raw WCS)"),
                flag("--json", None, "bool", Some(json!(false)), None, false, "Output machine-readable JSON metadata")
            ],
            "json_output_keys": ["ok", "input_path", "out_dxf_path", "layer", "annotations_added", "audit_anomalies_added"],
            "examples": [
                "maiyulao-cad annotate drawing.dwg -o reviewed.dxf --note \"1200,850,Check beam depth, verify stirrups\" --json",
                "maiyulao-cad annotate drawing.dwg -o reviewed.dxf --notes-json notes.json --include-audit --json"
            ]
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
        let l = flag_names("loops");
        assert!(l.contains(&"--no-rotate".to_string()), "loops schema missing --no-rotate: {l:?}");
        let a = flag_names("annotate");
        assert!(a.contains(&"--layout".to_string()), "annotate schema missing --layout: {a:?}");
        assert!(a.contains(&"--no-rotate".to_string()), "annotate schema missing --no-rotate: {a:?}");
    }
}
