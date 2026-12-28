---
name: maiyulao-cad
description: Draw, edit, inspect, query, measure, render (PNG/JPEG/OCG-PDF/SVG/tiles/GeoJSON/DWG-split), audit (with AEC/MCAD/standards profiles), RANSAC-aligned diff, and annotate binary AutoCAD .dwg, .dxf, and .dst sheet sets using pure-Rust maiyulao-cad v13.3.0 (zero AutoCAD/ODA/Python required).
---

# `maiyulao-cad` v13.3.0 — Agent-Native CAD SOP (JS-First `cad_eval` + 7 Core CLI Verbs)

> **Unified `CanonicalScene` / `RichSceneIR` Architecture + Default JS/TS Compiler MCP (`cad_eval`) + 7 Orthogonal CLI Primitives**: Zero-dependency pure-Rust **Eyes + Caliper + Calculator** for CAD (`.dwg` / `.dxf` / `.dst` / `.dws` / `.dwt`) with in-process JS/TS execution (zero Node.js), `ezpz` 2D constraint solver (`cad.sketch()`), `petgraph` parametric dependency graph (`cad.ir()`), `i_overlay` polygon offset/booleans, native binary `.dwg` output, and pluggable **AEC / TianZheng / MCAD PMI / Standards** vertical semantic packs.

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

> **MCP Server Registration (default JS/TS compiler)**: Generic MCP clients can use `{"mcpServers":{"maiyulao-cad":{"command":"maiyulao-cad","args":["mcp"]}}}`. **Codex CLI users should run `codex mcp add maiyulao-cad -- maiyulao-cad mcp` instead of pasting that JSON into `config.toml`.** The MCP server exposes only **`cad_eval`**; call `cad.dts()` (or run `maiyulao-cad eval --dts`) for the current TypeScript declarations.

## 1. Core Invariants
1. **Default to `cad_eval` (MCP) / `maiyulao-cad eval` (CLI) for multi-step CAD workflows** — run `cad.open(path)` once to reuse the in-memory document cache, filter/compute in Rust, and return compact summaries (zero wasted round-trips or image tokens).
2. **Call `cad.dts()` first when unsure of the JS/TS API** (`{"code":"return cad.dts();"}` or `maiyulao-cad eval --dts`).
3. **Always inspect/query structured data before rendering pixels** — `doc.summary()`, `doc.entities()`, `doc.texts()`, `doc.dimensions()`, `doc.inserts()`, `doc.loops()` return exact CAD world coordinates.
4. **Never dump full drawings raw into context**:
   - In CLI mode, `inspect <file> --json` defaults to `summary_mode: true` (`entity_rows` omitted, `texts`/`text_rows`/`dims` capped at 80). Use `--fields` or `--budget-tokens`.
   - **Check layout scope before reporting missing content.** Inspect `active_layout`, `layouts`, `other_layouts`, `paper_layouts_summary`, and `direct_native_tables` (`--layout "<sheet>"` or `--layout all`).
   - Check `xref_status` for unresolved attachments/overlays and `degraded_hints` / `degraded_reasons` before trusting totals.
5. **Dual-tier anti-hallucination physical area (`measure`)**:
   - `total_net_area_m2` is populated **only** when physical scale/units are verified. When uncalibrated, it stays `null` while `header_insunits_area_m2` exposes the unverified header-only fallback. Always check `scale_source`, `unit_mismatch_warning`, `scale_zones`, and `area_m2_unavailable_reason` before quoting square-meter quantities.
6. **Always pass `--json`** on CLI verbs so stdout is pure machine-readable JSON (`{ "ok": false, "error_code": ..., "message": ..., "hint": ... }` on failure).
7. **Non-destructive output**: Always write edits and new drawings to a fresh output path; never overwrite source files.

## 2. Default Mode: Embedded JS/TS (`cad_eval` / `maiyulao-cad eval`)

