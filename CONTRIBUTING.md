# Contributing to Maiyulao CAD (`maiyulao-cad`)

Thank you for contributing to `maiyulao-cad`!

## Workflow

1. Fork the repository or create a feature branch from `main` (direct pushes to `main` are restricted).
2. Keep changes focused and follow the architecture boundaries in [AGENTS.md](AGENTS.md):
   - Keep the Rust core (`rust/cadpeek_rs/`) domain-agnostic and scale-adaptive.
   - Keep Python (`src/cadpeek/__init__.py`) as a thin PyO3 JSON forwarding layer.
   - Only use permissive/MIT-compatible public CAD fixtures in `tests/fixtures/public_dwgs/` (never commit GPL or proprietary drawings).

## Local Verification (Fast Inner Loop)

```bash
# 1. Rust unit, MCP, and schema tests
cd rust/cadpeek_rs && cargo test --no-default-features --features cli

# 2. Architecture & version consistency gates
python3 scripts/ci/verify_architecture_gates.py --phase p2
python3 scripts/ci/sync_versions.py --check

# 3. Optional Python/PyO3 tests
maturin develop
pytest -q -rs tests/
```

## Pull Requests

- Target `main` with a clear description and link any related issue.
- Ensure all CI checks pass before requesting review.
