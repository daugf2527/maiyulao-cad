# Contributing to Maiyulao CAD (`maiyulao-cad`)

Thank you for contributing to `maiyulao-cad`! All human contributors and AI coding agents follow the same engineering constitution and automated CI gates.

## Mandatory Reading

Before writing code, review:

1. **[docs/RUST_ENGINEERING_STANDARDS.md](docs/RUST_ENGINEERING_STANDARDS.md)** — Industrial Rust Engineering Constitution (compiler & panic discipline, `<= 150`-line functions, `<= 5` params, typed `CadError`, NaN-safe sorting, scale-adaptive geometry, and mechanical P2 ratchet gates).
2. **[docs/WORKSPACE_ARCHITECTURE.md](docs/WORKSPACE_ARCHITECTURE.md)** — Unidirectional 6-layer Cargo workspace DAG (`L0..L5`) and dependency isolation boundaries.
3. **[AGENTS.md](AGENTS.md)** — Core architecture boundaries, MIT public repository hygiene, and async cloud-only CI policy.

## Workflow & Engineering Rules

1. Fork the repository or create a feature branch from `main` (direct pushes to `main` are restricted).
2. Keep changes focused and compliant with the automated P2 architecture gates:
   - Keep core kernel modules (`cad-kernel`, `scene_ir`, `rich_ir`, `topology`, `protocol`) domain-agnostic, zero-lexicon, and scale-adaptive.
   - Keep Python (`src/cadpeek/__init__.py`) as a thin PyO3 JSON forwarding layer (`<= 200` lines).
   - Never add broad `#![allow(clippy::all)]`/`#![allow(warnings)]`, production `.unwrap()`/`.expect()`/`panic!()`, new `thread_local!`, new `partial_cmp().unwrap_or()`, new `#[allow(clippy::too_many_arguments)]`, new `>150`-line functions, or scattered `std::env::var`.
   - Include a minimal, synthetic in-memory `acadrust` regression test for every bug fix.
3. **MIT Public Fixture Policy**: Only use permissive/MIT-compatible public CAD fixtures in `tests/fixtures/public_dwgs/` (e.g. `ACadSharp`, `mlightcad/cad-data`, `GDAL autotest`, official Autodesk samples). Never commit GPL assets, proprietary/customer drawings, or personal filesystem paths.

## Verification & Async CI/CD (GitHub Actions First)

Long-running build, test, and packaging tasks (Rust Release/Debug builds, full `cargo test`, PyO3 `maturin develop`, `pytest` matrices, and cross-platform CLI builds) **must run asynchronously on GitHub Actions** via `.github/workflows/ci.yml` rather than blocking your local machine.

Locally, run only the fast (`< 1s`) static consistency gates before pushing:

```bash
# Architecture, engineering standards & version consistency gates (< 1s)
python3 scripts/ci/verify_architecture_gates.py --phase p2
python3 scripts/ci/sync_versions.py --check
```

Then push your branch and open a Pull Request so GitHub Actions asynchronously runs the full 5-platform Linux / Windows / macOS / Python + PyO3 / npm CI matrix and `<= 24.0 MiB` release binary cap.

## Pull Requests

- Target `main`, fill out the checklist in `.github/PULL_REQUEST_TEMPLATE.md`, and link any related issue.
- Do not widen P2 ratchet ceilings without maintainer approval and a linked tracking issue.
- Ensure all required GitHub Actions CI checks pass before merge.
