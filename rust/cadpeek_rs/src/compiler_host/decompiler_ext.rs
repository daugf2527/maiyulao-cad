//! Extended entity decompilation for PR-2/3/4 drafting primitives:
//! `Point`, `Wipeout`, `Ellipse`, `Spline`, `Hatch`, `Leader`, `MultiLeader`, and `Table`.

use acadrust::entities::hatch::{BoundaryEdge, BoundaryPath, HatchStyleType};
use acadrust::entities::{EntityType, Hatch, HatchPattern};
use acadrust::types::Vector2;
use serde_json::{json, Value};
use std::fmt::Write as _;

use super::decompiler::{
    fmt_num, fmt_num_roundtrip, js_str, finite_parameter, mtext_plain_text, ocs_mirrored,
    sanitize_mtext_value, wrap_deg, Appearance,
};
use crate::drawing::{accepts_hatch_boundary, accepts_hatch_style, accepts_table_grid};

fn fmt_pt(x: f64, y: f64) -> Option<String> {
    let qx = finite_parameter(x)?;
    let qy = finite_parameter(y)?;
    Some(format!("[{}, {}]", fmt_num(qx), fmt_num(qy)))
}

fn fmt_pts(pts: &[[f64; 2]]) -> Option<String> {
    let mut out = Vec::with_capacity(pts.len());
    for &[x, y] in pts {
        out.push(fmt_pt(x, y)?);
    }
    Some(format!("[{}]", out.join(", ")))
}

/// The plan view of a HATCH stored in its OCS. Boundary edges, pattern lines
/// and the gradient direction are OCS values (DXF group 210 sets the plane).
/// `cad.Drawing` draws in plan view, so a mirrored -Z plane (AutoCAD MIRROR's
/// output, where OCS x is WCS -x) is written mirrored into world X, by the
/// same `ocs_mirrored` rule CIRCLE/ARC/LWPOLYLINE/ELLIPSE/INSERT use and the
/// renderer's `hatch_plane` applies. A tilted plane has no plan-view form.
#[derive(Clone, Copy)]
struct HatchPlan {
    mirrored: bool,
}

impl HatchPlan {
    fn of(h: &Hatch) -> Result<Self, &'static str> {
        let mirrored = ocs_mirrored(h.normal).ok_or("Hatch(tilted_ocs)")?;
        Ok(Self { mirrored })
    }

    /// World x of an OCS x. A zero stays `0.0`, never `-0.0`.
    fn x(self, x: f64) -> f64 {
        let v = if self.mirrored { -x } else { x };
        if v == 0.0 {
            0.0
        } else {
            v
        }
    }

    fn pt(self, x: f64, y: f64) -> [f64; 2] {
        [self.x(x), y]
    }

    /// A bulge turns the other way once x is mirrored.
    fn bulge(self, b: f64) -> f64 {
        self.x(b)
    }

    /// Stored start/end angles (degrees) and direction of a circular edge.
    ///
    /// A ccw edge starts at its stored angle `s`, a clockwise one at `-s`
    /// (acadrust `CircularArcEdge`). Mirroring x sends the point at angle `p`
    /// to `180 - p` and reverses the sweep, and in the stored convention of
    /// the reversed direction both ends become `s + 180`. Both ends move by
    /// the same half turn, so the sweep, and with it a full circle, is kept.
    fn arc(self, start_deg: f64, end_deg: f64, ccw: bool) -> (f64, f64, bool) {
        if !self.mirrored {
            return (start_deg, end_deg, ccw);
        }
        let shift = if start_deg >= 180.0 { -180.0 } else { 180.0 };
        (start_deg + shift, end_deg + shift, !ccw)
    }
}

