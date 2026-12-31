# Maiyulao CAD 6-Layer Workspace Split Architecture (#260)

> **Status (v13.5.0 Snapshot, 2026-12-30)**: Workspace now has **13 members** (added `cad-vm` 26.3k src LOC and `cad-web` 7.8k src LOC; `maiyulao-cad` 195.8k, `cad-scene-ir` 66.9k, `cad-kernel` 16.4k, `cad-runtime` 6.8k, `cad-enablers` 5.9k, `cad-plugin-api` 4.4k, `cad-shx` 3.2k, `cad-sidecar` 3.0k, `cad-standards` 2.3k, `cad-json-projection` 0.9k, `cad-render-assets` 0.8k) plus `[patch.crates-io]` shims `geo-compat` and `rstar-compat`. `acadrust` now uses our fork with `render-compile` (`fontdue`, `.glb` export, `lisp_probe`, `stroke-OCR` RPC, legacy `cli_schema`/`command_spec`, and 16 hidden CLI aliases have been retired). The detailed tables below preserve the **historical Step 3A baseline** (`v11.7.0`, Rust `1.92+`, resolver `2`) for traceability.
> **Scope**: Compile-time & structural acceleration for the pure-Rust workspace rooted at `rust/cadpeek_rs/Cargo.toml` (`v13.5.0`, Rust `1.92+`, resolver `2`).

---

## 1. Current State & Static Dependency Audit

### 1.1 Workspace Size Distribution (Post-Step 3A)

| Crate | Path | Source LOC | Role |
|---|---|---:|---|
| **`cad-scene-ir`** *(Step 3A)* | `rust/crates/cad-scene-ir` | **50,769** | **L2 unified scene IR, planar topology (`i_overlay`, `geo-polygonize-core`, `robust`, `curvo`, `nalgebra`, `petgraph`), `geometry_core`, `entity_geom`, `hatch_table`, `wcs_view`, `scale_consensus`, `scale_metrics`, `text_stitch`, `entity_filter`, `explode` (+ `SurfaceCache`), `doc_loader`, `text_decode`, `fidelity_ext`, `decode_ctx`, `protocol`, `components`, `cache_version`** |
| `cad-kernel` | `rust/crates/cad-kernel` | 12,783 | Domain-agnostic geometry, SE(3) transforms, analytic curves, units, `CanonicalScene`, single INSERT/MINSERT expander, `request_ctx` |
| `cad-plugin-api` | `rust/crates/cad-plugin-api` | 6,688 | Dual plugin trait bus, epistemic elicitation, rule packs, declarative `CommandSpec` |
| `cad-sidecar` | `rust/crates/cad-sidecar` | 6,012 | Multi-sheet `ProjectIR`, stroke-OCR client, `accoreconsole` bridge, read-only AutoLISP probe |
| `cad-enablers` | `rust/crates/cad-enablers` | 5,631 | Native AutoCAD enablers (dynamic blocks, annotative scales, DIESEL fields, DB audit, GIS/vertical classes) |
| `cad-runtime` *(Step 2)* | `rust/crates/cad-runtime` | 4,924 | L1 runtime foundation: `cad_trace`, `error_classify`, `memory_budget` (hook-based eviction), `curve_cache`, `agent_hints`, `doc_identity`, `cache_version` core, `block_defs`, `presentation`, `rule_pack_ctx` (`TitleBlockAliasMap`) |
| `cad-shx` *(Step 1)* | `rust/crates/cad-shx` | 2,785 | SHX binary vector font decoder (Shapes 1.0/1.1, Unifont 1.0, CJK BigFont 1.0), built-in single-stroke engineering glyphs, process-level SHX registry cache |
| `cad-standards` | `rust/crates/cad-standards` | 2,304 | `.dws`/`.dwt`/`.toml` CHECKSTANDARDS, `.dst` sheet sets, `.las` layer states |
| `cad-render-assets` *(Step 2)* | `rust/crates/cad-render-assets` | 644 | Pure-Rust `.ctb`/`.stb` plot style table adapter + zero-copy `LazyFont` rasterizer (`ttf-parser` + `yoke` + `flate2` + `adler2` isolated here) |
| `cad-json-projection` | `rust/crates/cad-json-projection` | 827 | `--fields` allowlist and `--budget-tokens` pruning of serialized responses (`serde` + `serde_json` only) |
| `geo` (`geo-compat`) | `rust/crates/geo-compat` | 6 | Patch facade aligning `geo-polygonize-core 1.3` (`0.32`) with `geo 0.34.0` (single `i_overlay 9.5` stack; `curvo 0.5.2` uses `geo 0.34` natively) |
| **`maiyulao-cad`** *(monolith)* | `rust/cadpeek_rs` | **129,553** | Remaining `rich_ir`, `pdf_ingest`, inspection/tables, rendering/PDF/tiles, domains, drawing edit/writeback, CLI/MCP/PyO3 |

