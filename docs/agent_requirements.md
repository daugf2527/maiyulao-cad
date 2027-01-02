# Agent-Facing Requirements & Correctness Contract

> Revised 2026-12-26. The primary consumer is an AI agent using `cad_eval` or the CLI.
> Images support selection and review. A print is also a deliverable when requested.

## 0. What the agent decides and what the kernel must prove

Keep four things distinct in every task record. Source facts identify the document version, layout,
instance path and entity. Derived values include the units, coordinate frame and calculation inputs.
Proposals identify assumptions, conflicts and missing evidence. Authorized intent defines the change
and its protected surroundings. A plausible proposal never establishes source provenance.

| Task | Agent decision | Kernel responsibility | Acceptance evidence |
|---|---|---|---|
| Draw or edit | Plan steps, disambiguate repeated objects and select the intended instance | Resolve stable identity, transforms and dependencies, preflight edits, apply atomically | Reopen the copy, verify target values and geometry, protected entities and associations. Check the original separately. |
| Render or plot | Pick view, layout, annotation and extent to answer the request | Supply coordinates, text extents, clipping, font substitutions and output | Check the requested content in the actual print or crop, along with extents and missing glyphs. |
| Take off quantities | Relate room labels, schedule rows and candidate boundaries. Flag conflicting readings. | Return source handles, virtual closures, units, exclusions and calculated quantities | Check one-to-one attribution separately from grouped sums. Keep observed labels and computed values separate. |
| DWG ↔ PDF | Choose between source recovery and creating an editable group for a new purpose | Preserve available provenance, instance membership, transforms and geometry | Check visual output, source membership and behavior after editing separately. Label inferred groups as new. |

Use small, reversible steps. Inspect ambiguous selections before writing. When the operation requires
extra objects, request a scope decision unless the task already authorizes it. If units, identity or
authority remain unresolved, return the conflicting evidence and the smallest question that resolves it.
A refusal must leave the input intact. An agent may retry with better evidence without overriding a guard.

### Three independent results per task

1. **Kernel** — supply the selection explicitly. Compare geometry, writes and associations with an independent reader, analytic fixture or labelled reference.
2. **Interface** — hold the version, input, layout and options fixed. Compare CLI and agent results including provenance, pagination and degradation. Reject unsupported combinations. Shared code parity alone cannot establish accuracy.
3. **Agent task** — start from the user request in a fresh context. Grade the reopened deliverable and the agent's report. Record first attempt, correction, clarification, unapproved changes, costs and repeated success. Separate scripted replay, guided trials and independent model runs.