fn hatch_edge_json(edge: &BoundaryEdge, plan: HatchPlan) -> Option<Value> {
    match edge {
        BoundaryEdge::Line(l) => Some(json!({
            "type": "line",
            "from": plan.pt(l.start.x, l.start.y),
            "to": plan.pt(l.end.x, l.end.y),
        })),
        BoundaryEdge::CircularArc(a) => {
            let (start, end, ccw) = plan.arc(a.start_angle.to_degrees(), a.end_angle.to_degrees(), a.counter_clockwise);
            Some(json!({
                "type": "arc",
                "center": plan.pt(a.center.x, a.center.y),
                "radius": a.radius,
                "start_deg": start,
                "end_deg": end,
                "ccw": ccw,
            }))
        }
        // With the major axis mirrored too, the point at parameter `t` of the
        // mirrored ellipse is the source point at `t` read the other way round:
        // the parameters stay and only the direction flips.
        BoundaryEdge::EllipticArc(el) => Some(json!({
            "type": "ellipse",
            "center": plan.pt(el.center.x, el.center.y),
            "major_axis": plan.pt(el.major_axis_endpoint.x, el.major_axis_endpoint.y),
            "ratio": el.minor_axis_ratio,
            "start_parameter": el.start_angle,
            "end_parameter": el.end_angle,
            "ccw": el.counter_clockwise != plan.mirrored,
        })),
        BoundaryEdge::Spline(sp) => {
            if !sp.control_points.is_empty() && sp.knots.len() == sp.control_points.len() + sp.degree as usize + 1 {
                let cps: Vec<[f64; 2]> = sp.control_points.iter().map(|p| plan.pt(p.x, p.y)).collect();
                let mut v = json!({
                    "type": "spline",
                    "degree": sp.degree,
                    "control_points": cps,
                    "knots": sp.knots,
                    "closed": false,
                });
                if sp.rational {
                    let ws: Vec<f64> = sp.control_points.iter().map(|p| p.z).collect();
                    v["weights"] = json!(ws);
                }
                Some(v)
            } else if sp.fit_points.len() >= 2 {
                let fps: Vec<[f64; 2]> = sp.fit_points.iter().map(|p| plan.pt(p.x, p.y)).collect();
                Some(json!({
                    "type": "spline",
                    "fit_points": fps,
                    "closed": false,
                }))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Points and bulges of a boundary loop.
type Ring = (Vec<[f64; 2]>, Vec<f64>);

/// The loop of a path that is one polyline, without the repeated closing point.
fn polyline_ring(path: &BoundaryPath, plan: HatchPlan) -> Option<Ring> {
    let [BoundaryEdge::Polyline(pe)] = path.edges.as_slice() else {
        return None;
    };
    let mut pts: Vec<[f64; 2]> = pe.vertices.iter().map(|v| plan.pt(v.x, v.y)).collect();
    let mut bulges: Vec<f64> = pe.vertices.iter().map(|v| plan.bulge(v.z)).collect();
    if pts.len() >= 2 && pts.first() == pts.last() {
        pts.pop();
        bulges.pop();
    }
    Some((pts, bulges))
}

fn points_boundary(outer: &Ring, others: &[Ring]) -> Value {
    let curved = |bulges: &[f64]| bulges.iter().any(|x| x.abs() > 1e-12);
    let mut b = json!({ "points": outer.0 });
    if curved(&outer.1) {
        b["bulges"] = json!(outer.1);
    }
    if !others.is_empty() {
        b["holes"] = others.iter().map(|(pts, _)| json!(pts)).collect();
        if others.iter().any(|(_, bulges)| curved(bulges)) {
            b["hole_bulges"] = others.iter().map(|(_, bulges)| json!(bulges)).collect();
        }
    }
    b
}

fn edges_boundary(mut loops: Vec<Vec<Value>>) -> Value {
    let others = loops.split_off(1.min(loops.len()));
    let outer = loops.pop().unwrap_or_default();
    let mut b = json!({ "edges": outer });
    if !others.is_empty() {
        b["hole_edges"] = json!(others);
    }
    b
}

/// The edges of a ring: a line for each straight span, an arc for each bulged one.
fn ring_edges(ring: &Ring) -> Vec<Value> {
    let (pts, bulges) = ring;
    pts.iter()
        .zip(pts.iter().cycle().skip(1))
        .zip(bulges)
        .filter(|((from, to), _)| from != to)
        .map(|((&from, &to), &bulge)| bulge_edge(from, to, bulge))
        .collect()
}

/// The span `from`→`to` with `bulge` as a `d.hatch` edge. Like `Path.toEdges`, a
/// clockwise arc stores its angles mirrored about the X axis (acadrust `CircularArcEdge`).
fn bulge_edge(from: [f64; 2], to: [f64; 2], bulge: f64) -> Value {
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    let chord = dx.hypot(dy);
    if !bulge.is_finite() || bulge.abs() <= 1e-12 || !chord.is_finite() || chord <= 1e-12 {
        return json!({ "type": "line", "from": from, "to": to });
    }
    // Half of the included angle `4·atan(bulge)`; positive turns counter-clockwise.
    let half = 2.0 * bulge.atan();
    let radius = chord * 0.5 / half.sin().abs();
    let apothem = chord * 0.5 / half.tan();
    let center = [
        0.5 * (from[0] + to[0]) - dy / chord * apothem,
        0.5 * (from[1] + to[1]) + dx / chord * apothem,
    ];
    let angle = |p: [f64; 2]| (p[1] - center[1]).atan2(p[0] - center[0]).to_degrees();
    let ccw = bulge > 0.0;
    let sign = if ccw { 1.0 } else { -1.0 };
    json!({
        "type": "arc",
        "center": center,
        "radius": radius,
        "start_deg": sign * angle(from),
        "end_deg": sign * angle(to),
        "ccw": ccw,
    })
}

/// The boundary in plan view, in a form that `d.hatch` accepts, or `None` if there is none.
fn hatch_boundary(h: &acadrust::entities::Hatch, plan: HatchPlan) -> Option<Value> {
    // `d.hatch` marks its first loop as the outer one, so the path the file
    // flags external goes first, wherever it is stored.
    let mut paths: Vec<&BoundaryPath> = h.paths.iter().collect();
    if let Some(outer) = paths.iter().position(|path| path.flags.is_external()) {
        paths[..=outer].rotate_right(1);
    }
    let rings: Option<Vec<Ring>> = paths.iter().map(|path| polyline_ring(path, plan)).collect();
    let boundary = if let Some(rings) = rings {
        let (outer, others) = rings.split_first()?;
        let by_points = points_boundary(outer, others);
        if accepts_hatch_boundary(&by_points) {
            return Some(by_points);
        }
        // `holes` have to lie inside `points`, apart from each other. Edges may
        // form separate areas, islands in holes and touching loops; bulged
        // spans become arcs there.
        edges_boundary(rings.iter().map(ring_edges).collect())
    } else {
        let edges = |path: &&BoundaryPath| -> Option<Vec<Value>> {
            path.edges.iter().map(|edge| hatch_edge_json(edge, plan)).collect()
        };
        edges_boundary(paths.iter().map(edges).collect::<Option<Vec<_>>>()?)
    };
    accepts_hatch_boundary(&boundary).then_some(boundary)
}

/// The definition lines the scene draws a hatch with, in its OCS, most
/// faithful first (`hatch_table::resolve_hatch_lines`): the decoded lines, which
/// already carry the hatch's scale, angle and origin, then, for a predefined
/// name, the `acad.pat` lines the renderer falls back to, placed at the same
/// scale, angle and origin. That fallback also stands in for decoded lines
/// `d.hatch` cannot take (a non-finite value, too many lines), as the name did.
///
/// `scale` and `angle` are the ones written as `scale` / `angleDeg`, so the
/// `acad.pat` lines are undone by exactly what the replay applies again; a
/// non-finite angle reads as 0 there, as an omitted `angleDeg` does.
fn ocs_definitions(h: &Hatch, scale: Option<f64>, angle: Option<f64>) -> Vec<HatchPattern> {
    let mut definitions = Vec::with_capacity(2);
    if !h.pattern.lines.is_empty() {
        definitions.push(h.pattern.clone());
    }
    let name = h.pattern.name.trim().to_ascii_uppercase();
    let builtin = cad_kernel::hatch_patterns::builtin_pat_lines(&name, scale.unwrap_or(1.0), angle.unwrap_or(0.0));
    if let Some(lines) = builtin {
        let origin = h.pattern_origin();
        let origin = if origin.x.is_finite() && origin.y.is_finite() { origin } else { Vector2::ZERO };
        let mut pattern = h.pattern.clone();
        pattern.lines.clear();
        for mut line in lines {
            line.base_point = line.base_point + origin;
            pattern.add_line(line);
        }
        definitions.push(pattern);
    }
    definitions
}

/// `pattern` before its scale and angle, in plan view, as `pattern_lines`.
/// `d.hatch` applies `scale` and `angleDeg` to the lines it is given.
///
/// A mirrored hatch is drawn as `M·R(a)·S·L` (M: x mirror, R: rotation, S:
/// scale, L: lines before both). Since `M·R(a) = R(-a)·M`, that is `R(-a)·S·(M·L)`:
/// the lines are mirrored here and the caller writes `angleDeg` as `-a`.
fn plan_pattern_lines(mut pattern: HatchPattern, scale: Option<f64>, angle: Option<f64>, plan: HatchPlan) -> Value {
    pattern.update(Vector2::ZERO, -angle.unwrap_or(0.0), scale.unwrap_or(1.0).recip());
    let line = |ln: &acadrust::entities::hatch::HatchPatternLine| {
        let (angle, base_x, offset_x) = if plan.mirrored {
            (std::f64::consts::PI - ln.angle, plan.x(ln.base_point.x), plan.x(ln.offset.x))
        } else {
            (ln.angle, ln.base_point.x, ln.offset.x)
        };
        json!({
            "angle_deg": angle.to_degrees(),
            "base": [base_x, ln.base_point.y],
            "offset": [offset_x, ln.offset.y],
            "dashes": ln.dash_lengths,
        })
    };
    Value::Array(pattern.lines.iter().map(line).collect())
}

fn hatch_to_js_and_json(
    h: &Hatch,
    handle: &str,
    raw_layer: &str,
    safe_layer: &str,
    style: &ExtStyle<'_>,
) -> Result<(Value, String), &'static str> {
    let unsupported = "Hatch(unsupported)";
    let plan = HatchPlan::of(h)?;
    let appearance = Appearance::new(&h.common, style.color);
    let boundary = hatch_boundary(h, plan).ok_or(unsupported)?;

    let stored_pattern = if h.is_solid { "SOLID" } else { h.pattern.name.as_str() };
    // A user-defined or custom pattern can be stored without a name. `d.hatch`
    // rejects a blank `pattern`, so such a fill is written by its lines alone.
    let pattern_name = Some(stored_pattern).filter(|name| !name.trim().is_empty());
    let mut fields = serde_json::Map::new();
    fields.insert("layer".to_owned(), json!(safe_layer));
    if let Some(name) = pattern_name {
        fields.insert("pattern".to_owned(), json!(name));
    }
    fields.insert(
        "style".to_owned(),
        json!(match h.style {
            HatchStyleType::Outer => "outer",
            HatchStyleType::Ignore => "ignore",
            HatchStyleType::Normal => "normal",
        }),
    );
    fields.insert("double".to_owned(), json!(h.is_double));
    let mut opts = Value::Object(fields);
    if !h.is_solid {
        let scale = Some(h.pattern_scale).filter(|s| s.is_normal() && *s > 0.0);
        let angle = Some(h.pattern_angle).filter(|a| a.is_finite());
        if let Some(scale) = scale {
            opts["scale"] = json!(scale);
        }
        if let Some(angle) = angle {
            let deg = angle.to_degrees();
            opts["angleDeg"] = json!(if plan.mirrored { wrap_deg(-deg) } else { deg });
        }
        // The lines replay what the scene draws, on either plane. A name alone
        // replays the built-in `acad.pat` lines at the new drawing's
        // `$MEASUREMENT`, without the pattern origin and unmirrored, so it
        // draws a decoded definition that differs from them (a PAT file's own
        // BRICK, an imperial drawing) differently from the scene.
        let definitions = ocs_definitions(h, scale, angle);
        let replayable = definitions.iter().map(|p| plan_pattern_lines(p.clone(), scale, angle, plan)).find(|lines| {
            let mut probe = opts.clone();
            probe["pattern_lines"] = lines.clone();
            accepts_hatch_style(&probe)
        });
        match replayable {
            Some(lines) => opts["pattern_lines"] = lines,
            // A mirrored line pattern is in general not that pattern turned
            // (BRICK, ZIGZAG, ESCHER), so its name cannot stand in for it.
            None if plan.mirrored && !definitions.is_empty() => return Err(unsupported),
            None => {}
        }
    }
    if h.gradient_color.enabled && !h.gradient_color.colors.is_empty() {
        opts["gradient"] = hatch_gradient(h, plan);
    }
    // Replaying the line runs the same check. A fill it cannot draw again
    // (no name and no lines, an unknown name, a gradient over a line pattern)
    // is counted as a skipped hatch instead of a script that fails on replay.
    if !accepts_hatch_style(&opts) {
        return Err(unsupported);
    }
    let mut rec = json!({
        "handle": handle,
        "type": "hatch",
        "layer": raw_layer,
        "pattern": stored_pattern,
        "is_solid": h.is_solid,
        "style": opts["style"],
        "double": h.is_double,
    });
    if let (Some(rec), Some(boundary)) = (rec.as_object_mut(), boundary.as_object()) {
        rec.extend(boundary.clone());
    }
    appearance.options(&mut opts);
    let line = format!("{}.hatch({boundary}, {});", style.target, js_opts(&opts, style.stroke));
    Ok((rec, line))
}

/// The gradient in the form of the `gradient` option of `d.hatch`. Its angle is
/// an OCS direction, so a mirrored hatch runs it at `180 - a` in plan view, as
/// `rich_ir` maps it through the hatch plane.
fn hatch_gradient(h: &acadrust::entities::Hatch, plan: HatchPlan) -> Value {
    let gradient = &h.gradient_color;
    let color = |c: &acadrust::entities::hatch::GradientColorEntry| match c.color.true_color_rgb() {
        Some((r, g, b)) => json!({ "pos": c.value, "rgb": [r, g, b] }),
        None => json!({ "pos": c.value, "aci": c.color.index() }),
    };
    json!({
        "name": gradient.name,
        "angle_deg": if plan.mirrored {
            wrap_deg(180.0 - gradient.angle.to_degrees())
        } else {
            gradient.angle.to_degrees()
        },
        "shift": gradient.shift,
        "colors": gradient.colors.iter().map(color).collect::<Vec<Value>>(),
    })
}

/// What an extended entity carries besides its geometry: target receiver (`"d"`
/// or `"b"`), explicit ACI color, and `stroke`, the `lineweight` / `linetype`
/// options it sets itself (empty when both are ByLayer), as a JS option suffix.
/// `width` / `widths` option of a wide LWPOLYLINE, read the way the renderer
/// reads it: a non-zero `constant_width` wins over the vertex widths, and
/// widths are drawn by absolute value. Empty for a thin polyline. `Err` when
/// the widths cannot be written as stored (a non-finite width, or repeated
/// vertices that `polyline` would merge), so the caller counts the loss.
pub(super) fn lwpolyline_width_opt(lp: &acadrust::entities::LwPolyline) -> Result<String, ()> {
    Ok(fmt_polyline_width(&lwpolyline_width_form(lp)?))
}

/// Width of a wide LWPOLYLINE, shared by its code option and its `entities`
/// record: a non-zero `constant_width` wins, a NaN one draws thin (as in the
/// renderer), else the per-vertex pairs. `Err` as in `lwpolyline_width_opt`.
fn lwpolyline_width_form(lp: &acadrust::entities::LwPolyline) -> Result<PolylineWidth, ()> {
    let cw = lp.constant_width;
    if cw.is_nan() {
        return Ok(PolylineWidth::None);
    }
    if cw.is_finite() && cw.abs() > crate::rich_ir::THIN_WIDTH {
        let w = finite_parameter(cw.abs()).ok_or(())?;
        return Ok(PolylineWidth::Uniform(w));
    }
    Ok(match vertex_width_pairs(lp)? {
        Some(pairs) => PolylineWidth::PerVertex(pairs),
        None => PolylineWidth::None,
    })
}

/// The width a wide polyline writes, the same in its code option and its
/// `entities` record.
enum PolylineWidth {
    /// Thin polyline: nothing is written.
    None,
    /// One width for the whole polyline.
    Uniform(f64),
    /// Per-vertex `[start, end]` widths, in written vertex order.
    PerVertex(Vec<[f64; 2]>),
}

fn fmt_polyline_width(width: &PolylineWidth) -> String {
    match width {
        PolylineWidth::None => String::new(),
        PolylineWidth::Uniform(w) => format!(", width: {}", fmt_num(*w)),
        PolylineWidth::PerVertex(pairs) => {
            let body: Vec<String> = pairs
                .iter()
                .map(|[s, e]| format!("[{}, {}]", fmt_num(*s), fmt_num(*e)))
                .collect();
            format!(", widths: [{}]", body.join(", "))
        }
    }
}

/// Per-vertex `[start, end]` widths of a polyline, in the order its vertices are
/// written. `Ok(None)` for a thin polyline. Consecutive duplicate vertices are
/// collapsed identically to `decompiler::normalize_polyline`, keeping the last
/// vertex in each run (the outgoing segment's effective width). `Err` when
/// geometry/widths are non-finite or cannot align with the normalized vertices.
fn vertex_width_pairs(lp: &acadrust::entities::LwPolyline) -> Result<Option<Vec<[f64; 2]>>, ()> {
    const THIN: f64 = crate::rich_ir::THIN_WIDTH;
    if lp.vertices.iter().all(|v| v.start_width.abs() <= THIN && v.end_width.abs() <= THIN) {
        return Ok(None);
    }
    let pts: Vec<[f64; 2]> = lp.vertices.iter().map(|v| [v.location.x, v.location.y]).collect();
    let bulges: Vec<f64> = lp.vertices.iter().map(|v| v.bulge).collect();
    let kept = super::decompiler::normalize_polyline(&pts, &bulges, lp.is_closed).ok_or(())?;
    let mut out_pts: Vec<[f64; 2]> = Vec::with_capacity(lp.vertices.len());
    let mut pairs: Vec<[f64; 2]> = Vec::with_capacity(lp.vertices.len());
    for v in &lp.vertices {
        let qx = finite_parameter(v.location.x).ok_or(())?;
        let qy = finite_parameter(v.location.y).ok_or(())?;
        let s = finite_parameter(v.start_width.abs()).ok_or(())?;
        let e = finite_parameter(v.end_width.abs()).ok_or(())?;
        let qpt = [qx, qy];
        if out_pts.last() == Some(&qpt) {
            // Same rule as `normalize_polyline`'s bulge update: the last vertex in a
            // consecutive duplicate run carries the outgoing segment's attributes.
            if let Some(last) = pairs.last_mut() {
                *last = [s, e];
            }
            continue;
        }
        out_pts.push(qpt);
        pairs.push([s, e]);
    }
    if lp.is_closed && out_pts.len() >= 2 && out_pts.first() == out_pts.last() {
        out_pts.pop();
        pairs.pop();
    }
    if out_pts.len() != kept.0.len() {
        return Err(());
    }
    Ok(Some(pairs))
}

/// One uniform, non-thin width shared by every vertex of a wide 2D POLYLINE
/// view: each vertex sets the same `start == end` width (the renderer's
/// fallback to the polyline's default 40/41 already applied). `None` for a
/// tapered or mixed polyline, which keeps its per-vertex pairs. The last
/// vertex of an open polyline counts too, as in `vertex_width_pairs`, so a 2D
/// POLYLINE and an LWPOLYLINE with the same vertex widths write the same
/// pairs.
fn uniform_polyline2d_width(lp: &acadrust::entities::LwPolyline) -> Option<f64> {
    let w = lp.vertices.first()?.start_width.abs();
    // Exact `==` on purpose: these are the stored widths, not computed values, and
    // only bit-equal widths may collapse into one `width` without changing what is
    // replayed. An epsilon would fold a slightly tapered polyline into a uniform one.
    let uniform = w > crate::rich_ir::THIN_WIDTH
        && lp.vertices.iter().all(|v| v.start_width.abs() == w && v.end_width.abs() == w);
    uniform.then_some(w)
}

/// Width of a 2D `POLYLINE`'s wide view: one uniform width as `width`, a
/// tapered or mixed polyline as its per-vertex `widths`. `Err` when the widths
/// cannot be written as stored, which the code side counts as `POLYLINE_WIDTH`.
fn polyline2d_width_form(lp: &acadrust::entities::LwPolyline) -> Result<PolylineWidth, ()> {
    if let Some(w) = uniform_polyline2d_width(lp) {
        let w = finite_parameter(w).ok_or(())?;
        return Ok(PolylineWidth::Uniform(w));
    }
    Ok(match vertex_width_pairs(lp)? {
        Some(pairs) => PolylineWidth::PerVertex(pairs),
        None => PolylineWidth::None,
    })
}

/// `width` / `widths` option of a wide 2D `POLYLINE`. Its vertices are read
/// through the renderer's own wide view (spline frame dropped, each vertex's
/// `[start, end]` width, the polyline's default 40/41 when it sets none), so
/// the decompiled code keeps the width the drawing shows. A single uniform
/// width is written as `width`, anything tapered or mixed as `widths`. `Err`
/// when the widths cannot be written as stored, so the caller counts the loss.
pub(super) fn polyline2d_width_opt(p: &acadrust::entities::Polyline2D) -> Result<String, ()> {
    Ok(fmt_polyline_width(&polyline2d_width(p)?))
}

/// Width of a 2D `POLYLINE`, shared by its code option and its `entities`
/// record, read through the renderer's wide view (`polyline2d_wide_view`, the
/// single home of the default-40/41 rule). `Err` when the widths cannot be
/// written as stored. Nothing for a thin polyline, and nothing for one whose
/// hidden spline frame is corrupt: `emit_curve_js` refuses that curve itself
/// as `Polyline2D(corrupt_frame)`, thin or wide, like the renderer.
fn polyline2d_width(p: &acadrust::entities::Polyline2D) -> Result<PolylineWidth, ()> {
    match crate::rich_ir::normalize::polyline2d_wide_view(p) {
        Some(lp) => polyline2d_width_form(&lp),
        None => Ok(PolylineWidth::None),
    }
}

/// Width entry of a wide LWPOLYLINE's or 2D `POLYLINE`'s `entities` record,
/// from the same [`PolylineWidth`] as its `width` / `widths` code option: one
/// uniform width as `width`, anything tapered or mixed as `widths`, and
/// nothing for a thin polyline or a width the code leaves out too.
fn record_polyline_width(width: Result<PolylineWidth, ()>, rec: &mut Value) {
    match width {
        Ok(PolylineWidth::Uniform(w)) => rec["width"] = json!(w),
        Ok(PolylineWidth::PerVertex(pairs)) => rec["widths"] = json!(pairs),
        Ok(PolylineWidth::None) | Err(()) => {}
    }
}

/// Write the stroke an object sets itself onto its `entities` record:
/// `lineweight` (1/100 mm, or "ByBlock"), `linetype` (its stored name),
/// `linetype_scale` when not 1, and a wide LWPOLYLINE or 2D POLYLINE's `width`
/// or `widths`. ByLayer, a scale of 1 and a thin polyline add nothing, as in
/// `code`.
pub(super) fn record_stroke(e: &EntityType, rec: &mut Value) {
    use acadrust::types::LineWeight;
    let c = e.common();
    match c.line_weight {
        LineWeight::Value(n) => rec["lineweight"] = json!(n),
        LineWeight::ByBlock => rec["lineweight"] = json!("ByBlock"),
        LineWeight::ByLayer | LineWeight::Default => {}
    }
    let name = c.linetype.trim();
    if !name.is_empty() && !name.eq_ignore_ascii_case("bylayer") {
        rec["linetype"] = json!(name);
    }
    let s = c.linetype_scale;
    if s.is_finite() && s > 0.0 && s != 1.0 {
        rec["linetype_scale"] = json!(s);
    }
    match e {
        EntityType::LwPolyline(lp) => record_polyline_width(lwpolyline_width_form(lp), rec),
        EntityType::Polyline2D(p2) => record_polyline_width(polyline2d_width(p2), rec),
        _ => {}
    }
}

pub(super) struct ExtStyle<'a> {
    pub target: &'a str,
    pub color: Option<u8>,
    pub stroke: &'a str,
}

/// Whether `d.table` can draw the table again: its rows run along +X (DXF 11/21), it lies in the
/// XY plane facing +Z (210/220/230) and its rows flow down. `d.table` has no option for the rest.
fn table_is_upright(tb: &acadrust::entities::Table) -> bool {
    use cad_kernel::transform::is_ocs_normal_standard_z;
    let h = tb.horizontal_direction;
    let len = h.length();
    // A zero direction is drawn along +X, as `Table::bounding_box` does. Otherwise the unit
    // direction must be +X within the 1e-12 that `is_ocs_normal_standard_z` allows the normal.
    let along_x = len <= 1e-12
        || (h.x / len > 0.0 && (h.y / len).abs() < 1e-12 && (h.z / len).abs() < 1e-12);
    along_x && is_ocs_normal_standard_z(tb.normal) && !tb.rows_flow_up()
}

fn sanitize_table_cell(raw: &str) -> Result<String, &'static str> {
    let normalized = raw.replace('\r', "").replace('\n', " ").replace('\t', " ");
    let cleaned: String = normalized.chars().filter(|c| !c.is_control()).collect();
    check_table_cell_length(&cleaned)?;
    Ok(cleaned)
}

fn check_table_cell_length(text: &str) -> Result<(), &'static str> {
    if text.encode_utf16().count() > 255 {
        return Err("Table(cell_too_long)");
    }
    Ok(())
}

