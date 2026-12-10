# Changelog

All notable changes to **卖鱼佬看图王 (Maiyulao CAD, `maiyulao-cad`)** are documented here.

## [11.0.0] - 2026-12-10

### Breaking Semantic Upgrades (Agent Precision & Anti-Overfitting)
- **Dual BBox Contract (`sheet_bbox` vs `extents_bbox`)**: Split drawing extents into `sheet_bbox` (alias `bbox`, outlier-clipped for framing/rendering with `bbox_outliers_excluded` count) and `extents_bbox` (filters only non-finite / `>1e15` bad coordinates, satisfying `extents_bbox == union(query finite physical entities)`). Fixed partial `ELLIPSE` arc bboxes, degenerate zero-extent `HATCH` boundary paths, and top-level/block `ATTDEF` exclusion.
- **Even-Odd Net Area with Hole/Island Subtraction (`total_net_area` + `total_gross_area`)**: Switched `total_net_area` across `measure`, `measure --loops`, and `audit` (`total_net_area_cad`) from `NonZero` union to deduplicated `EvenOdd` overlay so nested holes subtract and inner islands add back cleanly across survey-grade coordinate offsets (`CGCS2000` / `5e8`). Preserved `NonZero` outer union in `total_gross_area` / `total_gross_area_cad`.
- **Dimension-Calibrated `m²` & Safe `null` (`calibrated_scale`, `scale_source`)**: Added `calibrated_scale: {value, n_dims, spread, confidence}` computed from non-override linear dimensions. `total_net_area_m2` now resolves via priority `explicit_override -> calibrated_dims_and_note -> calibrated_dims_and_insunits`; when `n_dims == 0` or `spread > 10%`, `total_net_area_m2` returns `null` with explicit `area_m2_unavailable_reason` instead of fabricating values from unverified `$INSUNITS` template defaults. `unit_mismatch_warning` fires only on genuine multi-source contradictions.
- **Structural Title Candidate & Field Validators (`drawing_title_candidate`, `fields_rejected`)**: Kept `title_block.drawing_title` strictly zero-guess while adding `drawing_title_candidate: {text, cell, score, reasons}` ranked by orientation-agnostic CAD text-height rank, physical cell area share, and merge topology (zero vertical row-index bias; supports horizontal ISO/AIA blocks & short English titles like `"ROOF"`/`"SITE"`, with read-only exact-match bilingual ZH+EN exclusions in `domains/titleblock.rs`). Added strict format validators for `drawing_no` (rejecting strict calendar dates), `scale` (exact non-numeric token match + numeric ratio), and `date` (CJK, ISO/numeric, English month abbreviations, and 2-digit-year dates); rejected values are preserved transparently in `title_block.fields_rejected`.
- **Authoritative Linetype & PDF Solid-Line Preservation**: Unified all 4 rendering backends (`pdf_export`, `render`, `svg_labels`, `tiles`) onto `resolve_linetype_dash`: table-defined `LTYPE` records with empty or all-non-negative elements strictly remain solid (never falling through to name heuristics), unresolved external linetypes default to Continuous/solid per AutoCAD spec, true physical dash/gap scales are preserved without inflating sub-pixel or shrinking large-period patterns, and `INSERT` / `$PSLTSCALE` linetype scaling follows AutoCAD rules.
- **Physical Text Separation & Instance Disambiguation**: Separated physical sheet texts (`inspect.texts`, `texts_total`, `query --type ANY_TEXT`) from synthetic `STITCHED_TOKEN` (`stitched_tokens_total`, `--type STITCHED_TOKEN`) and template `ATTDEF` (`--type ATTDEF`). Added `insert_handle_path` and `sub_id` on `query` entities to disambiguate repeated `INSERT` instances, and converted all serialized `HashMap`s to `BTreeMap` for 100% cross-thread byte-identical determinism.

