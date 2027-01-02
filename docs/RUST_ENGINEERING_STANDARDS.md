# Maiyulao CAD Industrial Rust Engineering Standards

> **Scope**: Mandatory engineering constitution for all human contributors and AI coding agents working on `maiyulao-cad` (`rust/cadpeek_rs/` and `rust/crates/*`).
> **Enforcement**: Rules in this document are **mechanically enforced** by `rustc` (`[workspace.lints]`), `clippy.toml`, and `<1s` static CI gates in `scripts/ci/verify_architecture_gates.py --phase p2`.
> **Architecture Companion**: See [WORKSPACE_ARCHITECTURE.md](WORKSPACE_ARCHITECTURE.md) for the 6-layer crate dependency DAG and migration roadmap (`#260`).

---

## Pillar 1: Unidirectional 6-Layer Workspace DAG (分层单向依赖架构)

Every crate in Layer `k` may depend **only** on crates in Layers `< k`. Upward back-edges and circular module dependencies are forbidden and progressively enforced by Cargo itself:

1. **L0 — Foundations** (`cad-kernel`, `cad-plugin-api`, `cad-shx`, `cad-json-projection`): Pure domain-agnostic geometry, SE(3) transforms, analytic curves, unit dimensional analysis, `CanonicalScene`, `RequestContext`, plugin trait bus, SHX vector fonts, post-serialization JSON projection. Zero `domains::` references, zero vendor class tokens (`TCH_`, `TIANZHENG`, `AECC_`), zero CJK business lexicons, zero IO in geometry primitives.
2. **L1 — Runtime & Assets** (`cad-runtime`, `cad-standards`, `cad-enablers`, `cad-render-assets`): Tracing, typed error classification, memory budgets, curve cache, standards compliance, native AutoCAD enablers, `.ctb`/`.stb` & zero-copy font rasterization.
3. **L2 — Unified Scene & Geometry** (`cad-scene-ir`, `cad-rich-ir`): Scale-adaptive normalized scene IR, spatial indices, planar topology, polygonal XCLIP, annotative scale evaluation, and rich presentation IR.
4. **L3 — Parallel Consumers** (`cad-inspect`, `cad-sidecar`, `cad-render`, `cad-pdf`, `cad-tiles`, `cad-drawing`): Read-only inspection/BOM/tables, visual render/PDF/tile backends, and transactional writeback (`writeback/` is the sole `DwgWriter`/`DxfWriter` gate).
5. **L4 — Vertical Domain Packs** (`cad-domains`): AEC, TianZheng, MCAD, titleblock/project lexicons. Consumes `NormalizedScene` read-only (`[P2-DOMAINS-NO-RAW-CADDOC]`), never imports `i_overlay` directly (`[P2-NO-DOMAIN-IOVERLAY]`), and never depends on `render`, `mcp_stdio`, or `cli`.
6. **L5 — Thin Surface Shell** (`maiyulao-cad`: CLI / MCP / PyO3, plus `cad-web` & `cad-vm`): 7 orthogonal core verbs (`inspect`, `query`, `measure`, `render`, `audit`, `diff`, `annotate`) plus `doctor`, `mcp`, `eval`, `web` routed through `command_dispatch` + `ResponseEnvelope<T>`. Lower layers (`L0..L4`) must **never** reference `mcp_stdio` (`[P2-ZERO-MCP-BACKEDGE]`).

---

## Pillar 2: Compiler & Panic Discipline (编译器与零生产 Panic 铁律)

- **Workspace Lints Single Source of Truth**: Every workspace member inherits `[workspace.lints]` via `[lints] workspace = true` (`rust/cadpeek_rs/Cargo.toml`), enforcing `warnings = "deny"` and Clippy warnings (`dbg_macro`, `todo`, `unimplemented`).
- **Never Blind the Compiler (`[P2-NO-BROAD-ALLOW]`)**: Adding `#![allow(clippy::all)]`, `#![allow(warnings)]`, `#![allow(unused_imports)]`, `#![allow(dead_code)]`, `#[allow(clippy::all)]`, or `#[allow(warnings)]` is strictly forbidden. Legacy files are frozen in a monotonic ratchet (`#281`).
- **Zero Production Panics (`[P2-ZERO-PROD-UNWRAP]`, `[P2-WORKSPACE-ZERO-UNWRAP]`)**: Production code across `rust/cadpeek_rs/src/` and `rust/crates/*/src/` must never call `.unwrap()`, `.expect()`, `panic!()`, `todo!()`, or `unimplemented!()`. Handle errors explicitly with `?`, `ok_or(...)`, or deterministic fallbacks; compile static regexes without panicking or use deterministic lexers (`#279`, `#284`).
- **NaN-Safe Total Ordering (`[P2-NO-NAN-UNSAFE-SORT]`)**: Never write `a.partial_cmp(&b).unwrap_or(Ordering::Equal)` — `NaN` violates strict weak ordering and can panic `slice::sort_by` in Rust 1.81+. Always filter `!v.is_finite()` up front and sort with `f64::total_cmp` (`#276`).
- **No Silent Error Swallowing (`[P2-NO-SILENT-IO-SWALLOW]`, `clippy::let_underscore_must_use`)**: Never discard fallible filesystem/writeback/document-insert `Result` values (`fs::write`, `fs::create_dir*`, `fs::rename`, `fs::copy`, `fs::set_permissions`, `read_exact`, `add_entity*`, `add_layout`, `DwgWriter`/`DxfWriter`, `write_to_file`, `save_to_file`, `sync_all`) with bare `let _ = ...` (`#285`). Either propagate via `?`, handle explicitly, or log a structured `cad_trace!` diagnostic.

