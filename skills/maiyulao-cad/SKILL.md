---
name: maiyulao-cad
description: Draw, edit, inspect, query, measure, render (PNG/JPEG/OCG-PDF/SVG/tiles/GeoJSON/DWG-split), audit (with AEC/MCAD/standards profiles), RANSAC-aligned diff, and annotate binary AutoCAD .dwg, .dxf, and .dst sheet sets using pure-Rust maiyulao-cad v14.0.0 (zero AutoCAD/ODA/Python required).
---

# `maiyulao-cad` v14.0.0 — Agent-Native CAD SOP (JS-First `cad_eval` + 7 Core CLI Verbs)

> **Unified `CanonicalScene` / `RichSceneIR` Architecture + Default JS/TS Compiler MCP (`cad_eval`) + 8 Orthogonal CLI Verbs**: Zero-dependency pure-Rust **Eyes + Caliper + Calculator** for CAD (`.dwg` / `.dxf` / `.dst` / `.dws` / `.dwt`) with in-process JS/TS execution (zero Node.js), `ezpz` 2D constraint solver (`new cad.Sketch()`), `petgraph` parametric dependency graph (`new cad.ConstructionIR()`), `i_overlay` polygon offset/booleans, native binary `.dwg` output, and pluggable **AEC / TianZheng / MCAD PMI / Standards** vertical semantic packs.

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

If a documented option or method is missing, an older copy may come first in `PATH`. List all copies, then check the version of each one:
```bash
type -a maiyulao-cad        # Windows: where.exe maiyulao-cad
maiyulao-cad --version
```

> **MCP Server Registration (default JS/TS compiler)**: Generic MCP clients can use `{"mcpServers":{"maiyulao-cad":{"command":"maiyulao-cad","args":["mcp"]}}}`. **Codex CLI users should run `codex mcp add maiyulao-cad -- maiyulao-cad mcp` instead of pasting that JSON into `config.toml`.** The MCP server exposes only **`cad_eval`**; start with `cad.help()` (<=2 KiB 4-module index) or `cad.help("<module|symbol>")`, and fetch `cad.dts()` only when you need the full TypeScript declaration.

## 1. Core Invariants
1. **Default to `cad_eval` (MCP) / `maiyulao-cad eval` (CLI) for multi-step CAD workflows** — run `cad.open(path)` once to reuse the in-memory document cache, filter/compute in Rust, and return compact summaries (zero wasted round-trips or image tokens).
2. **Start with `cad.help()` first when unsure of the JS/TS API** (`cad.help()` -> <=2 KiB 4-module index; `cad.help("pdf")` / `cad.help("Drawing.circle")` -> slice from `compiler.d.ts`; `cad.dts()` or `maiyulao-cad eval --dts` -> full declaration).
3. **Always inspect/query structured data before rendering pixels** — `doc.summary()`, `doc.entities()`, `doc.texts()`, `doc.dimensions()`, `doc.inserts()`, `doc.loops()` return exact CAD world coordinates. A HATCH row joins its loops in `vertices`; draw each entry of `loops` (`vertices.slice(start, start + count)`) separately. For the outline length of a HATCH read `perimeter.total`, not `length` (also on `query` rows); with `exact: false` it may differ from the visible outline. A row with `vertices_omitted` has more than 512 points; call `doc.entities({ ..., include_points: true })` with a narrow filter.
4. **Never dump full drawings raw into context**:
   - In CLI mode, `inspect <file> --json` defaults to `summary_mode: true` (`entity_rows` omitted, `texts`/`text_rows`/`dims` capped at 80). Use `--fields` or `--budget-tokens`.
   - **Check layout scope before reporting missing content.** Inspect `active_layout`, `layouts`, `other_layouts`, `paper_layouts_summary`, and `direct_native_tables` (`--layout "<sheet>"` or `--layout all`).
   - Check `xref_status` for unresolved attachments/overlays and `degraded_hints` / `degraded_reasons` before trusting totals.
5. **Dual-tier anti-hallucination physical area (`measure`)**:
   - `total_net_area_m2` is populated **only** when physical scale/units are verified. When uncalibrated, it stays `null` while `header_insunits_area_m2` exposes the unverified header-only fallback. Always check `scale_source`, `unit_mismatch_warning`, `scale_zones`, and `area_m2_unavailable_reason` before quoting square-meter quantities.
6. **Always pass `--json`** on CLI verbs so stdout is pure machine-readable JSON (`{ "ok": false, "error_code": ..., "message": ..., "hint": ... }` on failure).
7. **Non-destructive output**: Always write edits and new drawings to a fresh output path; never overwrite source files. If the path exists, choose a new name; do not delete the old file.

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

### AI × CAD Cross-Discipline Quantity Takeoff Workflow (全专业通用算量母版 + 4 场景规则卡)
Let Rust handle **exact geometry & viewport isolation** while the AI detects the drawing discipline first and loads the matching rule card (`AEC/Interior`, `MEP`, `Structural/Civil/Landscape`, or `MCAD/Steel BOM`) — see [references/qto-workflow.md](./references/qto-workflow.md) (bundled inside the skill, with **1 Universal Master Prompt + 4 Pluggable Cards**) and [docs/ai-qto-playbook.md](../../docs/ai-qto-playbook.md):