### Reliability, Generalization & Agent Actionability
- **Hostile-Input & Resource Guards**: Added pre-flight block-expansion budget (`DEFAULT_MAX_EXPANDED_ENTITIES = 2_000_000`, `MAIYULAO_CAD_MAX_EXPANDED`, `RESOURCE_LIMIT`), ASCII DXF count/OLE/negative-LTYPE-73 pre-flight guards, `UPSTREAM_PANIC` error class, `cycle_refs_count`, `invalid_entities`, exact `f64` Liang–Barsky / Sutherland–Hodgman clipping for long lines in JPG/PDF/SVG/tiles, and `missing_glyphs` reporting (plus opt-in `embedded-cjk-font` feature requiring an explicit OFL font `<= 5 MiB`).
- **Format-Agnostic, Scale-Relative & Rotation-Normalized Layout Analysis**: Normalized binary DWG MTEXT soft wraps (`\r\n`) and degenerate HATCH loops so DWG == DXF; replaced remaining absolute coordinate floors with median-text-height / sheet-diagonal ratios; added dominant text-orientation normalization (`detect_dominant_text_angle_rad`) so 30°/90° rotated drawings preserve `title_block`, `design_notes`, `grid_tables`, `callout_clusters`, `frames`, and `sub_views` even with `--no-rotate`.
- **Agent Actionability & Deprecation Window**:
  - Added `degraded: bool`, `degraded_reasons: [...]`, `other_layouts: [{name, entities, texts, hint}]`, and `--budget-tokens N` (progressive context pruning preserving `title_block`, bboxes, `degraded_reasons`, `calibrated_scale`, `other_layouts`, with `budget_pruned` + lossless `retrieval_hints`).
  - **Deprecated (retained through `v11.2.x` for migration)**: `needs_oda_fallback` and `oda_fallback_reason` remain populated alongside `degraded` / `degraded_reasons`. Downstream agents should migrate to checking `degraded` and branching on `degraded_reasons`.

## [10.0.1] - 2026-12-10

### Kernel Primitives & Agent Pagination Fixes
- **Region `--bbox` Polygon Containment (`scene_ir.rs`)**: Switched `compute_closed_loops_with_gap_tol` and `extract_closed_loops_in_scene` `--bbox` filtering from bbox-intersection to strict containment (`bbox_contained_in`) so enclosing outer frames (e.g., A3 sheet borders) never pollute local sub-region net areas in `measure`, `measure --loops`, or `audit`.
- **Composable `query --text` Filters (`lib.rs`, `cadpeek_rs.rs`, `mcp_stdio.rs`)**: Added `search_inspect_output_filtered_paged` and `search_file_rs_filtered_paged` so CLI `query --text` and MCP `cad_query(text=...)` respect simultaneous `--bbox`, `--norm`, `--layer`, and `--type` filters (including `--layout all` and `--with-axes`).
- **Lossless `inspect` / `query --offset` Ordering & `ANY_TEXT` Alias (`lib.rs`, `scene_ir.rs`)**: Unified `(y desc, x asc, handle)` deterministic spatial ordering across `inspect.texts` and `query --type ANY_TEXT --offset`, and added the `ANY_TEXT` wildcard matching `TEXT | MTEXT | ATTRIB | ATTDEF | STITCHED_TOKEN | TOLERANCE | MULTILEADER | VERTICAL_LABEL | CALLOUT_CLUSTER | DESIGN_NOTE`.
- **MCP `cad_measure` Pagination & Docs Sync (`mcp_stdio.rs`, `cli_schema.rs`, `README.md`, `README_ZH.md`, `AGENTS.md`)**: Exposed `offset` pagination on MCP `cad_measure`/`cad_stats` (`instances=true`) and CLI `measure --offset`, added public MIT-clean `AGENTS.md`, and synchronized README docs to `v10.0.x` pure-Rust 7-primitive interfaces.

## [9.0.0] - 2026-12-09

### Major Architecture & Fidelity (`M1` + `M2`)
- **Unified `RichSceneIR` Frontend**: Consolidated all four visual/export backends (`render.rs`, `pdf_export.rs`, `svg_labels.rs`, `tiles.rs`) onto a single `RichSceneIR` primitive stream, deleting **9,447+ lines** of duplicated entity traversal code.
- **Engineering Fidelity Upgrades**: Added `SORTENTSTABLE` (`DRAWORDER`) draw order, complex text/shape linetypes (`GAS_LINE`/`BATTING`/SHX shapes), `RasterImage` polygonal clipping & embedding, non-rectangular PaperSpace `VPCLIP`, block-less `DIMENSION` & ACIS `3DSOLID`/`REGION` `explode()` wireframe projection, built-in royalty-free single-line `.shx` fallback fonts, and **PDF 1.5 Optional Content Groups (`/OCProperties` + `/Type /OCG` toggleable CAD layers)**.
- **Agent-Native 7 Orthogonal Core Primitives**: Converged the primary CLI & default MCP surface from 19 → 7 orthogonal verbs (`inspect`, `query`, `measure`, `render`, `audit`, `diff`, `annotate`) with 100% backward-compatible hidden aliases, unified 5-piece spatial filters, and dynamic MCP `protocolVersion` negotiation (`2024-*` / `2025-*` / `2026-*`).

