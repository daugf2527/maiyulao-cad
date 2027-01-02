# Maiyulao CAD (`maiyulao-cad`) Engineering Guidelines

## 1. Architecture Boundaries (v14.0.0)
- **Industrial Rust Engineering Constitution**: All human and AI contributors MUST follow [docs/RUST_ENGINEERING_STANDARDS.md](docs/RUST_ENGINEERING_STANDARDS.md) and [docs/WORKSPACE_ARCHITECTURE.md](docs/WORKSPACE_ARCHITECTURE.md) (workspace lints `warnings = "deny"`, zero prod panics, `<= 150`-line functions, `<= 5` params, typed `CadError`, NaN-safe `total_cmp`, zero new `thread_local!`/scattered `env::var`/broad `#![allow(...)]`). All rules are mechanically enforced by `scripts/ci/verify_architecture_gates.py --phase p2`.
- **Single-Binary Pure-Rust Core**: The runtime core lives in `rust/cadpeek_rs/` and `rust/crates/*` (13 workspace members + `geo-compat`/`rstar-compat` shims, using `acadrust`, `hayro-interpret`, `tiny-skia`, `krilla`, `rstar`, `i_overlay`, `cad-vm`, `cad-web`). Python (`src/cadpeek/__init__.py`) is strictly a thin PyO3 JSON forwarding layer (`<= 200` lines); do NOT reintroduce legacy Python parsers (`ezdxf`/`PyMuPDF`/`Shapely` runtime fallbacks) or `cadpeek-mcp`/`cadpeek-serve` Python daemons.
- **Four Core API Modules & Four Entry Surfaces** (aligned with `CAD_PUBLIC_EXPORTS` = 37, `enum Commands` = 12, and `cad.dts()` / progressive `cad.help()`):
  - **Viewing / Inspection**: `inspect`, `query`, `render`, `web`; `cad.open`, `cad.inspect`, `cad.query`, `cad.render`
  - **Drafting / Editing / Parametric**: `annotate`, `eval`; `cad.Drawing`, `cad.EditTransaction`, `cad.EditHistory`, `cad.EntityRef`, `cad.Path`, `cad.Sketch`, `cad.ConstructionIR`, `cad.snap`, `cad.create`, `cad.edit`, `cad.annotate`, `cad.createHistory`, `cad.openHistory`, `cad.polarPoints`, `cad.axisGrid`, `cad.solveSketch`, `cad.loadIR`
  - **PDF ↔ DWG Round-Trip**: `import-pdf` (unified defaults: `mode='recover'`, `useSourceIdentity=true`), `render -o *.pdf` (`--split-frames`, `--layout all`), `cad.importPdf` (vector PDF only; raster/hybrid pages hand off to VLM), `cad.render`
  - **Quantity Takeoff / Audit / Diff**: `measure`, `audit`, `diff`; `cad.measure`, `cad.audit`, `cad.diff`, `cad.exportXlsx`, `cad.offsetPolygon`, `cad.booleanPolygons`, `cad.layoutLabels`, `cad.place`, `cad.match`, `cad.assert`, `cad.assertProtected`, `cad.checkAll`
  - **Entry Surfaces**: CLI (`src/bin/cadpeek_rs.rs` — 8 core verbs incl. `import-pdf` + `doctor`, `mcp`, `eval`, `web`); MCP (`src/mcp_stdio.rs` — single `cad_eval` tool + prompts); JS/TS compiler (`cad.*` — 37 exports incl. progressive `cad.help` ≤ 2 KiB, full `cad.dts`, `cad.CoachError`); Python SDK (`src/cadpeek/__init__.py` — thin PyO3 JSON wrapper, 19 `__all__` symbols aligned to the 4 modules). Legacy JSON Schema (`command_spec.rs`, `cli_schema.rs`, `schema`, `cad.schema()`), legacy MCP profiles (`--profile core` / `full` / `aec` / `mcad` / `extended`), 16 hidden legacy CLI subcommands, `.glb` export, and `lisp_probe` are retired.