All examples below work directly in MCP `cad_eval` (`{"code":"..."}`) or on the CLI via `maiyulao-cad eval --code '...' --json` (or `--file script.js`).

### Inspect, filter, audit & visual check
```js
const doc = cad.open("plan.dwg", { layout: "Model" });
const summary = doc.summary();
const vps = doc.viewports({ layout: "all" }); // Fast PaperSpace clip_model_bbox & frozen layers without full loop stitching
const hiddenTexts = doc.texts({ include_hidden: true }).filter((t) => t.layer_hidden);
const fakeDims = doc.dimensions().filter((d) => d.is_overridden && Math.abs(d.mismatch_delta) > 1);
const dups = doc.duplicateSegments();
return { summary, vps: vps.length, hiddenCount: hiddenTexts.length, fakeDims, dupCount: dups.length };
```

### AI × CAD Quantity Takeoff Workflow (天地墙算量互补清单)
For architectural / interior quantity takeoff (QTO), let Rust handle **exact geometry & viewport isolation** while the AI applies **domain semantics, schedule heights, and regional deduction rules (`GB/T 50854-2024` / `RICS NRM2` / `DIN 18350`)** — see [references/qto-workflow.md](./references/qto-workflow.md) (bundled inside the skill) and the full playbook [docs/ai-qto-playbook.md](../../docs/ai-qto-playbook.md):

1. **Scope & Outliers first (先锁视口再量几何)**: Inspect `doc.summary().layouts` and `doc.viewports({ layout: "all" })` to pin each sheet's `clip_model_bbox` and `frozen_layers_in_vp`. Never run `cad.measure(file, { layout: "all" })` on huge 20+ layout files. Check `scale_source`, `total_net_area_m2` (`null` means uncalibrated), and `doc.dimensions()` `is_overridden` tamper deltas before quoting meters/m².
2. **HATCH Union Deduplication & Zone Clipping (地面/天棚按图纹分组布尔去重 + 范围裁剪)**: Never sum raw `HATCH` entity areas blindly, and never aggregate a whole layer without grouping by `(layer, hatch.pattern.name, color)` first (mixed patterns on one layer often represent different materials!). Pass each `(layer, pattern, color)` group into `cad.booleanPolygons("union", groupHatches, [])` for deduplicated net `area` and `perimeter`, intersect with closed zone boundary polylines when splitting sub-areas, distinguish whether skirting is priced inside the unit rate vs measured from `perimeter`, and flag unhatched rooms in `doc.loops()` / room labels.
3. **Line-Network Wall / Finish Decomposition (墙体线网几何拆解)**: Instead of `rawLength / 2`, run `doc.segmentRelations({ layer, against_layer, parallel_gap: [minGap, maxGap], max_cap_len, bbox })` to separate short end-caps (`short_cap_len`), merge collinear duplicates (`collinear_dup_len`), pair double-line opposite faces (`paired_centerline_approx_len`), isolate single-face runs (`unpaired_len`), and measure cross-layer overlaps (`against_matched_len`). Visually spot-check partitions vs full-height masonry walls via `cad.render(..., { max_px: 1200, max_kb: 100, grid: true })`, and explicitly list any missing schedule heights or opening rules rather than guessing.

> **Ready-to-paste QTO prompt (`直接发给 AI 的标准算量提示词`)**: Full Chinese + English templates live in [`references/qto-workflow.md`](./references/qto-workflow.md) (or invoke MCP prompt `measure-quantities`).
> Example: *"Use `cad_eval` on `plan.dwg`: pin target scope with `doc.viewports({ layout: 'all' })`, verify units/fake dims, union all HATCHes via `cad.booleanPolygons('union', ...)` (report area + perimeter + unhatched rooms), decompose double/single walls & cross-layer finish overlaps via `doc.segmentRelations(...)`, bind heights from schedule texts/notes using GB/T 50854-2024, spot-check via `cad.render()`, and list unverified assumptions explicitly."*