The ten sibling crates now account for **93.4k LOC (41.9%)**, reducing `maiyulao-cad` from 183.3k LOC to **129.6k LOC** while isolating `i_overlay`, `geo-polygonize-core`, `robust`, `petgraph` (removed from `maiyulao-cad` `[dependencies]`) and demoting `curvo`/`nalgebra` to `[dev-dependencies]`.

### 1.2 Tarjan SCC Audit & Root Cause of Monolithic Coupling

Static body-level call-graph analysis over `rust/cadpeek_rs/src/` (excluding comments, `#[cfg(test)]`, and legacy `#![allow(unused_imports)]` wildcard preludes inherited from the R1 `lib.rs` split) revealed:

- **12 acyclic DAG leaf/root modules** (outside any cycle): `json_projection` (834L), `block_defs` (434L), `ctb` (345L), `presentation` (310L), `lazy_font` (291L), `cad_trace` (260L), `sidecar_accore` (99L), `components` (75L), `hatch_table` (978L -> `presentation`), plus surface roots `pyo3_bindings` (1,137L), `runtime_report` (124L), `cli_schema` (23L).
- **1 giant strongly connected component (SCC)** containing 44 modules (~171k LOC pre-Step 1).

Crucially, the giant SCC is **not** caused by deep domain entanglement; it is held together by **three surgical back-edges** plus the legacy wildcard preludes in the 7 modules split out of `lib.rs` (`doc_loader`, `text_decode`, `geometry_core`, `dimensions_scale`, `inspect_engine`, `titleblock_tables`, `measure_search`):

| Back-Edge | Offending Calls | Affected Lower Modules | Surgical Cut |
|---|---|---|---|
| **Edge A: Lower layers -> `mcp_stdio`** *(Fixed in Step 2)* | `mcp_stdio::{RequestContext, current_request, request_cancelled, with_request}` | `cache_version`, `memory_budget`, `fidelity_ext`, `scene_ir/*`, `rich_ir/*`, `batch_frames`, `inspect_engine`, `tiles`, `domains/aec_rooms`, `health_annotate` | **Resolved in Step 2 (`cad-kernel::request_ctx`)**: sunk `RequestContext`, cancellation token, external-XREF TLS scope, and `IdentityStats` into `cad-kernel::request_ctx` (also unifying `cad-sidecar::process_tree`). Enforced permanently by `[P2-ZERO-MCP-BACKEDGE]` in `verify_architecture_gates.py`. |
| **Edge B: `shx_font` <-> `render` / `rich_ir`** *(Fixed in Step 1)* | `shx_font` -> `render::cached_shx_registry` & `rich_ir::builtin_shx` | `shx_font` (2,333L), `rich_ir/builtin_shx` (393L) | **Resolved in Step 1 (`cad-shx`)**: moved `SHX_REGISTRY_CACHE` + `builtin_shx` into `cad-shx`; `render` and `rich_ir` now re-export downward from `cad_shx`. |
| **Edge C: Non-render core -> `render`** *(Partially fixed in Step 2; remainder Step 3)* | `render::load_cached_doc` *(Fixed in Step 2)*, `render::clear_font_caches` *(Fixed in Step 2)*; remaining: `render::build_text_style_font_map` (2 sites), `render::is_renderable_ps_viewport` (1 site) | Remaining: `cad_protocol`, `inspect_engine/{context,walk_bridge}` | **Step 2**: inverted `memory_budget -> render::clear_font_caches` via `register_cache_eviction_hook` / `register_font_cache_clear_hook` and moved `load_cached_doc` into `doc_loader` (all 7 non-render callers updated). **Step 3**: move `build_text_style_font_map` and `is_renderable_ps_viewport` to `cad-scene-ir`. |

---

## 2. Target 6-Layer Unidirectional Workspace Architecture

Every crate in Layer `k` may depend **only** on crates in Layers `< k`. Cycles across layers are forbidden by Cargo itself.