Keep strict passes, differences, refusals and failures in the execution counts. Score whether a refusal
was appropriate separately. Record requested scope, reference, evidence, action and final state so that
a failed selection can be distinguished from a failed write. Never average these three results into a
single product score. The [evaluation guide](../scripts/eval/agent_ab/README.md) lists current coverage.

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
| T3 | Locate things spatially (bbox, frames, sub-views) | `inspect.sheet_bbox`, `inspect.extents_bbox`, `query --bbox` | `extents_bbox` filters only invalid coords (`NaN`/`Inf`/`>1e15`) and satisfies `extents_bbox == union(query finite entities)` excluding entities on the dimensional-constraint system layers (`*LayerNameForDynamicConstraint`, `*ADSK_CONSTRAINTS`, `*ADSK_CONSTRAINTS_<digits>`, whole-name match), which `query` still returns but which never plot or frame; `sheet_bbox` (alias `bbox`) applies outlier clipping (`bbox_outliers_excluded`); bbox deviation ≤ 1% of oracle diagonal | ≤ 1% |
| T4 | Title block fields | `inspect.title_block` | Human-labelled fields (`drawing_title`, `drawing_no`, `scale`, `date`); `drawing_title` stays strictly zero-guess while `drawing_title_candidate {text, cell, score, reasons}` ranks cells via layout-structural signals (`domains/titleblock.rs` provides read-only bilingual label/boilerplate exclusions) | P ≥ 0.95, null allowed; candidate R ≥ 0.85 |
| T5 | Quantities (length, area, counts) | `measure`, `audit` | Oracle recomputation on same visible plottable geometry (`invisible=0`, layer ON & unfrozen, excluding non-plotting layers `Defpoints`, the dimensional-constraint system layers (`*LayerNameForDynamicConstraint`, `*ADSK_CONSTRAINTS`, `*ADSK_CONSTRAINTS_<digits>`, whole-name match) and `Layer.plot=false` by default — surfaced transparently via `excluded_nonplot_layers: [{layer, entities, length}]` and reversible with `--include-nonplot-layers`; `DIMENSION`/`ACAD_TABLE` annotations are never exploded into room walls); cross-verb conservation (`measure == loops == audit`). **Area definitions**: (1) `total_gross_area` = NonZero union of all closed regions (explicit closed contours + 2-edge-connected planar faces of open linework, CCW-normalized before union, deduplicated by local-origin $D_n$ vertex-sequence congruence); (2) `total_net_area` = `total_gross_area` minus **strictly nested** inner regions by parity (even-odd nesting depth), plus each individual contour's own Even-Odd interior holes (e.g. self-touching keyhole polygons), while **partially overlapping** contours NEVER subtract each other; (3) `hatch_area` = total area of visible `HATCH` entities computed independently per each HATCH's own island style (`Normal`/`Outer`/`Ignore`). Analytic curves (`CIRCLE`, `ELLIPSE`, bulge polylines) preserve exact closed-form area, perimeter, and bbox extrema; polygonalization is used only for boolean overlay. **Budget & honesty**: loop noding uses R-tree spatial indexing without segment-count cliffs; if time/memory budget is exceeded, `degraded=true`, `loops_incomplete=true`, `degraded_reasons=["loop_noding_budget_exceeded(...)"]`, and `total_gross_area`/`total_net_area` return `null` (with optional `*_lower_bound`); `truncated` strictly indicates pagination (`returned < total`). **Space & unit separation**: `measure` defaults to `Model` space (`layout_selection_reason="measure_defaults_to_model_space"` + `active_layout_per_tilemode`); explicit PaperSpace measurement separates `paper` (units from `PlotSettings.paper_units`), per-`viewports[]` (`model` + `paper_projected_gross_area` + `scale_ratio`), and `model_visible_union` without ever summing paper and model areas. **Unit/m² chain**: `L_m = L_cad × m_per_cad` computed by one authoritative function shared by `total_net_area_m2` and `loops[].area_m2`; ambiguous unit-conversion `DIMLFAC` (`10^k`, `25.4^{±1}`, `304.8^{±1}`, `12^{±1}`) without independent evidence (`DIMPOST`, unit note, explicit unit-bearing dim) returns `null` + `dimlfac_scale_or_unit_ambiguous`; non-conversion `DIMLFAC` (e.g. `0.2` enlarged detail) scales locally; `confidence = high` requires ≥2 independent corroborating sources. | rel err ≤ 1e-4 (closed-form ≤ 1e-6; real-drawing gross ≤ 0.5%) |
| T6 | Revision diff | `diff` | Synthetic edits (add/move/delete N entities) recovered | P/R ≥ 0.95 |

Everything else (tiles, GeoJSON, DWG write, domain packs) is **experimental** until it has an oracle and a target.

## 3. Applicability boundary & agent actionability (v11.0.0)

