---
name: maiyulao-cad
description: Read, inspect, query, measure, render (JPEG/OCG-PDF/SVG/tiles/GeoJSON/DWG-split), audit (with AEC/MCAD/standards profiles), RANSAC-aligned diff, and annotate binary AutoCAD .dwg, .dxf, and .dst sheet sets using pure-Rust maiyulao-cad v11.1.0 (zero AutoCAD/ODA/Python required).
---

# `maiyulao-cad` v11.1.0 — Agent-Native CAD Blueprint Reading SOP

> **Unified `CanonicalScene` / `RichSceneIR` Architecture + 7 Orthogonal Core Primitives + Bidirectional Elicitation**: Zero-dependency pure-Rust **Eyes + Caliper + Calculator** for CAD (`.dwg` / `.dxf` / `.dst` / `.dws` / `.dwt`) with `SORTENTSTABLE` draw order, complex text/shape linetypes, `RasterImage` & `WIPEOUT`/`XCLIP` clipping, `VPCLIP`, ACIS `3DSOLID` / block-less `DIMENSION` `explode()`, built-in `.shx` single-line fonts, native binary `.dwg` output, and pluggable **AEC / TianZheng / MCAD PMI / Standards** vertical semantic packs.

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
   - `inspect <file> --json` defaults to `summary_mode: true` (`entity_rows` omitted, `texts`/`text_rows`/`dims` capped at 80).
   - Every bounded query reports explicit `total`, `returned`, and `truncated` flags so you know when to narrow `--bbox`, `--norm`, or `--layer`.
   - Use `--fields title_block,grid_tables,design_notes,bbox,needs_oda_fallback` or `--budget-tokens 5000` to project only required keys.
4. **Dual-tier anti-hallucination physical area (`measure`)**:
   - `total_net_area_m2` is populated **only** when physical scale/units are verified (explicit `$INSUNITS` + dimension calibration or user-verified `--context`). When unverified/uncalibrated, `total_net_area_m2` stays `null` (never hallucinated!) while `header_insunits_area_m2` exposes the unverified raw header-only fallback for inspection, and `scale_zones` reports per-subview scale boundaries on multi-scale sheets.
   - Always check `scale_source`, `unit_mismatch_warning`, `scale_zones`, and `area_m2_unavailable_reason` before quoting square-meter quantities.
5. **Bidirectional deterministic disambiguation (`elicitation` + `--context` / `--save-context`)**:
   - All 7 verbs are **100% non-blocking** (zero stdin hang). When high-entropy prior metadata is missing (e.g., `$INSUNITS=0`, all-layer-`0` drawing, ambiguous discipline/closure policy), the JSON response returns all deterministic raw geometry plus a top-level flat JSON Schema `elicitation` envelope (`<= 3` ranked choices with geometric posterior evidence and `resolution_hint`).
   - Resolve via `--context '<JSON|PATH>'` (MCP: `context: {...}`) and pass `--save-context` to persist the verified context into the project directory's **`.maiyulao-context.toml`**. Every subsequent drawing in that directory auto-loads `.maiyulao-context.toml` with zero repeat questions.
6. **Discover flags dynamically**: run `maiyulao-cad schema` or `maiyulao-cad schema <command>` instead of guessing options.

## 2. The 7 Orthogonal Core Primitives (Zero Ambiguity for AI Agents)

| # | Core Verb | Mental Model | Key Capabilities & Flags |
|---|---|---|---|
| 1 | `maiyulao-cad inspect <path>` | **See overview** | Single file → metadata, title block, tables (`native`/`grid`/`ole`), frames, design notes, stacked/leader `callout_clusters`, `.dst` sheet sets (`--fields`, `--max-texts`, `--budget-tokens`, `--layout`, `--preview`, `--include-occluded`, `--allow-external-xrefs`, `--context`, `--save-context`). Directory / `.dst` → parallel batch catalog & multi-sheet `ProjectIR` join (`-o <cat>`, `--recursive`). |
| 2 | `maiyulao-cad query <path>` | **Find targets** | `--text "<pat>" [--regex]` searches single file or catalog dir; `--instances [--block]` expands INSERT/MINSERT/ATTRIBs & dynamic block parameters; `--like-bbox x0,y0,x1,y1 [--allow-scale] [--allow-mirror]` finds exploded symbols; `--with-axes` attaches `"2-3轴交B-C轴"` grid locations; `--include-occluded` reveals entities masked by `WIPEOUT`/`XCLIP`. |
| 3 | `maiyulao-cad measure <file>` | **Calculate quantities** | Default → BOM block counts + per-layer lengths & closed areas (`total_net_area_m2` verified vs `header_insunits_area_m2` unverified header fallback + `scale_zones`, `--csv-dir`). `--loops [--min-area] [--gap-tol <tol>]` → individual closed planar polygon areas with micro-gap snapping + `contained_texts`. `--include-occluded` includes masked geometry; `--instances` → full block instance takeoff. |
| 4 | `maiyulao-cad render <file> -o <out>` | **Produce visuals / splits** | Auto-routes by `-o` extension or mode: `.jpg/.png` (VLM-budget crop + `--grid` + `--labels-json`), `.pdf` (searchable vector PDF with **OCG toggleable CAD layers** + `--layout all`), `.svg` (layer-grouped vector SVG), `--split-frames` / `--export-cad-dir ./sheets --cad-format dwg\|dxf`, or `--tiles [--gcp "x,y,lon,lat"...] [--format png\|jpg\|geojson]`. Honors `--allow-external-xrefs`. |
| 5 | `maiyulao-cad audit <file>` | **Inspect quality & semantics** | Core QA audit + embedded `0-100` `health` score/grade + dimension tamper checks + leader binding + area checks. Pass `--standards <std.dws\|std.dwt\|rules.toml>` to validate directly against enterprise AutoCAD `.dws`/`.dwt` standards or TOML rule packs; `--domain aec` for AxisGrid + Door/Window schedule cross-check + TianZheng decode; `--domain mcad` for GD&T + GB/T 1800 / ISO 286 fits + threads/chamfers/roughness; `--with-axes` for grid coordinates. |
| 6 | `maiyulao-cad diff <old> <new>` | **Compare revisions** | 3-tier geometric/semantic diff with `--auto-align` (RANSAC + Umeyama 2D similarity alignment for shifted/rotated/scaled revisions), `--with-axes`, and `-o redline.jpg\|redline.pdf`. |
| 7 | `maiyulao-cad annotate <file> -o <out>` | **Write markups** | Sole write verb: non-destructively writes revision clouds & review notes to a new `.dxf` or native binary `.dwg` (`--note "x,y,msg"`, `--notes-json`, `--include-audit`, `--layer`). |

