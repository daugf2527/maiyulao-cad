# Scale-Adaptive Geometric Tolerance Policy (`#43`)

`maiyulao-cad` processes CAD drawings whose raw coordinates span more than nine orders of magnitude: from sub-millimeter micro-precision components (`1e-4 .. 1e-2` drawing units) and architectural plans in meters (`1e0 .. 1e2` units) to millimeter shop drawings (`1e3 .. 1e5` units) and civil/GIS survey sheets (`1e6 .. 1e8` units, e.g., CGCS2000 / UTM).

Hardcoding absolute CAD-space thresholds such as `1e-6`, `1e-4`, or `1e-3` violates linear scale invariance:
- On **micro-scale (`<= 1e-3`)** or **meter/kilometer** drawings, an absolute floor like `1e-3` or `1e-4` drops valid short segments, inflates text bounding boxes, or rejects legitimate table grids.
- On **civil/GIS (`>= 1e6`)** drawings, IEEE-754 floating-point ULP spacing at `1e7` is `~1.9e-9` and affine transform round-off reaches `1e-5 .. 1e-4`, causing an absolute `1e-6` coincidence check to fail to deduplicate identical vertices.

---

## 1. Three-Tier Epsilon Classification Rules

Every small numeric literal (`1e-12 .. 1e-3`) in production Rust modules MUST fall into one of three audited categories:

### Class (a) — Mathematical Zero, Finiteness, and Dimensionless Ratio Guards (**Retained**)
Dimensionless or unit-normalized guards whose physical meaning does **not** depend on CAD coordinate magnitude:
- Division-by-zero denominators after non-degeneracy checks (e.g., `denom.max(1e-12)` when computing dimensionless aspect ratios `cw / ch` or `inter / uni`).
- Unit-vector / quaternion / OCS extrusion normal normalization (`len_sq <= 1e-24` or `len <= 1e-12` on direction cosines).
- Angular radian tolerances (`sweep <= 1e-9`, polyline bulge `|tan(theta / 4)| <= 1e-4`, cosine thresholds).
- Dimensionless scale-factor comparisons (`(dimlfac - 1.0).abs() <= 1e-3`, 2x2 matrix conformality `|nu - nv| <= 1e-6 * nu.max(nv)`).
- CAD file-format sentinel constants mandated by DXF/DWG specifications (e.g., AutoCAD `ACAD_TABLE` default imperial `0.18` style text height sentinel).

### Class (b) — CAD-Space Geometric Distance, Coincidence, and Snap Comparisons (**Migrate to `ScaleContext`**)
Any threshold compared directly against a length, radius, coordinate delta, bounding-box margin, or area expressed in raw drawing units:
- Minimum non-degenerate segment length, circle/arc radius, arrowhead barb length, or stroke width.
- Vertex deduplication and tie-breaking distance tolerances.
- Point-to-line collinearity, bounding-box containment padding, and table/leader/dimension endpoint snapping radii.
- Minimum text-height or table-dimension floors.

All Class (b) sites MUST derive their threshold from `cad_kernel::ScaleContext` (or `DrawingScaleContext`, which `Deref`s to `ScaleContext`) or from an explicit local feature dimension (`cell_width`, `row_height`, `polyline_span`) without scale-blind `1e-3` / `1e-4` / `1e-5` CAD-unit floors.

### Class (c) — Output Coordinate & Measurement Rounding (**Full `f64` or `round_sig12`**)
- Geometry/text coordinates and bounding boxes across `inspect`, `query`, `render`, and `measure` emit full finite `f64` precision (`#41`), never fixed 2-decimal `(v * 100.0).round() / 100.0` truncation.
- Derived scalar metrics requiring ULP stabilization use scale-invariant 12-significant-digit rounding (`ScaleContext::round_sig12`).

---

## 2. Canonical `cad_kernel::ScaleContext` Tolerance API

Defined in `rust/crates/cad-kernel/src/scale_context.rs` and re-exported at the `cad_kernel` crate root:

