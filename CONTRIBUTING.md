# Contributing to Maiyulao CAD (`maiyulao-cad`)

Thank you for contributing to `maiyulao-cad`!

## Workflow

1. Fork the repository or create a feature branch from `main` (direct pushes to `main` are restricted).
2. Keep changes focused and follow the architecture boundaries in [AGENTS.md](AGENTS.md):
   - Keep the Rust core (`rust/cadpeek_rs/`) domain-agnostic and scale-adaptive.
   - Keep Python (`src/cadpeek/__init__.py`) as a thin PyO3 JSON forwarding layer.
   - Only use permissive/MIT-compatible public CAD fixtures in `tests/fixtures/public_dwgs/` (never commit GPL or proprietary drawings).

## Verification & Async CI/CD (GitHub Actions First)

Long-running build, test, and packaging tasks (Rust Release/Debug builds, full `cargo test`, PyO3 `maturin develop`, `pytest` matrices, and cross-platform CLI builds) **must run asynchronously on GitHub Actions** via `.github/workflows/ci.yml` rather than blocking your local machine.

Locally, run only the fast (`< 1s`) static consistency gates before pushing:

```bash
# Architecture & version consistency gates (< 1s)
python3 scripts/ci/verify_architecture_gates.py --phase p2
python3 scripts/ci/sync_versions.py --check
```

Then push your branch and open a Pull Request so GitHub Actions asynchronously runs the full Linux / Windows / macOS / Python + PyO3 / npm CI matrix.

## Pull Requests

- Target `main` with a clear description and link any related issue.
- Rely on GitHub Actions CI for full verification and ensure all required CI checks pass before merge.
