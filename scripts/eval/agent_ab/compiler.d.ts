// compiler.d.ts — Embedded JS/TS CAD Compiler API (`globalThis.cad` & `import * as cad from "cad"`).
// Runs in-process inside the pure-Rust CAD kernel (zero subprocesses, zero external Node.js).
// Ex1: const d = new cad.Drawing({ units: "mm" }); d.circle(0,0,100,{layer:"OUTER"});
//      d.polarArray(8, 80, (i,x,y) => d.circle(x,y,9,{layer:"HOLES"})); return d.save("flange.dxf");
// Ex2: const doc = cad.open("plan.dxf"); return { h: doc.hiddenLayers(), t: doc.texts({ include_hidden: true }).length };
// Ex3 (QTO workflow): const doc = cad.open("plan.dwg"); const vp = doc.viewports({ layout: "all" })[0];
//      const bbox = vp?.clip_model_bbox || doc.summary().bbox;
//      const hatchNet = cad.booleanPolygons("union", doc.entities({ type: "HATCH", layer: ["SLAB"], bbox }), []);
//      const segRel = doc.segmentRelations({ layer: ["WALL"], parallel_gap: [40, 350], max_cap_len: 350, bbox });
//      return { area: hatchNet.area, perim: hatchNet.perimeter, segRel, fakeDims: doc.dimensions().filter(d => d.is_overridden) };

declare namespace cad {
  type Pt = [number, number];
  type BBox4 = [number, number, number, number];
  type Opts = Record<string, any>;
  type Result = { ok: true; [k: string]: any };

  interface SnapExpr {
    snap: "endpoint" | "midpoint" | "parameter" | "intersection" | "center" | "quadrant" | "tangent" | "perpendicular" | "nearest" | "vertex";
    of: string | [string, string];
    end?: "start" | "end";
    index?: number;
    parameter?: number;
    near?: Pt;
    base?: Pt;
    offset?: Pt;
  }
  type PtLike = Pt | SnapExpr;
  /** Existing objects may be selected by their live 32-digit lineage ID. */
  type TargetRef = string | EntityRef | EntityInfo | RawEntityInfo | { handle_hex?: string; handle?: string; id?: string; lineage_id?: string };

  class EntityRef {
    readonly id: string;
    readonly type: string;
    start(offset?: Pt): SnapExpr;
    end(offset?: Pt): SnapExpr;
    mid(index?: number, offset?: Pt): SnapExpr;
    center(offset?: Pt): SnapExpr;
    quadrant(index: number, offset?: Pt): SnapExpr;
    /** Object `index` of a request that made several, such as one line of a center mark (`id.index`). A center mark's own ref stands for all its lines in `refs`. */
    part(index: number): EntityRef;
  }

  interface SnapApi {
    endpoint(target: TargetRef, opts?: { end?: "start" | "end"; near?: Pt; offset?: Pt }): SnapExpr;
    midpoint(target: TargetRef, opts?: { index?: number; offset?: Pt }): SnapExpr;
    parameter(target: TargetRef, parameter: number, opts?: { index?: number; offset?: Pt }): SnapExpr;
    intersection(a: TargetRef, b: TargetRef, opts?: { near?: Pt; offset?: Pt }): SnapExpr;
    center(target: TargetRef, opts?: { offset?: Pt }): SnapExpr;
    quadrant(target: TargetRef, index: number, opts?: { offset?: Pt }): SnapExpr;
    tangent(target: TargetRef, baseOrOpts?: Pt | { base?: Pt; near?: Pt; offset?: Pt }, opts?: { near?: Pt; offset?: Pt }): SnapExpr;
    perpendicular(target: TargetRef, baseOrOpts?: Pt | { base?: Pt; near?: Pt; offset?: Pt }, opts?: { near?: Pt; offset?: Pt }): SnapExpr;
    nearest(target: TargetRef, near: Pt, opts?: { offset?: Pt }): SnapExpr;
    vertex(target: TargetRef, index: number, opts?: { offset?: Pt }): SnapExpr;
  }
  const snap: SnapApi;

  type OffsetJoin = "miter" | "round" | "bevel";
  type BooleanOp = "union" | "difference" | "intersection" | "xor";
  type PreferredSide = "auto" | "top" | "bottom" | "left" | "right";
  type LabelLayoutMode = "interior" | "boundary";

  interface OffsetPolygonOpts {
    closed?: boolean;
    join?: OffsetJoin;
    miter_limit?: number;
    round_step_deg?: number;
    layer?: string;
    color?: number;
    draw?: boolean;
  }
  interface BooleanPolygon { exterior: Pt[]; holes: Pt[][]; }
  type PolygonInput = Pt[] | Pt[][] | BooleanPolygon | BooleanPolygon[] | EntityInfo | EntityInfo[] | { polygons: BooleanPolygon[] };
  interface OffsetPolygonResult { contours: Pt[][]; bulge_contours?: Array<{ points: Pt[]; bulges: number[]; closed: boolean }>; polygons: BooleanPolygon[]; area: number; closed: boolean; }
  interface BooleanPolygonsResult { polygons: BooleanPolygon[]; area: number; perimeter: number; }

  interface LabelLayoutInput {
    id?: string;
    text?: string;
    anchor: Pt;
    width: number;
    height: number;
    priority?: number;
    preferred_side?: PreferredSide;
    layer?: string;
    text_height?: number;
  }
  interface LabelLayoutOpts {
    mode?: LabelLayoutMode;
    bounds?: BBox4;
    margin?: number;
    seed?: number;
    max_iterations?: number;
    leader_threshold?: number;
    obstacles?: BBox4[];
    include_entities?: boolean;
    draw?: boolean;
    draw_leaders?: boolean;
    layer?: string;
    leader_layer?: string;
    color?: number;
    leader_color?: number;
    text_height?: number;
  }
  interface LabelPlacement {
    id: string;
    anchor: Pt;
    pos: Pt;
    center: Pt;
    box: BBox4;
    side: string;
    overlaps_label: boolean;
    overlaps_obstacle: boolean;
    leader: Pt[] | null;
  }
  interface LabelLayoutResult {
    mode: LabelLayoutMode;
    seed: number;
    placements: LabelPlacement[];
    total: number;
    placed_conflict_free: number;
    remaining_overlaps: number;
    remaining_label_overlaps: number;
    remaining_obstacle_overlaps: number;
    iterations: number;
  }