```mermaid
flowchart TD
    L0["L0 Foundations: cad-kernel, cad-plugin-api, cad-shx, cad-json-projection"]
    L1["L1 Runtime & Assets: cad-runtime, cad-standards, cad-enablers, cad-render-assets"]
    L2["L2 Unified Scene & Geometry: cad-scene-ir, cad-rich-ir"]
    L3A["L3a Analysis & Inspection: cad-inspect, cad-tables, cad-sidecar"]
    L3B["L3b Visual Backends: cad-render, cad-pdf, cad-tiles"]
    L3C["L3c Editing & Writeback: cad-drawing"]
    L4["L4 Vertical Domain Packs: cad-domains"]
    L5["L5 Thin Surface Shell: maiyulao-cad (CLI / MCP / PyO3)"]

    L1 --> L0
    L2 --> L1
    L2 --> L0
    L3A --> L2
    L3A --> L1
    L3B --> L2
    L3B --> L1
    L3C --> L2
    L3C --> L1
    L4 --> L3A
    L4 --> L2
    L4 --> L1
    L5 --> L4
    L5 --> L3A
    L5 --> L3B
    L5 --> L3C
```

### 2.1 Layer-by-Layer Crate Inventory

| Layer | Crate | Status | Owned Modules (`rust/cadpeek_rs/src/` origin) | Est. LOC | Allowed Workspace Deps |
|---|---|---|---|---:|---|
| **L0** | `cad-kernel` | Existing *(+Step 2)* | `geom2d`, `mat2d`, `transform`, `curves`, `expander`, `canonical_scene`, `format_units`, `layer_table`, `sort_order`, `ablation`, **`request_ctx` (Step 2)**, *(+ future `components`)* | **12.6k** | *(none)* |
| **L0** | `cad-plugin-api` | Existing | Trait bus, `DomainAnalyzer`, `CustomObjectEnabler`, `CommandSpec`, rule packs | ~6.7k | *(none)* |
| **L0** | **`cad-shx`** | **Landed (Step 1)** | `shx_font.rs`, `rich_ir/builtin_shx.rs`, `SHX_REGISTRY_CACHE` | **2.8k** | *(none)* |
| **L0** | **`cad-json-projection`** | **Landed** | `json_projection` | **0.8k** | *(none)* |
| **L1** | `cad-standards` | Existing | `.dws`/`.dwt`/`.toml` compliance, `.dst`, `.las` | 2.3k | *(none)* |
| **L1** | `cad-enablers` | Existing | Dynamic blocks, annotative scales, DIESEL fields, smart count, DB audit, vertical classes | 5.6k | `cad-kernel`, `cad-plugin-api` |
| **L1** | **`cad-runtime`** | **Landed (Step 2)** | `cad_trace`, `error_classify`, `memory_budget`, `curve_cache`, `agent_hints`, `doc_identity`, `cache_version` (core), `block_defs`, `presentation`, `rule_pack_ctx` (`TitleBlockAliasMap`). *(Deferred to Step 3: `doc_loader` -> `scene_ir::build_normalized_scene_with_opts`, `fidelity_ext` -> `doc_loader`/`scene_ir` tests, `text_decode` -> `geometry_core`/`dimensions_scale`, `decode_ctx` & `protocol` -> `text_decode` + L5 domain-hook bootstrap)* | **4.9k** | `cad-kernel`, `cad-plugin-api` |
| **L1** | **`cad-render-assets`** | **Landed (Step 2)** | `ctb`, `lazy_font` | **0.6k** | *(none; pure asset/font decoders)* |
| **L2** | **`cad-scene-ir`** | **Landed (Step 3A)** | `scene_ir/*`, `entity_geom/*`, `geometry_core`, `hatch_table`, `wcs_view`, `scale_consensus`, `scale_metrics`, `text_stitch`, `entity_filter`, `explode`, `components`, `cache_version`, `doc_loader`, `text_decode`, `fidelity_ext`, `decode_ctx`, `protocol` | **50.8k** | `cad-kernel`, `cad-plugin-api`, `cad-shx`, `cad-enablers`, `cad-runtime` |
| **L2** | `cad-rich-ir` | Planned (Step 3B) | `rich_ir/*` (normalizer, style table, complex linetypes, raster/VPCLIP, render-backed explode bridge, text layout) | ~9.1k | `cad-kernel`, `cad-shx`, `cad-enablers`, `cad-runtime`, `cad-render-assets`, `cad-scene-ir` |
| **L3a** | `cad-inspect` | Planned (Step 4) | `inspect_engine/*`, `dimensions_scale`, `titleblock_tables`, `advanced_tables`, `cad_protocol`, `batch_frames/*`, `topology`, `dim_audit`, `measure_search`, `symbol_match`, `symbol_takeoff`, `health_annotate`, `project_audit`, `elicitation_eval`, `agent_hints`, `native_enablers_bridge`, `sidecar_accore` | ~45.5k | `L0..L2`, `cad-standards`, `cad-sidecar` |
| **L3a** | `cad-sidecar` | Existing | Multi-sheet `ProjectIR`, stroke-OCR client, `accoreconsole`, read-only AutoLISP probe | 6.0k | `cad-kernel` |
| **L3b** | `cad-render` | Planned (Step 4) | `render`, `svg_labels`, `tiles` | ~10.5k | `L0..L2`, `cad-render-assets` |
| **L3b** | `cad-pdf` | Planned (Step 4) | `pdf_export/*` | ~3.1k | `L0..L2`, `cad-render-assets`, `cad-render` |
| **L3c** | `cad-drawing` | Planned (Step 4) | `drawing/*`, `writeback/*` | ~9.9k | `L0..L2`, `cad-inspect` *(or narrow topology trait)* |
| **L4** | `cad-domains` | Planned (Step 5) | `domains/*` (AEC, TianZheng binary/enabler, MCAD, titleblock, arrow/room/project lexicons) | ~24.2k | `L0..L3a`, `cad-sidecar` |
| **L5** | `maiyulao-cad` | Final Shell (Step 6) | `lib.rs` (hook registration & re-exports), `response_envelope`, `command_dispatch`, `mcp_stdio/*`, `cli_schema`, `pyo3_bindings`, `runtime_report`, `bin/cadpeek_rs.rs` | ~16.2k | All needed `L0..L4` crates |

