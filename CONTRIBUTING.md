# Contributing to Maiyulao CAD (`maiyulao-cad`)

Thank you for contributing to `maiyulao-cad`! All human contributors and AI coding agents follow the same engineering constitution and automated CI gates.

## Mandatory Reading

Before writing code, review:

1. **[docs/RUST_ENGINEERING_STANDARDS.md](docs/RUST_ENGINEERING_STANDARDS.md)** — Industrial Rust Engineering Constitution (compiler & panic discipline, `<= 150`-line functions, `<= 5` params, typed `CadError`, NaN-safe sorting, scale-adaptive geometry, and mechanical P2 ratchet gates).
2. **[docs/WORKSPACE_ARCHITECTURE.md](docs/WORKSPACE_ARCHITECTURE.md)** — Unidirectional 6-layer Cargo workspace DAG (`L0..L5`) and dependency isolation boundaries.
3. **[AGENTS.md](AGENTS.md)** — Core architecture boundaries, `AGPL-3.0-only` licensing & public repository hygiene, and dual-track CI policy (local fast-check + cloud full-matrix).

## Workflow & Engineering Rules

1. **Claim an issue first / 先认领 Issue**: Before starting work on an issue, check its **Assignees** and leave a brief claim comment in the issue thread to avoid duplicate PRs.（开始处理某个 Issue 前，请先查看 **Assignees**，并在 Issue 评论区简短留言认领，以避免重复提交 PR。）
2. Fork the repository or create a feature branch from `main` (direct pushes to `main` are restricted).
3. Keep changes focused and compliant with the automated P2 architecture gates:
   - Keep core kernel modules (`cad-kernel`, `cad-scene-ir`, `rich_ir`, `topology`, `protocol`) domain-agnostic, zero-lexicon, and scale-adaptive; keep vertical lexicons under `rust/plugins/domains/`.
   - Keep the 4 core API modules (viewing/inspection, drafting/editing/parametric, PDF↔DWG round-trip, quantity takeoff/audit/diff) and `cad.dts()` / `CAD_PUBLIC_EXPORTS` / CLI (`inspect`, `query`, `measure`, `render`, `audit`, `diff`, `annotate`, `doctor`, `mcp`, `eval`, `web`) aligned whenever adding or changing public APIs.
   - Keep Python (`src/cadpeek/__init__.py`) as a thin PyO3 JSON forwarding layer (`<= 200` lines).
   - Never add broad `#![allow(clippy::all)]`/`#![allow(warnings)]`, production `.unwrap()`/`.expect()`/`panic!()`, new `thread_local!`, new `partial_cmp().unwrap_or()`, new `#[allow(clippy::too_many_arguments)]`, new `>150`-line functions, or scattered `std::env::var`.
   - Include a minimal, synthetic in-memory `acadrust` regression test for every bug fix.
4. **License (`AGPL-3.0-only`) & Public Fixture Policy**: Starting from `v12.0.0`, `maiyulao-cad` is licensed under **`AGPL-3.0-only`** (GNU Affero General Public License v3.0); historical releases `<= v11.7.0` remain MIT-licensed (contact via GitHub Issues for closed-source commercial integration or private commercial licensing). Public test fixtures in `tests/fixtures/` MUST strictly come from permissive/public sources (e.g. `ACadSharp`, `mlightcad/cad-data`, `GDAL autotest`, official Autodesk samples). Never commit `libredwg`/third-party GPL fixtures, proprietary/customer drawings, or personal filesystem paths.

## Verification & Dual-Track CI/CD (Local Fast-Check + Cloud Full-Matrix)

`maiyulao-cad` follows a **dual-track verification model**:

- **Track 1 — Local Fast-Check (before pushing)**: Run the `< 2s` static consistency gates, plus an optional single targeted incremental `cargo check` or single targeted Rust unit/integration test (`10–20s`) to catch compile, import, visibility, and unit-test errors immediately:

```bash
# Architecture, engineering standards & version consistency gates (< 2s)
python3 scripts/ci/verify_architecture_gates.py --phase p2
python3 scripts/ci/sync_versions.py --check

# Optional: single targeted Rust check or test (10-20s incremental)
cargo check --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli
cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib <filter>
```

- **Track 2 — Cloud Full-Matrix (GitHub Actions, ~7–8m)**: Strictly offload all heavy/full CI jobs — `cargo build --release`, full workspace `cargo test`, PyO3 `maturin develop`, full `pytest` (2,400+ tests), cross-platform packaging, and concurrent parallel Rust builds — to `.github/workflows/ci.yml` on GitHub Actions.

Push your branch and open a Pull Request so GitHub Actions asynchronously runs the full 5-platform Linux / Windows / macOS / Python + PyO3 / npm CI matrix and release binary-size gate.

## Pull Requests

- Target `main`, fill out the checklist in `.github/PULL_REQUEST_TEMPLATE.md`, and link any related issue.
- Do not widen P2 ratchet ceilings without maintainer approval and a linked tracking issue.
- Ensure all required GitHub Actions CI checks pass before merge.
- Reviewer, maintainer and releaser roles, promotion criteria, and the CODEOWNERS roster are defined in **[GOVERNANCE.md](GOVERNANCE.md)**（角色梯队、审查分流与发版备份见 GOVERNANCE.md）.

## Triage & SLA / 分流与响应时限

Enforced daily by `.github/workflows/triage.yml` (`scripts/ci/triage_sla.py`); the script only labels and comments, it never closes, merges or deletes anything.（由 `.github/workflows/triage.yml` 每日执行，只打标签与留言，从不自动关闭/合并/删除。）

- **Issue within 48 hours / 新 Issue 48 小时内**: every open issue must carry exactly one priority label (`P0-critical` / `P1-high` / `P2-debt` / `P3-later`), at least one type label (`bug` / `enhancement` / `documentation` / `rfc` / `question` / `accessibility` / `dependencies`), and a claim status (an assignee, or `help wanted` / `good first issue` when it is open for claiming). Otherwise it gets `needs-triage` plus one reminder; the label is removed automatically once the gaps are filled.
- **Duplicates & dispositions / 重复与已处置**: mark with `duplicate` (link the original), `invalid` or `wontfix`, then close. Open issues still carrying these labels are listed in the report for the weekly triage to close.
- **PRs idle for 14 days / PR 挂起 14 天**: a PR with no activity for 14 days gets a nudge comment (at most once per 14 idle days). The author updates it, or a maintainer decides: merge, convert to draft, or close with a `Carries #…` / superseded note. Draft PRs are not nudged: converting to draft parks the PR until it is marked ready for review.（草稿 PR 视为已搁置，不催办。）
- **Weekly triage / 每周 triage**: once a week, work through the latest "Triage SLA" run summary: clear `needs-triage`, close dispositioned issues, keep `P0`/`P1` countable, and keep 5–10 `good first issue` items stocked.
- **Backlog ceiling / 积压上限**: set the repository variable `TRIAGE_BACKLOG_CEILING` to the target number of open issues + PRs; the report flags when the backlog exceeds it.
