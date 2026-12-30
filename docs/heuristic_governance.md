# Heuristic & Lexicon Governance Policy (established `v11.1.0`, active through `v13.5.0`)

To prevent overfitting to any single drawing standard, design institute template, or language, every heuristic rule, threshold, and lexicon in `maiyulao-cad` follows the governance contract below, automatically enforced in CI by `scripts/ci/verify_architecture_gates.py`.

## 1. Core vs. Domain Boundary (CI-Enforced)
- **Strict Zero-Domain / Zero-CJK / Zero-Vendor Core Kernel** (`lib.rs`, `scene_ir.rs`, `cad_protocol.rs`, `batch_frames.rs`, `decode_ctx.rs`, `protocol.rs`, `render.rs`, `fidelity_ext.rs`, `rich_ir/`, `curves.rs`, `v7_bridge.rs`):
  - **0** production CJK string literals.
  - **0** direct `domains::*` imports outside `lib.rs` hook registration (`OnceLock` hooks wired via `ensure_domain_hooks_registered()`).
  - **0** vertical vendor markers (`TArch`/`THz`/`Tangent`/`天正`) — isolated in `rust/plugins/domains/tarch.rs`.
  - Must rely on geometric, topological, and CAD format-standard signals (`$INSUNITS`, PSLG/grid topology, true `(rowspan, colspan)` cell spans, CAD text-height rank, dominant text orientation, scale-relative tolerances normalized to `med_h` or sheet diagonal).
- **Allowlisted Format-Standard Unit / Drafting-Modifier Parsers**:
  - `format_units.rs` (`<= 47` literals) + `topology.rs` (`<= 7` literals) — strictly capped at `<= 55` combined CJK literals, paired with EN/ISO equivalents (`mm`/`cm`/`m`, `EQ`/`TYP`/`SYM`/`REF`/`AREA`) and fail-closed conflict rejection (`conflicting_unit_notes`).
  - `format_units.rs` English keyword literals (all-caps `[A-Z .]` string literals) are allowlisted item by item below and CI-capped at `<= 32` occurrences (`[FORMAT-EN-CAP]`); any literal not listed here fails `[FORMAT-EN-UNREGISTERED]`, and every allowlisted token must stay listed here (`[FORMAT-EN-DOC]`). Scope-cue occurrences are additionally capped at `<= 12` (`[FORMAT-EN-SCOPE-CAP]`).
    - Unit-note scope cues (global vs. local unit declaration): `ALL DIMENSION`, `GENERAL NOTE`, `DETAIL`, `SECTION`; non-planar subject cues (values that are not planar lengths): `ELEV`, `EL.`, `COORD`, `STATION`, `SLOPE`.
    - Standard ISO/ASME/GB non-numeric dimension annotation tokens (`is_standard_dim_annotation_token`): `EQ`, `EQUAL`, `TYP`, `TYPICAL`, `REF`, `MIN`, `MAX`, `NTS`, `N.T.S`, `VARIES`, `VAR`, `SIM`, `MATCH`, `VIF`, `VERIFY`, `HOLD`, `TBD`, `UNO`, `CLR`, `CL`.