// d.table stores raw MTEXT. Quote literal markup only in the replay script,
// after the JSON record has captured the visible values.
fn escape_table_cells(cells: &mut [Vec<String>]) -> Result<(), &'static str> {
    for text in cells.iter_mut().flatten() {
        if text.contains(['\\', '{', '}']) {
            *text = crate::drawing::escape_mtext_literal(text);
            check_table_cell_length(text)?;
        }
    }
    Ok(())
}

#[test]
fn table_replay_checks_the_encoded_utf16_length() {
    let mut cells = [vec![format!("{}X", "{".repeat(127))]];
    assert_eq!(escape_table_cells(&mut cells), Ok(()));
    assert_eq!(cells[0][0].encode_utf16().count(), 255);
    let mut long = [vec![format!("{}😀", "{".repeat(127))]];
    assert_eq!(escape_table_cells(&mut long), Err("Table(cell_too_long)"));
}

/// A JSON options object written as a JS literal, followed by `stroke`.
fn js_opts(opts: &Value, stroke: &str) -> String {
    let literal = opts.to_string();
    match literal.strip_suffix('}') {
        Some(head) if !stroke.is_empty() => format!("{head}{stroke}}}"),
        _ => literal,
    }
}

/// The `startParamRad`/`endParamRad` options that redraw the parameter span
/// `[start, end]` exactly.
///
/// A complete turn is judged by the kernel's own rule (`positive_sweep`), the
/// same one `entities()`, `measure` and the area code use, so the decompiler
/// never disagrees with them about what is closed. A full ellipse starting at
/// parameter 0 is the `cad.Drawing` default and writes no parameters at all;
/// one that starts elsewhere keeps its start and spans exactly `start + TAU`.
/// Every other span is written with round-trip exact numbers, so a near-full
/// open arc stays open and a closed one never decays into an arc (#878).
pub(super) fn ellipse_param_opts(start: f64, end: f64) -> Option<String> {
    use std::f64::consts::TAU;
    if !start.is_finite() || !end.is_finite() {
        return None;
    }
    if cad_kernel::transform::positive_sweep(start, end) == Some(TAU) {
        let s0 = start.rem_euclid(TAU);
        let s0 = if s0 >= TAU { 0.0 } else { s0 };
        if s0 == 0.0 {
            return Some(String::new());
        }
        return Some(format!(
            ", startParamRad: {}, endParamRad: {}",
            fmt_num_roundtrip(s0)?,
            fmt_num_roundtrip(s0 + TAU)?
        ));
    }
    Some(format!(
        ", startParamRad: {}, endParamRad: {}",
        fmt_num_roundtrip(start)?,
        fmt_num_roundtrip(end)?
    ))
}