1. **Detect Discipline, Scope & Outliers first (先判专业再锁视口)**: Inspect `doc.summary().layouts`, layers/blocks, and `doc.viewports({ layout: "all" })` to pin each sheet's `clip_model_bbox` and `frozen_layers_in_vp` (or isolate separate mechanical views / zone boundaries). Never run `cad.measure(file, { layout: "all" })` on huge 20+ layout files. Check `scale_source`, `total_net_area_m2` (`null` means uncalibrated), and `doc.dimensions()` `is_overridden` tamper deltas before quoting physical quantities.
2. **Point, Line & Surface Primitives (点/线/面分步防踩坑)**:
   - **Blocks (`doc.inserts()`)**: Count blocks, exclude legend templates, and warn if symbols were exploded onto layer `"0"`.
   - **Linear runs (`doc.segmentRelations()`)**: Pass `parallel_gap` and `max_cap_len` to separate short end-cap candidates (judged on native pre-`bbox` length; deduct only `short_cap_bridged_len`, review `short_cap_dangling_len`/`short_cap_isolated_len`, and keep `clip_short_len` bbox-cut stubs, which stay in `unique_len`), merge collinear duplicates, pair opposite faces (`paired_centerline_approx_len` for walls/double-line ducts/beams), isolate single runs (`unpaired_len`), and check cross-layer overlaps (`against_matched_len`).
   - **HATCH fills (`cad.booleanPolygons()`)**: Never sum raw `HATCH` areas blindly or flatten mixed patterns in one layer together. Group by `(layer, hatch.pattern.name, color)`, merge each group with `cad.booleanPolygons("union", groupHatches, [])` for net `area` and seam-free `perimeter`, intersect with closed zone boundary polylines when splitting sub-areas, and cross-check unhatched rooms in `doc.loops()`.
3. **Hidden Dimensions, Schedules & Visual Check (补第三维、对表账、截图核验)**: Bind missing 2D-projected dimensions (ceiling/story heights, MEP vertical risers, slab/plate thicknesses, unit weights, opening exclusions) from `doc.texts()` / `cad.inspect()` tables, inspect `cad.render(..., { max_px: 1200, max_kb: 100, grid: true })`, and explicitly list unverified assumptions rather than guessing.