  interface HiddenLayerSummary { hidden_layer_entity_count: number; hidden_by_layer: Record<string, number>; }
  interface DocSummaryLayout {
    name: string; raw_name: string; entities: number; annotations: number; direct_native_tables: number;
  }
  interface DocSummary {
    path: string; layout: string; units: string; insunits_code: number;
    /** `null` when no extent could be computed; `bbox_unavailable_reason` then says why. */
    bbox: [number, number, number, number] | null; bbox_unavailable_reason: string | null;
    visible_entity_count: number; hidden_layer_entity_count: number; hidden_by_layer: Record<string, number>;
    raw_top_level_entity_count: number; raw_top_level_hidden_count: number;
    layers: Array<{ name: string; frozen: boolean; off: boolean; hidden: boolean; color: number; rgb?: [number, number, number]; visible_count: number; hidden_count: number; raw_top_level_count: number }>;
    blocks: Array<{ name: string; count: number }>;
    layouts: DocSummaryLayout[];
    frame_count: number;
  }
  interface EntityLineage {
    id: string; handle: string; op: string; parents: string[]; retired_by: string | null;
    /** Contributing PDF marks per input primitive, separate from drawing-local parent IDs. */
    pdf_origins?: {kind: string; instance: string; part: number}[];
    unmarked_inputs?: number;
  }
  interface RawEntityInfo {
    lineage?: EntityLineage;
    handle: string; type: string; layer: string; layer_hidden: boolean; layer_frozen: boolean; color: number;
    block_name?: string; text?: string;
  }
  interface HatchLoopInfo {
    index: number; role: "outer" | "hole" | "disjoint" | "island"; parent_index?: number;
    closed: boolean; edge_types: string[]; points: Pt[]; bulges?: number[]; area: number; bbox: BBox4;
    /** The stored edges of a loop with a circular or elliptic arc or a bulge. `points` chords those arcs for display;
     * booleanPolygons() samples `curve` as finely as `area`, so the union of one row measures the row's area.
     * An arc is `center + u·cos(t) + v·sin(t)` for t from `start_angle` through `start_angle + sweep`. */
    curve?: Array<{ lines: { points: Pt[] } } | { arc: HatchLoopArc }>;
  }
  interface HatchLoopArc { center: Pt; u: Pt; v: Pt; start_angle: number; sweep: number; start: Pt; end: Pt; }
  interface HatchInfo {
    pattern: Record<string, any>;
    /** The loops of the fill the row shows, the input of booleanPolygons(). In a HATCH cut by a viewport they are
     * the cut rings: `index` is the position in this list and `edge_types` is ["line"]. */
    boundary_loops?: HatchLoopInfo[];
    /** The style that fills `boundary_loops` when it is not `pattern.style`: "Normal" for the cut rings of a viewport
     * clip, which already are the visible fill. `pattern.style` keeps the authored style. booleanPolygons() reads it first. */
    boundary_style?: "Normal" | "Outer" | "Ignore";
    boundary_loops_omitted?: boolean;
    loop_count?: number;
  }
  interface HatchLoopRange { index: number; role: "outer" | "hole" | "disjoint" | "island"; parent_index?: number; start: number; count: number; }
  interface VerticesOmitted { count: number; limit: number; reason: "vertex_limit"; loop_count?: number; fetch: string; }
  interface HatchPerimeter { outer: number; holes: number; total: number; exact: boolean; }
  interface EntityInfo {
    handle: string; type: string; layer: string; layer_hidden: boolean; layer_frozen: boolean; color: number;
    bbox: [number, number, number, number]; center?: Pt; start?: Pt; end?: Pt; radius?: number;
    start_angle?: number; end_angle?: number;
    /** Curve length. Not a perimeter for a HATCH: 0 for an unclipped fill, the outline of the visible part when a viewport cuts it. */
    length: number;
    area: number; closed: boolean;
    /** HATCH only. Sum of the loops that bound the filled area for its hatch style, in the same units and XY plane as `area`.
     * `outer` counts outer, disjoint and island loops. Each loop is added in full, so a shared edge counts twice.
     * Collapsed straight loops add no length. Collapsed or very thin loops, spline edges, gaps,
     * reversed edges, overlaps and crossings set `exact` to false. The total may then differ from the visible outline.
     * `null` with `perimeter_unavailable_reason` in a HATCH clipped by a viewport. */
    perimeter?: HatchPerimeter | null;
    perimeter_unavailable_reason?: "viewport_clipped";
    /** A HATCH lists its loops one after another. Draw each loop on its own: `vertices.slice(start, start + count)`. */
    vertices?: Pt[];
    /** HATCH only, present exactly when `vertices` is. `count` includes a repeated closing point.
     * `index` is the stored path number, as in `hatch.boundary_loops` of query({ include_points: true }).
     * In a HATCH cut by a viewport it is the position in this list. */
    loops?: HatchLoopRange[];
    /** Stands in for `vertices` and `loops` in a row above 512 points, where repeated closing points count.
     * A row without `vertices` and `vertices_omitted` has no points. */
    vertices_omitted?: VerticesOmitted;
    hatch?: HatchInfo; text?: string; height?: number; rotation?: number; block_name?: string; scale?: Pt; measurement?: number;
  }
  /** One row per placement in the opened layout: its own top-level entity, or on a sheet a model entity
   * once per viewport that shows it (`viewport_space` set to e.g. `"Layout2:VP2"`).
   * `space` is `"model" | "paper"`, `active_layout` is the opened layout name, and `bbox` is in that
   * layout's coordinates. Note: negative PaperSpace `DIMLFAC` values are currently ignored upstream
   * (`resolve_dim_style_overrides_with_source` filters `dimlfac > 0`), defaulting to `1.0`. */
  interface DimInfo {
    handle: string; type: string; layer: string; space: "model" | "paper"; active_layout: string;
    viewport_space?: string; display_text: string; numeric_text: number | null;
    actual_measurement: number; is_overridden: boolean; mismatch_delta: number; bbox: [number, number, number, number];
  }
  /** Same placements as `DimInfo`; references nested in block definitions are not rows.
   * On viewport-projected rows (`viewport_space` set), `bbox` is in **paper** coordinates while
   * `x`, `y`, `scale`, and `rotation` remain in **model** coordinates. */
  interface InsertInfo {
    handle: string; block: string; layer: string; space: "model" | "paper"; active_layout: string;
    viewport_space?: string; x: number; y: number; scale: Pt; rotation: number;
    bbox: [number, number, number, number];
    /** Tag -> value; a repeated tag keeps its first ATTRIB. */
    attrs: Record<string, string>;
    /** Every ATTRIB in order, present only when a tag repeats in this INSERT. */
    attrib_entries?: { tag: string; value: string; handle_hex: string }[];
  }
  interface LoopInfo {
    index: number; layer: string; area: number; area_m2: number | null;
    perimeter: number; bbox: [number, number, number, number]; centroid: Pt; vertices: Pt[];
    /** Layout whose frame `bbox`, `centroid` and `vertices` are in. On `paper` layouts, one row is
     *  emitted per viewport showing the loop: `area` is restored to model units while `bbox`,
     *  `centroid` and `vertices` remain in paper coordinates. */
    active_layout: string; space: "model" | "paper";
  }
  interface DuplicateSegmentGroup { layer: string; p1: Pt; p2: Pt; length: number; count: number; handles: string[]; active_layout: string; space: "model" | "paper"; }
  /** Native ARC and polyline arc spans count with their analytic length and follow the same rules
   *  as straight spans: collinear deduplication, parallel pairing and cross-layer matching use exact
   *  circular geometry (foot inside the partner, separation in the band, tangents within the angle).
   *  Short arcs test their endpoint tangents against transverse same-layer lines and arcs. */
  interface SegmentRelationMetrics {
    raw_count: number; raw_len: number;
    /** Short-cap **candidates**: source (pre-`bbox`) length <= `max_cap_len`. A long segment the
     *  `bbox` cut short is never a candidate; it stays in `main_*`/`unique_*` (see `clip_short_*`). */
    short_cap_count: number; short_cap_len: number;
    /** Candidates whose both ends touch a transverse same-layer segment: genuine closing caps. */
    short_cap_bridged_count: number; short_cap_bridged_len: number;
    /** Candidates with exactly one end on a transverse same-layer segment (ticks, stubs). */
    short_cap_dangling_count: number; short_cap_dangling_len: number;
    /** Free-standing short lines: neither end touches a transverse same-layer segment. */
    short_cap_isolated_count: number; short_cap_isolated_len: number;
    /** Segments the `bbox` trimmed: length kept inside and their native length before clipping. */
    clipped_count: number; clipped_len: number; clipped_src_len: number;
    /** Long segments left `<= max_cap_len` only by `bbox` clipping (kept in `main_*`/`unique_*`). */
    clip_short_count: number; clip_short_len: number;
    main_count: number; main_len: number; unique_count: number; unique_len: number;
    collinear_dup_len: number; paired_face_len: number; paired_centerline_approx_len: number;
    unpaired_len: number; against_matched_len: number; against_unmatched_len: number;
    /** Unique length on non-circular (affinely distorted) arcs: deduplicated against the same
     *  support only, never paired or matched, so it is also part of `unpaired_len`. */
    affine_arc_len: number;
  }
  interface SegmentRelationsOpts {
    layer?: string | string[]; layers?: string | string[];
    against_layer?: string | string[]; against_layers?: string | string[];
    bbox?: BBox4 | string; parallel_gap?: [number, number];
    max_cap_len?: number; collinear_tol?: number; angle_tol_deg?: number;
    against_max_gap?: number; same_layer_only?: boolean; include_hidden?: boolean;
    /** Layout to measure; overrides `cad.open`'s (`null` counts as unset; non-string throws `InvalidArgs`). `auto` picks it as `measure` does (Model unless empty); `bbox` is in its frame. */
    layout?: string;
  }
  interface SegmentRelationsResult extends SegmentRelationMetrics {
    parallel_gap_applied: [number, number] | null;
    max_cap_len: number;
    collinear_tol: number;
    against_max_gap: number;
    by_layer: Record<string, SegmentRelationMetrics>;
    /** Layout measured, chosen as `measure` chooses it. */
    active_layout: string;
    layout_selection_reason: string;
    active_layout_per_tilemode: string | null;
    /** `paper`: `segmentRelations()` returns paper-projected lengths, each at its viewport's own scale. */
    space: "model" | "paper";
  }
  interface ViewportInfo {
    layout: string; handle: string; id: number; scale_ratio: string; lambda: number;
    twist_deg: number; non_plan: boolean; perspective: boolean;
    paper_bbox: BBox4; clip_model_polygon: Pt[]; clip_model_bbox: BBox4 | null;
    frozen_layers_in_vp: string[];
  }