```js
// Quick QTO recipe: deduplicate ceiling hatches + decompose double-line partition & finish runs inside a viewport bbox
const doc = cad.open("plan.dwg");
const vp = doc.viewports({ layout: "all" })[0];
const bbox = vp?.clip_model_bbox || doc.summary().bbox;
const hatches = doc.entities({ type: "HATCH", layer: ["CEIL"], bbox });
const ceilNet = cad.booleanPolygons("union", hatches, []);
const wallRel = doc.segmentRelations({ layer: ["WALL"], parallel_gap: [40, 350], max_cap_len: 350, bbox });
const finishRel = doc.segmentRelations({ layer: ["TILE"], against_layer: ["WALL"], against_max_gap: 350, bbox });
return { ceilArea: ceilNet.area, ceilPerim: ceilNet.perimeter, wallRel, finishRel };
```

Return a render result (`out_path` ending in `.jpg`/`.jpeg`/`.png`) from `cad_eval` to inspect geometry visually:
```js
return cad.render("plan.dwg", "preview.jpg", { max_px: 1200, max_kb: 100, grid: true });
```

### Create a new editable drawing (`cad.Drawing`, `doc.raw`, `cad.create`)
```js
const d = new cad.Drawing({ units: "mm", dimension_height: 120 });
d.layer("AREA", { color: 4 }).layer("DIM", { color: 32 }).layer("HOLES", { color: 3 });
d.rect(0, 0, 4000, 3000, { layer: "AREA" });
d.linearDim([0, 0], [4000, 0], { layer: "DIM", axis: "x", offset: -450 });
d.polarArray(6, 500, (i, x, y) => d.circle(x, y, 25, { layer: "HOLES" }), { center: [2000, 1500] });

// First-class Drawing methods cover ellipse (including elliptical arcs), spline/splineFit/splineControl, hatch, leader, multileader, table, wipeout, attdef, point, offsetPolygon, booleanPolygons, and autoLayoutLabels.
d.hatch([[0, 0], [600, 0], [600, 400], [0, 400]], { layer: "AREA", pattern: "SOLID" });
// `.raw()` remains an escape hatch for low-level custom spec fields.

const saved = d.save("room.dwg");
const area = cad.measure("room.dwg", { loops: true, layer: "AREA" });
return { saved, area };
```

> **JS facade vs full declarative spec**: `Drawing` exposes first-class methods for `ellipse` (two overloads: numeric radii `(center, rx, ry, opts)` or vector+ratio `(center, [mx, my], ratio, opts)` with `0 < ratio <= 1`), `spline` / `splineFit` / `splineControl` (with knots/weights/tangents), `hatch` (polyline/bulge/edge paths, islands, patterns & 2-color DXF `453=2` gradients), `leader`, `multileader`, `table`, `wipeout`, `attdef`, and `point`. Use `{ rgb: [r, g, b] }` (never bare `[r, g, b]`) for TrueColor, optional `transparency`, and expect `d.save()` to throw on existing paths (always write to a new filename). Unknown option keys are rejected strictly with actionable `how_to_fix` guidance. Use `cad.create(fullSpec, out)` when passing a complete declarative writer spec directly (including `linetypes`, `dimension_styles`, `text_styles`, `layouts`, and `operations` such as `trim`/`extend`/`break`/`fillet`/`chamfer`/`offset` (`corners: "sharp" | "round"`)/`stretch`/`explode`/`mirror`/`array`/`join`/`bind_parameter`/`set_parameter`). Dimension text respects `DIMLUNIT`/`DIMFRAC`/`DIMZIN`; MTEXT formatting can be preserved via `set.raw_value` and `query --include-raw-text`. Call `cad.dts()` (or `maiyulao-cad eval --dts`) for exact signatures.