/// An ELLIPSE keeps its center and major axis in WCS, but a mirrored -Z normal
/// runs its parameters clockwise in plan view: the point at `t` is the +Z
/// point at `-t`. Such an ellipse is written as the +Z one over `[-end, -start]`.
/// A tilted ellipse is refused, since `cad.Drawing` only draws in plan view.
fn emit_ellipse(
    el: &acadrust::entities::Ellipse,
    handle: &str,
    raw_layer: &str,
    safe_layer: &str,
    style: &ExtStyle<'_>,
) -> Result<(Value, String), &'static str> {
    let mirrored = super::decompiler::ocs_mirrored(el.normal).ok_or("Ellipse(tilted_ocs)")?;
    let (start, end) = if mirrored {
        (-el.end_parameter, -el.start_parameter)
    } else {
        (el.start_parameter, el.end_parameter)
    };
    let invalid = "Ellipse(invalid)";
    let center = fmt_pt(el.center.x, el.center.y).ok_or(invalid)?;
    let major = fmt_pt(el.major_axis.x, el.major_axis.y).ok_or(invalid)?;
    let ratio = finite_parameter(el.minor_axis_ratio).ok_or(invalid)?;
    if ratio <= 0.0 || ratio > 1.0 {
        return Err(invalid);
    }
    let params = ellipse_param_opts(start, end).ok_or(invalid)?;
    let rec = json!({
        "handle": handle,
        "type": "ellipse",
        "layer": raw_layer,
        "center": [el.center.x, el.center.y],
        "axis": [el.major_axis.x, el.major_axis.y],
        "ratio": el.minor_axis_ratio,
        "start_parameter": start,
        "end_parameter": end,
    });
    let line = format!(
        "{}.ellipse({center}, {major}, {}, {{ layer: {}{params}{}{} }});",
        style.target,
        fmt_num(ratio),
        js_str(safe_layer),
        Appearance::new(&el.common, style.color).js(),
        style.stroke
    );
    Ok((rec, line))
}

