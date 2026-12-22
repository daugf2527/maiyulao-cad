---
name: maiyulao-cad
description: Draw, inspect, query, measure, render (PNG/JPEG/OCG-PDF/SVG/tiles/GeoJSON/DWG-split), audit (with AEC/MCAD/standards profiles), RANSAC-aligned diff, and annotate binary AutoCAD .dwg, .dxf, and .dst sheet sets using pure-Rust maiyulao-cad v11.4.0 (zero AutoCAD/ODA/Python required).
---

# `maiyulao-cad` v11.4.0 — Agent-Native CAD Blueprint Reading SOP

> **Unified `CanonicalScene` / `RichSceneIR` Architecture + 7 Orthogonal Core Primitives + Bidirectional Elicitation**: Zero-dependency pure-Rust **Eyes + Caliper + Calculator** for CAD (`.dwg` / `.dxf` / `.dst` / `.dws` / `.dwt`) with `SORTENTSTABLE` draw order, complex text/shape linetypes, `RasterImage` & `WIPEOUT`/`XCLIP` clipping, `VPCLIP`, ACIS `3DSOLID` / block-less `DIMENSION` `explode()`, built-in `.shx` single-line fonts, native binary `.dwg` output, and pluggable **AEC / TianZheng / MCAD PMI / Standards** vertical semantic packs.

## 0. Installation & Auto-Setup (安装与环境自检)

Before running any CAD command, check if `maiyulao-cad` is already installed (`maiyulao-cad doctor --json`). If `command not found`, install the standalone pure-Rust binary (no Python/Node/AutoCAD/ODA required):