**Dimension style inheritance**: each `dimension_styles` entry accepts `based_on` to copy an existing style and override only the fields explicitly supplied. The optional `scale` field sets `DIMSCALE`; when omitted with `based_on`, the source scale and all other omitted values are preserved. With `based_on`, `text_height` is optional; without it, the existing required `text_height` behavior remains. A missing `based_on` name is rejected.

### Safe transactional edit (`beginEdit`)
```js
const doc = cad.open("apartment.dwg", { layout: "Model", auto_rotate: false });
const doors = doc.inserts({ block: "Door900" }).filter((x) => x.x === 3900 && x.y === 180);
const res = doc.beginEdit()
  .move(doors, 300, 0)
  .protect({ layers: ["WALL"] })
  .commit("apartment-moved.dwg");
const diff = cad.diff("apartment.dwg", "apartment-moved.dwg");
return { res, diff };
```

### Constraint sketch & parametric dependency IR (`cad.sketch` / `cad.ir`)
```js
const s = cad.sketch()
  .point("a", 0, 0, { fixed: true })
  .point("b", 120, 0)
  .line("ab", "a", "b")
  .horizontal("ab")
  .distance("a", "b", 100);
const solved = s.solve();
const d = new cad.Drawing({ units: "mm" });
s.emitTo(d, { layer: "OUTER" });
return { solvedOk: solved.ok, saved: d.save("sketch.dxf") };
```

See `examples/apartment.js` and `examples/flange-sketch-ir.js` for complete runnable scripts. Run `maiyulao-cad eval --file examples/apartment.js --json`.

## 3. CLI Orthogonal Core Primitives (7 Direct Verbs)

| # | Core Verb | Mental Model | Key Capabilities & Flags |
|---|---|---|---|
| 1 | `maiyulao-cad inspect <path>` | **See overview** | File/dir/`.dst` metadata, title block, tables, frames, design notes (`--fields`, `--max-texts`, `--budget-tokens`, `--layout`, `--include-occluded`, `--allow-external-xrefs`, `--context`, `--save-context`). |
| 2 | `maiyulao-cad query <path>` | **Find targets** | `--text "<pat>" [--regex]`, `--instances [--block]`, `--like-bbox`, `--with-axes`, `--dependencies <handle>`, `--include-occluded`. |
| 3 | `maiyulao-cad measure <file>` | **Calculate quantities** | BOM counts + per-layer lengths/closed areas (`--csv-dir`), `--loops [--min-area] [--gap-tol]`, `--include-occluded`, `--instances`. |
| 4 | `maiyulao-cad render <file> -o <out>` | **Produce visuals / splits** | `.jpg/.png` (`--grid`, `--max-px`, `--max-kb`), searchable OCG `.pdf` (`--layout all`), `.svg`, `--split-frames`, `--tiles` (`--gcp`, `--format geojson`). |
| 5 | `maiyulao-cad audit <file>` | **Inspect quality & semantics** | `0-100` health score, dimension tamper checks, `--spec`, `--standards <.dws|.dwt|.toml>`, `--domain aec|mcad`, `--with-axes`. |
| 6 | `maiyulao-cad diff <old> <new>` | **Compare revisions** | 3-tier diff with `--auto-align` (RANSAC + Umeyama), `--with-axes`, `-o redline.jpg|redline.pdf`. |
| 7 | `maiyulao-cad annotate <file> -o <out>` | **Markup / CLI JSON create & edit** | Review notes/clouds, or legacy file-based `--create plan.json` / `--edit ops.json`. |

> **System & Shortcuts**: `eval` (in-process JS/TS CLI; use `eval --dts` for declarations), `doctor --json`, `mcp`. Hidden compatibility aliases (`crop`, `pdf`, `svg`, `tile`, `search`, `loops`, `stats`, `frames`, `health`, `batch`, `catalog-search`, `match-symbol`, `axes`, `cross-check`, `overlay-check`, `pmi`) remain supported.