fn emit_spline(
    sp: &acadrust::entities::Spline,
    handle: &str,
    raw_layer: &str,
    safe_layer: &str,
    style: &ExtStyle<'_>,
) -> Option<(Value, String)> {
    let d = sp.degree as usize;
    if !sp.control_points.is_empty()
        && (1..=10).contains(&sp.degree)
        && sp.control_points.len() > d
        && sp.control_points.len() <= 4096
        && sp.knots.len() == sp.control_points.len() + d + 1
        && sp.knots.iter().all(|k| k.is_finite())
        && sp.knots.windows(2).all(|w| w[0] <= w[1])
    {
        let mut cps: Vec<[f64; 2]> = Vec::with_capacity(sp.control_points.len());
        for p in &sp.control_points {
            cps.push([finite_parameter(p.x)?, finite_parameter(p.y)?]);
        }
        if cps.windows(2).all(|w| w[0] == w[1]) {
            return None;
        }
        let cps_js = fmt_pts(&cps)?;
        let mut opts = json!({
            "degree": sp.degree,
            "knots": sp.knots,
            "closed": sp.flags.closed,
            "periodic": sp.flags.periodic,
            "layer": safe_layer,
        });
        Appearance::new(&sp.common, style.color).options(&mut opts);
        let mut rec = json!({
            "handle": handle,
            "type": "spline",
            "layer": raw_layer,
            "degree": sp.degree,
            "control_points": cps,
            "knots": sp.knots,
            "closed": sp.flags.closed,
            "periodic": sp.flags.periodic,
        });
        if sp.flags.rational && sp.weights.len() == sp.control_points.len() {
            opts["weights"] = json!(sp.weights);
            rec["weights"] = json!(sp.weights);
        }
        let line = format!("{}.splineControl({cps_js}, {});", style.target, js_opts(&opts, style.stroke));
        return Some((rec, line));
    }
    if sp.fit_points.len() >= 2 {
        let fps: Vec<[f64; 2]> = sp.fit_points.iter().map(|p| [p.x, p.y]).collect();
        let fps_js = fmt_pts(&fps)?;
        let mut rec = json!({
            "handle": handle,
            "type": "spline",
            "layer": raw_layer,
            "fit_points": fps,
            "closed": sp.flags.closed,
        });
        let mut opts = json!({ "closed": sp.flags.closed, "layer": safe_layer });
        let [start, end] = cad_kernel::curves::fit_end_tangents(sp);
        for (option, key, tangent) in [("startTangent", "start_tangent", start), ("endTangent", "end_tangent", end)] {
            if let Some(t) = tangent.filter(|t| t.x != 0.0 || t.y != 0.0) {
                opts[option] = json!([t.x, t.y]);
                rec[key] = json!([t.x, t.y]);
            }
        }
        if let Some(knots) = [(1, "centripetal"), (2, "uniform")].iter().find(|k| k.0 == sp.knot_parameterization) {
            opts["parameterization"] = json!(knots.1);
            rec["parameterization"] = json!(knots.1);
        }
        Appearance::new(&sp.common, style.color).options(&mut opts);
        return Some((rec, format!("{}.splineFit({fps_js}, {});", style.target, js_opts(&opts, style.stroke))));
    }
    None
}

