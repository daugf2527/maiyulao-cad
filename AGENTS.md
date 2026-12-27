# Maiyulao CAD (`maiyulao-cad`) Engineering Guidelines

## 1. Architecture Boundaries (v10.0.0)
- **Industrial Rust Engineering Constitution**: All human and AI contributors MUST follow [docs/RUST_ENGINEERING_STANDARDS.md](docs/RUST_ENGINEERING_STANDARDS.md) and [docs/WORKSPACE_ARCHITECTURE.md](docs/WORKSPACE_ARCHITECTURE.md) (workspace lints `warnings = "deny"`, zero prod panics, `<= 150`-line functions, `<= 5` params, typed `CadError`, NaN-safe `total_cmp`, zero new `thread_local!`/scattered `env::var`/broad `#![allow(...)]`). All rules are mechanically enforced by `scripts/ci/verify_architecture_gates.py --phase p2`.
- **Single-Binary Pure-Rust Core**: The runtime core lives in `rust/cadpeek_rs/` (`acadrust`, `tiny-skia`, `fontdue`, `krilla`, `rstar`, `i_overlay`). Python (`src/cadpeek/__init__.py`) is strictly a thin PyO3 JSON forwarding layer (`<= 200` lines); do NOT reintroduce legacy Python parsers (`ezdxf`/`PyMuPDF`/`Shapely` runtime fallbacks) or `cadpeek-mcp`/`cadpeek-serve` Python daemons.
- **Agent Interfaces**: Primary CLI (`src/bin/cadpeek_rs.rs`) exposes 7 orthogonal verbs: `inspect`, `query`, `measure`, `render`, `audit`, `diff`, `annotate` (plus `doctor`, `mcp`, `eval`). MCP (`src/mcp_stdio.rs`) exposes only the embedded JS/TS compiler tool `cad_eval` and workflow prompts; legacy JSON Schema (`command_spec.rs`, `cli_schema.rs`, `schema`, `cad.schema()`) and hidden legacy MCP profiles (`--profile core` / `full` / `aec` / `mcad` / `extended`) are retired. Keep legacy CLI subcommands hidden (`#[command(hide = true)]`) for backward compatibility.
- **Unidirectional Kernel Isolation**:
  - Core kernel modules (`lib.rs`, `scene_ir.rs`, `rich_ir/`, `topology.rs`, `batch_frames.rs`, `protocol.rs`) MUST remain domain-agnostic, zero-lexicon, and scale-adaptive (normalize tolerances relative to median text height / sheet diagonal / `$INSUNITS`, never hardcode `1 CAD unit = 1 mm`).
  - Domain semantics (`src/domains/aec.rs`, `src/domains/tarch.rs`, `src/domains/mcad.rs`) and geospatial tiles (`src/tiles.rs`) consume public IR/inspect outputs read-only; never embed industry keyword lists or vertical business heuristics inside the core kernel.
- **Deterministic Extraction Contracts**:
  - `title_block`: Only extract structured fields (`drawing_title`, `drawing_no`, `scale`, `date`, `author`) from explicit adjacent label-value table cells or explicit prefixes. Never guess titles from unmatched text suffixes; always return full `grid` + `raw_cells` for downstream reasoning.
  - `design_notes`: Cluster multi-line blocks using geometric alignment & spatial cohesion rather than hardcoded prose blacklists.
  - Cross-pipeline conservation: `inspect.bbox == render.bbox == pdf.bbox` and `measure == loops == audit` net closed-loop areas must agree on shared Scene-IR coordinates; `--bbox` loop filtering must use containment so enclosing outer borders never leak into local sub-regions.
  - Lossless cursor pagination: `inspect.texts` and `query --type ANY_TEXT --offset` share `(y desc, x asc, handle)` ordering.

## 2. Licensing & Public Repository Hygiene (`AGPL-3.0-only`)
- Starting from `v12.0.0`, this repository (`maiyulao-cad`) is licensed under **`AGPL-3.0-only`** (GNU Affero General Public License v3.0); historical releases `<= v11.7.0` remain MIT-licensed. For closed-source commercial integration or private commercial licensing, please contact via GitHub Issues.
- All public test fixtures in `tests/fixtures/` (including `tests/fixtures/public_dwgs/`) MUST come from permissive/public sources (`ACadSharp`, `mlightcad/cad-data`, `GDAL autotest`, Autodesk official samples).
- **Never** commit `libredwg` or third-party GPL fixtures, proprietary/customer drawings, personal filesystem paths, or internal workspace identifiers into tracked source, docs, or tests.