  interface DocPageOptions {
    /** Skip this many matching rows after filtering (default 0). */
    offset?: number;
    /** Maximum rows to return (default 100000). Use 0 for all remaining rows. */
    limit?: number;
  }
  interface DrawingDoc {
    readonly path: string;
    readonly layout: string;
    summary(opts?: { include_frames?: boolean }): DocSummary;
    hiddenLayers(): HiddenLayerSummary;
    snapshotVersion(): string;
    /** Expanded scene order by anchor (y descending, x ascending, handle). Use expand_blocks: false for rawEntities behavior.
     * include_points: true returns every vertex of rows that would have `vertices_omitted`. It cannot be combined with
     * expand_blocks: false. On large drawings filter by type, layer or bbox, or page with offset and limit. */
    entities(opts?: DocPageOptions & { type?: string | string[]; layer?: string | string[]; block?: string; bbox?: number[] | string; text?: string; regex?: boolean; include_hidden?: boolean; include_occluded?: boolean; expand_blocks?: boolean; include_points?: boolean }): EntityInfo[];
    lineage(opts: { id: string } | { handle: string }): (EntityLineage & { children: string[] }) | null;
    /** Top-level entities in drawing order, counting each INSERT once. */
    rawEntities(opts?: DocPageOptions & { lineage?: boolean; type?: string | string[]; layer?: string | string[]; block?: string; include_hidden?: boolean }): RawEntityInfo[];
    /** Same anchor order as entities({ type: "ANY_TEXT" }). */
    texts(opts?: DocPageOptions & { layer?: string | string[]; regex?: string; bbox?: number[] | string; include_hidden?: boolean; include_occluded?: boolean }): Array<{ handle: string; type: string; layer: string; layer_hidden: boolean; layer_frozen: boolean; text: string; x: number; y: number; height: number; rotation: number; bbox: number[] }>;
    dimensions(opts?: { layer?: string | string[]; include_hidden?: boolean }): DimInfo[];
    inserts(opts?: { block?: string; layer?: string | string[]; include_hidden?: boolean }): InsertInfo[];
    /** Every method below takes its own `layout` (`null` counts as unset; non-string throws `InvalidArgs`).
     *  Without one, `loops` and `pointInLoop` read `cad.open`'s view: the frame `summary`, `texts`, `entities`,
     *  `dimensions` and the `bbox` of `inserts` are in, so a point or bbox read off those goes straight in
     *  (an insert's `x`/`y` is its stored insertion point, not a sheet point). `segments`, `duplicateSegments`
     *  and `segmentRelations` measure the layout `measure` would, where `auto` means Model unless Model is
     *  empty. Every object result, and every row of an array result, names its layout (`active_layout`,
     *  `space`); on `paper`, `loops()` keeps `area` in model units while `bbox`/`centroid`/`vertices` stay in
     *  paper coordinates, and `segmentRelations()` returns paper-projected lengths. */
    loops(opts?: { layer?: string | string[]; bbox?: number[] | string; layout?: string }): LoopInfo[];
    pointInLoop(x: number, y: number, opts?: { layer?: string | string[]; layout?: string }): { inside: boolean; loop_index: number | null; area: number | null; active_layout: string; layout_selection_reason: string; active_layout_per_tilemode: string | null; space: "model" | "paper" };
    segments(opts?: { layer?: string | string[]; include_hidden?: boolean; layout?: string }): Array<{ handle: string; layer: string; x1: number; y1: number; x2: number; y2: number; length: number; active_layout: string; space: "model" | "paper" }>;
    duplicateSegments(opts?: { layer?: string | string[]; tol?: number; layout?: string }): DuplicateSegmentGroup[];
    /** Pure-geometric separation of short caps, collinear overlaps, parallel-paired bands, and cross-layer overlaps (no domain constants). */
    segmentRelations(opts?: SegmentRelationsOpts): SegmentRelationsResult;
    /** Fast PaperSpace viewport clip polygons (`clip_model_bbox`), scale ratios, and `frozen_layers_in_vp` (pass `{ layout: 'all' }` across all sheets). */
    viewports(opts?: { layout?: string }): ViewportInfo[];
    decompile(opts?: { include_hidden?: boolean; include_hidden_layers?: boolean; include_entities?: boolean; include_code?: boolean }): { snapshot_version: string; layout: string; units: string; layers: any[]; blocks: any[]; entities: any[]; code: string; structure: Record<string, any>; loss_report: { lossy: boolean; replayable: boolean; emitted_entity_count: number; emitted_block_count: number; skipped_count: number; skipped_by_type: Record<string, number> } };
    /** Lift drawing entities into a live parametric ConstructionIR dependency graph. */
    decompileIR(opts?: { include_hidden?: boolean }): ConstructionIR;
    beginEdit(): EditTransaction;
    inspect(opts?: Opts): Result;
    /** source accepts a lineage ID or source_ref for one entity, or a hex handle to list instances. */
    query(opts?: Opts): Result;
    /** source accepts a lineage ID or source_ref to measure one entity. */
    /** With rooms:true returns room candidates, evidence and schedule comparisons. See cad.measure. */
    measure(opts?: Opts): Result;
    /** Health findings live under `health.finding_count` / `health.findings` and `dim_anomalies_total` (not top-level `finding_count`). */
    audit(opts?: Opts): Result;
    /** source accepts a lineage ID or source_ref to highlight one entity in a PNG. */
    render(out: string, opts?: Opts): Result;
    /** A PDF that decoded to nothing throws EMPTY_DRAWING unless allowEmptyPage is true. */
    saveAs(out: string, opts?: { allowPartialHybrid?: boolean; allowEmptyPage?: boolean; reencode?: true }): Result;
    annotate(out: string, notes: object[], opts?: Opts): Result;
    close(): Result;
    dispose(): Result;
  }

  type DwgFormatVersion = "AC1021" | "AC1024" | "AC1027" | "AC1032" | "2007" | "2010" | "2013" | "2018" | "R2007" | "R2010" | "R2013" | "R2018";
  type EntityColor = number | "ByLayer" | "ByBlock" | { rgb: [number, number, number] };
  /** `linetype_scale`: the object's own linetype scale (DXF 48, > 0, default 1). */
  interface CommonOpts { layer?: string; color?: EntityColor; linetype?: string; lineweight?: number | string; transparency?: number | string; linetype_scale?: number; id?: string; }