fn emit_multileader(
    ml: &acadrust::entities::MultiLeader,
    handle: &str,
    raw_layer: &str,
    safe_layer: &str,
    style: &ExtStyle<'_>,
) -> Result<(Value, String), &'static str> {
    let color_opt = Appearance::new(&ml.common, style.color).js();
    let receiver = style.target;
    let root = ml.context.leader_roots.first().ok_or("MultiLeader(no_root)")?;
    let qax = finite_parameter(ml.context.content_base_point.x).ok_or("MultiLeader(invalid)")?;
    let qay = finite_parameter(ml.context.content_base_point.y).ok_or("MultiLeader(invalid)")?;
    let at = [ml.context.content_base_point.x, ml.context.content_base_point.y];
    let mut tips: Vec<[f64; 2]> = Vec::new();
    for ln in &root.lines {
        if let Some(p) = ln.points.first() {
            let qpx = finite_parameter(p.x).ok_or("MultiLeader(invalid)")?;
            let qpy = finite_parameter(p.y).ok_or("MultiLeader(invalid)")?;
            if [qpx, qpy] != [qax, qay] {
                tips.push([p.x, p.y]);
            }
        }
    }
    if tips.is_empty() || tips.len() > 32 {
        return Err("MultiLeader(no_tips)");
    }
    // The same reading as MTEXT: `d.multileader()` writes a line break as `\P` and escapes `\`,
    // `{`, `}`, so the lines and those characters come back exactly.
    let text = sanitize_mtext_value(&mtext_plain_text(&ml.context.text_string))
        .ok_or("MultiLeader(invalid_text)")?;
    let h = finite_parameter(ml.context.text_height)
        .filter(|&v| v > 0.0)
        .ok_or("MultiLeader(invalid_height)")?;
    let tips_js = fmt_pts(&tips).ok_or("MultiLeader(invalid)")?;
    let at_js = fmt_pt(at[0], at[1]).ok_or("MultiLeader(invalid)")?;
    Ok((
        json!({
            "handle": handle,
            "type": "multileader",
            "layer": raw_layer,
            "points": tips,
            "at": at,
            "value": text,
            "height": h,
        }),
        format!(
            "{receiver}.multileader({tips_js}, {at_js}, {}, {{ layer: {}, height: {}{color_opt}{} }});",
            js_str(&text),
            js_str(safe_layer),
            fmt_num(h),
            style.stroke
        ),
    ))
}