## 4. MCP Profiles, Sandboxes & Context Persistence
- **Default compiler server (1 tool)**: `maiyulao-cad mcp` exposes only **`cad_eval`**. Call `{"code":"return cad.dts();"}` for the full TypeScript declarations, or run `maiyulao-cad eval --dts` in CLI mode.
- **No MCP profile switch**: do not use the retired `--profile` variants; the current server contract is the single `cad_eval` tool.
- **External XREF Sandbox**: defaults to `SameDirOrSubdir`; pass `--allow-external-xrefs` for `AllowLocal`.
- **Enterprise Standards**: `--standards <.dws|.dwt|.toml>` checks layer names, ACI colors, lineweights, text/dim styles.
- **Autodesk `.dst` Sheet Sets**: native pure-Rust `.dst` reading links sheet numbers, titles, layouts, and callouts into `ProjectIR`.
- **Project Context (`.maiyulao-context.toml`)**: pass `--context '{"domain":"aec_arch","base_unit":"mm"}' --save-context` once per project folder.
- **Legacy JSON creation/editing**: `annotate --create examples/apartment.json -o plan.dwg --json` and `examples/drawing.md` remain available for CLI file workflows and regression fixtures.

## 5. VLM Visual Cropping & Coordinate Rules
- Keep `--max-px <= 1200` and `--max-kb <= 100` for vision models; add `--grid` for world coordinate rulers.
- Unified spatial filter: `--layout`, `--bbox xmin,ymin,xmax,ymax` (native negative coords), `--norm u0,v0,u1,v1` (`[0..1]` fractions), `--layer`, `--no-rotate`.
- Trace a measurement via `source_ref` in `measure --source` or `render --source` (PNG path for highlighting).
- Raster format override: `render -o view.jpg --format png` writes `view.png`; always read the reported `out_path`.
- Split-frame PDF: run `render sheets.dwg -o ./out_pdfs --split-frames --format pdf --json`; check `items[].pdf_path` and `combined_pdf_path`. Without `--format pdf`, split frames default to JPEG.

## 6. Failure Handling & Exit Codes
- **Exit codes**: `0` = success, `1` = runtime/parse/I/O error, `2` = CLI argument/usage error.
- **Structured errors**: inspect `error_code` (`FILE_NOT_FOUND`, `INVALID_BBOX`, `INVALID_ARGS`, `EMPTY_DRAWING`, `UNSUPPORTED_FORMAT`, `PARSE_ERROR`, `PREFLIGHT_ERROR`, `RUNTIME_ERROR`) and `hint`.
- **Missing CJK / SHX glyphs**: run `maiyulao-cad doctor --json`, inspect `fonts.shx.search_dirs` and `fonts.ttf`, then pass `--font <path>` or `--shx-dir <dir>` (or `MAIYULAO_SHX_DIR`, alias `CADPEEK_SHX_DIR`). No SHX/CJK fonts are bundled or downloaded.

## 7. Quick Start Prompts & Recipes
- **BOM 算量 & 净面积**: *"Inspect `floor_plan.dwg` via `cad_eval`, export block counts, and calculate closed-room net areas with `1.0mm` gap healing."*
- **防篡改审图**: *"Open `structural.dwg` with `cad.open()` and list all overridden dimensions where `Math.abs(mismatch_delta) > 1`, plus run `cad.audit(..., { domain: 'aec' })`."*
- **参数化画图 & 改图验证**: *"Use `new cad.Drawing()` with `polarArray` to draw a flange, verify the `AREA` loop, then shift one hole with `beginEdit().protect(...)` and render a preview."*
- **图纸版本对比**: *"Diff `v1.dwg` and `v2.dwg` with `auto_align: true` and export a redline PDF."*

## 8. Community & Support
- **交流 QQ 群 / Community QQ Group**: `450053762`
- **GitHub Issues**: https://github.com/daugf2527/maiyulao-cad/issues