> **Ready-to-paste Universal QTO Prompt**: Use the copy-paste Chinese & English cross-discipline master templates + 4 pluggable rule cards in [`references/qto-workflow.md`](./references/qto-workflow.md) (or invoke MCP prompt `measure-quantities`).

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
const dxf = d.save("room.dxf"); // the same drawing, no need to draw it again
const area = cad.measure("room.dwg", { loops: true, layer: "AREA" });
return { saved, dxf, area };
```

**Save rules**:
- Each `d.save(path)` writes the whole drawing. Draw more and save again when needed.
- A failed `d.save()` keeps the content. Correct the path or the version, or add a missing linetype, style, block or object, and call it again on the same object.
- An object, block, style or operation that is itself invalid cannot be removed or replaced. Close the drawing and draw it again.
- Call `d.toSpec()` before the first `d.save()`. After it, `toSpec()` throws `COACH_SPEC_SAVED`. It throws `COACH_SPEC_STREAMED` from 2048 queued objects or operations on, after `autoLayoutLabels()`, and after a `save()` that failed for another reason than its path.
- `d.close()` frees the memory; later calls throw `COACH_DRAWING_CLOSED`.
- An object that reads others (a dimension, leader, center mark, snap, `of`/`refs`, or an associative hatch) written after an edit (`fillet`, `trim`, `offset`, `mirror`, ...) sees the edited geometry. It runs with the edits after every plain object, so it is drawn on top of plain objects written after it: an associative solid fill covers them. When the fill does not need the edited geometry, write it before the first edit; otherwise add `{ op: "draw_order", handles: [id], to: "back" }` to `d.toSpec().operations` and save with `cad.create(spec, out)`.
- A block builder (`d.block(name, b => { ... })`) keeps objects only: an edit in it (`b.fillet`, `b.trim`, `b.offset`, `b.mirror`, ...) throws `COACH_EDIT_IN_BLOCK`. Draw the block's final geometry instead.
- Limits: 8 open drawings, and 500000 objects together in drawings on which `save()` was called. Above a limit, the oldest saved drawings without new changes are released (`COACH_DRAWING_RELEASED`); their files stay. Drawings with a failed save or new changes are never released and do not count toward the 8.
- `HEAP_LIMIT_EXCEEDED` ends the script, also inside `try`/`catch`: at a 9th open drawing without any `save()` (a drawing opens at 2048 queued objects or operations), or when drawings with a failed save or new changes hold more than 500000 objects. Call `d.close()` on drawings that you do not need.

> **JS facade vs full declarative spec**: `Drawing` exposes first-class methods for `ellipse` (two overloads: numeric radii `(center, rx, ry, opts)` or vector+ratio `(center, [mx, my], ratio, opts)` with `0 < ratio <= 1`), `spline` / `splineFit` / `splineControl` (with knots/weights/tangents), `hatch` (polyline/bulge/edge paths, islands, patterns & 2-color DXF `453=2` gradients), `leader`, `multileader`, `table`, `wipeout`, `attdef`, and `point`. Use `{ rgb: [r, g, b] }` (never bare `[r, g, b]`) for TrueColor, optional `transparency`, and expect `d.save()` to throw on existing paths (always write to a new filename). Unknown option keys are rejected strictly with actionable `how_to_fix` guidance. Use `cad.create(fullSpec, out)` when passing a complete declarative writer spec directly (including `linetypes`, `dimension_styles`, `text_styles`, `layouts`, and `operations` such as `trim`/`extend`/`break`/`fillet` (LINE, ARC, corners of one LWPOLYLINE, or a LINE that joins the end of an open one)/`chamfer` (the same without ARC)/`offset` (`corners: "sharp" | "round"`)/`stretch`/`explode`/`mirror`/`array`/`join`/`bind_parameter`/`set_parameter`). Dimension text respects `DIMLUNIT`/`DIMFRAC`/`DIMZIN`; MTEXT formatting can be preserved via `set.raw_value` and `query --include-raw-text`. Call `cad.dts()` (or `maiyulao-cad eval --dts`) for exact signatures.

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

### Constraint sketch & parametric dependency IR (`new cad.Sketch` / `new cad.ConstructionIR`)
```js
const s = new cad.Sketch()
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
| 2 | `maiyulao-cad query <path>` | **Find targets** | `--text "<pat>" [--regex]`, `--block` (ASCII case-insensitive, resolves dynamic block names; entity rows: exact name or `*`/`?` glob, anonymous `*U12` always literal; `--instances --block` stays substring, so `Door*` finds 0 instances and `*U4` also hits `*U40`), `--instances`, `--like-bbox`, `--with-axes`, `--dependencies <handle>`, `--include-occluded`. |
| 3 | `maiyulao-cad measure <file>` | **Calculate quantities** | BOM counts + per-layer lengths/closed areas (`--csv-dir`), `--loops [--min-area] [--gap-tol]`, `--include-occluded`, `--instances`. |
| 4 | `maiyulao-cad render <file> -o <out>` | **Produce visuals / splits** | `.jpg/.png` (`--grid`, `--max-px`; `--max-kb` is JPEG-only), searchable OCG `.pdf` (`--layout all`), `.svg`, `--split-frames`, `--tiles` (`--gcp`, `--format geojson`). |
| 5 | `maiyulao-cad audit <file>` | **Inspect quality & semantics** | `0-100` health score, dimension tamper checks, `--spec`, `--standards <.dws|.dwt|.toml>`, `--domain aec|mcad`, `--with-axes`. |
| 6 | `maiyulao-cad diff <old> <new>` | **Compare revisions** | 3-tier diff with `--auto-align` (RANSAC + Umeyama), `--with-axes`, `-o redline.jpg|redline.pdf`. |
| 7 | `maiyulao-cad annotate <file> -o <out>` | **Markup / CLI JSON create & edit** | Review notes/clouds, or legacy file-based `--create plan.json` / `--edit ops.json`. |
| 8 | `maiyulao-cad import-pdf <in.pdf> -o <out.dwg\|dxf>` | **PDF -> CAD import** | Imports one whole page (`--page N` / `--layout "Page N"`); defaults match JS `cad.importPdf` (`--mode recover`, `useSourceIdentity=true`). Pass `--mode visual` or `--no-source-identity` to opt out. |

> **System & Shortcuts**: `eval` (in-process JS/TS CLI; use `eval --dts` for declarations), `doctor --json`, `mcp`, `web`. The 16 hidden legacy aliases (`crop`, `pdf`, `svg`, `tile`, `search`, `loops`, `stats`, `frames`, `health`, `batch`, `catalog-search`, `match-symbol`, `axes`, `cross-check`, `overlay-check`, `pmi`) were removed in v13.5.0: use `render` (`-o *.pdf|*.svg`, `--tiles`, `--split-frames`), `query --text`, `measure --loops`, `inspect <dir>`, `audit`, or `eval`.

## 4. MCP Profiles, Sandboxes & Context Persistence
- **Default compiler server (1 tool)**: `maiyulao-cad mcp` exposes only **`cad_eval`**. Start with `{"code":"return cad.help();"}` (<=2 KiB 4-module index), drill down with `cad.help("<module|symbol>")`, or fetch `cad.dts()` / `maiyulao-cad eval --dts` for the full declaration.
- **No MCP profile switch**: do not use the retired `--profile` variants; the current server contract is the single `cad_eval` tool.
- **API stability**: `cad.*` exports, CLI verbs and `cad_eval` follow the [API stability and deprecation policy](https://github.com/daugf2527/maiyulao-cad/blob/main/docs/api_stability.md). Deprecated APIs carry `@deprecated since X.Y.Z, removal N.0.0; use ...` in `cad.dts()`; migrate before that major release.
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