## 3. Verification & CI/CD Policy (Dual-Track: Local Fast-Check + Cloud Full-Matrix)
- **Track 1 — Local Fast-Check (`< 2s` static gates + 10–20s incremental targeted Rust check)**:
  - Always run the `< 2s` static architecture & version gates locally before pushing (enforces [docs/RUST_ENGINEERING_STANDARDS.md](docs/RUST_ENGINEERING_STANDARDS.md)):
    ```bash
    python3 scripts/ci/verify_architecture_gates.py --phase p2
    python3 scripts/ci/sync_versions.py --check
    ```
  - For Rust changes, a **single targeted incremental check or unit/integration test** is allowed locally (10–20s on a multi-core dev machine) to eliminate compile, import, visibility, and unit-test errors before pushing:
    ```bash
    cargo check --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli
    cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib <filter>
    # or a single targeted integration test file: --test <name>
    ```
- **Track 2 — Cloud Full-Matrix (GitHub Actions, ~7–8m)**:
  - **STRICT RULE — Offload all heavy builds and full verification matrices to `.github/workflows/ci.yml` on GitHub Actions runners, NOT locally.**
  - **NEVER run locally**: `cargo build --release`, full workspace `cargo test`, `maturin develop`, full `pytest` (2,400+ tests), cross-platform packaging, or concurrent parallel Rust builds.
  - **Standard dual-track workflow**:
    1. Edit code cleanly on a feature branch.
    2. Run Track 1 local fast-checks (`< 2s` static gates + optional single targeted `cargo check` / `cargo test --lib <filter>` or `--test <name>`).
    3. `git commit && git push` and open/update a PR to trigger `.github/workflows/ci.yml` asynchronously on GitHub Actions.
    4. Immediately move on to the next task while GitHub runners execute the parallel 5-platform CI matrix + release binary-size gate (`<= 50 MiB`); merge once GitHub Actions checks are green.
  - **Explicit exceptions only**: A local `--release` build or offline local release artifact is allowed **only** when the user explicitly requests a local diagnostic reproduction or offline artifact — and even then, run a single targeted command, never concurrent parallel Rust builds or full local CI suites.

## 4. Engineering & PR Review Methodology (Falsification-First)
Apply these six rules when implementing, auditing, or merging changes (including already-merged PRs):
1. **Falsify first, never trust a green flow alone**: Treat passing happy-path checks as necessary but insufficient. Actively look for brittle patches, upstream pitfalls, and subtle regressions before merging:
   - Check substring filters for over-matching (e.g., `TREE` matching `STREET`, `TEXT` matching `CONTEXT`); prefer delimiter-tokenized matching.
   - Check control-code/regex rules for false positives on normal expressions and identifiers (e.g., `2^16`, `10^12`, `A-1`, `M-20`), and require negative-case unit tests.
   - Check bounded I/O (use `Read::take(limit + 1)`, never `metadata().len()` alone) and sibling code paths (e.g., offline vs online extraction/upgrade paths).
   - Verify the PR description matches the actual helper/predicate called (do not accept untested claims).
2. **Use real-scale and version-baseline evidence**: Prefer representative real drawings/PDFs and explicit cross-version baselines (`v11.6.0` vs `v11.7.0` vs `v12.0.0`) over toy samples. Never present `debug`/`ci`-profile timings or single-branch PR checks as `release` performance or combined `origin/main` CI results (explicitly flag push CI runs cancelled by concurrency).
3. **Attribute with instruments, never guess by eye**: Use dedicated static/coverage/duplication/dependency/profiling tools (`dhat`, `hyperfine`, `cargo-machete`, `cargo-shear`, `vulture`, `jscpd`, `cargo-llvm-cov`, `cargo-geiger`) and structural/semantic search (`codegraph`, `fast-context`, `rg`) to locate root causes, clones, dead code, and bare tolerances.
4. **Reject heuristics; drive to structural root causes**: Do not stack magic thresholds or string-matching band-aids (e.g., hardcoded `> 50.0`, `/ 100.0`, bare `1e-N` tolerances, `message.contains(...)`, or ad-hoc grid filters). Fix via invariants, explicit instance/scope boundaries (e.g., full `insert_handle_path` instead of `.first()`), exact predicates (`robust::orient2d`), `ScaleContext` tolerances, and typed errors.
5. **Check proven solutions first; reuse before writing**: Before authoring custom logic, verify external/upstream designs and existing repository helpers (`is_explicit_title_label` over narrower `is_canonical_title_key`; `cad-shx` glyph geometry, `ezpz`, `robust::orient2d`, `hayro` native `advance_width()`, Dulmage–Mendelsohn + QuickXplain).
6. **Codify rules & split traceable PRs**: Persist recurring lessons in `AGENTS.md` and CI gates; split work into focused single-responsibility PRs. Every audit or PR report MUST explicitly separate **Fixed**, **Unfixed / Debt**, **Upstream Limitations**, and **Measured Scope** (profile, platform, corpus, and combined `main` CI status).