  /**
   * Objects are checked in groups of 2048 and in `save()`. A draw call can therefore throw because of an earlier object.
   * Its own object is then already queued, so do not repeat the call.
   */
  class Drawing {
    constructor(opts?: { units?: string; version?: DwgFormatVersion | string; dwg_version?: DwgFormatVersion | string; max_entities?: number; max_geometry_budget?: number; font_file?: string; bigfont_file?: string; dimension_height?: number; point_display_mode?: number; point_display_size?: number; wipeout_frame?: number });
    layer(name: string, opts?: { color?: number; rgb?: [number, number, number]; linetype?: string; lineweight?: number | string; transparency?: number | string; plot?: boolean }): this;
    linetype(name: string, pattern: number[], opts?: { description?: string }): this;
    /** Default `decimals` is `3`; pass `decimals: 0` for integer annotations. Supports `based_on` inheritance when enabled. */
    dimStyle(name: string, opts: { based_on?: string; scale?: number; text_height?: number; arrow_size?: number; arrow_type?: string; extension_offset?: number; extension_length?: number; text_gap?: number; decimals?: number }): this;
    textStyle(name: string, opts?: { font_file?: string; bigfont_file?: string; big_font_file?: string; width_factor?: number }): this;
    layout(name: string, paperMm: Pt, viewports: Array<{ locked?: boolean; center: Pt; size: Pt; view_center: Pt; view_height?: number; scale?: number }>, opts?: { plot_lineweights?: boolean; plot_scale?: string; plot_style?: string; plot_offset_mm?: Pt }): this;
    line(x1: number | PtLike, y1: number | PtLike, x2?: number | CommonOpts, y2?: number, opts?: CommonOpts): this;
    circle(cx: number | PtLike, cy: number, r?: number | CommonOpts, opts?: CommonOpts): this;
    arc(cx: number | PtLike, cy: number, r: number, startDeg: number, endDeg?: number | CommonOpts, opts?: CommonOpts): this;
    /** Numeric overload: `rx` and `ry` are both semi-axis radii in drawing units (NOT a ratio). For `color`, use ACI `1..255`, `"ByLayer"`, `"ByBlock"`, or `{ rgb: [r, g, b] }` (never bare `[r, g, b]`). */
    ellipse(center: PtLike, rx: number, ry: number, opts?: CommonOpts & { rotationDeg?: number; rotation_deg?: number; startAngleDeg?: number; endAngleDeg?: number; start_angle_deg?: number; end_angle_deg?: number; startParamRad?: number; endParamRad?: number; start_parameter?: number; end_parameter?: number }): this;
    /** Vector overload: `majorAxis` is `[mx, my]` and `ratio` is minor/major in `(0, 1]` (e.g. `d.ellipse([0, 0], [260, 0], 0.65)`). */
    ellipse(center: PtLike, majorAxis: Pt, ratio: number, opts?: CommonOpts & { rotationDeg?: number; rotation_deg?: number; startAngleDeg?: number; endAngleDeg?: number; start_angle_deg?: number; end_angle_deg?: number; startParamRad?: number; endParamRad?: number; start_parameter?: number; end_parameter?: number }): this;
    spline(points: PtLike[], opts?: CommonOpts & { mode?: "fit" | "control"; degree?: number; knots?: number[]; weights?: number[]; startTangent?: Pt; endTangent?: Pt; parameterization?: "chord" | "centripetal" | "sqrt" | "uniform"; closed?: boolean; periodic?: boolean }): this;
    splineFit(fitPoints: PtLike[], opts?: CommonOpts & { startTangent?: Pt; endTangent?: Pt; parameterization?: "chord" | "centripetal" | "sqrt" | "uniform"; closed?: boolean }): this;
    splineControl(controlPoints: PtLike[], opts?: CommonOpts & { degree?: number; knots?: number[]; weights?: number[]; closed?: boolean; periodic?: boolean }): this;
    hatch(boundary: Pt[] | Path | EntityRef | { refs: Array<EntityRef | string>; holeRefs?: Array<EntityRef | string>; hole_refs?: Array<EntityRef | string> } | { points: Pt[]; bulges?: number[]; holes?: Pt[][]; hole_bulges?: number[][] } | { edges: object[]; hole_edges?: object[][] } | BooleanPolygon | BooleanPolygonsResult | OffsetPolygonResult, opts?: CommonOpts & { associative?: boolean; holeRefs?: Array<EntityRef | string>; hole_refs?: Array<EntityRef | string>; holes?: Pt[][]; bulges?: number[]; hole_bulges?: number[][]; holeBulges?: number[][]; hole_edges?: object[][]; holeEdges?: object[][]; pattern?: string; scale?: number; pattern_scale?: number; angleDeg?: number; pattern_angle?: number; origin?: Pt; style?: "normal" | "outer" | "ignore"; double?: boolean; customLines?: object[]; pattern_lines?: object[]; gradient?: { name: string; angle_deg?: number; shift?: number; colors: Array<{ pos: number; aci: number } | { pos: number; rgb: [number, number, number] }> } }): this;
    stroke(path: Path, opts?: CommonOpts): this;
    rect(x: number, y: number, w: number, h: number, opts?: CommonOpts): this;
    centeredRect(cx: number, cy: number, w: number, h: number, opts?: CommonOpts): this;
    offsetRect(x: number, y: number, w: number, h: number, delta: number, opts?: CommonOpts): this;
    /** `width`: constant segment width; `widths`: `[start, end]` width of the segment leaving each point (one pair per point). Use one or the other. */
    polyline(points: PtLike[], opts?: CommonOpts & { closed?: boolean; bulges?: number[]; width?: number; widths?: [number, number][] }): this;
    offsetPolyline(points: Pt[], delta: number, opts?: OffsetPolygonOpts): this;
    /** Native i_overlay 9.4 polygon offset (or cavalier_contours when closed=false); draws contours unless opts.draw === false. */
    offsetPolygon(points: Pt[], delta: number, opts?: OffsetPolygonOpts): OffsetPolygonResult;
    /** Native i_overlay 9.4 polygon Boolean op; draws resulting rings when opts.draw === true or opts.layer is provided. */
    booleanPolygons(op: BooleanOp, subject: PolygonInput, clip: PolygonInput, opts?: CommonOpts & { draw?: boolean }): BooleanPolygonsResult;
    /** Two-stage pure-Rust 2D non-overlapping label layout (interior rstar+SA or boundary Bekos+PAVA) with optional auto-drawing. */
    autoLayoutLabels(labels: LabelLayoutInput[], opts?: LabelLayoutOpts): LabelLayoutResult;
    point(x: number | PtLike, y?: number | CommonOpts, opts?: CommonOpts): this;
    wipeout(points: PtLike[], opts?: CommonOpts & { show_frame?: boolean }): this;
    attdef(tag: string, x: number | PtLike, y?: number | CommonOpts, opts?: CommonOpts & { height?: number; default?: string; prompt?: string; rotation_deg?: number; rotation?: number; invisible?: boolean; style?: string }): this;
    text(x: number | PtLike, y: number | string, value?: string | (CommonOpts & { height?: number; rotation?: number; rotation_deg?: number; justify?: string; align?: string; style?: string; width_factor?: number; oblique_deg?: number; backward?: boolean; upside_down?: boolean }), opts?: CommonOpts & { height?: number; rotation?: number; rotation_deg?: number; justify?: string; align?: string; style?: string; width_factor?: number; oblique_deg?: number; backward?: boolean; upside_down?: boolean }): this;
    mtext(x: number | PtLike, y: number | string, value?: string | (CommonOpts & { height?: number; width?: number; rotation?: number; rotation_deg?: number; style?: string; attach?: "top_left" | "top_center" | "top_right" | "middle_left" | "middle_center" | "middle_right" | "bottom_left" | "bottom_center" | "bottom_right"; line_spacing?: number }), opts?: CommonOpts & { height?: number; width?: number; rotation?: number; rotation_deg?: number; style?: string; attach?: "top_left" | "top_center" | "top_right" | "middle_left" | "middle_center" | "middle_right" | "bottom_left" | "bottom_center" | "bottom_right"; line_spacing?: number }): this;
    leader(points: PtLike[], opts?: CommonOpts & { style?: string; arrow?: boolean }): this;
    multileader(points: PtLike[], at: PtLike, value: string, opts?: CommonOpts & { height?: number; arrow_size?: number }): this;
    table(at: PtLike, cells: string[][], opts: CommonOpts & ({ row_height: number; row_heights?: never } | { row_heights: number[]; row_height?: never }) & { column_width?: number; column_widths?: number[]; text_height?: number; style?: string }): this;
    linearDim(p1: PtLike | number, p2: PtLike | number, optsOrX2?: (CommonOpts & { offset?: number; text?: string; text_override?: string; axis?: "x" | "y"; mode?: string; style?: string; dim_line_point?: PtLike; jog_at?: PtLike }) | number, y2?: number, opts?: CommonOpts & { offset?: number; text?: string; text_override?: string; axis?: "x" | "y"; mode?: string; style?: string; dim_line_point?: PtLike; jog_at?: PtLike }): this;
    alignedDim(p1: PtLike, p2?: PtLike, opts?: CommonOpts & { of?: TargetRef; offset?: number; dim_line_point?: PtLike; jog_at?: PtLike; text?: string; text_override?: string; style?: string }): this;
    radialDim(targetOrCenter: TargetRef | PtLike, optsOrRim?: (CommonOpts & { parameter?: number; offset?: number; text?: string; text_override?: string; style?: string }) | PtLike, opts?: CommonOpts & { parameter?: number; offset?: number; text?: string; text_override?: string; style?: string }): this;
    diameterDim(targetOrCenter: TargetRef | PtLike, optsOrRim?: (CommonOpts & { parameter?: number; offset?: number; text?: string; text_override?: string; style?: string }) | PtLike, opts?: CommonOpts & { parameter?: number; offset?: number; text?: string; text_override?: string; style?: string }): this;
    angularDim(vertex: PtLike, p1: PtLike, p2: PtLike, opts?: CommonOpts & { offset?: number; text?: string; text_override?: string; style?: string }): this;
    /** Ordinate (X or Y) dimension from `datum` (default [0, 0]); `leaderEnd` must run along y for axis "x". */
    ordinateDim(feature: PtLike, leaderEnd: PtLike, opts: CommonOpts & { axis: "x" | "y"; datum?: PtLike; text?: string; text_override?: string; style?: string }): this;
    /** Arc length, counter-clockwise from `from` to the angle of `to`; `offset` moves the dimension arc outward. */
    arcLengthDim(targetOrCenter: TargetRef | PtLike, optsOrFrom: (CommonOpts & { offset: number; text?: string; text_override?: string; style?: string }) | PtLike, to?: PtLike, opts?: CommonOpts & { offset: number; text?: string; text_override?: string; style?: string }): this;
    /** Radius shown from `center_override`; the value is the true radius. jog_angle_deg is 5..90 (default DIMJOGANG). */
    joggedRadiusDim(targetOrCenter: TargetRef | PtLike, optsOrRim: (CommonOpts & { center_override: PtLike; jog_at?: PtLike; jog_angle_deg?: number; parameter?: number; text?: string; text_override?: string; style?: string }) | PtLike, opts?: CommonOpts & { center_override: PtLike; jog_at?: PtLike; jog_angle_deg?: number; text?: string; text_override?: string; style?: string }): this;
    /** DIMCENTER: plain lines. `size` is DIMCEN on the drawing (default from the style; half the text height in a new drawing or style); negative adds center lines and needs `radius`. Through `add({ type: "center_mark", ... })` the returned ref names every line (in `refs`) and `ref.part(n)` names line n. */
    centerMark(targetOrCenter: TargetRef | PtLike, opts?: CommonOpts & { radius?: number; size?: number; style?: string }): this;
    block(name: string, builder: ((b: Drawing) => void) | object[], opts?: { base_point?: Pt }): this;
    insert(blockName: string, x: number | PtLike, y?: number | (CommonOpts & { scale?: number; scale_x?: number; scale_y?: number; rotation?: number; rotation_deg?: number; attrs?: Record<string, string>; attributes?: Record<string, string> }), opts?: CommonOpts & { scale?: number; scale_x?: number; scale_y?: number; rotation?: number; rotation_deg?: number; attrs?: Record<string, string>; attributes?: Record<string, string> }): this;
    add(specEntity: object): EntityRef;
    addLine(x1: number | PtLike, y1: number | PtLike, x2?: number | CommonOpts, y2?: number, opts?: CommonOpts): EntityRef;
    addCircle(cx: number | PtLike, cy: number, r?: number | CommonOpts, opts?: CommonOpts): EntityRef;
    addArc(cx: number | PtLike, cy: number, r: number, startDeg: number, endDeg?: number | CommonOpts, opts?: CommonOpts): EntityRef;
    addPolyline(points: PtLike[], opts?: CommonOpts & { closed?: boolean; bulges?: number[] }): EntityRef;
    addRect(x: number, y: number, w: number, h: number, opts?: CommonOpts): EntityRef;
    addPoint(x: number | PtLike, y?: number | CommonOpts, opts?: CommonOpts): EntityRef;
    addText(x: number | PtLike, y: number | string, value?: string | CommonOpts, opts?: CommonOpts & { height?: number; rotation?: number; rotation_deg?: number; justify?: string; align?: string; style?: string; width_factor?: number; oblique_deg?: number; backward?: boolean; upside_down?: boolean }): EntityRef;
    addMtext(x: number | PtLike, y: number | string, value?: string | CommonOpts, opts?: CommonOpts & { height?: number; width?: number; rotation?: number; rotation_deg?: number; style?: string; attach?: "top_left" | "top_center" | "top_right" | "middle_left" | "middle_center" | "middle_right" | "bottom_left" | "bottom_center" | "bottom_right"; line_spacing?: number }): EntityRef;
    addInsert(blockName: string, x: number | PtLike, y?: number | CommonOpts, opts?: CommonOpts & { scale?: number; scale_x?: number; scale_y?: number; rotation?: number; rotation_deg?: number; attrs?: Record<string, string>; attributes?: Record<string, string> }): EntityRef;
    /** LINE or ARC with LINE or ARC: both stay and a tangent ARC joins them (`layer` names its layer). LINE with the end
     * segment of an open LWPOLYLINE: the polyline takes the LINE in, on `layer` if the two layers differ. */
    fillet(a: TargetRef, b: TargetRef, radius: number, opts?: { picks?: [Pt, Pt]; layer?: string; id?: string }): this;
    /** Corners of one LWPOLYLINE: the one between two picked neighbouring segments, or `all`. */
    fillet(target: TargetRef, radius: number, opts?: { picks?: [Pt, Pt]; all?: boolean; id?: string }): this;
    /** LINE with LINE or with the end segment of an open LWPOLYLINE. `distance` is for `a`, `distance2` for `b`. */
    chamfer(a: TargetRef, b: TargetRef, distance: number, opts?: { distance2?: number; picks?: [Pt, Pt]; layer?: string; id?: string }): this;
    chamfer(target: TargetRef, distance: number, opts?: { distance2?: number; picks?: [Pt, Pt]; all?: boolean; id?: string }): this;
    offset(target: TargetRef, distance: number, side: string, opts?: { id?: string }): this;
    trim(target: TargetRef, against: TargetRef | TargetRef[], pick: Pt, opts?: { id?: string }): this;
    extend(target: TargetRef, to: TargetRef, opts?: { end?: "start" | "end"; id?: string }): this;
    breakAt(target: TargetRef, at: Pt, opts?: { to?: Pt; id?: string }): this;
    mirror(targets: TargetRef | TargetRef[], axis: [Pt, Pt], opts?: { keep_source?: boolean; id?: string }): this;
    array(target: TargetRef, rows: number, cols: number, spacing: Pt, opts?: { id?: string }): this;
    join(targets: TargetRef | TargetRef[], opts?: { tolerance?: number; result?: "line"; id?: string }): this;
    polarArray(count: number, radius: number, cb?: (i: number, x: number, y: number, angleDeg: number) => void, opts?: { center?: Pt; startDeg?: number; stepDeg?: number }): Array<{ index: number; x: number; y: number; angleDeg: number }>;
    axisGrid(opts: { xSpans: number[]; ySpans: number[]; origin?: Pt; overhang?: number }): { xs: number[]; ys: number[]; intersections: Pt[]; spansX: number[]; spansY: number[]; drawAxes(doc: Drawing, opts?: Opts): void; drawDimensions(doc: Drawing, opts?: Opts): void };
    raw(specEntity: object): this;
    /**
     * The drawing as a JSON spec for `cad.create()`. Call it before the first `save()`; after that it throws `COACH_SPEC_SAVED`.
     * It throws `COACH_SPEC_STREAMED` when content already moved to the native session: at 2048 queued entities, in
     * `autoLayoutLabels()`, or in a `save()` that failed for another reason than its path. A closed drawing throws
     * `COACH_DRAWING_CLOSED`, a released one `COACH_DRAWING_RELEASED`.
     */
    toSpec(): object;
    /**
     * Writes the whole drawing to a new file. Draw more and save again, or save the same drawing as DXF and as DWG.
     * Existing files are never overwritten: `HOST_ERROR: InvalidArgs: output already exists`.
     *
     * A failed save keeps the content. Correct the path or the version, or add what was missing (a linetype, a style, the
     * block of an insert, an object that an operation names), and call `save()` again on the same object. An object, block,
     * style or operation that is itself invalid cannot be removed or replaced: close the drawing and draw it again. The same
     * applies to a block that inserts a block defined after it, and to a style based on a style defined after it.
     *
     * Saved drawings stay open. The oldest ones without new changes are released when another drawing opens while 8 are
     * open, or when all drawings on which `save()` was called hold more than 500000 objects together. Their files stay;
     * later calls throw `COACH_DRAWING_RELEASED`. Two cases end the script with `HEAP_LIMIT_EXCEEDED`, which `catch` cannot
     * stop: a 9th open drawing without any `save()` (a drawing opens at 2048 objects), and more than 500000 objects in
     * drawings with a failed save or with new changes. Use `close()` for drawings that you do not need.
     */
    save(outPath: string, opts?: { version?: DwgFormatVersion | string; dwg_version?: DwgFormatVersion | string; include_entities?: boolean; include_changes?: boolean }): Result;
    /** Ends this drawing and frees its memory. Later calls throw `COACH_DRAWING_CLOSED`. */
    close(): Result;
    dispose(): Result;
  }