pub(super) struct ExtSource<'a> {
    pub doc: &'a acadrust::CadDocument,
    pub handle: &'a str,
    pub raw_layer: &'a str,
    pub safe_layer: &'a str,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ExtLosses {
    pub formula_cells: usize,
    pub numeric_cells: usize,
}

fn table_cells(
    doc: &acadrust::CadDocument,
    tb: &acadrust::entities::Table,
    losses: &mut ExtLosses,
) -> Result<Vec<Vec<String>>, &'static str> {
    use acadrust::entities::{CellType, CellValueType, TableCellContentType};
    let decode = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let mut cells = Vec::with_capacity(tb.rows.len());
    for row in &tb.rows {
        let mut values = Vec::with_capacity(tb.columns.len());
        for col in 0..tb.columns.len() {
            let Some(cell) = row.cells.get(col) else {
                values.push(String::new());
                continue;
            };
            let text = crate::text_decode::resolve_table_cell_text_with_ctx(
                doc,
                &decode,
                tb.common.handle,
                cell,
            );
            values.push(sanitize_table_cell(&text)?);
            // A block cell's legacy handle names its block record. A text cell's
            // handle and per-content FIELD links cannot survive literal replay.
            let legacy_field = cell.cell_type == CellType::Text
                && cell.value_handle.is_some_and(|h| h.value() != 0);
            let content_field = cell.contents.iter().any(|c| {
                c.content_type == TableCellContentType::Field
                    || c.field_handle.is_some_and(|h| h.value() != 0)
            });
            if legacy_field || content_field {
                losses.formula_cells += 1;
            } else if cell.contents.iter().any(|c| {
                matches!(c.value.value_type, CellValueType::Long | CellValueType::Double)
                    && c.value.display().is_empty()
                    && c.value.numeric_value.is_finite()
            }) {
                losses.numeric_cells += 1;
            }
        }
        cells.push(values);
    }
    Ok(cells)
}

#[test]
fn decompiler_table_cells_resolve_links_and_numeric_fallbacks_once() {
    use acadrust::entities::{CellContent, CellType, CellValueType, TableBuilder};
    use acadrust::objects::{Field, ObjectType};
    let mut doc = acadrust::CadDocument::new();
    let handle = doc.allocate_handle();
    let mut field = Field::default();
    field.handle = handle;
    field.value_string = "42".into();
    doc.objects.insert(handle, ObjectType::Field(Box::new(field)));

    let mut table = TableBuilder::new(1, 5).build();
    let mut link = CellContent::text("");
    link.field_handle = Some(handle);
    let linked = table.cell_mut(0, 0).unwrap();
    linked.contents = vec![CellContent::text("Total"), link];
    linked.value_handle = Some(handle);
    table.cell_mut(0, 1).unwrap().value_handle = Some(handle);
    let mut number = CellContent::text("");
    number.value.value_type = CellValueType::Double;
    number.value.numeric_value = 12.5;
    table.cell_mut(0, 2).unwrap().contents = vec![number];
    let block = table.cell_mut(0, 3).unwrap();
    block.cell_type = CellType::Block;
    block.value_handle = Some(doc.allocate_handle());
    table.rows[0].cells.truncate(4);

    let mut losses = ExtLosses::default();
    let cells = table_cells(&doc, &table, &mut losses).unwrap();
    assert_eq!(cells[0], ["Total 42", "42", "12.5", "", ""]);
    assert_eq!(losses.formula_cells, 2);
    assert_eq!(losses.numeric_cells, 1);
}