> **Parallelism Payoff**: Once L2 (`cad-scene-ir` + `cad-rich-ir`) is extracted, **L3a (`cad-inspect`)**, **L3b (`cad-render` + `cad-pdf`)**, and **L3c (`cad-drawing`)** compile **concurrently** on multi-core runners and never recompile each other when one backend changes.

---

## 3. Third-Party Heavy Dependency Isolation Matrix

Splitting the monolith physically removes heavy rendering, PDF, spreadsheet, and geometry crates from the compile graph of unrelated crates.

### 3.1 Rendering, PDF, Table & Packaging Dependencies

| Third-Party Crate(s) | Current Consumers in `maiyulao-cad` | Target Exclusive Owner Crate | Removed From Core Compile Graph |
|---|---|---|---|
| `lopdf` (`0.42`) | `pdf_export/*` only | `cad-pdf` | `cad-scene-ir`, `cad-inspect`, `cad-render`, `cad-drawing`, `cad-domains` |
| `krilla` (`0.8.2`) | `lazy_font`, `pdf_export/*` | `cad-render-assets` (behind `pdf` feature) + `cad-pdf` | `cad-scene-ir`, `cad-inspect`, `cad-drawing`, `cad-domains` |
| `ttf-parser` (`0.25`), `yoke` (`0.8`) | `lazy_font` only | `cad-render-assets` | `cad-scene-ir`, `cad-inspect`, `cad-drawing`, `cad-domains` |
| `tiny-skia` (`0.12`) | `lazy_font`, `render`, `pdf_export`, `svg_labels`, `tiles`, `rich_ir/{raster_vpclip,text_layout}` *(plus `scene_ir/source.rs` diagnostic PNG helper)* | `cad-render-assets`, `cad-rich-ir`, `cad-render`, `cad-pdf` | `cad-scene-ir` *(after moving debug PNG helper out of `scene_ir/source.rs`)*, `cad-inspect`, `cad-drawing`, `cad-domains` |
| `image` (`0.25`) | `render`, `pdf_export`, `rich_ir/raster_vpclip`, `mcp_stdio/output` | `cad-rich-ir`, `cad-render`, `cad-pdf`, `maiyulao-cad` | `cad-scene-ir`, `cad-inspect`, `cad-drawing`, `cad-domains` |
| `flate2` (`1`), `adler2` (`2`), `memchr` (`2`) | `ctb` (+ `memchr` in `pdf_export`) | `cad-render-assets`, `cad-pdf` | `cad-scene-ir`, `cad-inspect`, `cad-drawing`, `cad-domains` |
| `calamine` (`0.40`), `zip` (`9.1`) | `advanced_tables` only | `cad-inspect` (or `cad-tables`) | `cad-scene-ir`, `cad-render`, `cad-pdf`, `cad-drawing`, `cad-domains` |
| `quick-xml` (`0.42`) | `advanced_tables`, `tiles` | `cad-inspect`, `cad-render` | `cad-scene-ir`, `cad-pdf`, `cad-drawing`, `cad-domains` |
| `base64` (`0.22`) | `mcp_stdio/*` only | `maiyulao-cad` (L5) | All L0–L4 crates |
| `pyo3` (`0.29`), `clap` (`4`), `sha2` (`0.10`) | `pyo3_bindings`, `bin/cadpeek_rs.rs` | `maiyulao-cad` (L5) | All L0–L4 crates |

