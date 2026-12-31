## Summary
<!-- Briefly describe what this PR changes and why. -->

## Related Issue
<!-- Closes #... / Refs #... -->

## Evidence (Required per `AGENTS.md`)
- **Fixed**: <!-- Root cause fixed and where. -->
- **Unfixed / Debt**: <!-- Remaining gaps or follow-ups. -->
- **Upstream Limitations**: <!-- Known upstream/format limits. -->
- **Measured Scope**: <!-- Profile (debug/ci/release), platform, corpus/repro, negative-case test location, before/after numbers, and combined `main` CI status. -->

## Engineering Standards Checklist (`docs/RUST_ENGINEERING_STANDARDS.md`)
- [ ] **1. Workspace DAG**: Respects unidirectional 6-layer boundaries (`docs/WORKSPACE_ARCHITECTURE.md`); zero lower-layer back-edges to `mcp_stdio`, `render`, or `domains::`.
- [ ] **2. Compiler & Panic Discipline**: Zero new broad `#![allow(...)]`/`#[allow(clippy::all)]`, zero prod `.unwrap()`/`.expect()`/`panic!()`/`todo!()`, NaN-safe `f64::total_cmp` (no `partial_cmp().unwrap_or()`), no silent `let _ =` swallowing fallible `Result`.
- [ ] **3. Function & Module Size**: New/refactored files `<= 1,000` LOC, new prod functions `<= 150` lines, params `<= 5` (typed `*Opts`/`*Request` structs), zero new `#[allow(clippy::too_many_arguments)]`.
- [ ] **4. Types, Math & Config**: Typed `CadError` & structs (no new `Result<_, String>` or raw `Value`), local-origin translation for large coordinates, `ScaleContext` / exact predicates (no raw physical `1e-N`), zero new `score +=`, zero new `thread_local!`, no new scattered `env::var`.
- [ ] **5. Invariant Tests & License Hygiene**: Minimal synthetic in-memory `acadrust` regression test included (where applicable); `AGPL-3.0-only` compatible; no proprietary/GPL-incompatible fixtures, personal home paths, or internal identifiers.
- [ ] **6. Dual-Track Verification (Local Fast-Check + Cloud Full-Matrix)**:
  - [ ] `python3 scripts/ci/verify_architecture_gates.py --phase p2` passed locally with 0 violations and no unapproved ratchet increases.
  - [ ] `python3 scripts/ci/sync_versions.py --check` passed locally.
  - [ ] (For Rust changes) Single targeted `cargo check` / `cargo test --lib <filter>` (or `--test <name>`) passed locally; full matrix offloaded to GitHub Actions.
  - [ ] Waiting for full 5-platform GitHub Actions CI + release binary-size gate to turn green before merge.