### Takeoff, Georeferencing & Native DWG Output (`M3`)
- **Exploded-Symbol Matching (`query --like-bbox`)**: Rotation-, mirror-, and scale-invariant geometric template matcher over `RichSceneIR`.
- **RANSAC Auto-Align Diff (`diff --auto-align`)**: 2D similarity RANSAC + Umeyama refinement eliminates false positives on shifted/rotated/rescaled revisions.
- **GCP Satellite Overlay & GeoJSON (`render --tiles --gcp` / `--format geojson`)**: 4-parameter Helmert least-squares georeferencing onto Leaflet satellite basemaps plus RFC 7946 `features.geojson` export.
- **Native Binary `.dwg` Write & Multi-Frame Physical Split**: `annotate -o reviewed.dwg` and `frames --export-cad-dir ./sheets --cad-format dwg|dxf`.

### Pluggable Vertical Domain Packs (`M4`)
- **AEC (`domains/aec.rs`)**: Structural `AxisGrid` extraction & `--with-axes` coordinate tagging across `query`/`diff`/`audit`, Door/Window/Equipment `cross-check` reconciliation, and multi-discipline `overlay-check` clash detection (`--profile aec`).
- **TianZheng Fallback (`domains/tarch.rs`)**: Deterministic DXF group-code decoding for `PROXYGRAPHICS=0` `TCH_AXIS`/`TCH_WALL`/`TCH_OPENING`/`TCH_COLUMN`/`TCH_ELEVATION` injected directly into `RichSceneIR` rendering.
- **MCAD PMI (`domains/mcad.rs`)**: Native `TOLERANCE` GD&T feature control frames with leader binding, exact GB/T 1800 / ISO 286-1 tolerance zone & fit solver, threads, chamfers, and surface roughness (`--profile mcad`).

### Real-World Corpus Fidelity & Kernel Hardening (`v9.0.0` Pre-Release)
- **Generic Stacked / Leader Callout Clustering (`inspect.callout_clusters` + `query --text`)**: Pure geometric spatial clustering (zero domain regex) merges vertically stacked annotations and leader-bar pairs (including cross-layer `TEXT` + `TEXT` and left/right-pointing `MULTILEADER` + `TEXT`) while excluding tables, title blocks, design notes, and long legends.
- **AutoCAD `.ctb` Protocol Fix (`ctb.rs`)**: Fixed `0xC3000000` pure-black decoding, out-of-order `plot_style` `Color_<N>` slot mapping, keyed `custom_lineweight_table`, and `screen=` parsing.
- **Visual Parity & Mechanical PMI**: Added `OLE2FRAME` table fallback rendering, `MTEXT` inline `\H` height scaling & `rectangle_width` word-wrapping, PaperSpace `VIEWPORT` projection across turned-off border layers, pure-vector rendering for all 14 ASME Y14.5 / ISO 1101 GD&T symbols (eliminating missing-font tofu boxes), `\S` stacked-tolerance digit spacing, and recursive `INSERT`/`ATTRIB` traversal in `domains/mcad.rs`.
- **AEC & TArch Robustness**: Filtered non-axis layers (`DOOR`/`WINDOW`/`FURN`) from structural axis detection, added English `DOOR SCHEDULE`/`WINDOW SCHEDULE` (`SYM.`/`REF#`) matching, and disabled unaligned binary blind scans on `AC1032` `PROXYGRAPHICS=0` entities.
- **Native `.dwg` Sanitization, MCAD Boundaries, Auto-Layout, Title Block & Unit Warnings**: Stripped non-encodable custom/unknown objects (e.g., `DATATABLE`) before `DwgWriter` and turned `--export-cad-dir` all-frame write failures into explicit errors; fixed `domains/mcad.rs` non-consuming delimiter boundaries (`Ra1.6/Ra3.2`, `M8,M10`, `C1.5/C2`) and rejected steel/concrete grades (`C30`/`C45`) as chamfers; upgraded `--layout auto` to prefer plotted PaperSpace viewport sheets when ModelSpace is an unframed extreme-aspect-ratio draft (`>3.5`); filtered GB/T 10609.1 boilerplate (`共 张 第 张`, `（签名）`, `见 图`) from `title_block.drawing_title`; and added `unit_mismatch_warning` across `inspect` / `measure` / `audit` when design-note units (`cm`/`m`) conflict with `$INSUNITS`.