- **Unidirectional Kernel Isolation**:
  - Core kernel modules (`rust/cadpeek_rs/src/lib.rs`, `rust/crates/cad-scene-ir/src/{scene_ir.rs,protocol.rs}`, `rust/cadpeek_rs/src/{rich_ir/,topology.rs,batch_frames.rs,cad_protocol.rs}`) MUST remain domain-agnostic, zero-lexicon, and scale-adaptive (normalize tolerances relative to median text height / sheet diagonal / `$INSUNITS`, never hardcode `1 CAD unit = 1 mm`).
  - Domain semantics (`rust/plugins/domains/aec.rs`, `rust/plugins/domains/tarch.rs`, `rust/plugins/domains/mcad.rs`) and geospatial tiles (`rust/cadpeek_rs/src/tiles.rs`) consume public IR/inspect outputs read-only; never embed industry keyword lists or vertical business heuristics inside the core kernel.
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
2. **Use real-scale and version-baseline evidence**: Prefer representative real drawings/PDFs and explicit cross-version baselines (e.g. `v12.x` vs `v13.x` / current release tag vs `origin/main`) over toy samples. Never present `debug`/`ci`-profile timings or single-branch PR checks as `release` performance or combined `origin/main` CI results (explicitly flag push CI runs cancelled by concurrency).
3. **Attribute with instruments, never guess by eye**: Use dedicated static/coverage/duplication/dependency/profiling tools (`dhat`, `hyperfine`, `cargo-machete`, `cargo-shear`, `vulture`, `jscpd`, `cargo-llvm-cov`, `cargo-geiger`) and structural/semantic search (`codegraph`, `fast-context`, `rg`) to locate root causes, clones, dead code, and bare tolerances.
4. **Reject heuristics; drive to structural root causes**: Do not stack magic thresholds or string-matching band-aids (e.g., hardcoded `> 50.0`, `/ 100.0`, bare `1e-N` tolerances, `message.contains(...)`, or ad-hoc grid filters). Fix via invariants, explicit instance/scope boundaries (e.g., full `insert_handle_path` instead of `.first()`), exact predicates (`robust::orient2d`), `ScaleContext` tolerances, and typed errors.
5. **Check proven solutions first; reuse before writing**: Before authoring custom logic, verify external/upstream designs and existing repository helpers (`is_explicit_title_label` over narrower `is_canonical_title_key`; `cad-shx` glyph geometry, `ezpz`, `robust::orient2d`, `hayro` native `advance_width()`, Dulmage–Mendelsohn + QuickXplain).
6. **Codify rules & split traceable PRs**: Persist recurring lessons in `AGENTS.md` and CI gates; split work into focused single-responsibility PRs. Every audit or PR report MUST explicitly separate **Fixed**, **Unfixed / Debt**, **Upstream Limitations**, and **Measured Scope** (profile, platform, corpus, and combined `main` CI status).

### Non-Negotiable PR Merge Blockers & Triage Priority
Hold a PR and request explicit maintainer sign-off — **even when CI is green and tests look thorough** — if it hits any of these six blockers:
1. **No shadow parsers or codecs mirroring upstream internals**: Never add hand-rolled decoders/parsers/length counters that mirror `hayro`, `acadrust`, or `i_overlay` internals (`#1073`, reverted by `#1189`). Fix the upstream dependency directly (e.g. `decode_limit` inside `hayro-syntax` per `#1036`, following `storytold/pdfcraft#411` / `#7790`).
2. **No guard-side tolerance widening to mask upstream divergence**: Never loosen conservation/verification guards — especially scaling tolerance by absolute coordinate `magnitude`, which blinds checks on small geometry far from the origin (`#1112`, tracked in `#1191`). Fix origin shifting and solver parity at the source (e.g. `daugf2527/acadrust`).
3. **No unmotivated new magic numbers or heuristics**: Reject bare physical thresholds, ad-hoc safety factors, or keyword/substring guesses without a mathematical invariant or explicit instance boundary.
4. **No silent rejection of previously valid inputs**: Any intentional tightening that turns previously readable CAD/PDF files into hard errors must be flagged explicitly with user impact, rationale, and workaround before merging (e.g. `#1073` rejecting valid `[/FlateDecode /FlateDecode]` chains).
5. **Check version collisions, semantic overlaps, and superseding `Carries` PRs**: Before batch-merging, check shared frozen registries (e.g. `REASON_CODES_VERSION` / `FROZEN_V10` collision between `#1152` and `#1050`), adjacent-line semantic interactions (e.g. `#1181` vs `#1168`), and whether a `Carries #N` PR contains extra bug fixes over a greener original (never close `#1175` in favor of `#1135` just because `#1135` is green).
6. **Core-mission triage priority & hard architectural boundaries**: Enforce Pillar 1–5 boundaries (zero core lexicons, zero prod panics, bounded `Read::take` I/O, unidirectional layering). Prioritize PRs that directly fix the four core workflows — **viewing, drafting/editing, PDF↔DWG round-trip, and quantity takeoff** — ahead of pure refactor/cleanup batches (e.g. `#263` error-type migrations) or oversized multi-feature bundles.

