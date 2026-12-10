# Heuristic & Lexicon Governance Policy (`v11.0.0`)

To prevent overfitting to any single drawing standard, design institute template, or language, every heuristic rule, threshold, and lexicon in `maiyulao-cad` follows the governance contract below.

## 1. Core vs. Domain Boundary
- **Core kernel (`lib.rs`, `scene_ir.rs`, `topology.rs`, `batch_frames.rs`, `rich_ir/`)**: Must rely on geometric, topological, and format-standard signals (`$INSUNITS`, line-grid topology, cell merge spans, CAD text-height rank, dominant text orientation, scale-relative tolerances normalized to `med_h` or sheet diagonal).
- **Domain layer (`src/domains/titleblock.rs`, `aec.rs`, `tarch.rs`, `mcad.rs`)**: Owns bilingual (ZH + EN) label/boilerplate tables and vertical-industry semantics, consumed read-only by the core. Every domain lexicon used during layout scoring must have an ablation env switch (e.g. `MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN=1`) verifying that core geometric signals carry the majority of accuracy (ablation drop <= 10pp).

## 2. Pull-Request Entry Gate for New Heuristics
Any PR adding or tuning a heuristic rule, regex, threshold, or keyword entry MUST include:
1. **1 positive + 3 negative examples** in unit tests (covering at least one non-target language or standard, e.g. ISO / ASME / DIN / generic GB).
2. **Scale & rotation invariance**: Tolerances must be expressed as ratios of `median_text_height` or `sheet_diagonal` (never absolute CAD units like `2.0` or `50.0`), and must pass `translate`, `scale x2`, `scale x0.5`, `rot 30°`, `rot 90°` metamorphic checks.
3. **Sensitivity sweep**: New numeric thresholds must be swept `±30%` on the `dev` corpus; cliff-edge drops (> 5pp) indicate overfitting and block merge.
4. **Debug trigger telemetry**: New rules register hits via `rule_telemetry::record_hit("<module>.<rule_id>")` (compiled to a zero-cost no-op in `--release`, active in `debug` builds via `rule_telemetry::snapshot()`). Quarterly cleanup removes rules with zero triggers across the public + private regression suites.

## 3. Production CJK String Literal Inventory (2026-12-10 Audit)
Automated AST/source scan of `rust/cadpeek_rs/src/` (excluding comments and `#[cfg(test)] mod tests`): **221 production CJK string literals** across 10 files (plus 126 test-only fixture literals).

| Module | Prod Literals (Lines) | Classification | Disposition / Backlog |
|---|---:|---|---|
| `domains/titleblock.rs` | 89 (13) | Bilingual ZH+EN title-block label & boilerplate exclusion table | **Keep in `domains/`** (read-only consumer; verified 0.8pp ablation drop without it) |
| `domains/aec.rs` | 24 (24) | AEC vertical domain pack (axis grid labels, door/window schedule) | **Keep in `domains/`** (opt-in domain profile) |
| `domains/mcad.rs` | 2 (2) | Chamfer angle unit (`°`/`度`) regex | **Keep in `domains/`** (opt-in domain profile) |
| `bin/cadpeek_rs.rs`, `cli_schema.rs`, `mcp_stdio.rs` | 3 (3) | CLI/MCP user-facing help descriptions | **Keep** (documentation strings only, zero runtime branching) |
| `lib.rs` (unit notes, dates, explicit KV labels, non-numeric scale phrases) | ~45 (18) | Essential bilingual format/standard lexicons (`毫米`/`cm`, `年`/`月`/`日`, `图号`/`比例`/`日期`, `见图`/`示意`) | **Keep**; paired with EN equivalents (`mm`/`cm`, `DWG NO`/`SCALE`/`DATE`, `NTS`/`AS SHOWN`) and strict format validators (`fields_rejected`) |
| `lib.rs` (table-title suffixes, boilerplate substrings) | ~28 (11) | Replaceable layout heuristics (`一览表`, `特性表`, `参数表`, `工程量表`, `说明`) | **Backlog (v11.x)**: migrate to `domains/titleblock.rs` or replace with pure geometric top-of-table / centered-heading scoring |
| `batch_frames.rs` | 21 (16) | Border layer/block name hints (`图框`, `标准框`) + title-block KV lookup keys | **Backlog (v11.x)**: fold KV lookup onto `TitleBlockInfo` typed fields and move border-layer hints to `domains/` |
| `topology.rs` | 7 (7) | Standard drafting dimension modifiers (`均分`, `等分`, `对称`, `参考`) & claimed-area (`面积`) regex | **Keep** (paired with EN `EQ`, `TYP`, `SYM`, `REF`, `AREA`) |
| `fidelity_ext.rs` | 2 (2) | XREF basemap layer hint (`底图`) | **Backlog (v11.x)**: move to `domains/aec.rs` or pure XREF-depth classification |

## 4. Holdout & Anti-Leakage Discipline
- `dev` and `holdout` splits are strictly isolated (`~/.config/cadpeek-eval/`); individual `holdout` files are NEVER inspected for tuning.
- When private corpora share drawing binders / parent folders across `dev` and `holdout`, evaluations MUST report **parent-directory-grouped** metrics AND pass an **independent external heterogeneous corpus** (Autodesk/ACadSharp/mlightcad + multi-standard ISO/ASME/DIN/GB fixtures).
- Release gate: `dev` vs `holdout` generalization gap must stay `<= 3pp`.