/// Return losses only for an emitted entity. A refused table is counted once
/// by its caller even if we had already inspected some of its cells.
pub(super) fn try_emit_extended(
    e: &EntityType,
    source: ExtSource<'_>,
    style: &ExtStyle<'_>,
    entities_json: &mut Option<Vec<Value>>,
    code: &mut String,
) -> Result<Option<ExtLosses>, &'static str> {
    let ExtSource { doc, handle, raw_layer, safe_layer } = source;
    let mut losses = ExtLosses::default();
    let appearance = Appearance::new(e.common(), style.color);
    let color_opt = appearance.js();
    let receiver = style.target;
    let emitted: Option<(Value, String)> = match e {
        EntityType::Point(p) => {
            let pt = fmt_pt(p.location.x, p.location.y).ok_or("Point(invalid)")?;
            Some((
                json!({ "handle": handle, "type": "point", "layer": raw_layer, "at": [p.location.x, p.location.y] }),
                format!("{receiver}.point({pt}, {{ layer: {}{color_opt}{} }});", js_str(safe_layer), style.stroke),
            ))
        }
        EntityType::Wipeout(w) => {
            let mut pts: Vec<[f64; 2]> = w
                .world_boundary_vertices()
                .into_iter()
                .map(|v| [v.x, v.y])
                .collect();
            if pts.len() >= 2 && pts.first() == pts.last() {
                pts.pop();
            }
            if pts.len() < 3 {
                return Err("Wipeout(degenerate)");
            }
            let pts_js = fmt_pts(&pts).ok_or("Wipeout(invalid)")?;
            Some((
                json!({ "handle": handle, "type": "wipeout", "layer": raw_layer, "points": pts }),
                format!("{receiver}.wipeout({pts_js}, {{ layer: {}{color_opt}{} }});", js_str(safe_layer), style.stroke),
            ))
        }
        EntityType::Ellipse(el) => Some(emit_ellipse(el, handle, raw_layer, safe_layer, style)?),
        EntityType::Spline(sp) => Some(emit_spline(sp, handle, raw_layer, safe_layer, style).ok_or("Spline(unsupported)")?),
        EntityType::Hatch(h) => Some(hatch_to_js_and_json(h, handle, raw_layer, safe_layer, style)?),
        EntityType::Leader(l) => {
            if l.vertices.len() < 2 {
                return Err("Leader(degenerate)");
            }
            let pts: Vec<[f64; 2]> = l.vertices.iter().map(|v| [v.x, v.y]).collect();
            let pts_js = fmt_pts(&pts).ok_or("Leader(invalid)")?;
            Some((
                json!({ "handle": handle, "type": "leader", "layer": raw_layer, "points": pts, "arrow": l.arrow_enabled }),
                format!(
                    "{receiver}.leader({pts_js}, {{ layer: {}, arrow: {}{color_opt}{} }});",
                    js_str(safe_layer),
                    l.arrow_enabled,
                    style.stroke
                ),
            ))
        }
        EntityType::MultiLeader(ml) => Some(emit_multileader(ml, handle, raw_layer, safe_layer, style)?),
        EntityType::Table(tb) => {
            let nrows = tb.rows.len();
            let ncols = tb.columns.len();
            if nrows == 0 || ncols == 0 {
                return Err("Table(empty)");
            }
            // `table_cells` builds exactly nrows × ncols cells (padding unstored ones), the shape
            // `d.table` checks on replay, so both sides ask one question before any allocation.
            if !accepts_table_grid(nrows, ncols) {
                return Err("Table(too_many_cells)");
            }
            let mut cells = table_cells(doc, tb, &mut losses)?;
            // `d.table` replays exact per-column widths and per-row heights; any size it cannot
            // take (zero, negative, non-finite) is reported instead of being clamped (#1183).
            let widths: Vec<f64> = tb.columns.iter().map(|c| c.width).collect();
            let heights: Vec<f64> = tb.rows.iter().map(|r| r.height).collect();
            if widths.iter().chain(&heights).any(|v| !v.is_finite() || *v <= 0.0) {
                return Err("Table(invalid)");
            }
            if !table_is_upright(tb) {
                return Err("Table(direction)");
            }
            // One height keeps the familiar `row_height`; differing heights need `row_heights`.
            let (height_key, height_value) = if heights.iter().all(|&h| h == heights[0]) {
                ("row_height", json!(heights[0]))
            } else {
                ("row_heights", json!(heights))
            };
            let at = [tb.insertion_point.x, tb.insertion_point.y];
            let at_js = fmt_pt(at[0], at[1]).ok_or("Table(invalid)")?;
            let mut opts = json!({
                "layer": safe_layer,
                "column_widths": widths,
            });
            opts[height_key] = height_value.clone();
            appearance.options(&mut opts);
            let mut rec = json!({
                "handle": handle,
                "type": "table",
                "layer": raw_layer,
                "at": at,
                "cells": cells,
                "column_widths": widths,
            });
            rec[height_key] = height_value;
            escape_table_cells(&mut cells)?;
            let cells_json = json!(cells);
            Some((
                rec,
                format!("{receiver}.table({at_js}, {cells_json}, {});", js_opts(&opts, style.stroke)),
            ))
        }
        _ => None,
    };
    let Some((mut rec, line)) = emitted else {
        return Ok(None);
    };
    appearance.record(&mut rec);
    if let Some(list) = entities_json.as_mut() {
        list.push(rec);
    }
    let _ = writeln!(code, "{line}");
    Ok(Some(losses))
}

pub(super) fn decompile_angular_3pt_dim(
    da: &acadrust::entities::DimensionAngular3Pt,
    handle: &str,
    layer: &str,
    (appearance, stroke): (Appearance, &str),
    entities_json: &mut Vec<Value>,
    code: &mut String,
) -> bool {
    let v = da.angle_vertex;
    let p1 = da.first_point;
    let p2 = da.second_point;
    let arc_pt = da.definition_point;
    let offset = (arc_pt.x - v.x).hypot(arc_pt.y - v.y);
    let mut rec = json!({
        "handle": handle,
        "type": "dimension",
        "subtype": "angular",
        "layer": layer,
        "vertex": [v.x, v.y],
        "from": [p1.x, p1.y],
        "to": [p2.x, p2.y],
        "dim_line_point": [arc_pt.x, arc_pt.y],
        "offset": offset,
    });
    appearance.record(&mut rec);
    entities_json.push(rec);
    if !offset.is_finite() || offset <= 1e-9 {
        return false;
    }
    // The arc point, not just its radius: it says which of the two sectors
    // between the rays is measured, the reflex one included.
    let _ = writeln!(
        code,
        "d.raw({{ type: \"dimension\", mode: \"angular\", layer: {}, vertex: [{}, {}], from: [{}, {}], to: [{}, {}], dim_line_point: [{}, {}]{} }});",
        js_str(layer),
        fmt_num(v.x),
        fmt_num(v.y),
        fmt_num(p1.x),
        fmt_num(p1.y),
        fmt_num(p2.x),
        fmt_num(p2.y),
        fmt_num(arc_pt.x),
        fmt_num(arc_pt.y),
        appearance.js() + stroke,
    );
    true
}