> **System & Domain Shortcuts**: `doctor --json` (environment self-check), `schema [cmd]` (typed JSON schema), `mcp [--profile core|aec|mcad|full]` (native pure-Rust JSON-RPC 2.0 stdio MCP server). Legacy & domain shortcuts (`crop`, `pdf`, `svg`, `tile`, `search`, `loops`, `stats`, `frames`, `health`, `batch`, `catalog-search`, `match-symbol`, `axes`, `cross-check`, `overlay-check`, `pmi`) remain 100% supported as hidden aliases.

## 3. Security Sandboxes, Standards & Multi-Sheet Assets (v11.1.0)
- **External XREF Sandbox (`--allow-external-xrefs`)**: By default, external XREF resolution enforces the strict **`SameDirOrSubdir`** sandbox policy (only resolves XREF targets inside the host drawing's directory or its subdirectories; symlink/parent-directory escapes are rejected). Passing `--allow-external-xrefs` relaxes the policy to **`AllowLocal`** to permit resolving external XREFs outside the drawing's directory tree.
- **Enterprise Standards (`--standards <.dws|.dwt|.toml>`)**: Feed existing AutoCAD `.dws` / `.dwt` files directly (zero hand-written config) or custom `.toml` rule packs to check layer names, ACI colors, lineweights, text/dim styles, and compliance assertions.
- **Autodesk `.dst` Sheet Sets**: Native pure-Rust `.dst` decryption (`acadrust::sheet_set`) links sheet numbers, titles, layouts, general notes, schedules, and cross-sheet detail callouts (`3 / J-05`) into a unified `ProjectIR`.
- **Occlusion & Micro-Gap Controls**:
  - `--gap-tol <CAD_UNITS>` snaps tiny drafting gaps when closing planar loops in `measure --loops`.
  - `--include-occluded` opts in to inspect/query/measure entities otherwise hidden under `WIPEOUT` or `XCLIP` boundaries.
- **Project Context Persistence (`.maiyulao-context.toml`)**:
  - Example: `maiyulao-cad measure plan.dwg --context '{"domain":"aec_arch","base_unit":"mm"}' --save-context --json` writes `.maiyulao-context.toml` next to the drawing for automatic reuse across all sheets in that folder.

## 4. MCP Server Profiles (Recommended Zero-Python Integration)
- **General CAD (`core`, default — 7 tools)**: `maiyulao-cad mcp` → `cad_inspect`, `cad_query`, `cad_measure`, `cad_render`, `cad_audit`, `cad_diff`, `cad_annotate`.
- **AEC / Civil / MEP (`aec` — 10 tools)**: `maiyulao-cad mcp --profile aec` → 7 core tools + `cad_axes`, `cad_cross_check`, `cad_overlay_check`.
- **Mechanical Manufacturing (`mcad` — 8 tools)**: `maiyulao-cad mcp --profile mcad` → 7 core tools + `cad_pmi`.
- Automatically negotiates MCP `protocolVersion` (`2024-*` / `2025-*` / `2026-*`), supports stateless `elicitation` responses + `context` arguments, and handles both newline-delimited JSON-RPC and `Content-Length` framing.

## 5. VLM Visual Cropping & Coordinate Rules
- **Context budget**: keep `--max-px <= 1200` and `--max-kb <= 100` when passing JPEGs to vision models.
- **Overview first**: `maiyulao-cad render drawing.dwg -o overview.jpg --grid --max-px 1200 --max-kb 100 --json` overlays world coordinate rulers on image edges.
- **Unified spatial 5-piece filter**: `--layout`, `--bbox xmin,ymin,xmax,ymax` (native negative coords), `--norm u0,v0,u1,v1` (**`[0..1]` fractions**, never `0..1000`), `--layer`, `--no-rotate`.
- **Unprojected site plans onto satellite maps**: pass `>=2` `--gcp "cad_x,cad_y,lon,lat"` pairs to `render <file> -o ./tiles --tiles` for 4-parameter Helmert georeferencing + Leaflet OSM/Gaode Satellite overlay, or `--format geojson` for RFC 7946 `features.geojson`.

## 6. Failure Handling & Exit Codes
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