  class EditTransaction {
    layer(name: string, opts?: { color?: number; rgb?: [number, number, number]; linetype?: string; lineweight?: number | string; transparency?: number | string; plot?: boolean }): this;
    textStyle(name: string, opts?: { font_file?: string; bigfont_file?: string; big_font_file?: string; width_factor?: number }): this;
    block(name: string, builder: ((b: Drawing) => void) | object[], opts?: { base_point?: Pt }): this;
    /** `layout` in the spec names an existing sheet. Without it the object goes to Model. */
    add(entitySpec: object): this;
    line(x1: number | PtLike, y1: number | PtLike, x2?: number | Opts, y2?: number, opts?: Opts): this;
    circle(cx: number | PtLike, cy: number, r?: number | Opts, opts?: Opts): this;
    arc(cx: number | PtLike, cy: number, r: number, startDeg: number, endDeg?: number | Opts, opts?: Opts): this;
    /** Numeric overload: `rx` and `ry` are both semi-axis radii in drawing units (NOT a ratio). */
    ellipse(center: PtLike, rx: number, ry: number, opts?: Opts): this;
    /** Vector overload: `majorAxis` is `[mx, my]` and `ratio` is minor/major in `(0, 1]`. */
    ellipse(center: PtLike, majorAxis: Pt, ratio: number, opts?: Opts): this;
    spline(points: PtLike[], opts?: Opts): this;
    splineFit(fitPoints: PtLike[], opts?: Opts): this;
    splineControl(controlPoints: PtLike[], opts?: Opts): this;
    hatch(boundary: Pt[] | Path | object, opts?: Opts): this;
    stroke(path: Path, opts?: Opts): this;
    rect(x: number, y: number, w: number, h: number, opts?: Opts): this;
    polyline(points: PtLike[], opts?: { closed?: boolean; bulges?: number[]; width?: number; widths?: [number, number][]; layer?: string; color?: number }): this;
    point(x: number | PtLike, y?: number | Opts, opts?: Opts): this;
    wipeout(points: PtLike[], opts?: { show_frame?: boolean; layer?: string; color?: number }): this;
    text(x: number | PtLike, y: number | string, value?: string | Opts, opts?: { height?: number; rotation?: number; rotation_deg?: number; layer?: string; justify?: string; align?: string; style?: string; width_factor?: number; oblique_deg?: number; backward?: boolean; upside_down?: boolean }): this;
    mtext(x: number | PtLike, y: number | string, value?: string | Opts, opts?: { height?: number; width?: number; rotation?: number; rotation_deg?: number; layer?: string; style?: string; attach?: "top_left" | "top_center" | "top_right" | "middle_left" | "middle_center" | "middle_right" | "bottom_left" | "bottom_center" | "bottom_right"; line_spacing?: number }): this;
    leader(points: PtLike[], opts?: { style?: string; arrow?: boolean; layer?: string; color?: number }): this;
    multileader(points: PtLike[], at: PtLike, value: string, opts?: { height?: number; arrow_size?: number; layer?: string; color?: number }): this;
    table(at: PtLike, cells: string[][], opts: ({ row_height: number; row_heights?: never } | { row_heights: number[]; row_height?: never }) & { column_width?: number; column_widths?: number[]; text_height?: number; style?: string; layer?: string; color?: number }): this;
    linearDim(p1: PtLike | number, p2: PtLike | number, optsOrX2?: (CommonOpts & { offset?: number; text?: string; text_override?: string; axis?: "x" | "y"; mode?: string; style?: string; dim_line_point?: PtLike; jog_at?: PtLike }) | number, y2?: number, opts?: CommonOpts & { offset?: number; text?: string; text_override?: string; axis?: "x" | "y"; mode?: string; style?: string; dim_line_point?: PtLike; jog_at?: PtLike }): this;
    alignedDim(p1: PtLike, p2?: PtLike, opts?: { of?: TargetRef; offset?: number; dim_line_point?: PtLike; jog_at?: PtLike; text?: string; text_override?: string; style?: string; layer?: string }): this;
    radialDim(targetOrCenter: TargetRef | PtLike, optsOrRim?: Opts | PtLike, opts?: Opts): this;
    diameterDim(targetOrCenter: TargetRef | PtLike, optsOrRim?: Opts | PtLike, opts?: Opts): this;
    angularDim(vertex: PtLike, p1: PtLike, p2: PtLike, opts?: { offset?: number; text?: string; text_override?: string; style?: string; layer?: string }): this;
    /** Ordinate (X or Y) dimension from `datum` (default [0, 0]); `leaderEnd` must run along y for axis "x". */
    ordinateDim(feature: PtLike, leaderEnd: PtLike, opts: Opts & { axis: "x" | "y"; datum?: PtLike; text?: string; text_override?: string; style?: string }): this;
    /** Arc length, counter-clockwise from `from` to the angle of `to`; `offset` moves the dimension arc outward. */
    arcLengthDim(targetOrCenter: TargetRef | PtLike, optsOrFrom: (Opts & { offset: number; text?: string; text_override?: string; style?: string }) | PtLike, to?: PtLike, opts?: Opts & { offset: number; text?: string; text_override?: string; style?: string }): this;
    /** Radius shown from `center_override`; the value is the true radius. jog_angle_deg is 5..90 (default DIMJOGANG). */
    joggedRadiusDim(targetOrCenter: TargetRef | PtLike, optsOrRim: (Opts & { center_override: PtLike; jog_at?: PtLike; jog_angle_deg?: number; parameter?: number; text?: string; text_override?: string; style?: string }) | PtLike, opts?: Opts & { center_override: PtLike; jog_at?: PtLike; jog_angle_deg?: number; text?: string; text_override?: string; style?: string }): this;
    /** DIMCENTER: plain lines. `size` is DIMCEN on the drawing (default from the style; half the text height in a new drawing or style); negative adds center lines and needs `radius`. Through `add({ type: "center_mark", ... })` the returned ref names every line (in `refs`) and `ref.part(n)` names line n. */
    centerMark(targetOrCenter: TargetRef | PtLike, opts?: Opts & { radius?: number; size?: number; style?: string }): this;
    insert(blockName: string, x: number | PtLike, y?: number | Opts, opts?: { layer?: string; scale?: number; scale_x?: number; scale_y?: number; rotation?: number; attrs?: Record<string, string> }): this;
    addLine(x1: number | PtLike, y1: number | PtLike, x2?: number | Opts, y2?: number, opts?: Opts): EntityRef;
    addCircle(cx: number | PtLike, cy: number, r?: number | Opts, opts?: Opts): EntityRef;
    addArc(cx: number | PtLike, cy: number, r: number, startDeg: number, endDeg?: number | Opts, opts?: Opts): EntityRef;
    addPolyline(points: PtLike[], opts?: Opts): EntityRef;
    addRect(x: number, y: number, w: number, h: number, opts?: Opts): EntityRef;
    addPoint(x: number | PtLike, y?: number | Opts, opts?: Opts): EntityRef;
    addText(x: number | PtLike, y: number | string, value?: string | Opts, opts?: Opts): EntityRef;
    addMtext(x: number | PtLike, y: number | string, value?: string | Opts, opts?: Opts): EntityRef;
    addInsert(blockName: string, x: number | PtLike, y?: number | Opts, opts?: Opts): EntityRef;
    /** LINE or ARC with LINE or ARC: both stay and a tangent ARC joins them (`layer` names its layer). LINE with the end
     * segment of an open LWPOLYLINE: the polyline takes the LINE in, on `layer` if the two layers differ. */
    fillet(a: TargetRef, b: TargetRef, radius: number, opts?: { picks?: [Pt, Pt]; layer?: string; id?: string }): this;
    /** Corners of one LWPOLYLINE: the one between two picked neighbouring segments, or `all`. */
    fillet(target: TargetRef, radius: number, opts?: { picks?: [Pt, Pt]; all?: boolean; id?: string }): this;
    /** LINE with LINE or with the end segment of an open LWPOLYLINE. `distance` is for `a`, `distance2` for `b`. */
    chamfer(a: TargetRef, b: TargetRef, distance: number, opts?: { distance2?: number; picks?: [Pt, Pt]; layer?: string; id?: string }): this;
    chamfer(target: TargetRef, distance: number, opts?: { distance2?: number; picks?: [Pt, Pt]; all?: boolean; id?: string }): this;
    offset(target: TargetRef, distance: number, side: string, opts?: { id?: string }): this;
    trim(target: TargetRef, against: TargetRef | TargetRef[], pick: Pt, opts?: { id?: string }): this;
    extend(target: TargetRef, to: TargetRef, opts?: { end?: "start" | "end"; id?: string }): this;
    breakAt(target: TargetRef, at: Pt, opts?: { to?: Pt; id?: string }): this;
    mirror(targets: TargetRef | TargetRef[], axis: [Pt, Pt], opts?: { keep_source?: boolean; id?: string }): this;
    array(target: TargetRef, rows: number, cols: number, spacing: Pt, opts?: { id?: string }): this;
    join(targets: TargetRef | TargetRef[], opts?: { tolerance?: number; result?: "line"; id?: string }): this;
    move(targets: TargetRef | TargetRef[], dx: number, dy: number, options?: { on_association: "reject" | "detach" }): this;
    rotate(targets: TargetRef | TargetRef[], cx: number, cy: number, angleDeg: number): this;
    scale(targets: TargetRef | TargetRef[], cx: number, cy: number, factor: number): this;
    /** Default reject. Explicit detach freezes a supported hatch or singly driven
     * dimension. Requires one delete in a strict DWG edit. */
    delete(targets: TargetRef | TargetRef[], options?: { on_association: "reject" | "detach" }): this;
    renameBlock(oldName: string, newName: string): this;
    blockify(name: string, targets: TargetRef | TargetRef[], opts?: { base_point?: Pt; layer?: string; id?: string }): this;
    replaceStrokesWithText(targets: TargetRef | TargetRef[], x: number | PtLike, y: number | string, value?: string | Opts, opts?: { height?: number; rotation?: number; layer?: string; justify?: string; style?: string }): this;
    /** A HATCH also takes `pattern`, `pattern_scale`, `pattern_angle`, `pattern_lines`, `gradient` and, for a new
     * boundary, `points`, `bulges`, `holes`, `hole_bulges`, `edges`, `hole_edges`. Values are final, not factors.
     * A polyline or a spline also takes `closed`, `reverse`; a polyline `constant_width`, `plinegen`,
     * `vertex_edits: {index, move?, insert?, remove?, bulge?, width?}[]`; a spline `fit_point_edits: {index, move?, insert?, remove?}[]`,
     * `control_point_edits: {index, move?, weight?}[]`, `fit_tolerance`. Numbers count from 0 in the order before the operation. */
    set(target: TargetRef, patch: Opts): this;
    setDynamicParams(target: TargetRef, params: Record<string, string | number | boolean>): this;
    protect(opts: { layers?: string[]; handles?: string[]; tol?: number }): this;
    canUndo(): boolean;
    canRedo(): boolean;
    historyDepth(): { undo: number; redo: number; ops: number };
    undo(): this;
    redo(): this;
    /** Commits the edit. Non-strict fallback is enabled by default (`allow_lossy: true`); pass `strict: true` or `allow_lossy: false` to enforce lossless refusal. */
    commit(outPath: string, opts?: { allow_lossy?: boolean; strict?: boolean; strict_lossless?: boolean; dry_run?: boolean; max_operations?: number; max_entities?: number; max_geometry_budget?: number; include_entities?: boolean; include_changes?: boolean }): Result;
  }