- **Linux / macOS / Android (Termux)**:
  ```bash
  curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
  ```
  - *China mirror (中国大陆网络加速)*:
    ```bash
    curl -fsSL https://gh-proxy.com/https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | GH_PROXY=https://gh-proxy.com sh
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

> **Optional MCP Server Registration**: To expose `maiyulao-cad` as native MCP tools in Claude Code / Cursor / Windsurf / Cline / Codex / Trae / Cherry Studio, add `{"mcpServers":{"maiyulao-cad":{"command":"maiyulao-cad","args":["mcp"]}}}`. See §4 for tool discovery and legacy JSON profiles.

## 1. Core Invariants
1. **Always inspect or query structured data before rendering pixels** — `inspect --json`, `query --json`, and `measure --json` cost zero image tokens and return exact CAD world coordinates.
2. **Always pass `--json`** on CLI commands so stdout is pure machine-readable JSON (failures return `{ "ok": false, "error_code": ..., "message": ..., "hint": ... }`).
3. **Never dump full drawings raw into context**:
   - `inspect <file> --json` defaults to `summary_mode: true` (`entity_rows` omitted, `texts`/`text_rows`/`dims` capped at 80).
   - Every bounded query reports explicit `total`, `returned`, and `truncated` flags so you know when to narrow `--bbox`, `--norm`, or `--layer`.
   - Use `--fields title_block,grid_tables,design_notes,bbox,needs_oda_fallback` or `--budget-tokens 5000` to project only required keys.
   - **Check layout scope before reporting missing content.** Run `inspect <file> --layout Model --fields active_layout,layouts,other_layouts,paper_layouts_summary --json`. Check `direct_native_tables` for visible tables owned directly by each layout and `paper_layouts_summary` for extracted table titles, counts and title blocks. A sparse sheet can contain schedules and viewports. Read its cells with `inspect <file> --layout "<sheet>" --fields native_tables,grid_tables,title_block --json`. Use `--layout all` for separate results from every nonempty layout.
   - `audit.health.has_title_block` describes the selected layout. Check `paper_title_block_layouts` for titles found on other sheets when auditing Model. Check `xref_status` for unresolved attachments and overlays, including paths blocked by the sandbox.
4. **Dual-tier anti-hallucination physical area (`measure`)**:
   - `total_net_area_m2` is populated **only** when physical scale/units are verified (explicit `$INSUNITS` + dimension calibration or user-verified `--context`). When unverified/uncalibrated, `total_net_area_m2` stays `null` (never hallucinated!) while `header_insunits_area_m2` exposes the unverified raw header-only fallback for inspection, and `scale_zones` reports per-subview scale boundaries on multi-scale sheets.
   - Always check `scale_source`, `unit_mismatch_warning`, `scale_zones`, and `area_m2_unavailable_reason` before quoting square-meter quantities.
5. **Bidirectional deterministic disambiguation (`elicitation` + `--context` / `--save-context`)**:
   - All 7 verbs are **100% non-blocking** (zero stdin hang). When high-entropy prior metadata is missing (e.g., `$INSUNITS=0`, all-layer-`0` drawing, ambiguous discipline/closure policy), the JSON response returns all deterministic raw geometry plus a top-level flat JSON Schema `elicitation` envelope (`<= 3` ranked choices with geometric posterior evidence and `resolution_hint`). In CLI `inspect --json`, `elicitation` and `context_applied` sit under `.inspect` (same shape as the MCP `cad_inspect` and PyO3 response roots).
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
| 7 | `maiyulao-cad annotate <file> -o <out>` | **Draw, edit or annotate** | Use `--create plan.json -o new.dwg` to create new drawings. Review mode non-destructively writes revision clouds & review notes to a new `.dxf` or native binary `.dwg` (`--note "x,y,msg"`, `--notes-json`, `--include-audit`, `--layer`). |

> **System & Domain Shortcuts**: `doctor --json` (environment self-check), `schema [cmd]` (typed JSON schema), `mcp` (native pure-Rust JSON-RPC 2.0 stdio MCP server; see §4 for profiles). Legacy & domain shortcuts (`crop`, `pdf`, `svg`, `tile`, `search`, `loops`, `stats`, `frames`, `health`, `batch`, `catalog-search`, `match-symbol`, `axes`, `cross-check`, `overlay-check`, `pmi`) remain 100% supported as hidden aliases.

## 3. Security Sandboxes, Standards & Multi-Sheet Assets (v11.1.0)
- **External XREF Sandbox (`--allow-external-xrefs`)**: By default, external XREF resolution enforces the strict **`SameDirOrSubdir`** sandbox policy (only resolves XREF targets inside the host drawing's directory or its subdirectories; symlink/parent-directory escapes are rejected). Passing `--allow-external-xrefs` relaxes the policy to **`AllowLocal`** to permit resolving external XREFs outside the drawing's directory tree.
- **Enterprise Standards (`--standards <.dws|.dwt|.toml>`)**: Feed existing AutoCAD `.dws` / `.dwt` files directly (zero hand-written config) or custom `.toml` rule packs to check layer names, ACI colors, lineweights, text/dim styles, and compliance assertions.
- **Autodesk `.dst` Sheet Sets**: Native pure-Rust `.dst` decryption (`acadrust::sheet_set`) links sheet numbers, titles, layouts, general notes, schedules, and cross-sheet detail callouts (`3 / J-05`) into a unified `ProjectIR`.
- **Occlusion & Micro-Gap Controls**:
  - `--gap-tol <CAD_UNITS>` snaps tiny drafting gaps when closing planar loops in `measure --loops`.
  - `--include-occluded` opts in to inspect/query/measure entities otherwise hidden under `WIPEOUT` or `XCLIP` boundaries.
- **Project Context Persistence (`.maiyulao-context.toml`)**:
  - Example: `maiyulao-cad measure plan.dwg --context '{"domain":"aec_arch","base_unit":"mm"}' --save-context --json` writes `.maiyulao-context.toml` next to the drawing for automatic reuse across all sheets in that folder.

### Create editable CAD geometry

Check `maiyulao-cad schema annotate` for `drawing_schema`. Use `annotate --create plan.json -o plan.dwg --json` to create a new Model drawing. The JSON file contains the value of `create` below. With the legacy JSON MCP profile (see §4), pass the full object as arguments to `cad_annotate`.

```json
{"out":"plan.dwg","create":{"units":"mm","entities":[
  {"type":"rect","from":[0,0],"to":[4000,3000]},
  {"type":"dimension","axis":"x","from":[0,0],"to":[4000,0],"offset":-500}
]}}
```

Use explicit units and confirmed measurements. Ask for missing design dimensions before claiming site accuracy. Keep area outlines on a dedicated layer. Verify `readback_verified`, render a preview and run `measure --loops --layer AREA` if the outline is on AREA. Never infer real-world accuracy from dimensions generated from the same coordinates. Choose a fresh output path for each revision.

### Edit independent Model entities

Use `query --layout Model --no-rotate --json` for top-level native geometry. Choose items with an empty block path and source document 0. In one snapshot, specify each handle once. The operations `move` and `copy` take delta, `rotate` takes center and angle_deg, `scale` takes center and a positive factor, and `delete` needs only the target. Each target requires handle_hex and etype. Add block for INSERT. Use changes[].new_handle_hex for a copied entity and query the new output for the next snapshot. The supported types and fields appear in `schema annotate`.

For new drawings use ellipse, spline, solid hatch with optional holes, mtext, dimension_styles and layouts with rectangular viewports. Paper sizes, viewport centers and sizes use millimetres. View centers and view heights use model units. Render each requested layout by name.

### Move an existing block reference

Query `--instances --layout Model --no-rotate --json` first. Match a unique placement by position, space and raw block name. Use the returned `snapshot_version` and an `operations` array of `{"op":"move_insert","handle_hex":"<handle_hex>","block":"<raw_block_name>","delta":[300,0]}` with the requested world XY displacement in drawing units. Check `schema annotate` for `edit_schema`. Use `annotate source.dwg --edit moves.json -o moved.dwg --json` or pass only `file`, inline `edit` and a fresh same-format `out` to the legacy MCP tool `cad_annotate`. Re-query on InputChanged. For move_insert choose an ordinary top-level Model insert. Confirm `changes` and `readback_verified`. Render the affected area. Report that wall openings and dimensions remain fixed when `associations_updated` is false.

## 4. MCP Tool Discovery and Compatibility Profiles

Start with `tools/list`: `v12.0.0` and binaries built from the current source
default to the `compiler` profile and expose only `cad_eval`. In that profile, call
`cad_eval` with `{"code":"return cad.dts();"}` to get the TypeScript API.
Earlier releases (`v11.7.0` and prior) defaulted to the seven legacy JSON tools.

If your workflow calls named JSON tools directly, choose a legacy profile
explicitly. The `cad_annotate` examples above and the JSON-tool `context`
arguments in §1 use these profiles.

- **General CAD (`core` — 7 tools)**: `maiyulao-cad mcp --profile core` → `cad_inspect`, `cad_query`, `cad_measure`, `cad_render`, `cad_audit`, `cad_diff`, `cad_annotate`.
- **AEC / Civil / MEP (`aec` — 10 tools)**: `maiyulao-cad mcp --profile aec` → 7 core tools + `cad_axes`, `cad_cross_check`, `cad_overlay_check`.
- **Mechanical Manufacturing (`mcad` — 8 tools)**: `maiyulao-cad mcp --profile mcad` → 7 core tools + `cad_pmi`.
- **Core + legacy utilities (`full`)**: `maiyulao-cad mcp --profile full`.
- **Core + legacy utilities + domain tools (`extended`)**: `maiyulao-cad mcp --profile extended`.
- Automatically negotiates MCP `protocolVersion` (`2024-*` / `2025-*` / `2026-*`), supports stateless `elicitation` responses + `context` arguments, and handles both newline-delimited JSON-RPC and `Content-Length` framing.

## 5. VLM Visual Cropping & Coordinate Rules
- **Context budget**: keep `--max-px <= 1200` and `--max-kb <= 100` when passing JPEGs to vision models.
- **Trace a measurement**. Reuse a `source_ref` from `query` with the same drawing and layout in `measure --source` or `render --source`. Use a PNG path for source highlighting. Check units, `degraded_reasons` and `net_area_error` where available. Output rounding alone cannot bound geometric error.
- **Raster formats**. `render -o view.jpg --format png` writes `view.png`. Use the reported `out_path`. Omit the raster format for PDF, SVG, GLB and split frames.
- **Overview first**: `maiyulao-cad render drawing.dwg -o overview.jpg --grid --max-px 1200 --max-kb 100 --json` overlays world coordinate rulers on image edges.
- **Unified spatial 5-piece filter**: `--layout`, `--bbox xmin,ymin,xmax,ymax` (native negative coords), `--norm u0,v0,u1,v1` (**`[0..1]` fractions**, never `0..1000`), `--layer`, `--no-rotate`.
- **Unprojected site plans onto satellite maps**: pass `>=2` `--gcp "cad_x,cad_y,lon,lat"` pairs to `render <file> -o ./tiles --tiles` for 4-parameter Helmert georeferencing + Leaflet OSM/Gaode Satellite overlay, or `--format geojson` for RFC 7946 `features.geojson`.

## 6. Failure Handling & Exit Codes
- **Exit codes**: `0` = success, `1` = runtime/parse/I/O error, `2` = CLI argument/usage error.
- **Structured `--json` errors**: inspect `error_code` (`FILE_NOT_FOUND`, `INVALID_BBOX`, `INVALID_ARGS`, `EMPTY_DRAWING`, `UNSUPPORTED_FORMAT`, `PARSE_ERROR`, `RUNTIME_ERROR`) and `hint`.
- **Missing CJK / SHX glyphs**: run `maiyulao-cad doctor --json` and read `fonts`: `fonts.shx.search_dirs` lists the SHX search directories in lookup order (`CADPEEK_SHX_DIR` entries first, then the OS defaults), whether each exists and the `.shx` files inside; `fonts.ttf` shows the TTF/CJK font rendering selects without `--font` and where it came from. `doctor` prints the same information as text. Then pass `--font <path>` or `--shx-dir <dir>` (or set `CADPEEK_SHX_DIR`). When a drawing reports `missing_shx_fonts`, the font names are in that array and `degraded_hints` points to it.
- **SHX lookup**: `--shx-dir <dir>`, then `CADPEEK_SHX_DIR` (several directories separated by the platform path separator; `;` is also accepted outside Windows), then OS defaults such as `~/.local/share/cadpeek/shx`. Some commands also look in the drawing's own directory and its `fonts/` and `shx/` subdirectories; `doctor` does not list those per-drawing directories.
- **Licensing**: no SHX font files and no CJK font are bundled or downloaded. Get commercial SHX fonts (for example AutoCAD or Chinese BigFont files) yourself from a source you are licensed to use. Open-source CJK fonts such as Noto Sans CJK can be installed system-wide or pointed to with `--font` / `MAIYULAO_CAD_FONT`.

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
