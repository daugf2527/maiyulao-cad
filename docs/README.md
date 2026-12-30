# Documentation Index (`docs/`)

Start here for active architecture standards, specifications, benchmarks, and release operations. Completed phase plans and historical snapshots live under [`archive/`](./archive/).

## Architecture & Engineering Governance
- [`RUST_ENGINEERING_STANDARDS.md`](./RUST_ENGINEERING_STANDARDS.md) — Industrial Rust engineering standards & P2 ratchet gates
- [`WORKSPACE_ARCHITECTURE.md`](./WORKSPACE_ARCHITECTURE.md) — Unidirectional 6-layer Cargo workspace DAG (`L0..L5`)
- [`heuristic_governance.md`](./heuristic_governance.md) — Allowlist & zero-heuristic governance contract
- [`api_stability.md`](./api_stability.md) — `cad_eval` / CLI / MCP API 稳定性与弃用政策（清单 [`api_surface.json`](./api_surface.json)）
- [`scale_adaptive_tolerances.md`](./scale_adaptive_tolerances.md) — Scale-adaptive geometric tolerance design

## Active Specs, Evaluation & Planning
- [`ENTITY_REPLAY.md`](./ENTITY_REPLAY.md) — 图元来源、转换核对和日志回放
- [`roadmap.md`](./roadmap.md) — Product & engine roadmap
- [`agent_requirements.md`](./agent_requirements.md) — Agent task contracts (`T4`/`T5`/`T6`)
- [`benchmark_public_dwg_suite.md`](./benchmark_public_dwg_suite.md) — Public DWG regression suite
- [`ai-qto-playbook.md`](./ai-qto-playbook.md) — AI × CAD 工程算量标准清单与避坑工作流（天地墙 / 视口 / 去重 / 计价口径互补）
- [`takeoff-architecture-and-benchmark.md`](./takeoff-architecture-and-benchmark.md) — Quantity takeoff architecture & benchmark
- [`engine_eval.md`](./engine_eval.md) — Dual-engine comparison guide
- [`layer_review.md`](./layer_review.md) — Layer-level audit notes
- [`drawing-edit-plan.md`](./drawing-edit-plan.md) — Drawing edit fidelity plan
- [`scene_ir_worklist.md`](./scene_ir_worklist.md) — Scene-IR parity worklist

## Release & Distribution
- [`release_and_marketplace_sync.md`](./release_and_marketplace_sync.md) — Release & marketplace sync runbook
- [`distribution_channels_status.md`](./distribution_channels_status.md) — Distribution channel snapshot checklist

## Historical Archive
Completed wave plans, module refactor logs, and old promotion drafts are preserved in [`docs/archive/`](./archive/) so active docs stay focused.
