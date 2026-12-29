# `scripts/eval/` — Evaluation & Diagnostic Harnesses

This directory contains evaluation scripts and offline geometric replay harnesses.
They are **not** part of the shipped `maiyulao-cad` release binary or Python wheel.

## 1. Active CI & Core Benchmark Entrypoints

| Script | Role | Used By |
|---|---|---|
| `ci_gate.py` | End-to-end refactor & regression gate runner | `.github/workflows/ci.yml` (`Python Eval & Refactor`) |
| `four_dim_gate.py` | Reforged 4-state honest referee ledger & anti-regression ratchet (`draw`, `render`, `takeoff`, `pdf-dwg`) | `.github/workflows/ci.yml`, `nightly.yml`, `cad-check` |
| `four_dim_draw_suite.py` | Complex apartment + `#538` opening stretch + `decompile` 6 pitfalls + associative hatch 4-tier + strict zero-lossy edits + ODA tag diff + BricsCAD ping-pong | `four_dim_gate.py` |
| `four_dim_render_suite.py` | OFF/FROZEN zero-leak, Nyquist dense hatch, WIPEOUT mask, empty-sheet filter, 5-channel GeoJSON/SHX conservation & 8x8 grid BricsCAD parity | `four_dim_gate.py` |
| `four_dim_takeoff_pdf_suite.py` | `canteen.dwg` 36-room schedule + 6 dirty-CAD traps + historical takeoff/audit/diff regressions + ODA DXF equivalence + 4-ratio PDF<->DWG roundtrips | `four_dim_gate.py` |
| `pdf_structure_recovery.py` | PDF->DWG structure matrix on one fixed layout/page: visual vs recover (with / without source identity) vs CLI default, comparing placements, shared definitions, attributes, dimension types and constraints (reported, not tallied) | `four_dim_takeoff_pdf_suite.py` |
| `four_dim_pdf_exams.py` | `PR-1..PR-8` historical PDF<->DWG regression exams (`2 Tr`/`3 Tr` dedup, Bezier circle/holed hatch, `re B` & zero-len cap, hybrid scan block, sidecar) | `four_dim_takeoff_pdf_suite.py` |
| `four_dim_metrics.py` | 4-state `Tally`, energy-preserving `BOX` 8x8 spatial grid line-art parity, multi-engine PDF rasterization, ODA `ACAD2018` DXF group-code tag auditor | `four_dim_gate.py` |
| [cad_regression.py](cad_regression.md) | Model-space trace reconciliation, paired PDF reproducers and DWG reduction | Offline batches and public pytest fixtures |
| `takeoff_baseline.py` | Quantity takeoff benchmark harness (scale, area, symbols, PDF) | Takeoff roadmap & PR verification |
| `make_takeoff_fixtures.py` | Synthetic zero-private-data takeoff fixture generator | `takeoff_baseline.py` |
| `agent_task_eval.py` | Multi-step AI agent CAD task evaluation harness | Offline agent evals |
| `geometry_oracle.py` | Geometric reference oracle comparisons | Offline geometry verification |
| `edit_oracle.py` | Writeback/edit fidelity verification | Offline writeback verification |
| `t6_diff_eval.py` | Topological diff benchmark | Offline diff regression |
| `budget_check.py` | Token/output budget validation | Offline MCP/CLI eval |

## 2. Offline Experimental & Replay Utilities

All other `*.py` scripts (`action_compare.py`, `area_sweep.py`, `cluster_replay.py`,
`face_policy_replay.py`, `layer_review.py`, `line_divergence.py`, etc.) and HTML
viewers (`layer_index.html`, `layer_view.html`) are offline developer diagnostic
tools used with `#[cfg(test)] #[ignore]` probes (`scene_ir::layer_probe`) during
deep geometric root-cause analysis.

## 3. Standalone Offline Rust Replay Crates

- `scripts/eval/cad3d/`: Standalone offline 3D inspection prototype (intentionally
  excluded from the root Cargo workspace so optional experimental dependencies do
  not enter `Cargo.lock` or the release binary).
- `scripts/eval/polygonize/`: Standalone open-chord polygonizer replay driver
  consuming dumps produced by `scene_ir::layer_probe` (also intentionally outside
  the root workspace).