## [8.0.2] - 2026-12-09

### Release & Installer Closed-Loop Fixes
- **Version Bump to `8.0.2`**: Updated `rust/cadpeek_rs/Cargo.toml`, `pyproject.toml`, `package.json`, `src/cadpeek/__init__.py`, `.claude-plugin/plugin.json`, and `.claude-plugin/marketplace.json` (`Formula/maiyulao-cad.rb` intentionally stays on published `v8.0.1` hashes until `v8.0.2` release artifacts are generated).
- **`install.sh` & `install.ps1` `GH_PROXY` + SHA-256 Closed-Loop**:
  - Embedded `BUILTIN_SHA256` lookup tables covering all 6 published `v8.0.1` release binaries so mirror downloads still verify against pinned official hashes.
  - Prioritized checksum resolution: (1) built-in `BUILTIN_SHA256` entry, (2) direct official GitHub `SHA256SUMS.txt` with short timeout (`8s` connect / `20s` max), (3) explicit user-trusted `GH_PROXY` fallback for `SHA256SUMS.txt` with clear notice (never falling back to unconfigured public mirrors for checksums; remains Fail-Closed otherwise).
- **`npm/scripts/postinstall.js` Verification Hardening**:
  - Preserved real published `BUILTIN_SHA256["8.0.1"]` checksums (without mislabeling them as `8.0.2`).
  - Checks `BUILTIN_SHA256` first, then direct official `SHA256SUMS.txt` (`20s` timeout), then user-specified `GH_PROXY` only when direct fetch fails and `GH_PROXY` is explicitly configured; remains Fail-Closed when no trusted checksum can be resolved.

### QA Remediation & Security Hardening
- **Coordinate & Viewport Geometry (`BUG-01`–`BUG-04`)**: Fixed CLI/MCP `--norm` top-left Y-axis inversion with `[0, 1]` bounds validation, unified `$UCSXDIR` `auto_rotate` across Scene-IR & `annotate`, added PaperSpace viewport scale/clipping & viewport space isolation in `loops`, and fixed Scene-IR `normal.z=-1` `ELLIPSE` WCS center.
- **Security & Resource Caps (`SEC-01`–`SEC-03`)**: Added `XrefSandboxPolicy` (`CADPEEK_XREF_SANDBOX`) and server upload/CTB validation, escaped `</script>` and HTML title in tile `index.html`, and capped MCP `Content-Length` (32 MB), CTB zlib decompression (16 MB), and CFB stream allocations (16 MB).
- **Architecture & Stability (`ARCH-01`, `BUG-05`–`BUG-09`)**: Unified Scene-IR onto `CORE_DOC_CACHE` and `FONT_CACHE`, preserved `_rust_core` results when optional `ezdxf`/ODA are absent, replaced `.round()` bucket snapping with R*-tree + Union-Find clustering, fixed `ACAD_TABLE` 2D merged cell fills, CSV UTF-8-SIG BOM, and killable server timeout workers.

## [8.0.1] — Memory & Allocator Optimization (-64% Peak RSS)

- **CLI `mimalloc` Global Allocator**: Enabled `mimalloc` (`default-features = false`) on Linux/macOS/Windows standalone CLI binaries (Android keeps native Bionic Scudo; PyO3 `cdylib` stays on system allocator for ABI safety), reported in `maiyulao-cad doctor --json` (`"allocator": "mimalloc"`).
- **Memory-Budgeted LRU Caches**: Added byte budgets to `CORE_DOC_CACHE` (`192 MB`, `CADPEEK_DOC_CACHE_MB`) and `SCENE_CACHE` (`128 MB`, `CADPEEK_SCENE_CACHE_MB`) with out-of-lock drop + `malloc_trim(0)` on large evictions.
- **Streaming Zero-Cache `batch` + Mega-File Queue**: `batch` now parses without polluting `CORE_DOC_CACHE` and serializes `>= 10 MB` mega-drawings while keeping `< 10 MB` drawings parallel on `rayon` (cutting multi-mega-DWG peak RSS by **64.1%**, from 3.51 GB to 1.26 GB).
- **Repo Hygiene**: Rewrote `Dockerfile` to an ~80 MB pure-Rust multi-stage image, updated `Formula/maiyulao-cad.rb`, removed legacy ODA scripts/roadmaps, and fixed zero-ODA CI mocking.

## [8.0.0] — Clean Scene-IR Architecture & Full Hardening