- Supported input: DWG AC1012–AC1032 and DXF. Outside that, or when proxy/custom objects, missing glyphs, invalid coordinates, cycle refs, or expansion/parse limits trigger, outputs carry `degraded: true` and structured `degraded_reasons: [...]`. Deprecated fields `needs_oda_fallback` / `oda_fallback_reason` remain populated until at least `v14.0.0` (see [`api_stability.md`](./api_stability.md)).
- Multi-layout drawings always emit `other_layouts: [{name, entities, texts, hint}]` (alongside existing `rich_other_layouts`) so agents can switch via `--layout <name>`. An entry also carries `raw_name` (the exact DXF tab name) when it differs from the decoded `name` or when `hint` is a selector/placeholder that does not spell it out; pass that value to `--layout`.
- Context budgeting: passing `--budget-tokens N` (or MCP `budget_tokens`) progressively trims `inspect` JSON (`frames[].design_notes` → `dynamic_fields` → `dims` → `texts` → `callouts`/`verticals` → `tables` → `design_notes`) while preserving `title_block`, bboxes, `degraded_reasons`, `calibrated_scale`, `other_layouts`, and emitting `budget_pruned` + lossless `retrieval_hints`. Without `--budget-tokens`, default field types remain backward-compatible.
- When auto-selected Model includes native tables from paper layouts, follow the returned `query --layout all --type ACAD_TABLE_CELL_DIRECT` hint. It counts each layout’s cells before pagination and excludes viewport projections. Use `--type ACAD_TABLE_CELL` to include projected cells. Both filters return rows of type `ACAD_TABLE_CELL`. An auto-selected PaperSpace layout keeps its hint on that layout (`--type ACAD_TABLE_CELL`, no `--layout all`), because its inventory already is its own tables plus the Model tables seen through its viewports. If such an inventory unexpectedly holds another layout’s tables, the hint widens to `--layout all` with `ACAD_TABLE_CELL_DIRECT`, so each table is replayed once rather than once per viewport copy. `ACAD_TABLE_CELL_DIRECT` is a `query`-only filter: `search --type ACAD_TABLE_CELL_DIRECT` fails with an error instead of silently returning 0 hits.
- Domain packs (`aec`, `tarch`, `mcad`) only activate on positive evidence; otherwise they return nothing rather than guesses.
- Per-document explicit `DocDecodeCtx` (zero thread-local global decode state) auto-discovers drawing-directory `.shx` fonts without `CADPEEK_SHX_DIR`, preserves XREF `$DWGCODEPAGE` isolation, decodes R2018+ multiline `ATTRIB.embedded_mtext` and `ACAD_FIELD`, and enforces `XrefSandboxPolicy::SameDirOrSubdir` by default (override via `--allow-external-xrefs`).
- `WIPEOUT` draw-order occlusion (`occluded_by_wipeout`) hides covered obsolete text/loops by default (reversible via `--include-occluded`); explicit drafting gap closure is opt-in via `--gap-tol`.
- For planar polylines, `query.closed` reflects the source flag. A face recovered from open edges is a measurement result, not an edit to the original path. Set `--gap-tol 0` for roundoff-only endpoint matching; an omitted tolerance retains local drafting clustering for mixed paths. Check `clustered_loop_count` as well as `gap_snapped_count`.
- The overlay and published loop rows share the same duplicate decisions. `measurement.source_records` includes duplicate contributors, not just the retained contour. A quantized signature only selects candidates. Complete straight or curved walks with exactly two incident edges per endpoint need no implicit drafting repair.
- `unresolved_curve_containment` means the available evidence could not certify a hole or an overlap, for example when one REGION covers part of a hole of another REGION. Net area is unavailable, not zero; inspect the source loops before using a physical quantity. Scale-zone `net_area_cad` can likewise be null when the zone cannot be resolved.
- `measurement.source_plane` reports the source Z check (`horizontal`, `different_planes`, `non_horizontal`, or `missing_z`). The result remains an XY projection; a projected loop does not establish spatial closure. `non_horizontal` does not imply non-coplanarity.
- `audit.top_loops[].label_source` distinguishes a `contained_text` anchor from a `bbox_candidate` fallback. The latter is a naming hint only. The text test uses the insertion point, not the entire glyph outline.
- `diff` entity counts and redlines cover entities only. Check `document_changes.insunits` separately for a change of the DXF `$INSUNITS` header (`from` and `to` are integer codes). A header change does not rescale the stored coordinates or prove a physical unit conversion.
- Multi-scale ModelSpace drawings refuse fabricated global scalar `total_net_area_m2` (`area_m2_unavailable_reason = "multi_scale_modelspace"`) and emit partitioned `scale_zones`; unannotated drawings with valid `$INSUNITS` expose explicit unverified fallback `header_insunits_area_m2` + `area_m2_confidence`.
- `query --text` always includes the canonical `entities` array regardless of `--block` / spatial filters, and `schema --json` is reflection-verified against Clap CLI flags.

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