  interface HistoryEntry {
    rev: number;
    label: string;
    file: string;
    sha256: string;
    bytes: number;
    snapshot_version: string;
  }
  interface HistoryStatus {
    ok: true;
    cursor: number;
    total_revisions: number;
    can_undo: boolean;
    can_redo: boolean;
    undo_depth: number;
    redo_depth: number;
    current_rev: number;
    current_label: string;
    current_sha256: string;
    snapshot_version: string;
    entries: HistoryEntry[];
  }
  class EditHistory {
    readonly path: string;
    readonly journalDir?: string;
    status(): HistoryStatus;
    canUndo(): boolean;
    canRedo(): boolean;
    apply(editFn: (tx: EditTransaction, doc: DrawingDoc) => void, opts?: { allow_lossy?: boolean; max_operations?: number; max_entities?: number; max_geometry_budget?: number; include_entities?: boolean; include_changes?: boolean }): HistoryStatus & { edit: Result };
    apply(label: string, editFn: (tx: EditTransaction, doc: DrawingDoc) => void, opts?: { allow_lossy?: boolean; max_operations?: number; max_entities?: number; max_geometry_budget?: number; include_entities?: boolean; include_changes?: boolean }): HistoryStatus & { edit: Result };
    undo(): HistoryStatus;
    redo(): HistoryStatus;
  }

