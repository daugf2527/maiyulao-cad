---
name: maiyulao-cad
description: Read, inspect, search, crop, render, audit, diff, and tile binary AutoCAD .dwg and .dxf engineering drawings using the pure-Rust maiyulao-cad CLI (zero AutoCAD/ODA/Python required). Use whenever an AI Agent needs structured CAD data, title blocks, tables, dimensions, VLM-friendly JPEG crops, searchable vector PDFs, or GIS tile pyramids.
---

# `maiyulao-cad` — Agent-Native CAD Blueprint Reading SOP

## 1. Core Invariants
1. **Always inspect structured data before rendering pixels** — `inspect --json` and `search --json` cost zero image tokens and return exact world coordinates.
2. **Always pass `--json`** on CLI commands so stdout is machine-readable JSON (failures return `{ "ok": false, "error_code": ..., "message": ..., "hint": ... }`).
3. **Never dump full drawings raw into context**:
   - `inspect <file> --json` defaults to `summary_mode: true` (`entity_rows` omitted, `texts`/`text_rows`/`dims` capped at 150).
   - Use `--fields title_block,grid_tables,design_notes,bbox,needs_oda_fallback` to project only required keys.
   - Use `search <file> "<pattern>" --regex --json` for targeted lookups and `suggested_bbox`.
   - Only pass `--include-entities` or `--full` when writing to disk or post-processing programmatically.
4. **Discover flags dynamically**: run `maiyulao-cad schema` or `maiyulao-cad schema <command>` instead of guessing CLI options.

## 2. Tool Selection Table

| Goal | Command | Key Flags |
|---|---|---|
| Discover commands & typed flags | `maiyulao-cad schema [cmd]` | `[command]` |
| Verify runtime & CJK fonts | `maiyulao-cad doctor --json` | `--json` |
| Triage drawing metadata & tables | `maiyulao-cad inspect <file> --json` | `--fields`, `--max-texts`, `--layout`, `--preview` |
| Find keywords / specs / callouts | `maiyulao-cad search <file> "<pat>" --json` | `--regex`, `--layout` |
| Detect multi-sheet frames | `maiyulao-cad frames <file> --json` | `--export-dir`, `--export-pdf` |
| Render overview or detail JPEG | `maiyulao-cad crop <file> -o out.jpg --json` | `--bbox`, `--norm`, `--grid`, `--max-px`, `--max-kb`, `--split-frames`, `--labels-json` |
| Export layer-grouped vector SVG | `maiyulao-cad svg <file> -o out.svg --json` | `--bbox`, `--norm`, `--theme`, `--max-px`, `--ctb` |
| Export searchable vector PDF | `maiyulao-cad pdf <file> -o out.pdf --json` | `--layout all`, `--bbox`, `--ctb`, `--split-frames` |
| Score drawing engineering hygiene | `maiyulao-cad health <file> --json` | `--layout`, `--no-rotate` |
| Audit dims, leaders & closed areas | `maiyulao-cad audit <file> --json` | `--layout` |
| Non-destructive AI review DXF notes | `maiyulao-cad annotate <file> -o rev.dxf --json` | `--note "x,y,msg"`, `--notes-json`, `--include-audit`, `--layer` |
| Takeoff BOM & layer lengths/areas | `maiyulao-cad stats <file> --json` | `--layer`, `--bbox`, `--csv-dir` |
| Compare two drawing revisions | `maiyulao-cad diff <old> <new> --json` | `--tol`, `--jpg`, `--pdf` |
| Build Slippy / Deep-Zoom tiles | `maiyulao-cad tile <file> -o <dir> --json` | `--min-zoom`, `--max-zoom`, `--epsg`, `--format` |
| Index a folder of DWGs | `maiyulao-cad batch <dir> -o <cat> --json` | `--recursive`, `--max-files` |
| Search across indexed catalog | `maiyulao-cad catalog-search <cat> "<q>" --json` | `--regex`, `--limit` |
| Native pure-Rust stdio MCP Server | `maiyulao-cad mcp` | JSON-RPC 2.0 `stdio` (9 consolidated tools) |

## 3. VLM Visual Cropping Rules
- **Context budget**: keep `--max-px <= 1200` and `--max-kb <= 100` when passing JPEGs to vision models.
- **Overview first**: render with `--grid` (`maiyulao-cad crop drawing.dwg -o overview.jpg --grid --max-px 1200 --max-kb 100 --json`) so CAD world axes appear on the image borders.
- **Coordinate systems**:
  - `--norm u0,v0,u1,v1` expects `[0..1]` fractions (e.g. `0.25,0.25,0.75,0.75`), **never** `0..1000`.
  - `--bbox xmin,ymin,xmax,ymax` accepts negative CAD coordinates directly (e.g. `--bbox -1660,-560,-460,-100`).
- **Multi-frame ModelSpace drawings**: run `frames --json` first, or use `crop --split-frames -o ./sheets --json` to isolate finished sheets from draft clutter.
- **Grounded label coordinates**: pass `--labels-json labels.json` to `crop` to export exact `pixel_bbox`, `norm_bbox`, and `world_xy` for every visible annotation in the rendered image, or use `svg` for layer-grouped `<g data-layer="...">` vector inspection.
- **Giant maps / city plans**: generate a tile pyramid with `tile`, then read `tilemap.json`'s `tiles_index` (`z`, `x`, `y`, `path`, `label_count`, `labels`) to pick only relevant `{z}/{x}/{y}.png` tiles instead of rendering one unreadable full-map image.
- **Non-destructive review markups**: use `health --json` to score drawing hygiene (`0..100`, `A..F`) and `annotate <file> -o reviewed.dxf --note "x,y,message" --include-audit --json` to write AI revision clouds onto a dedicated layer without touching the source file.
- **Native MCP & Claude Plugin**: configure `maiyulao-cad mcp` over `stdio` (9 consolidated tools, zero Python), or install via `.claude-plugin` (`claude plugin marketplace add daugf2527/maiyulao-cad && claude plugin install maiyulao-cad@maiyulao-cad`).

## 4. Failure Handling & Exit Codes
- **Exit codes**: `0` = success, `1` = runtime/parse/I/O error, `2` = CLI argument/usage error.
- **Structured `--json` errors**: check `error_code` (`FILE_NOT_FOUND`, `INVALID_BBOX`, `EMPTY_DRAWING`, `UNSUPPORTED_FORMAT`, `PARSE_ERROR`, `RUNTIME_ERROR`) and follow `hint`.
- **3D / proprietary objects**: always inspect `needs_oda_fallback` in `inspect --json`. If `true` (e.g., 3D ACIS solids or proprietary custom objects), report clearly that full proprietary/3D geometry fidelity requires AutoCAD or ODA.
- **Missing CJK glyphs**: run `maiyulao-cad doctor --json` to verify `cjk_font_detected`, or pass `--font <path/to/font.ttc>` / `--shx-dir <dir>` (or set `CADPEEK_SHX_DIR`).