### 3.2 Geometry & Topology Stack (9 Crates) Containment

Today `maiyulao-cad` directly depends on 9 geometry/math crates. Separating `cad-scene-ir` and `cad-drawing` cleanly partitions them without rewriting battle-tested algorithms:

| Geometry Crate | Current Call Sites | Target Owner Crate | Convergence Notes |
|---|---|---|---|
| `kurbo` (`0.13.1`) | `cad-kernel`, `scene_ir/{arc_metric,mat2d}`, `drawing/*` | `cad-kernel` (re-exported), `cad-scene-ir`, `cad-drawing` | Primary 2D analytic curve kernel |
| `polycool` (`0.4`) | `cad-kernel` only | `cad-kernel` | Polynomial root solver; already isolated |
| `rstar` (`0.14`) | `cad-kernel`, `cad-sidecar`, `scene_ir`, `inspect`, `domains`, `tiles` | `cad-kernel` + spatial consumers | Shared R*-tree index |
| `i_overlay` (`9.4`) | `scene_ir/{overlay_ops,overlay_error}`, `hatch_table` | `cad-scene-ir` | Already forbidden in `domains/*` by `verify_architecture_gates.py` (`[P2-NO-DOMAIN-IOVERLAY]`) |
| `geo` (`0.34.0`) + `geo-compat{,-033}` | `scene_ir/*`, `drawing/{curves,snap}`, `domains/aec_rooms` | `cad-scene-ir`, `cad-drawing` | Route `domains/aec_rooms` polygon checks through `cad-scene-ir` helpers to remove `geo` from `cad-domains` |
| `geo-polygonize-core` (`=1.3.0`) | `scene_ir/{polygonize,mixed_polygonize}` only | `cad-scene-ir` | Exclusive to planar face polygonization |
| `curvo` (`=0.3.3`) + `nalgebra` (`0.35`) | `scene_ir/{source,spline_nodes*,mixed_faces,area_engine,contour_identity,paperspace_measure,layer_probe}` | `cad-scene-ir` | Exclusive to NURBS spline contact & mixed-face area engine; compiles once when editing non-geometry layers |
| `robust` (`1.2.0`) | `scene_ir/planar_cycles` only | `cad-scene-ir` | Exclusive to adaptive-precision orientation predicates |
| `petgraph` (`0.8.3`) | `components`, `scene_ir/planar_cycles` | `cad-kernel` (`components`) / `cad-scene-ir` | Graph connectivity & planar cycles |
| `cavalier_contours` (`0.9.0`) | `drawing/{path,derive/cut}` only | `cad-drawing` | Exclusive to CAD polyline offsetting & boolean cut in edit workflows |

---

## 4. `acadrust` Feature Slimming Assessment

In `rust/cadpeek_rs/Cargo.toml`:

```toml
acadrust = { workspace = true, features = ["render", "export"] }
```

### 4.1 Verified Production Call Sites (Code Audit)

Static scanning of the entire `rust/` tree confirms that **both** features currently have live production callers—neither can be blindly deleted without feature gating or upstream changes:

1. **`acadrust/render`** (live in 3 production files + 1 integration test):
   - `rust/crates/cad-shx/src/builtin_shx.rs` (moved from `rich_ir/builtin_shx.rs`): calls `acadrust::render::acadrust_shx()` for the built-in royalty-free Shapes 1.0 byte buffer.
   - `rust/cadpeek_rs/src/rich_ir/explode_bridge.rs`: calls `acadrust::render::compile` (wireframe mode) as Stage-3 fallback for 3D ACIS `SOLID3D`/`REGION`/`SURFACE`/`BODY` B-rep tessellation and `DWF`/`DGN` Underlay compilation. `PDF` underlays are read by `pdf_ingest` (`rich_ir/underlay.rs`).
   - `rust/cadpeek_rs/src/scene_ir/layer_probe.rs`: calls `acadrust::render::compile` for layer-probe geometry verification.
   - `rust/cadpeek_rs/tests/cli_render_missing_glyphs.rs`: writes `acadrust::render::acadrust_shx()` into a temp SHX fixture.
2. **`acadrust/export`** (live in 1 production module + CLI & MCP):
   - `rust/cadpeek_rs/src/rich_ir/explode_bridge.rs::export_document_glb` calls `acadrust::io::export::gltf::export_document`, wired into `bin/cadpeek_rs.rs` and `mcp_stdio.rs` for 3D `.glb` export.