### Architecture & New Universal AI Primitives
- **Clean `scene_ir.rs` Single-Source-of-Truth Layer**: 8-slot LRU cache, O(N) `XClipIndex` (eliminating O(N_objects × N_inserts) scans), case-insensitive layers & `VPFROZEN`, `0`-layer inheritance from parent `INSERT`, `$INSUNITS` resolver, and `rstar::RTree` spatial index.
- **3 New Zero-Domain-Coupling AI Primitives** (CLI + 15-tool Pure-Rust MCP + Python SDK):
  - `maiyulao-cad query`: R*-tree spatial & layer/type/block entity query returning `handle`, exact `bbox`, and optional stroked vertices.
  - `maiyulao-cad stats --instances`: Full per-`INSERT` & expanded `MINSERT` coordinates, rotation, scale, layer, and `ATTRIB` metadata.
  - `maiyulao-cad loops`: Layer-filtered closed polygon extraction (`i_overlay` net union area, `$INSUNITS`-derived `area_m2`, vertex rings, and point-in-polygon `contained_texts`).
- **15-Tool Pure-Rust MCP Parity**: Added `cad_query`, `cad_stats`, `cad_loops`, `cad_svg`, `cad_pdf`, `cad_annotate`; dual stdin/stdout framing (NDJSON + `Content-Length:` LSP headers).

### Reliability, Geometry & Contract Hardening
- **Zero Non-Test `.unwrap()` / `.expect()`**: Eliminated all 39 non-test panic sites across the Rust engine; hardened `.xlsx` sparse parsing (`MAX_XLSX_ROWS=5000, MAX_XLSX_COLS=200`), `parse_cell_ref` checked arithmetic, and ZIP local header bounds checks.
- **Geometry Truth**: Fixed mirrored `Arc` bbox double-negation, mirrored `LwPolyline`/`Polyline2D` `bulge` inversion, rotated `INSERT` text angle, `XCLIP` clipping across renderers/labels/tiles, associative `"L=<>mm"` / `"Ø<>"` substitution, and hybrid ModelSpace + PaperSpace extraction.
- **Zero Silent Truncation**: Explicit `total` / `returned` / `truncated` metadata across `inspect`, `search`, `query`, `stats --instances`, `loops`, `frames`, `audit`, `diff`; removed the 100-row table silent drop and standalone sparse-sheet table false discard.
- **De-Domainized `health` & Hardened `annotate`**: Removed subjective title-block/design-notes score deductions; pinned revision clouds on exact defect coordinates while staggering only leader text endpoints; auto-upgrade pre-R2007 DXF to UTF-8 `AC1027` and route annotations into the active PaperSpace/ModelSpace layout.
- **Python / Rust Unification & Installers**: Routed Python SDK unconditionally through `_rust_core`, unified `--norm` to `[0..1]`, moved `ezdxf`/`pymupdf`/`shapely` to optional `[legacy]`, fixed `\U+D800` surrogate, `\\M+5`, ACI `0` ByBlock, O(N) text dedup, 64-char SHA-256, and upgraded `install.ps1` / `install.sh` / `npm` postinstall to auto-resolve latest releases with `gh-proxy` fallback and `SHA256SUMS.txt` verification.

## [7.1.0] — Embedded MCP, Plugin, SVG, Grounded Labels, Health & Annotate
- Pure-Rust JSON-RPC 2.0 `stdio` MCP server (`maiyulao-cad mcp`), `.claude-plugin` marketplace manifest, `crop --labels-json` pixel-exact `fontdue` bounding boxes, layer-grouped vector `svg`, `health` scoring, and non-destructive `annotate` DXF writer.

## [7.0.0 – 7.0.2] — Tile Pyramid, Multi-Frame Batch, SHX, Advanced Tables & Agent-Native CLI
- Pure-Rust GIS tile pyramid (`tile` + `AcDbGeoData` + Leaflet preview + per-tile label index), `frames` / `--split-frames` / `batch` / `catalog-search`, recursive XREF & 3D mesh/AcGi proxy decoding, native `.shx` / BigFont bytecode decoder, diagonal headers / stitched long tables / OLE Excel extraction, compact `inspect --json`, `schema` introspection, and `skills/maiyulao-cad/SKILL.md`.

## [6.0.0 – 6.3.6] — Pure-Rust Native Engine
- Replaced the ~487 MB legacy ODA + Qt + Python stack with a standalone pure-Rust native engine (`acadrust` + `tiny-skia` + `fontdue` + `krilla` + `rstar` + `i_overlay`) supporting Windows, macOS, Linux, and Android.
