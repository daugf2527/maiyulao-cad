# Maiyulao CAD (`maiyulao-cad`) Engineering Guidelines

## 1. Architecture Boundaries (v10.0.0)
- **Industrial Rust Engineering Constitution**: All human and AI contributors MUST follow [docs/RUST_ENGINEERING_STANDARDS.md](docs/RUST_ENGINEERING_STANDARDS.md) and [docs/WORKSPACE_ARCHITECTURE.md](docs/WORKSPACE_ARCHITECTURE.md) (workspace lints `warnings = "deny"`, zero prod panics, `<= 150`-line functions, `<= 5` params, typed `CadError`, NaN-safe `total_cmp`, zero new `thread_local!`/scattered `env::var`/broad `#![allow(...)]`). All rules are mechanically enforced by `scripts/ci/verify_architecture_gates.py --phase p2`.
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

## 3. Verification & CI/CD Policy (Strict: Async GitHub Actions Only — No Local CI Runs)
- **STRICT RULE — All CI/CD and heavy build/test jobs MUST run asynchronously on GitHub Actions servers, NOT locally.**
  - **Do NOT run local CI suites or heavy builds** (`cargo build`, `cargo build --release`, `cargo test`, `maturin develop`, `pytest`, cross-platform packaging, or concurrent Rust compilations) as part of routine development, PR review, or patrol loops. Offload all heavy compilation, full Rust/Python/PyO3/npm test matrices, binary-size gates (`<= 24 MiB`), and cross-platform builds to `.github/workflows/ci.yml` on GitHub runners.
  - **Allowed local checks (`< 1s` lightweight static gates only; enforces [docs/RUST_ENGINEERING_STANDARDS.md](docs/RUST_ENGINEERING_STANDARDS.md))**:
    ```bash
    python3 scripts/ci/verify_architecture_gates.py --phase p2
    python3 scripts/ci/sync_versions.py --check
    ```
  - **Standard async workflow**:
    1. Edit code cleanly on a feature branch.
    2. Run only the `< 1s` static architecture & version gates above.
    3. `git commit && git push` and open/update a PR to trigger `.github/workflows/ci.yml` asynchronously on GitHub Actions.
    4. Immediately move on to the next task while GitHub runners execute the full 5-platform CI matrix; merge once GitHub Actions checks are green.
  - **Explicit exceptions only**: Local compilation or targeted single-binary execution is allowed **only** when the user explicitly requests a local diagnostic reproduction or an offline local release artifact — and even then, run a single targeted command, never parallel Rust builds or full local CI suites.