3. **`acadrust/serde`** (opt-in):
   - Enabled only under `source-audit = ["cli", "acadrust/serde"]` (already isolated from default CLI/PyO3 builds).

### 4.2 Transitive Compile & Size Cost of `acadrust` Features

Inspecting `rust/cadpeek_rs/Cargo.lock` (and commit `2150fc4` which enabled `["render", "export"]`) shows what those two features add to `acadrust`:

- **`fontdue`** — **100% exclusive to `acadrust`**. Maiyulao CAD itself replaced `fontdue` with zero-copy `lazy_font` (`ttf-parser` + `tiny-skia` + `yoke`). However, `acadrust/render` pulls `fontdue` in unconditionally, and `rust/cadpeek_rs/build.rs` reads `version_of("fontdue")` for `engine_versions::FONTDUE`.
- **`earcut`** — **100% exclusive to `acadrust`** (pulled in by `render`/`export` mesh triangulation).
- **`image` default features (`gif`, `color_quant`)** — `maiyulao-cad` intentionally declares `image` with `default-features = false, features = ["png", "jpeg", "bmp", "tiff", "webp"]`, but `acadrust/render` enables default features of `image`, dragging `gif` and `color_quant` back into the unified dependency graph.
- **Workspace feature unification blast radius**: Because `maiyulao-cad` enables `acadrust` `["render", "export"]` in the shared workspace, Cargo unifies those features onto `acadrust` for `cad-kernel`, `cad-standards`, `cad-enablers`, `cad-sidecar`, and `cad-shx` whenever building `--workspace`.

### 4.3 Concrete Slimming Action Plan (Deferred to Dedicated Feature PRs)

1. **Short-term (in-repo, requires `cargo update` to regenerate `Cargo.lock`)**:
   - Gate `export_document_glb` behind an opt-in Cargo feature `gltf-export = ["acadrust/export"]` (enabled in release CLI or on demand) so `cargo test` / Python-only workflows do not require `acadrust/export`.
   - Do **not** manually strip `export` from `Cargo.toml` without running Cargo to update `Cargo.lock`, because `cargo build --locked` verifies every transitive dependency edge in `Cargo.lock`.
2. **Medium-term (upstream `acadrust` feature split)**:
   - Split upstream `acadrust`'s `render` feature into `render-compile` (pure wireframe/B-rep `compile()` + `acadrust_shx()` bytes, zero `fontdue`/`image`) and `render-raster` (`fontdue` + `image`).
   - Once switched to `render-compile`, remove `fontdue`, `gif`, and `color_quant` from the dependency graph and drop `FONTDUE` from `rust/cadpeek_rs/build.rs` (expected savings: ~300–500 KiB stripped release binary + faster clean builds across all 5 CI platforms).
   - Optionally extract `acadrust::shx` + `acadrust_shx()` outside `render` so `cad-shx` needs zero `acadrust/render` feature at all.

---

## 5. `cargo-hakari` Adoption Prerequisites & Rollout Plan

### 5.1 Why Not Enable `cargo-hakari` in Step 1?

`cargo-hakari` creates a workspace-wide `workspace-hack` crate that unifies feature sets of shared dependencies across workspace members so Cargo compiles each shared third-party crate **once** instead of rebuilding it with differing feature flags per package (`cargo test -p maiyulao-cad` vs `cargo test --workspace --exclude maiyulao-cad`).

Right now (6 small sibling crates + 1 monolith), feature divergence across workspace members is small:
- `acadrust`: `[]` in `cad-kernel`/`cad-standards`/`cad-enablers`/`cad-sidecar`, `["render"]` in `cad-shx`, `["render", "export"]` in `maiyulao-cad`.
- `serde`: `["derive"]` in 4 crates, `["derive", "rc"]` in `cad-kernel` & `maiyulao-cad`.
- `rustix`: `["event", "fs", "process"]` in `cad-sidecar`, `["process"]` in `maiyulao-cad`.

While `maiyulao-cad` still contains 183k LOC, rebuild cost is dominated by `maiyulao-cad` itself rather than third-party crate feature re-compilation.

### 5.2 Prerequisites Before Enabling `cargo-hakari`

Enable `cargo-hakari` right after **Step 3 (`cad-scene-ir` + `cad-rich-ir` extracted)** when the workspace reaches `>= 9` substantive crates and developers / CI routinely run per-crate `cargo test -p <crate>`:

