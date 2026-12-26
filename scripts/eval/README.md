# `scripts/eval/` — Evaluation & Diagnostic Harnesses

This directory contains evaluation scripts and offline geometric replay harnesses.
They are **not** part of the shipped `maiyulao-cad` release binary or Python wheel.

## 1. Active CI & Core Benchmark Entrypoints

| Script | Role | Used By |
|---|---|---|
| `ci_gate.py` | End-to-end refactor & regression gate runner | `.github/workflows/ci.yml` (`Python Eval & Refactor`) |
| `four_dim_gate.py` | Unified 4-dimension referee gate (`draw`, `render`, `takeoff`, `pdf-dwg`) for PRs, Nightly 546-file corpus, and local commercial BricsCAD/ODA referees | `.github/workflows/ci.yml`, `nightly.yml`, `cad-check` |
| `four_dim_pdf_exams.py` | Synthetic torture exams for 5 PDF<->DWG traps (`PDFSHX` `Tr 3`, Bezier circle compactness, dashes, NTS/multi-scale, nested clip/raster) | `four_dim_gate.py` |
| `four_dim_metrics.py` | Sparse line-art similarity (Euclidean tolerance F1 + Chamfer + ink overdraw ratio), multi-engine PDF rasterization, tiered corpus sampler | `four_dim_gate.py` |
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