  interface SketchConstraintOpts { priority?: number; weight?: number; label?: string; }
  interface SolveSketchResult {
    ok: boolean; converged: boolean; iterations: number; priority_solved: number; error?: string;
    points: Record<string, Pt>;
    lines: Record<string, { p0: Pt; p1: Pt; length: number }>;
    circles: Record<string, { center: Pt; radius: number }>;
    arcs: Record<string, { center: Pt; start: Pt; end: Pt; radius: number; start_deg: number; end_deg: number }>;
    ellipses: Record<string, { center: Pt; major_axis: Pt; ratio: number }>;
    splines: Record<string, { control_points: Pt[]; degree: number; closed: boolean }>;
    primitives: Array<Record<string, any>>;
    dof: {
      status?: "fully_constrained" | "underconstrained" | "redundant" | "mixed_over_and_under" | "conflicting" | "failed" | "solved_no_dof_analysis";
      fully_constrained: boolean;
      analysis_skipped?: boolean;
      redundant_possible?: boolean;
      underconstrained_count: number; underconstrained_vars: string[];
      unsatisfied_constraints: Array<{ index: number; kind: string; label?: string }>;
      minimal_conflict_set?: Array<{ index: number; kind: string; label?: string }>;
      conflict_timed_out?: boolean;
      dm?: {
        rows: number; vars: number; matched: number;
        overconstrained_rows: number; overconstrained_vars: number;
        overconstrained_constraints: Array<{ index: number; kind: string; label?: string }>;
        underconstrained_rows: number; underconstrained_vars: number;
        underconstrained_var_names: string[];
        well_constrained_size: number; well_constrained_blocks: number; max_blt_block: number;
      };
      warnings: Array<{ index?: number; kind?: string; label?: string; message: string }>;
    };
  }
  class Sketch {
    constructor(opts?: { maxIterations?: number; tolerance?: number; stepTolerance?: number });
    point(id: string, x: number, y: number, opts?: { fixed?: boolean; fixedX?: boolean; fixedY?: boolean }): this;
    line(id: string, p0: string, p1: string, opts?: { layer?: string }): this;
    circle(id: string, center: string, radius: number, opts?: { fixedRadius?: boolean; layer?: string }): this;
    arc(id: string, center: string, start: string, end: string, opts?: { layer?: string }): this;
    fixed(point: string, xOrOpts?: number | (SketchConstraintOpts & { x?: number; y?: number }), y?: number, opts?: SketchConstraintOpts): this;
    coincident(p0: string, p1: string, opts?: SketchConstraintOpts): this;
    concentric(c0: string, c1: string, opts?: SketchConstraintOpts): this;
    distance(p0: string, p1: string, value: number, opts?: SketchConstraintOpts): this;
    horizontalDistance(p0: string, p1: string, value: number, opts?: SketchConstraintOpts): this;
    verticalDistance(p0: string, p1: string, value: number, opts?: SketchConstraintOpts): this;
    horizontal(line: string, opts?: SketchConstraintOpts): this;
    vertical(line: string, opts?: SketchConstraintOpts): this;
    parallel(line0: string, line1: string, opts?: SketchConstraintOpts): this;
    perpendicular(line0: string, line1: string, opts?: SketchConstraintOpts): this;
    angle(line0: string, line1: string, degrees: number, opts?: SketchConstraintOpts): this;
    pointsAngle(p0: string, p1: string, p2: string, degrees: number, opts?: SketchConstraintOpts): this;
    equalLength(line0: string, line1: string, opts?: SketchConstraintOpts): this;
    equalRadius(c0: string, c1: string, opts?: SketchConstraintOpts): this;
    radius(target: string, value: number, opts?: SketchConstraintOpts): this;
    midpoint(line: string, point: string, opts?: SketchConstraintOpts): this;
    pointLineDistance(point: string, line: string, value: number, opts?: SketchConstraintOpts): this;
    symmetric(axis: string, p0: string, p1: string, opts?: SketchConstraintOpts): this;
    tangent(line: string, circle: string, opts?: string | (SketchConstraintOpts & { side?: "auto" | "left" | "right" })): this;
    circleTangent(c0: string, c1: string, opts?: string | (SketchConstraintOpts & { side?: "auto" | "exterior" | "interior" })): this;
    pointOnArc(arc: string, point: string, opts?: SketchConstraintOpts): this;
    arcLength(arc: string, value: number, opts?: SketchConstraintOpts): this;
    arcAngle(arc: string, degrees: number, opts?: SketchConstraintOpts): this;
    toSpec(): object;
    solve(): SolveSketchResult;
    emitTo(doc: Drawing, opts?: { layer?: string; color?: number; linetype?: string; lineweight?: any }): Drawing;
  }

  interface IrNodeOpts { layer?: string; depends_on?: string[]; protected?: boolean; }
  interface IrPatchReport {
    revision: number; changed_roots: string[]; dirty_nodes: string[]; preserved_nodes: string[];
    total_entities: number; rolled_back: boolean; error: string | null;
  }
  class ConstructionIR {
    readonly units: string;
    constructor(opts?: { units?: string });
    param(name: string, value: number): this;
    params(obj: Record<string, number>): this;
    primitive(id: string, spec: object, opts?: IrNodeOpts): this;
    sketch(id: string, sketchOrSpec: Sketch | object, opts?: IrNodeOpts): this;
    polarPattern(id: string, spec: { source_node: string; count: number | string; radius: number | string; center?: [number | string, number | string]; startDeg?: number | string; stepDeg?: number | string; rotate?: boolean }, opts?: IrNodeOpts): this;
    linearPattern(id: string, spec: { source_node: string; countX: number | string; countY?: number | string; dx: number | string; dy?: number | string }, opts?: IrNodeOpts): this;
    assert(id: string, spec: { check: "min_clearance" | "max_bbox" | "param_range" | "non_empty" | "sketch_converged"; target?: string; targets?: string[]; param?: string; min?: number | string; max?: number | string; max_width?: number | string; max_height?: number | string }, opts?: IrNodeOpts): this;
    addNode(nodeSpec: object): IrPatchReport;
    removeNode(id: string, opts?: { allow_protected?: boolean }): IrPatchReport;
    evaluate(): IrPatchReport;
    patchParams(updates: Record<string, number>, opts?: { allow_protected?: boolean }): IrPatchReport;
    patchNode(id: string, nodeSpec: object, opts?: { allow_protected?: boolean }): IrPatchReport;
    inspect(): { revision: number; units: string; params: Record<string, number>; topo_order: string[]; node_count: number; feature_count: number; edge_count: number; edges: Array<{ from: string; to: string; kind: string }>; nodes_summary: any[]; total_entities: number; last_patch: IrPatchReport | null };
    toJSON(): object;
    flatten(): { units: string; layers: any[]; entities: any[] };
    compileTo(outputPath: string): Result;
    close(): Result;
    dispose(): Result;
  }

  class Path {
    constructor(startPt: PtLike);
    lineTo(pt: PtLike): this;
    bulgeTo(pt: PtLike, bulge: number): this;
    arcTo(center: PtLike, radius: number, startDeg: number, endDeg: number, ccw?: boolean): this;
    quadTo(ctrl: PtLike, endPt: PtLike): this;
    cubicTo(c1: PtLike, c2: PtLike, endPt: PtLike): this;
    close(): this;
    isClosed(): boolean;
    toEdges(): { edges: object[] };
    toBulgePolyline(opts: { maxError: number }): { points: Pt[]; bulges: number[]; closed: boolean };
    toPolygon(opts: { maxSagitta: number }): Pt[];
  }

  class CoachError extends Error { code: string; detail?: any; }

