---
name: maiyulao-cad
description: Read, inspect, query, measure, render (JPEG/OCG-PDF/SVG/tiles/GeoJSON/DWG-split), audit (with AEC/MCAD domain profiles), RANSAC-aligned diff, and annotate binary AutoCAD .dwg and .dxf drawings using pure-Rust maiyulao-cad v11.0.0 (zero AutoCAD/ODA/Python required).
---

# `maiyulao-cad` v11.0.0 — Agent-Native CAD Blueprint Reading SOP

> **Unified `RichSceneIR` Architecture + 7 Orthogonal Core Primitives**: Zero-dependency pure-Rust **Eyes + Caliper + Calculator** for CAD (`.dwg` / `.dxf`) with `SORTENTSTABLE` draw order, complex text/shape linetypes, `RasterImage` clipping, `VPCLIP`, ACIS `3DSOLID` / block-less `DIMENSION` `explode()`, built-in `.shx` single-line fonts, native binary `.dwg` output, and pluggable **AEC / TianZheng / MCAD PMI** vertical semantic packs.

## 0. Installation & Auto-Setup (安装与环境自检)

Before running any CAD command, check if `maiyulao-cad` is already installed (`maiyulao-cad doctor --json`). If `command not found`, install the ~21 MB standalone pure-Rust binary (no Python/Node/AutoCAD/ODA required):

- **Linux / macOS / Android (Termux)**:
  ```bash
  curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
  ```
  - *China mirror (中国大陆网络加速)*:
    ```bash
    GH_PROXY=https://gh-proxy.com curl -fsSL https://gh-proxy.com/https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
    ```
- **Windows (PowerShell)**:
  ```powershell
  irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
  ```
- **Homebrew (macOS / Linux)**:
  ```bash
  brew install https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/Formula/maiyulao-cad.rb
  ```
- **Cargo / Manual Releases (fallback)**:
  ```bash
  cargo install --git https://github.com/daugf2527/maiyulao-cad --no-default-features --features cli --bin maiyulao-cad
  # Or download prebuilt binaries: https://github.com/daugf2527/maiyulao-cad/releases
  ```

Verify installation and CJK font discovery:
```bash
maiyulao-cad doctor --json
```

> **Optional MCP Server Registration**: To expose `maiyulao-cad` as native MCP tools in Claude Code / Cursor / Windsurf / Cline / Codex / Trae / Cherry Studio, add `{"mcpServers":{"maiyulao-cad":{"command":"maiyulao-cad","args":["mcp"]}}}` (or pass `["mcp", "--profile", "aec"]` / `"mcad"` / `"full"`).

## 1. Core Invariants
1. **Always inspect or query structured data before rendering pixels** — `inspect --json`, `query --json`, and `measure --json` cost zero image tokens and return exact CAD world coordinates.
2. **Always pass `--json`** on CLI commands so stdout is pure machine-readable JSON (failures return `{ "ok": false, "error_code": ..., "message": ..., "hint": ... }`).
3. **Never dump full drawings raw into context**:
   - `inspect <file> --json` defaults to `summary_mode: true` (`entity_rows` omitted, `texts`/`text_rows`/`dims` capped at 150).
   - Every bounded query reports explicit `total`, `returned`, and `truncated` flags so you know when to narrow `--bbox`, `--norm`, or `--layer`.
   - Use `--fields title_block,grid_tables,design_notes,bbox,needs_oda_fallback` to project only required keys.
4. **Discover flags dynamically**: run `maiyulao-cad schema` or `maiyulao-cad schema <command>` instead of guessing options.

## 2. The 7 Orthogonal Core Primitives (Zero Ambiguity for AI Agents)

| # | Core Verb | Mental Model | Key Capabilities & Flags |
|---|---|---|---|
| 1 | `maiyulao-cad inspect <path>` | **See overview** | Single file → metadata, title block, tables (`native`/`grid`/`ole`), frames, design notes, stacked/leader `callout_clusters` (`--fields`, `--max-texts`, `--layout`, `--preview`). Directory → parallel batch catalog (`-o <cat>`, `--recursive`). |
| 2 | `maiyulao-cad query <path>` | **Find targets** | `--text "<pat>" [--regex]` searches single file or catalog dir; `--instances [--block]` expands INSERT/MINSERT/ATTRIBs; `--like-bbox x0,y0,x1,y1 [--allow-scale] [--allow-mirror]` finds exploded symbols; `--with-axes` attaches `"2-3轴交B-C轴"` grid locations. |
| 3 | `maiyulao-cad measure <file>` | **Calculate quantities** | Default → BOM block counts + per-layer lengths & closed areas (`--csv-dir`). `--loops [--min-area]` → individual closed planar polygon areas (`area_m2` + `contained_texts`). `--instances` → full block instance takeoff. |
| 4 | `maiyulao-cad render <file> -o <out>` | **Produce visuals / splits** | Auto-routes by `-o` extension or mode: `.jpg/.png` (VLM-budget crop + `--grid` + `--labels-json`), `.pdf` (searchable vector PDF with **OCG toggleable CAD layers** + `--layout all`), `.svg` (layer-grouped vector SVG), `--split-frames` / `--export-cad-dir ./sheets --cad-format dwg\|dxf`, or `--tiles [--gcp "x,y,lon,lat"...] [--format png\|jpg\|geojson]`. |
| 5 | `maiyulao-cad audit <file>` | **Inspect quality & semantics** | Core QA audit + embedded `0-100` `health` score/grade + dimension tamper checks + leader binding + area checks. Pass `--domain aec` for AxisGrid + Door/Window schedule cross-check + TianZheng decode; `--domain mcad` for GD&T + GB/T 1800 / ISO 286 fits + threads/chamfers/roughness; `--with-axes` for grid coordinates. |
| 6 | `maiyulao-cad diff <old> <new>` | **Compare revisions** | 3-tier geometric/semantic diff with `--auto-align` (RANSAC + Umeyama 2D similarity alignment for shifted/rotated/scaled revisions), `--with-axes`, and `-o redline.jpg\|redline.pdf`. |
| 7 | `maiyulao-cad annotate <file> -o <out>` | **Write markups** | Sole write verb: non-destructively writes revision clouds & review notes to a new `.dxf` or native binary `.dwg` (`--note "x,y,msg"`, `--notes-json`, `--include-audit`, `--layer`). |