1. **Workspace member threshold**: `>= 9` active crates with overlapping multi-feature dependencies (`acadrust`, `serde`, `serde_json`, `rstar`, `geo`, `kurbo`, `image`, `tiny-skia`, `rustix`).
2. **Feature discipline**: `acadrust` feature split (`render-compile` vs `export`) settled so `workspace-hack` does not accidentally pull `export` or `pyo3` into every lightweight test crate (`[hakari]` `unify-target-host = "auto"`, exclude `pyo3`/`clap` optional features from `workspace-hack`).
3. **Version-sync integration**: Register `rust/crates/workspace-hack/Cargo.toml` in `scripts/ci/sync_versions.py` (or exclude `publish = false` hack crates explicitly from Tier-A version bumps) and ensure `build.rs` handles `workspace-hack` cleanly.
4. **CI drift gate**: Add a fast `cargo hakari generate --diff` + `cargo hakari verify` check in `.github/workflows/ci.yml` so `workspace-hack/Cargo.toml` never drifts from `Cargo.lock`.
5. **Crate-level `--no-default-features` hygiene**: Keep `workspace-hack` dev/workspace-only or behind `[dependencies]` strictly following Hakari's standard `dep-format-version = "4"` so published crates (if ever published to crates.io) remain clean.

---

## 6. Phased Migration Table (Steps 1–6)