  /** `layout` / `auto_rotate` set the view every DrawingDoc method reads; inspect/query/measure/audit/render/annotate take their own `layout` / `no_rotate` to override it. */
  function open(path: string, opts?: { layout?: string; auto_rotate?: boolean; include_hidden?: boolean; include_hidden_layers?: boolean; max_file_bytes?: number }): DrawingDoc;
  function createHistory(targetPath: string, opts?: { journalDir?: string; reset?: boolean; label?: string }): EditHistory;
  function openHistory(targetPath: string, opts?: { journalDir?: string }): EditHistory;
  function solveSketch(spec: object): SolveSketchResult;
  function loadIR(json: object | string): ConstructionIR;
  /** Inspect a drawing file, `.dst` sheet set, or list `.dxf`/`.dwg` files in a directory (read-only). */
  function inspect(fileOrDir: string, opts?: Opts): Result;
  /** source accepts a lineage ID or source_ref for one entity, or a hex handle to list instances.
   * HATCH rows carry the same `perimeter` as DrawingDoc.entities(), with or without include_points. */
  function query(path: string, opts?: Opts): Result;
  /** source accepts a lineage ID or source_ref to measure one entity. */
  /** bbox (world) or norm ([u0,v0,u1,v1] fractions of the measured layout, as `--norm`) limits the
   * take-off; an explicit bbox wins, a whole-sheet norm is no filter, a bad norm is an error.
   * The same region options apply to cad.query and cad.audit. With layout "all", query and
   * measure project norm onto each layout; audit refuses a partial norm there (name one layout).
   * rooms:true selects candidates on one layout. Optional layer(s), bbox or norm (centroid), unit,
   * scale, context, limit (0 for all), no_vertices and no_rotate. Check truncated, degraded,
   * rooms_meta, rooms[].source_handles and room_reconciliation before using area_m2.
   * A candidate may contain several scheduled rooms. Do not assign its area to each label. */
  function measure(path: string, opts?: Opts): Result;
  /** Pass a directory path to run multi-sheet index, title-block & callout reference consistency audit. */
  /** Health findings live under `health.finding_count` / `health.findings` and `dim_anomalies_total` (not top-level `finding_count`). */
  function audit(fileOrProjectDir: string, opts?: Opts): Result;
  function diff(a: string, b: string, opts?: Opts): Result;
  /** Options: layout, no_rotate, theme, bbox, norm, layer, max_px, max_kb (.jpg output only), grid. `source` (a lineage ID or source_ref) draws that item alone into a PNG. */
  function render(path: string, out: string, opts?: Opts): Result;
  function create(spec: object, out: string, opts?: Opts): Result;
  /** Materialize one vector PDF page into AC1027 Model space. Scans require allowPartialHybrid.
   * For an unchanged Model export with trusted drawing units, pass the matching render result's
   * pages[page - 1].model_mm_per_paper_mm as scale when present. This restores lengths in mm,
   * subject to PDF precision. It cannot recover the original origin, shared block definitions or constraints.
   * useSourceIdentity trusts V1 marks from a known layered export in both modes (defaults to true, matching CLI `import-pdf`).
   * mode defaults to "recover" (matching CLI `import-pdf`); pass "visual" for raw unrecovered strokes.
   * In recover mode the placement table groups visible Model members into nested INSERTs.
   * recover_report.source_inserts_recovered and source_inserts_skipped count top-level instances.
   * source_blocks_recovered includes nested definitions. Old exports use geometric recovery.
   * source_entities and unattributed_entities count decoded vectors and text before recovery.
   * page_content is "drawing", "raster_only", "unmaterialized" or "blank"; empty_output is true when the written drawing holds no entities.
   * A blank page throws EMPTY_DRAWING (detail.page, detail.page_count) and writes nothing unless allowEmptyPage is true.
   * A page whose only paint is unsupported throws PDF_CONTENT_UNMATERIALIZED and has no opt-in. */
  function importPdf(pdfPath: string, outPath: string, opts?: { page?: number; scale?: "auto" | "paper" | number; mode?: "visual" | "recover"; curveMode?: "native" | "biarc"; images?: "sidecar" | "skip"; separateDimensions?: boolean; preserveCoincidentLines?: boolean; useSourceIdentity?: boolean; allowPartialHybrid?: boolean; allowEmptyPage?: boolean }): Result;
  function edit(path: string, transaction: object, out: string, opts?: Opts): Result;
  function annotate(path: string, out: string, notes: object[], opts?: Opts): Result;
  function assert(condition: boolean, message: string, detail?: object): void;
  function checkAll(checks: Array<() => void>): { ok: true; passed: number };
  function assertProtected(beforePath: string, afterPath: string, opts: { layers?: string[]; handles?: string[]; tol?: number }): Result;
  function polarPoints(count: number, radius: number, opts?: { center?: Pt; startDeg?: number; stepDeg?: number }): Array<{ index: number; x: number; y: number; angleDeg: number }>;
  function axisGrid(opts: { xSpans: number[]; ySpans: number[]; origin?: Pt; overhang?: number }): ReturnType<Drawing["axisGrid"]>;
  /** Native i_overlay 9.4 closed-polygon offset (self-intersection safe, handles inset splitting/collapse) & cavalier_contours open-polyline offset. */
  function offsetPolygon(points: Pt[], delta: number, opts?: OffsetPolygonOpts): OffsetPolygonResult;
  /** Native i_overlay 9.4 2D polygon Boolean operation (union, difference, intersection, xor). */
  function booleanPolygons(op: BooleanOp, subject: PolygonInput, clip: PolygonInput): BooleanPolygonsResult;
  /** Deterministic pure-Rust 2D non-overlapping label layout engine (`interior` rstar+SA or `boundary` Bekos+PAVA zero-crossing leaders). */
  function layoutLabels(labels: LabelLayoutInput[], obstacles?: BBox4[], opts?: LabelLayoutOpts): LabelLayoutResult;
  type PlaceRegion = BBox4 | Pt[] | { exterior: Pt[]; holes?: Pt[][] };
  interface PlaceOptions {
    /** Positive candidate step and minimum distance between returned points. */
    minSpacing: number;
    /** Grid scans rows from [xmin + margin, ymin + margin], increasing x then y (default).
     * Boundary samples each inset exterior edge from its start, excluding its end. */
    mode?: "grid" | "boundary";
    /** Clearance from the region boundary, holes and obstacles (0 to 1e11 inclusive). Defaults to zero. */
    margin?: number;
    /** Select up to this many points by deterministic greedy max-min sampling (1..65536).
     * Start at the first feasible candidate. Each next candidate maximizes the distance
     * to its nearest selected point, breaking ties in scan order.
     * Omit to return all accepted points in scan order. */
    count?: number;
  }
  /** Place points in a region, excluding holes and obstacles including their edges.
   * At zero margin the outer region edge is allowed. Boxes require xmin < xmax and ymin < ymax.
   * Coordinates must be finite and within ±1e12. The region and obstacles together may have
   * up to 65,536 vertices and 256 holes. The candidate limit is 65,536 before filtering.
   * @example cad.place([0, 0, 8, 4], [], { minSpacing: 2, margin: 1 }).points */
  function place(region: PlaceRegion, obstacles: PlaceRegion[], opts: PlaceOptions): { points: Pt[] };
  interface MatchResult {
    pairs: Array<{ source_index: number; target_index: number; cost: number }>;
    total_cost: number;
  }
  /** Minimum-cost one-to-one matching of source rows to target columns.
   * Supply a rectangular array of finite nonnegative costs, up to 65,536 rows and 65,536 cells.
   * Returns min(rows, columns) pairs in ascending source order with zero-based indices.
   * An empty matrix or zero columns gives no pairs and zero cost.
   * The exact sum of selected costs must not exceed Number.MAX_VALUE.
   * @example cad.match([[1, 2], [1, 8]]).total_cost // 3 */
  function match(costMatrix: number[][]): MatchResult;
  interface XlsxCellSpec {
    v?: string | number | boolean | null;
    f?: string;
    formula?: string;
    text?: string;
    num_format?: string;
    highlight?: boolean;
    bold?: boolean;
    bg_color?: string;
    align?: "left" | "center" | "right";
    comment?: string;
  }
  type XlsxCellValue = string | number | boolean | null | XlsxCellSpec;
  interface XlsxColumnSpec {
    label: string;
    key?: string;
    width?: number;
    num_format?: string;
    align?: "left" | "center" | "right";
    /** Symbolic formula template expanded per row (`"{Length} * {Height}"` -> `"=B3*C3"`). */
    row_formula?: string;
    /** Auto footer aggregation (`"sum" | "avg" | "count" | "min" | "max"`) or static total label string. The footer keeps a live formula and caches the value it evaluates to over the written rows; formulas whose result is unknown (no `v`) cache an empty string, never a fake 0. */
    total?: string;
  }
  interface XlsxImageSpec {
    path: string;
    row?: number;
    col?: number;
    scale_width?: number;
    scale_height?: number;
    alt_text?: string;
  }
  interface XlsxSheetSpec {
    name: string;
    title?: string;
    subtitle?: string;
    note?: string;
    freeze_header?: boolean;
    auto_filter?: boolean;
    auto_totals?: boolean;
    headers: Array<string | XlsxColumnSpec>;
    rows: Array<XlsxCellValue[] | Record<string, XlsxCellValue>>;
    summary_rows?: Array<XlsxCellValue[] | Record<string, XlsxCellValue>>;
    col_widths?: number[];
    highlight_values?: string[];
    images?: XlsxImageSpec[];
  }
  interface XlsxExportSpec {
    sheets: XlsxSheetSpec[];
    highlight_values?: string[];
  }
  interface XlsxSheetSummary {
    name: string;
    rows_written: number;
    formula_cells: number;
    highlighted_rows: number;
    images_embedded: number;
  }
  interface XlsxExportResult {
    ok: true;
    out_path: string;
    bytes_written: number;
    sheet_count: number;
    sheets: XlsxSheetSummary[];
  }
  /** Write a multi-sheet Excel `.xlsx` workbook with live formulas, symbolic column templates, auto totals, status highlights, and optional images. */
  function exportXlsx(outPath: string, spec: XlsxExportSpec): XlsxExportResult;
  /** Return this full built-in TypeScript API declaration string at runtime. */
  function dts(): string;
  /** Return a compact (<= 2 KiB) 4-module directory when called with no topic, or slice `compiler.d.ts` by module (`'view' | 'draw' | 'pdf' | 'qa'`), symbol (`'importPdf'`), or member (`'Drawing.circle'`). */
  function help(topic?: string): string;
}