| Method | Scaling Anchor | Typical Use |
|---|---|---|
| `ScaleContext::new(span_w, span_h, text_heights, insunits_code, insunits_to_mm)` | Full sheet span + observed text heights + `$INSUNITS` | Primary constructor (wrapped by `DrawingScaleContext::from_doc_and_ents`) |
| `ScaleContext::from_span_and_text_h(span_w, span_h, median_text_h)` | Sheet span + precomputed median text height | Lightweight constructor for table/grid kernels without `&CadDocument` |
| `ctx.characteristic_scale() -> f64` | `max(median_text_h, sheet_diag * 1e-3, unit_mm_inv * 1e-3)` | Positive homogeneous characteristic feature length |
| `ctx.geom_eps() -> f64` | `max(median_text_h * 1e-6, sheet_diag * 1e-8, 64 * EPSILON * sheet_diag)` | Minimum non-degenerate segment length, circle/arc radius, or barb length |
| `ctx.coincident_tol() -> f64` | `max(median_text_h * 1e-4, sheet_diag * 1e-7, geom_eps)` | Vertex coincidence deduplication (e.g., 3-point `SOLID` arrowheads) & nearest-target distance tie-breaking |
| `ctx.collinear_tol() -> f64` | `max(median_text_h * 1e-3, sheet_diag * 1e-6, coincident_tol)` | Point-on-segment / bbox enclosure margin & row/rule alignment padding |
| `ctx.snap_tol() -> f64` | `clamp(max(sheet_diag * 2.5e-4, median_text_h * 0.05), collinear_tol, max(median_text_h * 0.6, sheet_diag * 2.5e-3))` | Endpoint junction snapping & dimension/table anchor binding |
| `ScaleContext::relative_span_eps(span, frac)` | `max(|span| * frac, |span| * 16 * EPSILON)` | Local scale-relative tolerance without absolute CAD-unit floors |
| `ScaleContext::points_span(pts)` | `max(width, height)` of finite 2D points | Local feature span anchor for polygons/rings |
| `ScaleContext::polygon_boundary_eps(pts)` | `min(relative_span_eps(span, 1e-5), 1e-6)` | Local point-on-boundary tolerance for polygons (`<= 1e-6` cap so large polygons don't swallow small offsets, while scaling linearly for `span << 1`) |
| `ScaleContext::ring_close_eps(pts)` | `relative_span_eps(span, 1e-9)` | Ring closure coincidence check |
| `ScaleContext::coord_eq_eps(a, b)` | `max(max(|a|, |b|, 1.0) * 1e-9, ...)` or local relative span | Near-equal coordinate pair check |
| `ScaleContext::bbox_pad_rel(bbox, frac)` | `relative_span_eps(max(w, h), frac)` | Bounding-box padding scaled to local box extent |
| `ScaleContext::area_zero_eps(bbox)` | `relative_span_eps(max(w, h), 1e-6)^2` | Non-degenerate polygon area threshold scaled to clip/bbox area |
| `ScaleContext::segment_zero_eps(a, b)` | `relative_span_eps(max(|a|, |b|, |b-a|), 1e-12)` | Non-degenerate segment length check |

### Linear Homogeneity Invariant
For every positive scale factor $\lambda \in [10^{-6}, 10^{9}]$:

$$\text{tol}(\lambda W,\; \lambda H,\; \lambda h_{\text{text}},\; f_{\text{mm}} / \lambda) \;=\; \lambda \cdot \text{tol}(W,\; H,\; h_{\text{text}},\; f_{\text{mm}})$$

Verified by unit tests in `cad_kernel::scale_context::tests` across `1e-3` micro-scale, `1e0` meter-scale, `1e3` millimeter-scale, and `1e6+` civil/GIS coordinates.

---

## 3. Audited Module Inventory (Wave 6 Migration)

| Module | Class (a) Retained Guards | Class (b) Migrated Sites |
|---|---|---|
| `rust/cadpeek_rs/src/domains/arrow_attr.rs` | Arc radian sweep (`1e-9`, `1e-6`), 2x2 matrix singular/conformality ratio (`1e-9`, `1e-3 * max`), barb length ratio & unit-bisector zero guard (`1e-9`, `1e-6`) | `detect_solid_arrowhead` vertex coincidence (`coincident_tol`) & leg floor (`geom_eps`); 19 block/model curve segment & radius filters (`geom_eps`); text height floor (`max(median_text_h * 0.5, geom_eps)` replacing `1e-3`); enclosing-INSERT bbox margin (`collinear_tol` replacing `1e-3`); R*-tree tie-break tolerance (`coincident_tol` replacing `1e-6`); open barb min length (`geom_eps`); Class (c) `arrow_tip_xy`/`text_xy`/`distance` switched from 2/3-decimal rounding to `ScaleContext::round_sig12` |
| `rust/cadpeek_rs/src/titleblock_tables.rs` | Aspect-ratio & IoU union division-by-zero guards (`cw.max(geom_eps)`, `uni.max(...)`), polyline bulge angle threshold (`0.05`) | Grid snap floor/cap (`sctx.geom_eps()` replacing `1e-6`/`1e-5`); cell/component text padding (`sctx.collinear_tol()` replacing `1e-4`); table min width/height (`sctx.geom_eps()` replacing `1e-3`); min rule length & step tolerances (`sctx.geom_eps()` replacing `1e-4`/`1e-3`); cell text stitcher height floor; Class (c) `GridTableItem`/`TitleBlockInfo`/`DesignNoteBlock` bboxes switched from 2-decimal `r2` to `ScaleContext::round_sig12` |
| `rust/cadpeek_rs/src/hatch_table.rs` | Radian & dash-count guards, `ACAD_TABLE` `0.18` imperial default style sentinel, `MAX_ABS_COORD` overflow guard | `fit_table_cell_lines` row-height & character-height floors (scaled relative to `max(cw, rh) * 1e-6` instead of absolute `1e-6`); `expand_wide_polyline_to_polygons` positive-width, width-uniformity (`1e-6 * fw.abs()` without scale-blind `.max(1.0)`), and degenerate-segment thresholds scaled to polyline span |
| `rust/cadpeek_rs/src/dimensions_scale.rs` | Standard unit-conversion ratio table (`1e-3` relative error), `dimlfac` mode clustering (`5%` relative gap), direction-vector normalization (`1e-12`), bulge threshold (`1e-4`) | `bind_dim_targets_rs` text-height filter & `snap_tol` (via `ScaleContext`, removing `1e-6` / `1e-5` floors); `text_entity_visual_center_ocs` `Fit`/`Aligned` span check (`span > h * 1e-3` replacing `span > 1e-3`); `find_table_title_rs` table width & vertical search gap floors (relative to `row_h` / table span instead of `1e-6` / `1e-4`) |
| `rust/cadpeek_rs/src/scene_ir.rs` + `scene_ir/*.rs` | Dimensionless viewport scale snap (`1e-3`), area parity ratio (`1e-7`), relative bbox padding (`1e-4`), stitch ratios (`1e-3`/`1e-2`/`1e-5`), angle/unit-vector guards (`1e-9`/`1e-12`), pre-transform XCLIP exact equality (`a.x == b.x \|\| a.y == b.y`) | Local CAD-space Class (b) tolerances unified onto `cad_kernel::ScaleContext` (`polygon_boundary_eps`, `ring_close_eps`, `coord_eq_eps`, `bbox_pad_rel`, `area_zero_eps`, `segment_zero_eps`, `relative_span_eps`) across `scene_ir.rs`, `wipeout.rs`, `planar_cycles.rs`, `viewport_anno.rs`, `mat2d.rs`, `polygonize.rs`, `paperspace_measure.rs`, `stitch.rs` |