| Step | Target Crate(s) | Pre-Cut Back-Edges to Break | Net LOC Extracted | Heavy Deps Isolated Out of Core | Static / CI Verification Gate |
|---|---|---|---:|---|---|
| **Step 1** *(Done)* | **`cad-shx`** | Move `SHX_REGISTRY_CACHE` from `render.rs` + merge `rich_ir/builtin_shx.rs`; move domain-specific rebar classifier test to `domains/aec.rs` | **2,785** | Breaks `shx_font <-> render` & `shx_font <-> rich_ir` cycles; standalone SHX + CJK BigFont unit | `sync_versions.py --check`, `verify_architecture_gates.py --phase p2`, `cargo test --workspace`, `cargo build --locked` |
| **Step 2** *(Done)* | **`cad-render-assets`** (`ctb`, `lazy_font`) + **`cad-runtime`** (`cad_trace`, `error_classify`, `memory_budget`, `curve_cache`, `agent_hints`, `doc_identity`, `cache_version` core, `block_defs`, `presentation`, `rule_pack_ctx`) + **`cad-kernel::request_ctx`** | Sunk `mcp_stdio::{RequestContext, request_cancelled, current_request, with_request}`, `allow_external_xrefs`, and `IdentityStats` into `cad-kernel::request_ctx`; unified `cad-sidecar::process_tree`; inverted `memory_budget -> {scene_ir, doc_loader, render}` via `register_cache_eviction_hook`; moved `load_cached_doc` to `doc_loader` (7 non-render callers cleaned). Deferred cyclic modules (`doc_loader`, `fidelity_ext`, `text_decode`, `decode_ctx`, `protocol`) to Step 3 cleanly without trait hacks. | **5,868** | Drops `ttf-parser`, `yoke`, `adler2` from `maiyulao-cad` `[dependencies]` (and demotes `flate2` to `[dev-dependencies]`); isolates them in `cad-render-assets` | `[P2-ZERO-MCP-BACKEDGE]` gate added; `sync_versions.py --check`, `verify_architecture_gates.py --phase p2`, `cargo test --workspace`, `cargo build --locked` |
| **Step 3.0** *(Done)* | **In-Place Pre-Cut Cleanup** (`cad-kernel` helper sink + `scene_ir` / `doc_loader` cuts + `#281` + `build.rs`) | Updated `build.rs` `lock_version` to resolve dual-version crates across all workspace members; sunk `round_sig12`, `OrthoCamera3D`, `canonical_traversal`, and `parse_explicit_unit_to_meters` into `cad-kernel`; removed `tiny-skia`/`render` from `scene_ir/source.rs` via highlight callback; type-erased `NormalizedScene.query_enrich` (`scene_ir` -> `elicitation_eval` cut) and `doc_loader.inspect_cache` (`doc_loader` -> `InspectOutput` cut); moved `extract_viewport_clip_polygon`, `ProxyBannerRegistry`, and `layout_paper_units` into `scene_ir` and switched `scene_ir` `SortOrderIndex` to `cad-kernel`; removed `#![allow(clippy::all)]` from all 11 `scene_ir/*.rs` files and wildcard preludes from `doc_loader.rs`, `text_decode.rs`, and `geometry_core.rs` (`[P2-NO-BROAD-ALLOW]` 19 → 5). | — *(in-place)* | Decouples `scene_ir` from `tiny-skia`, `render`, `elicitation_eval`, and `cad_protocol`; keeps `Cargo.lock` unchanged | `[P2-SCENE-IR-NO-UPWARD-BACKEDGE]` gate added; `[P2-NO-BROAD-ALLOW]` 19 → 5; `sync_versions.py --check`, `verify_architecture_gates.py --phase p2` |
| **Step 3A** *(Done)* | **`cad-scene-ir`** (`scene_ir/*`, `entity_geom/*`, `geometry_core`, `hatch_table`, `wcs_view`, `scale_consensus`, `components`, `cache_version`, `doc_loader`, `text_decode`, `fidelity_ext`, `decode_ctx`, `protocol`, `scale_metrics`, `text_stitch`, `entity_filter`, `explode`) | Extracted pure scale metrics (`dimensions_scale` -> `scale_metrics`), text stitching (`inspect_engine` -> `text_stitch`), entity filter (`measure_search` -> `entity_filter`), and pure-geometry ACIS/dimension explosion + `SurfaceCache` (`rich_ir/explode_bridge` -> `explode` with `register_acis_render_compile_hook`); inverted `doc_loader -> pdf_ingest` via `register_pdf_ingest_hook`; wired `register_domain_hooks_bootstrap` & self-registering cache eviction hooks; kept render/cross-layer test probes in `maiyulao-cad` via `test-probes` dev-feature | **50,769** | Removes `i_overlay`, `geo-polygonize-core`, `robust`, `petgraph` from `maiyulao-cad` `[dependencies]` and demotes `curvo`/`nalgebra` to `[dev-dependencies]`; `cad-scene-ir` has zero `acadrust/render`, `acadrust/export`, `tiny-skia`, `image`, `hayro-interpret`, `memmap2` | `[P2-SCENE-IR-CRATE]` / `[P2-SCENE-IR-DEP]` added; 19 Tier-A manifests synced; `verify_architecture_gates.py --phase p2`, `cargo test --workspace`, `cargo build --locked` |
| **Step 3B** | **`cad-rich-ir`** (`rich_ir/*`) | Extract `cad-rich-ir` physical crate; move `build_text_style_font_map` out of `render.rs` | ~9,100 | Isolates `rich_ir` above `cad-scene-ir` + `cad-render-assets`; **enable `cargo-hakari` here** | All area/curve parity & oracle gates green |
| **Step 4** | **`cad-render`** (`render`, `svg_labels`, `tiles`) + **`cad-pdf`** (`pdf_export/*`) + **`cad-drawing`** (`drawing/*`, `writeback/*`) + **`cad-inspect`** (`inspect_engine/*`, `dimensions_scale`, `titleblock_tables`, `advanced_tables`, `batch_frames/*`, `topology`, `dim_audit`, `measure_search`, `symbol_*`, `health_annotate`, `project_audit`, `elicitation_eval`, `agent_hints`) | Replace `domains -> render::load_cached_doc` with `cad_runtime::load_cad_doc_cached_with_hit`; narrow `drawing -> topology` & `batch_frames -> pdf_export` boundaries via traits or L5 orchestration | ~69,000 | Isolates `lopdf` + `krilla` into `cad-pdf`; `cavalier_contours` into `cad-drawing`; `calamine` + `zip` + `quick-xml` into `cad-inspect`/`cad-render`; L3a/L3b/L3c build in parallel | Full 5-platform CI matrix + `<= 24 MiB` binary gate + Python/PyO3 suite |
| **Step 5** | **`cad-domains`** (`domains/*`) | Route `domains/aec_rooms.rs` polygon helpers through `cad-scene-ir`; wire hook registration cleanly in L5 `lib.rs` | ~24,200 | Removes `geo` from `cad-domains`; enforces kernel/domain isolation at **compile time** via Cargo DAG instead of Python regex alone | `[KERNEL-DOMAIN]` + `[P2-DOMAINS-NO-RAW-CADDOC]` guaranteed by `rustc` |
| **Step 6** | **`maiyulao-cad`** (thin L5 shell) | Keep only `response_envelope`, `command_dispatch`, `mcp_stdio/*`, `cli_schema`, `pyo3_bindings`, `runtime_report`, `bin/cadpeek_rs.rs` | ~16,200 *(residual)* | `pyo3`, `clap`, `sha2`, `base64` confined strictly to L5 shell | Incremental CLI/MCP edits compile only ~16k LOC instead of 183k LOC (>5x faster edit-test loop) |