> **System & Domain Shortcuts**: `doctor --json` (environment self-check), `schema [cmd]` (typed JSON schema), `mcp [--profile core|aec|mcad|full]` (native pure-Rust JSON-RPC 2.0 stdio MCP server). Legacy & domain shortcuts (`crop`, `pdf`, `svg`, `tile`, `search`, `loops`, `stats`, `frames`, `health`, `batch`, `catalog-search`, `match-symbol`, `axes`, `cross-check`, `overlay-check`, `pmi`) remain 100% supported as hidden aliases.

## 3. MCP Server Profiles (Recommended Zero-Python Integration)
- **General CAD (`core`, default — 7 tools)**: `maiyulao-cad mcp` → `cad_inspect`, `cad_query`, `cad_measure`, `cad_render`, `cad_audit`, `cad_diff`, `cad_annotate`.
- **AEC / Civil / MEP (`aec` — 10 tools)**: `maiyulao-cad mcp --profile aec` → 7 core tools + `cad_axes`, `cad_cross_check`, `cad_overlay_check`.
- **Mechanical Manufacturing (`mcad` — 8 tools)**: `maiyulao-cad mcp --profile mcad` → 7 core tools + `cad_pmi`.
- Automatically negotiates MCP `protocolVersion` (`2024-*` / `2025-*` / `2026-*`) and supports both newline-delimited JSON-RPC and `Content-Length` framing.

## 4. VLM Visual Cropping & Coordinate Rules
- **Context budget**: keep `--max-px <= 1200` and `--max-kb <= 100` when passing JPEGs to vision models.
- **Overview first**: `maiyulao-cad render drawing.dwg -o overview.jpg --grid --max-px 1200 --max-kb 100 --json` overlays world coordinate rulers on image edges.
- **Unified spatial 5-piece filter**: `--layout`, `--bbox xmin,ymin,xmax,ymax` (native negative coords), `--norm u0,v0,u1,v1` (**`[0..1]` fractions**, never `0..1000`), `--layer`, `--no-rotate`.
- **Unprojected site plans onto satellite maps**: pass `>=2` `--gcp "cad_x,cad_y,lon,lat"` pairs to `render <file> -o ./tiles --tiles` for 4-parameter Helmert georeferencing + Leaflet OSM/Gaode Satellite overlay, or `--format geojson` for RFC 7946 `features.geojson`.

## 5. Failure Handling & Exit Codes
- **Exit codes**: `0` = success, `1` = runtime/parse/I/O error, `2` = CLI argument/usage error.
- **Structured `--json` errors**: inspect `error_code` (`FILE_NOT_FOUND`, `INVALID_BBOX`, `INVALID_ARGS`, `EMPTY_DRAWING`, `UNSUPPORTED_FORMAT`, `PARSE_ERROR`, `RUNTIME_ERROR`) and `hint`.
- **Missing CJK / SHX glyphs**: run `maiyulao-cad doctor --json`, pass `--font <path>` or `--shx-dir <dir>` (or set `CADPEEK_SHX_DIR`). Built-in single-line `.shx` fallback is bundled automatically.

## 6. Quick Start Prompts & Recipes (中英文典型使用示例)
- **BOM 算量 & 净面积 / BOM & Net Area**:
  - *"Inspect `floor_plan.dwg`, export block BOM counts to `./bom_csv`, and calculate closed-room net areas with `1.0mm` gap healing."*
  - *"帮我统计 `floor_plan.dwg` 里所有门窗和设备数量导出 CSV，并按闭合房间算出净面积。"*
- **防篡改审图 & 专业校验 / QA Audit**:
  - *"Run `audit` on `structural.dwg` with `--domain aec --with-axes` to catch any faked `DIMOVERRIDE` dimensions and cross-check door/window schedules."*
  - *"检查 `structural.dwg` 有没有手改假尺寸（画 1200 标 1500），并核对门窗表和平面图数量是否一致。"*
- **图纸版本对比 & 批注写回 / Revision Diff & Markup**:
  - *"Diff `v1.dwg` and `v2.dwg` with `--auto-align` and export a wavy revision-cloud `redline.pdf`, then annotate `v2.dwg` with audit notes into `reviewed.dwg`."*
  - *"对比 `v1.dwg` 和 `v2.dwg` 的修改点（自动纠偏对齐），生成带云线的红线 PDF。"*
- **批量拆图 & 矢量 PDF / Sheet Splitting & Vector PDF**:
  - *"Split all sub-frames in `sheets.dwg` into searchable CJK vector PDFs under `./out_pdfs`."*
- **总平图转卫星瓦片 / Site Plan to GIS Tiles**:
  - *"Georeference `site_plan.dwg` using `--gcp` control points and export Leaflet slippy tiles + GeoJSON."*

## 7. Community & Support (交流与反馈)
- **交流 QQ 群 / Community QQ Group**: `450053762`
- **GitHub Issues**: https://github.com/daugf2527/maiyulao-cad/issues