---

## Pillar 3: Anti-God-File & Anti-God-Function Limits (反上帝文件与反上帝函数红线)

Thresholds are mirrored in `rust/cadpeek_rs/clippy.toml` and enforced by P2 CI ratchets:

- **Module Size Soft Cap**: New or refactored Rust source files must stay **`<= 1,000` LOC**. Split cohesive responsibilities into submodules rather than appending to legacy monoliths (`lib.rs <= 6,000`, `scene_ir.rs <= 2,000`).
- **Production Function Hard Cap (`[P2-MAX-NEW-FN-LINES]`)**: Every new production function must stay **`<= 150` lines** (`too-many-lines-threshold = 150`). Structure pipelines cleanly as **input validation -> pure algorithmic stage -> structured typed output**. Legacy functions `> 150` lines are frozen in a ratchet (`#266`) and may not grow by more than `+10` lines.
- **Parameter Count Hard Cap (`[P2-NO-NEW-TOO-MANY-ARGS]`)**: Every new function must take **`<= 5` parameters** (`too-many-arguments-threshold = 5`). Group related options into strongly typed `*Opts`, `*Request`, or `*Context` structs. Adding `#[allow(clippy::too_many_arguments)]` anywhere in production code fails CI immediately (`#266`).

---

## Pillar 4: Type-Driven Design, Math Rigor & Config Discipline (类型驱动与数学严谨性)

- **Typed Errors Over `String`**: New internal and dispatch functions must return `Result<T, CadError>` (`[P2-TYPED-DISPATCH-ERROR]`), never `Result<_, String>` (`[P2-STRING-ERROR-BUDGET-RATCHET]`). Do not add string-prefix heuristics to `error_classify.rs` (`[P2-ERROR-CLASSIFY-GUESS-RATCHET]`, `#263`).
- **Typed Structs Over Raw JSON & Wide Tuples**: Return strongly typed `Serialize` structs instead of raw `serde_json::Value` (`[P2-TYPED-DOMAIN-ANALYZERS]`, `[P2-NO-JSON-SCRAPING-IN-EVAL]`, `[P2-ZERO-JSON-PATCHING]`), and never introduce 7/8-element raw tuples (`[P2-NO-RAW-78-TUPLES]`) or raw `[f64; 6]` affine arrays (`[P2-NO-RAW-MAT6]`; use `cad_kernel::KernelMat2D`).
- **Large-Coordinate Numerical Stability**: Before computing polygon areas, shoelace sums, or cross products on world coordinates (`~1e6..1e8` geodetic CAD drawings), translate to a local origin first (reuse `cad_kernel::geom2d`) to prevent catastrophic floating-point cancellation (`#276`).
- **Scale-Adaptive & Exact Geometry**: Never hardcode physical CAD tolerances (`1e-6`, `1e-9`, or `1 CAD unit = 1 mm`). Normalize geometric tolerances via `ScaleContext` (`#277`), use exact orientation predicates (`robust`) for planar predicates, and route boolean/area topology through deterministic integer snap rounding (`i_overlay` via `scene_ir::overlay_ops`).
- **Deterministic Evidence Tiers Over Magic Scores (`[P2-NO-NEW-SCORE-MAGIC]`)**: Never introduce ad-hoc `score += 0.xx` floating-point accumulation (`#278`). Use `cad_plugin_api::TieredDetection` (`Tier 1 StrongStructural > Tier 2 GeometricAnnotation > Tier 3 AuxiliaryMetadata`, with strict non-overlapping confidence bands and structured `matched_signals`).
- **Centralized Configuration (`[P2-CENTRALIZED-ENV-CONFIG]`, `[P2-NO-PROD-CAD-REVIEW-ENV]`)**: Never scatter `std::env::var` / `env::var_os` inside `L1..L5` business, rendering, caching, or geometry modules (`#283`), and never expose arbitrary string-key pass-through wrappers. Route all `L1..L5` runtime knobs through strongly-typed `cad_runtime::runtime_config::RuntimeConfig` (`MAIYULAO_*` primary + `CADPEEK_*` alias registry). Offline `CAD_REVIEW_*` probe env vars are forbidden in non-test production code (`#282`). Crates below or beside `cad-runtime` in the Pillar 1 DAG (`cad-kernel`, `cad-shx`, `cad-sidecar`) never read the environment either: `maiyulao-cad` injects the values (`ensure_runtime_config_injected`). The only listed exception is platform path discovery (`ProgramFiles` in `cad-shx`).
- **Zero New `thread_local!` (`[P2-NO-NEW-THREAD-LOCAL]`)**: Never add new production `thread_local!` state (`#261`, preventing hidden coupling and TLS exhaustion under tight `RLIMIT_AS`). Pass explicit context parameters instead.

