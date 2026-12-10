# Maiyulao CAD (`maiyulao-cad`) Engineering Guidelines

## 1. Architecture Boundaries (v10.0.0)
- **Single-Binary Pure-Rust Core**: The runtime core lives in `rust/cadpeek_rs/` (`acadrust`, `tiny-skia`, `fontdue`, `krilla`, `rstar`, `i_overlay`). Python (`src/cadpeek/__init__.py`) is strictly a thin PyO3 JSON forwarding layer (`<= 200` lines); do NOT reintroduce legacy Python parsers (`ezdxf`/`PyMuPDF`/`Shapely` runtime fallbacks) or `cadpeek-mcp`/`cadpeek-serve` Python daemons.
- **7 Orthogonal Agent Primitives**: Primary CLI (`src/bin/cadpeek_rs.rs`) and default MCP (`src/mcp_stdio.rs`, `--profile core`) expose 7 orthogonal verbs: `inspect`, `query`, `measure`, `render`, `audit`, `diff`, `annotate` (plus `doctor`, `schema`, `mcp`). Keep legacy subcommands hidden (`#[command(hide = true)]`) for backward compatibility.
- **Unidirectional Kernel Isolation**:
  - Core kernel modules (`lib.rs`, `scene_ir.rs`, `rich_ir/`, `topology.rs`, `batch_frames.rs`, `protocol.rs`) MUST remain domain-agnostic, zero-lexicon, and scale-adaptive (normalize tolerances relative to median text height / sheet diagonal / `$INSUNITS`, never hardcode `1 CAD unit = 1 mm`).
  - Domain semantics (`src/domains/aec.rs`, `src/domains/tarch.rs`, `src/domains/mcad.rs`) and geospatial tiles (`src/tiles.rs`) consume public IR/inspect outputs read-only; never embed industry keyword lists or vertical business heuristics inside the core kernel.
- **Deterministic Extraction Contracts**:
  - `title_block`: Only extract structured fields (`drawing_title`, `drawing_no`, `scale`, `date`, `author`) from explicit adjacent label-value table cells or explicit prefixes. Never guess titles from unmatched text suffixes; always return full `grid` + `raw_cells` for downstream reasoning.
  - `design_notes`: Cluster multi-line blocks using geometric alignment & spatial cohesion rather than hardcoded prose blacklists.
  - Cross-pipeline conservation: `inspect.bbox == render.bbox == pdf.bbox` and `measure == loops == audit` net closed-loop areas must agree on shared Scene-IR coordinates; `--bbox` loop filtering must use containment so enclosing outer borders never leak into local sub-regions.
  - Lossless cursor pagination: `inspect.texts` and `query --type ANY_TEXT --offset` share `(y desc, x asc, handle)` ordering.

## 2. Public Repository Hygiene (MIT License)
- This repository (`maiyulao-cad`) is MIT-licensed. All samples in `tests/fixtures/public_dwgs/` must come from permissive MIT/public sources (`ACadSharp`, `mlightcad/cad-data`, `GDAL autotest`, Autodesk official samples).
- **Never** commit GPL fixtures (e.g., `libredwg`), proprietary/customer drawings, personal filesystem paths, or internal workspace identifiers into tracked source, docs, or tests.

## 3. Verification & Build Commands
```bash
# 1. Rust unit + MCP + schema tests
cd rust/cadpeek_rs && cargo test --no-default-features --features cli

# 2. Release binary build
cd rust/cadpeek_rs && cargo build --release --no-default-features --features cli --bin maiyulao-cad

# 3. PyO3 extension & Python convergence / public DWG gate tests
.venv/bin/maturin develop --release
.venv/bin/pytest -q -rs tests/
```
