# Agent-Facing Requirements & Correctness Contract

> Status: draft v0 (2026-12-10). Primary consumer: **AI agents** calling `maiyulao-cad` via CLI `--json` or MCP.
> Human-facing rendering is secondary and only matters insofar as agents use images for visual grounding.

## 1. Primary user

An LLM agent that cannot see the drawing natively and must answer engineering questions from structured output.
Consequences:

- **Precision over recall.** A silently wrong value (area, dimension, title, text) propagates into downstream reasoning.
  When unsure, return `null` + an explicit `reason` / `degraded` flag instead of a plausible default.
- **Determinism.** Same file + same version ⇒ byte-identical normalized JSON (ordering included), independent of thread count.
- **Lossless retrieval.** Anything summarized in `inspect` must be retrievable losslessly via `query` with stable pagination.
- **Stable schema.** Breaking field changes only across major versions, with a deprecation window.

## 2. Top tasks (in priority order) and how correctness is judged

| # | Agent task | Primary verbs | Correctness definition (independent oracle) | Target |
|---|---|---|---|---|
| T1 | Read all physical text (notes, labels, attributes, tables) | `query --type ANY_TEXT`, `inspect.texts` | Char-bag & unique-string P/R vs ODA→DXF→ezdxf (`TEXT`/`MTEXT`/`ATTRIB`/`MULTILEADER`/`ACAD_TABLE_CELL`/`ACAD_PROXY_TEXT` incl. block-nested). Synthetic `STITCHED_TOKEN` and uninstantiated `ATTDEF` templates are strictly excluded from `inspect.texts`/`texts_total`/`ANY_TEXT` (queryable only explicitly via `--type STITCHED_TOKEN` / `--type ATTDEF`; derived count exposed in `stitched_tokens_total`). | P ≥ 0.98, R ≥ 0.98 |
| T2 | Read dimensions | `query --type DIMENSION` | Count ratio and measurement multiset vs oracle `get_measurement()` | count ≥ 0.98, value R ≥ 0.95 |
| T3 | Locate things spatially (bbox, frames, sub-views) | `inspect.sheet_bbox`, `inspect.extents_bbox`, `query --bbox` | `extents_bbox` filters only invalid coords (`NaN`/`Inf`/`>1e15`) and satisfies `extents_bbox == union(query finite entities)`; `sheet_bbox` (alias `bbox`) applies outlier clipping (`bbox_outliers_excluded`); bbox deviation ≤ 1% of oracle diagonal | ≤ 1% |
| T4 | Title block fields | `inspect.title_block` | Human-labelled fields (title, number, scale, date) | P ≥ 0.95, null allowed |
| T5 | Quantities (length, area, counts) | `measure`, `audit` | Oracle recomputation on same entities; cross-verb conservation | rel err ≤ 1e-4 |
| T6 | Revision diff | `diff` | Synthetic edits (add/move/delete N entities) recovered | P/R ≥ 0.95 |

Everything else (tiles, GeoJSON, DWG write, domain packs) is **experimental** until it has an oracle and a target.

## 3. Applicability boundary

- Supported input: DWG AC1012–AC1032 and DXF. Outside that, or when proxy/custom objects dominate, outputs MUST carry
  `degraded=true` with reasons (unknown entity classes, missing SHX/BigFont, recovered errors).
- Domain packs (`aec`, `tarch`, `mcad`) only activate on positive evidence; otherwise they return nothing rather than guesses.

## 4. Evaluation layers

| Layer | What | Set | Gate |
|---|---|---|---|
| L1 robustness | no crash, bounded time/RSS | large random samples (public + private) | 100% exit 0 or explicit error |
| L2 independent oracle | T1–T3 metrics above | `scripts/oracle_eval.py` (ODA → DXF → ezdxf) | per-task targets |
| L3 task QA | human-labelled agent questions | 50–100 Q/A per corpus | accuracy tracked per release |
| Invariants | metamorphic checks (translate/rotate/scale/version-roundtrip ⇒ same semantics; self-diff empty) | public fixtures | must hold |

Dataset split & anti-overfitting policy:
- `dev` (tune freely) / `holdout` (run only at release, never tuned against) / `wild` (independent external heterogeneous sources).
- When a private corpus shares parent folders / drawing binders across `dev` and `holdout`, every heuristic evaluation MUST additionally report **parent-directory-grouped** metrics (per-folder & worst-folder generalization) AND pass an **independent external heterogeneous corpus** (e.g. Autodesk / ACadSharp / mlightcad / multi-standard ISO/ASME/DIN/GB public fixtures) so single-organization template memorization cannot falsely pass.
- Private corpora never enter the public repo; only aggregate metrics may be recorded.

## 5. Change policy for heuristics

Every new heuristic rule / threshold / lexicon entry must ship with ≥1 positive and ≥3 negative examples and must not
regress L2 metrics on `holdout`. Thresholds are swept ±30% before release; cliff-edge behaviour is a red flag for overfitting.