---

## Pillar 5: Invariant-Driven Testing & Public Repository Hygiene (不变量驱动测试与公共卫生)

- **Red-First Synthetic Regression Tests**: Every bug-fix PR must include a minimal, self-contained synthetic test constructed in memory via `acadrust` (zero private/external fixture dependency) that fails before the fix and passes after.
- **Geometric & Cross-Pipeline Invariants**: Changes touching entity extraction, transforms, or topology must verify:
  - Cross-pipeline conservation (`inspect.bbox == render.bbox == pdf.bbox`, `measure == loops == audit`).
  - Large-coordinate translation invariance (`+1e7` offset).
  - Non-uniform scaling and negative-determinant mirroring.
  - `WIPEOUT` masking, polygonal `XCLIP`, PaperSpace viewports, and large `MINSERT` grids (`400+` cells).
  - Zero-lexicon ablation (`MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`).
- **License & Public Repository Hygiene (`[P2-PUBLIC-REPO-HYGIENE]`)**: `maiyulao-cad` is `AGPL-3.0-only` from `v12.0.0` (`<= v11.7.0` MIT). Never commit proprietary/customer drawings, third-party GPL-incompatible assets or headers, personal home directory paths (`/home/<name>/`, `/Users/<name>/`, `C:\Users\<name>\`), or internal workspace identifiers.
- **Browser-Portable VM (`[P2-WASM-PORTABLE-VM]`)**: `wasm32-unknown-unknown` ships `std` stubs that compile and then fail at run time, so `cargo check` for that target proves nothing about them. `cad-vm` reads the clock only through `web_time`, stays single-threaded, and takes bytes from its host instead of the filesystem, network or processes (`#783`, `#823`). The release build of `cad-vm`'s `wasm_probe` example must also stay within the 8 MiB gzip first-load budget (`scripts/ci/verify_wasm_budget.py`, CI job `wasm-probe-budget`).

---

## Pillar 6: Cloud-Only Async CI & PR Review Discipline (云端异步 CI 与评审纪律)

- **Local Pre-Push Checks (`< 1s` only)**: Do **not** run heavy local `cargo build` / `cargo test` / `maturin` / `pytest` loops during routine development (see [AGENTS.md](../AGENTS.md) §3). Locally run only:
  ```bash
  python3 scripts/ci/verify_architecture_gates.py --phase p2
  python3 scripts/ci/sync_versions.py --check
  ```
- **5-Platform GitHub Actions Verification**: Push your feature branch and open a PR to execute the full Linux / Windows / macOS (`arm64` + `x86_64`) / Python+PyO3 / npm CI matrix and the `<= 50.0 MiB` stripped release binary cap (matching `scripts/ci/verify_architecture_gates.py` and `.github/workflows/ci.yml`).
- **Zero Unapproved Gate Exemptions**: Never widen a ratchet ceiling or add a new allowlist entry in `scripts/ci/verify_architecture_gates.py` without explicit maintainer approval and a linked tracking issue.

---

## 7. Automated Standards Ratchet Table (`verify_architecture_gates.py --phase p2`)

Every standards gate below locks existing debt **strictly downward** (new files must start at `0`; legacy files may only decrease until their tracking issue burns the ceiling down to `0`):

| Gate ID | Enforced Rule | Frozen Baseline (on `main`) | Target | Tracking Issue |
|---|---|---:|---:|---|
| `[P2-NO-BROAD-ALLOW]` | Forbid `#![allow(clippy::all\|warnings\|unused_imports\|dead_code)]` & `#[allow(clippy::all\|warnings)]` | 0 | 0 | Enforced (`#281` closed) |
| `[P2-ZERO-PROD-UNWRAP]` | Zero production `.unwrap()` in `rust/cadpeek_rs/src/` | 0 | 0 | Enforced |
| `[P2-WORKSPACE-ZERO-UNWRAP]` | Zero prod `.unwrap()`/`.expect()`/`panic!`/`todo!`/`unimplemented!` across `rust/crates/*/src/` | 0 | 0 | Enforced (`#284` closed) |
| `[P2-NO-NEW-THREAD-LOCAL]` | Zero production `thread_local!` across `rust/` (explicit `RequestContext` + `ScopedThreadSlot`, zero glibc TLS destructors) | 0 | 0 | Enforced (`#261` closed) |
| `[P2-CENTRALIZED-ENV-CONFIG]` | Zero new scattered `env::var` / `env::var_os` across `rust/` (`L1..L5` typed `RuntimeConfig`, no pass-throughs) | 0 files (`ProgramFiles` platform path listed separately) | 0 | `#283` |
| `[P2-NO-PROD-CAD-REVIEW-ENV]` | Zero `CAD_REVIEW_*` offline review env vars in non-test production code | 0 | 0 | Enforced (`#282`) |
| `[P2-NO-SILENT-IO-SWALLOW]` | Zero silent `let _ =` filesystem/writeback/header-read/doc-insert swallows (`+ clippy::let_underscore_must_use`) | 0 | 0 | Enforced (`#285`) |
| `[P2-NO-NAN-UNSAFE-SORT]` | Zero new `partial_cmp(...).unwrap_or(...)` across `rust/` | 0 | 0 | Enforced (`#276` closed) |
| `[P2-NO-NEW-TOO-MANY-ARGS]` | Zero new `#[allow(clippy::too_many_arguments)]` per file across `rust/` | 32 files (92 hits) | 0 (non-FFI) | `#266` |
| `[P2-MAX-NEW-FN-LINES]` | Zero new prod functions `> 150` lines (and legacy growth `<= +10` lines) | 167 legacy fns | 0 | `#266` |
| `[P2-STRING-ERROR-BUDGET-RATCHET]` | Zero new `Result<_, String>` types per file across `rust/` | 125 files (790 hits) | 0 | `#263` |
| `[P2-ERROR-CLASSIFY-GUESS-RATCHET]` | Zero new text matches in `error_classify.rs` | 85 | `<= 10` | `#263` |
| `[P2-NO-NEW-SCORE-MAGIC]` | Zero new heuristic `score +=` float accumulators (uses `TieredDetection` strict tiers) | 0 | 0 | Enforced (`#278` closed) |
| `[P2-ZERO-MCP-BACKEDGE]` | Zero lower-layer (`L0..L4`) references to `mcp_stdio` | 0 | 0 | `#260` |
| `[P2-PUBLIC-REPO-HYGIENE]` | Zero personal home paths or GPL license headers in tracked sources/docs/tests | 0 | 0 | Enforced |
| `[P2-WASM-PORTABLE-VM]` | Zero std APIs in `cad-vm` (and its browser probe) that compile for `wasm32-unknown-unknown` but panic or return `Unsupported` at run time: `std::time::{Instant,SystemTime,UNIX_EPOCH}`, `std::thread`, `std::fs`, `std::process`, `std::net`, `rayon` (imports, aliases and call sites) | 0 | 0 | Enforced (`#783`) |
| `[P2-SHADOW-PARSER-FULL]` | Zero direct CAD/PDF parser dependencies (`acadrust`, `hayro`, `hayro-*`, `lopdf`; `-`/`_` and case folded, `package =` renames and `workspace = true` resolved; an explicit `package.workspace` resolves `\` separators and a unique case-folded match like Cargo on Windows; one that is absolute (drive-qualified included), leaves the repository, or does not open a scanned in-repo `[workspace]` manifest (symlink/junction targets checked on disk) fails closed, and so does an inherited alias the workspace does not define) in any repository `Cargo.toml` (`[dependencies]`, `[build-dependencies]`, `[dev-dependencies]`, `[target.*.*]`), except existing consumers bound by manifest path + exact crate: `rust/cadpeek_rs` (`acadrust`, `hayro-interpret`, `lopdf`), nine `rust/crates/cad-*` and `scripts/eval/cad3d` (`acadrust` only) | 0 | 0 | Enforced (`#1370`) |