- **Domain Layer (`rust/plugins/domains/titleblock.rs`, `aec.rs`, `aec_rooms.rs`, `tarch.rs`, `mcad.rs`, `arrow_attr.rs`, `project_lexicon.rs`)**:
  - Owns all multilingual (ZH/EN/DE/JA/KO) label/boilerplate tables and vertical-industry semantics, consumed read-only via hooks.
  - **Unified Ablation Switch**: `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`, `MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN=1`, and `MAIYULAO_NO_TITLEBLOCK_LEXICON=1` are unified to a single predicate (`cad_kernel::domain_lexicons_disabled()`, injected from `RuntimeConfig` by the CLI / MCP / PyO3 entry points) with **0/132** byte-level divergence on `dev`.
  - **Sidecar project graph**: `rust/crates/cad-sidecar/src/project_graph.rs` holds no lexicon or regex; its title-metadata, discipline, sheet-role, design-parameter, schedule, equipment, detail-callout and plan-tag heuristics are injected from `domains/project_lexicon.rs` via `register_project_lexicon_hooks` and switched off by the same switch (CI `[SIDECAR-LEXICON]`).
  - **Project consistency checks**: `domains/project_consistency.rs` runs zero-lexicon structural checks for `audit <dir>` / `audit <x.dst>` only; `MAIYULAO_DISABLE_PROJECT_CONSISTENCY=1` (read once through `RuntimeConfig` for `cad_kernel::project_consistency_disabled()`) turns them off, giving `project_consistency: null` and `project_consistency_unavailable_reason: "disabled"`. The sheet-index threshold (>= 60% of a column's non-empty cells and >= 3 hits) is swept ±30% in `rust/cadpeek_rs/tests/api_project_consistency.rs`.
  - **Verified Ablation Gate (`dev`, `n=132` with title block)**: `drawing_title_candidate` recall is **96.21%** with domain lexicons enabled and **94.70%** with all domain lexicons disabled (**1.52pp drop**, well inside the `<= 10.0pp` gate).

## 2. Pull-Request Entry Gate for New Heuristics
Any PR adding or tuning a heuristic rule, regex, threshold, or keyword entry MUST include:
1. **1 positive + 3 negative examples** in unit tests (covering at least one non-target language or standard, e.g. ISO / ASME / DIN / JIS / KS / generic GB).
2. **Scale & rotation invariance**: Tolerances must be expressed as ratios of `median_text_height` or `sheet_diagonal` (never absolute CAD units like `2.0` or `50.0`), and must pass `translate`, `scale x2`, `scale x0.5`, `rot 30°`, `rot 90°` metamorphic checks (`scripts/eval/ci_gate.py`).
3. **Sensitivity sweep**: New numeric thresholds must be swept `±30%` on the `dev` corpus; cliff-edge drops (> 5pp) indicate overfitting and block merge.
4. **CI Architecture Gate**: `python3 scripts/ci/verify_architecture_gates.py --phase p0 --check-binary` must pass with **0 violations** and release binary size `<= 50.0 MiB`.
5. **Debug trigger telemetry**: New rules register hits via `rule_telemetry::record_hit("<module>.<rule_id>")` (compiled to a zero-cost no-op in `--release`, active in `debug` builds via `rule_telemetry::snapshot()`). Quarterly cleanup removes rules with zero triggers across the public + private regression suites.

## 3. Production CJK String Literal Inventory (2026-12-11 Post-P0 Automated Audit)
Automated AST/source scan of `rust/cadpeek_rs/src/` (excluding comments and `#[cfg(test)] mod tests`) via `scripts/ci/verify_architecture_gates.py`: **391 production CJK string literals** across 10 allowlisted files — **0 unregistered kernel literals**.

| Module | Prod Literals (Lines) | Classification | CI Gate / Disposition |
|---|---:|---|---|
| `domains/titleblock.rs` | 256 (138) | Multilingual title-block label, boilerplate, table-title, note-heading & CJK linetype fallback tables | **Allowed (`domains/`)** — unified ablation switch verified (`1.52pp` drop on `dev`, `0/132` dual-switch mismatch) |
| `domains/aec_rooms.rs` | 46 (14) | AEC room-schedule lexicon | **Allowed (`domains/`)** — opt-in domain pack |
| `domains/aec.rs` | 27 (26) | AEC axis grid, rebar PUA decoder, seismic grade & door/window pack | **Allowed (`domains/`)** — opt-in domain pack |
| `domains/mcad.rs` | 4 (4) | Chamfer angle unit (`°`/`度`) & mechanical tolerance notes | **Allowed (`domains/`)** — opt-in domain pack |
| `domains/arrow_attr.rs` | 1 (1) | Leader callout attribute domain helper | **Allowed (`domains/`)** — opt-in domain pack |
| `domains/project_lexicon.rs` | 42 (29) | Project-graph title labels, discipline prefixes, sheet roles, design-parameter / schedule / detail-callout lexicon (moved out of `cad-sidecar` in v11.4; not in the 2026-12-11 total above) | **Allowed (`domains/`)** — injected via `register_project_lexicon_hooks`, unified ablation switch |
| `format_units.rs` | 47 (28) | Format-standard unit declaration & `$DIMPOST` parsers (extracted out of `lib.rs`) | **CI-capped (`format_units.rs + topology.rs <= 55`)**; paired with EN equivalents + fail-closed conflict rejection |
| `topology.rs` | 7 (7) | Standard drafting dimension modifiers (`均分`/`等分`/`对称`/`参考`) & claimed-area (`面积`) | **CI-capped (`format_units.rs + topology.rs <= 55`)**; paired with EN `EQ`/`TYP`/`SYM`/`REF`/`AREA` |
| `bin/cadpeek_rs.rs`, `cli_schema.rs`, `mcp_stdio.rs` | 3 (3) | CLI/MCP user-facing help descriptions | **Allowed (docs-only)** — zero runtime branching |
| **Core Kernel (`lib.rs`, `cad_protocol.rs`, `batch_frames.rs`, `render.rs`, `fidelity_ext.rs`, `decode_ctx.rs`, `protocol.rs`, `scene_ir.rs`, `rich_ir/*`, `v7_bridge.rs`)** | **0 (0)** | Strictly geometric / CAD-protocol core | **CI hard-blocked (`== 0`)** |

## 4. Holdout & Anti-Leakage Discipline
- `dev` and `holdout` splits are strictly isolated (`~/.config/cadpeek-eval/`); `scripts/eval/verify_split_disjoint.py --hash` enforces zero SHA-256 overlap before private runs. Individual `holdout` files are NEVER inspected for tuning.
- When private corpora share drawing binders / parent folders across `dev` and `holdout`, evaluations MUST report **parent-directory-grouped** metrics AND pass an **independent external heterogeneous corpus** (`tests/fixtures/eval_t4_titleblock_gt.jsonl` + `tests/fixtures/eval_l3_qa_public.jsonl` + Autodesk/ACadSharp/mlightcad MIT DWGs).
- Release gate: `dev` vs `holdout` generalization gap must stay `<= 3pp`.
