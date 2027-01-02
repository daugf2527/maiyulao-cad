//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
use super::*;

pub(super) fn build_style_font_map(doc: &CadDocument) -> HashMap<String, String> {
    let mut map = HashMap::with_capacity(doc.text_styles.len() + 1);
    for st in doc.text_styles.iter() {
        let font = if !st.font_file.trim().is_empty() {
            st.font_file.trim().to_string()
        } else if !st.big_font_file.trim().is_empty() {
            st.big_font_file.trim().to_string()
        } else {
            st.true_type_font.trim().to_string()
        };
        map.insert(st.name.to_ascii_lowercase(), font);
    }
    crate::text_decode::alias_empty_text_style_to_standard(&mut map);
    map
}

#[cfg(test)]
mod empty_style_font_tests {
    use super::*;

    #[test]
    fn scene_style_font_map_reads_an_empty_style_name_as_standard() {
        let mut doc = CadDocument::new();
        {
            let st = doc.text_styles.get_mut("Standard").expect("Standard");
            st.font_file = "tssdeng.shx".to_string();
        }
        let map = build_style_font_map(&doc);
        assert_eq!(resolve_style_font(&map, ""), "tssdeng.shx");
        assert_eq!(resolve_style_font(&map, ""), resolve_style_font(&map, "STANDARD"));
        assert_eq!(resolve_style_font(&map, "NO_SUCH_STYLE"), "");
    }
}

pub(super) fn resolve_style_font<'a>(style_fonts: &'a HashMap<String, String>, style_name: &str) -> &'a str {
    style_fonts
        .get(&style_name.to_ascii_lowercase())
        .map(|s| s.as_str())
        .unwrap_or("")
}

/// TEXT value decoded the way `query` reports it (without FIELD resolution or
/// SHX fonts next to the drawing).
pub fn decoded_text_value(doc: &CadDocument, t: &acadrust::entities::Text) -> String {
    let style_fonts = build_style_font_map(doc);
    let decoded = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None)
        .decode_text(&t.value, resolve_style_font(&style_fonts, &t.style));
    crate::decode_ctx::single_line_visible_text(&decoded)
        .unwrap_or_default()
        .to_string()
}

pub fn viewport_model_to_paper_mat(vp: &Viewport) -> SceneMat2D {
    SceneMat2D::projected(viewport_placement(vp))
}

/// Compose DCS once, before projecting block-local geometry to paper.
pub fn viewport_placement(vp: &Viewport) -> Mat4 {
    let scale = if vp.view_height.abs() > 1e-9 {
        vp.height / vp.view_height
    } else {
        1.0
    };
    let camera = cad_kernel::transform::OrthoCamera3D::from_viewport(vp);
    let [ux, uy, uz] = camera.right;
    let [vx, vy, vz] = camera.up;
    let dcs = Mat4([
        ux, uy, uz, 0.,
        vx, vy, vz, 0.,
        0., 0., 1., 0.,
        0., 0., 0., 1.,
    ]);
    let target = vp.view_target;
    // DXF stores a PaperSpace viewport's view center (group 12) in the *rotated* view frame
    // (`DCS = R(twist) * WCS`): for a twisted viewport the stored center is rotated by
    // `twist_angle` relative to the model point it actually centers. Model geometry must
    // therefore be rotated by `+twist_angle` into that frame before subtracting `view_center`.
    // (Using `-twist_angle` mirrored the projection for any viewport with a non-zero twist,
    // pushing the whole plan far outside the viewport clip and rendering the sheet empty.)
    Mat4::translation(vp.center.x - scale * vp.view_center.x, vp.center.y - scale * vp.view_center.y, 0.)
        .mul(&Mat4::scale(scale, scale, 1.))
        .mul(&Mat4::rotation_z(vp.twist_angle))
        .mul(&dcs)
        .mul(&Mat4::translation(-target.x, -target.y, -target.z))
}

pub fn is_renderable_ps_viewport(vp: &Viewport) -> bool {
    vp.id >= 2
        && vp.is_on()
        && !vp.status.is_off
        && !vp.off_screen
        && vp.dxf_status.map_or(true, |s| s > 0)
        && vp.width.is_finite()
        && vp.height.is_finite()
        && vp.view_height.is_finite()
        && vp.width > 1e-12
        && vp.height > 1e-12
        && vp.view_height > 1e-12
}

fn strip_closing_dup(pts: &mut Vec<[f64; 2]>) {
    if pts.len() >= 3 {
        if let (Some(first), Some(last)) = (pts.first().copied(), pts.last().copied()) {
            if (first[0] - last[0]).hypot(first[1] - last[1]) < 1e-9 {
                pts.pop();
            }
        }
    }
}

fn sample_spline_2d(sp: &acadrust::entities::Spline) -> Vec<[f64; 2]> {
    let Ok(trace) = crate::curves::trace_spline(sp, |p| p) else {
        return Vec::new();
    };
    let parts: Vec<(Vec<[f64; 2]>, f64)> = trace
        .parts
        .into_iter()
        .filter_map(|part| {
            let pts: Vec<[f64; 2]> = part
                .points
                .into_iter()
                .filter(|p| p.x.is_finite() && p.y.is_finite())
                .map(|p| [p.x, p.y])
                .collect();
            (pts.len() >= 2).then_some((pts, part.length_xy))
        })
        .collect();
    if parts.is_empty() {
        return Vec::new();
    }
    if parts.len() == 1 {
        let Some((mut out, _)) = parts.into_iter().next() else {
            return Vec::new();
        };
        strip_closing_dup(&mut out);
        return out;
    }
    // Check whether multi-part pen-up segments form a continuous corner-split chain.
    let is_chain = parts.windows(2).all(|w| {
        match (w[0].0.last().copied(), w[1].0.first().copied()) {
            (Some(a), Some(b)) => (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-6,
            _ => false,
        }
    });
    if is_chain {
        let mut merged: Vec<[f64; 2]> = Vec::new();
        for (pts, _) in parts {
            for p in pts {
                let is_dup = merged
                    .last()
                    .is_some_and(|prev| (prev[0] - p[0]).hypot(prev[1] - p[1]) < 1e-9);
                if !is_dup {
                    merged.push(p);
                }
            }
        }
        strip_closing_dup(&mut merged);
        return merged;
    }
    // Disjoint pen-up parts: pick the dominant closed/polygonal contour (largest enclosed area,
    // breaking ties by arc length) instead of silently dropping the entire viewport clip.
    let mut best: Option<(bool, f64, f64, Vec<[f64; 2]>)> = None;
    for (pts, length_xy) in &parts {
        let is_closed = match (pts.first().copied(), pts.last().copied()) {
            (Some(a), Some(b)) => (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-6,
            _ => false,
        };
        let mut cand = pts.clone();
        strip_closing_dup(&mut cand);
        if cand.len() < 3 {
            continue;
        }
        let area = cad_kernel::geom2d::contour_signed_area(&cand).abs();
        let len = if length_xy.is_finite() { *length_xy } else { 0.0 };
        let replace = match &best {
            None => true,
            Some((best_closed, best_area, best_len, _)) => {
                (is_closed, area > 1e-12) > (*best_closed, *best_area > 1e-12)
                    || ((is_closed == *best_closed && (area > 1e-12) == (*best_area > 1e-12))
                        && (area > *best_area + 1e-12
                            || ((area - *best_area).abs() <= 1e-12 && len > *best_len)))
            }
        };
        if replace {
            best = Some((is_closed, area, len, cand));
        }
    }
    if let Some((_, _, _, pts)) = best {
        return pts;
    }
    // Fallback when individual disjoint parts each have < 3 points: merge valid contour vertices.
    let mut merged: Vec<[f64; 2]> = Vec::new();
    for (pts, _) in parts {
        for p in pts {
            let is_dup = merged
                .last()
                .is_some_and(|prev| (prev[0] - p[0]).hypot(prev[1] - p[1]) < 1e-9);
            if !is_dup {
                merged.push(p);
            }
        }
    }
    strip_closing_dup(&mut merged);
    merged
}

/// Extract non-rectangular PaperSpace `Viewport` clip polygon from `vp.clip_boundary_handle`
/// (supporting `LwPolyline` with bulge arcs, `Polyline2D`, `Circle`, `Ellipse`, `Spline`).
/// Returns `None` for plain rectangular viewports (`clip_boundary_handle.is_null()`).
pub fn extract_viewport_clip_polygon(doc: &CadDocument, vp: &Viewport) -> Option<Vec<[f64; 2]>> {
    if vp.clip_boundary_handle.is_null() {
        return None;
    }
    let entity = doc.get_entity(vp.clip_boundary_handle)?;
    // Same defined-geometry rule the loader probe uses for `invalid_coordinates`
    // (`poly_rule::lwpolyline_is_valid` / `polyline2d_is_valid` / `polyline3d_is_valid`,
    // `conic_rule::circle_is_valid` / `ellipse_is_valid`, spline control/fit points). A NaN/Inf
    // bulge would otherwise degrade to a chord, a NaN/Inf normal would fall back to +Z and an
    // out-of-range center/radius/vertex Z would be sampled, all silently clipping the viewport
    // to a shape the boundary never named. An undefined boundary clips nothing: `None`, which
    // callers already treat as an invalid (non-null handle) clip.
    if crate::text_decode::entity_has_invalid_coords(entity) {
        return None;
    }
    let pts: Vec<[f64; 2]> = match entity {
        EntityType::LwPolyline(lp) => {
            crate::curves::viewport_bulge_poly(
                lp.vertices.iter().map(|v| ([v.location.x, v.location.y], v.bulge)),
                lp.is_closed, lp.elevation, lp.normal,
            )
        }
        EntityType::Polyline2D(pl) => {
            crate::curves::viewport_bulge_poly(
                cad_kernel::entity_geom::polyline::polyline2d_curve(pl)
                    .iter()
                    .map(|v| ([v.location.x, v.location.y], v.bulge)),
                pl.flags.is_closed(), pl.elevation, pl.normal,
            )
        }
        EntityType::Circle(ci) => {
            if !ci.radius.is_finite() || ci.radius <= 1e-9 {
                return None;
            }
            // 128 segments keeps inscribed-polygon area error <= 0.04% (< 1e-3 relative tolerance).
            let arc = cad_kernel::transform::Mat4::IDENTITY.project_circle(
                ci.center,
                ci.radius,
                ci.normal,
                0.0,
                TAU,
            )?;
            arc.sample(cad_kernel::curves::ArcStepPolicy::Fixed(128), false)
        }
        EntityType::Ellipse(el) => {
            let a = el.major_axis_length();
            let b = el.minor_axis_length();
            if !a.is_finite() || !b.is_finite() || a <= 1e-9 || b.abs() <= 1e-9 {
                return None;
            }
            let arc = cad_kernel::transform::Mat4::IDENTITY.project_ellipse(el)?;
            let is_full = arc.full();
            let policy = if is_full {
                cad_kernel::curves::ArcStepPolicy::Fixed(128)
            } else {
                cad_kernel::curves::ArcStepPolicy::MaxAngle {
                    rad: PI / 48.0,
                    min: 16,
                    max: 128,
                }
            };
            arc.sample(policy, !is_full)
        }
        EntityType::Spline(sp) => sample_spline_2d(sp),
        EntityType::Polyline(pl) => pl
            .vertices
            .iter()
            .filter(|v| v.location.x.is_finite() && v.location.y.is_finite())
            .map(|v| [v.location.x, v.location.y])
            .collect(),
        EntityType::Polyline3D(pl) => cad_kernel::entity_geom::polyline::polyline3d_curve(pl)
            .iter()
            .filter(|v| v.position.x.is_finite() && v.position.y.is_finite())
            .map(|v| [v.position.x, v.position.y])
            .collect(),
        _ => return None,
    };

    if pts.len() >= 3 {
        Some(pts)
    } else {
        None
    }
}

/// Single canonical PaperSpace non-rectangular `VPCLIP` polygon extractor so `render`, `pdf`,
/// `inspect`, `query`, `measure`, `loops`, `audit`, and `diff` share 100% identical clipping.
#[inline]
pub fn extract_vp_clip_polygon_paper(doc: &CadDocument, vp: &Viewport) -> Option<Vec<[f64; 2]>> {
    extract_viewport_clip_polygon(doc, vp)
}

pub(super) fn bbox_passes_vp_clip(bb: [f64; 4], vp_box: [f64; 4], clip: Option<&ActiveClip>) -> bool {
    boxes_intersect(bb, vp_box) && clip.is_none_or(|c| c.passes_box(bb))
}

#[derive(Clone)]
pub struct ActiveClip {
    pub(super) ring: Arc<geo::LineString<f64>>,
    pub(super) inverted: bool,
}

impl ActiveClip {
    pub fn new(poly: Vec<[f64; 2]>, inverted: bool) -> Self {
        Self::from_slice(&poly, inverted)
    }

    pub(super) fn from_slice(poly: &[[f64; 2]], inverted: bool) -> Self {
        let mut ring: geo::LineString = poly.iter().copied().collect();
        ring.close();
        Self { ring: Arc::new(ring), inverted }
    }

    pub fn passes(&self, x: f64, y: f64) -> bool {
        use geo::coordinate_position::{coord_pos_relative_to_ring, CoordPos};
        let inside = self.ring.0.len() >= 4
            && coord_pos_relative_to_ring(geo::Coord { x, y }, &self.ring) != CoordPos::Outside;
        inside != self.inverted
    }

    pub(super) fn boundary_meets_box(&self, bbox: [f64; 4]) -> bool {
        use geo::Intersects;
        let rect = geo::Rect::new([bbox[0], bbox[1]], [bbox[2], bbox[3]]);
        self.ring.lines().any(|line| rect.intersects(&line))
    }

    pub fn passes_box(&self, bbox: [f64; 4]) -> bool {
        self.boundary_meets_box(bbox) || self.passes(bbox[0], bbox[1])
    }

    pub fn contains_box(&self, bbox: [f64; 4]) -> bool {
        // A box disjoint from the ring has a constant inside/outside classification.
        !self.boundary_meets_box(bbox) && self.passes(bbox[0], bbox[1])
    }

    /// Filter `bbox` against this clip (returning `None` if disjoint / completely excluded by an
    /// inverted clip) and clamp to the clip's finite AABB when non-inverted.
    pub fn clamp_box(&self, bbox: (f64, f64, f64, f64)) -> Option<(f64, f64, f64, f64)> {
        let arr = [bbox.0, bbox.1, bbox.2, bbox.3];
        if !arr.iter().all(|v| v.is_finite()) || bbox.0 > bbox.2 || bbox.1 > bbox.3 || !self.passes_box(arr) {
            return None;
        }
        if self.inverted {
            return Some(bbox);
        }
        let mut cx0 = f64::INFINITY;
        let mut cy0 = f64::INFINITY;
        let mut cx1 = f64::NEG_INFINITY;
        let mut cy1 = f64::NEG_INFINITY;
        for c in &self.ring.0 {
            if c.x.is_finite() && c.y.is_finite() {
                cx0 = cx0.min(c.x);
                cy0 = cy0.min(c.y);
                cx1 = cx1.max(c.x);
                cy1 = cy1.max(c.y);
            }
        }
        let ix0 = bbox.0.max(cx0);
        let iy0 = bbox.1.max(cy0);
        let ix1 = bbox.2.min(cx1);
        let iy1 = bbox.3.min(cy1);
        (ix0 <= ix1 && iy0 <= iy1 && ix0.is_finite() && iy0.is_finite() && ix1.is_finite() && iy1.is_finite())
            .then_some((ix0, iy0, ix1, iy1))
    }

    /// Exact 2D segment clipping across a chain of `ActiveClip`s (handling polygonal, rotated,
    /// and inverted `XCLIP`s) returning the tight AABB of surviving sub-segments.
    pub fn clip_segments_bbox(
        clips: &[Self],
        p0: (f64, f64),
        p1: (f64, f64),
    ) -> Option<(f64, f64, f64, f64)> {
        if !p0.0.is_finite() || !p0.1.is_finite() || !p1.0.is_finite() || !p1.1.is_finite() {
            return None;
        }
        if (p1.0 - p0.0).hypot(p1.1 - p0.1)
            <= cad_kernel::ScaleContext::segment_zero_eps([p0.0, p0.1], [p1.0, p1.1])
        {
            return clips.iter().all(|c| c.passes(p0.0, p0.1)).then_some((p0.0, p0.1, p0.0, p0.1));
        }
        let mut segs: Vec<Vec<[f64; 2]>> = vec![vec![[p0.0, p0.1], [p1.0, p1.1]]];
        for clip in clips {
            if clip.ring.0.len() < 4 {
                if !clip.inverted {
                    return None;
                }
                continue;
            }
            let raw_ring: Vec<[f64; 2]> = clip.ring.0[..clip.ring.0.len() - 1]
                .iter()
                .map(|c| [c.x, c.y])
                .collect();
            let ccw = ccw_ring(&raw_ring);
            let masks = [ccw.as_ref()];
            let rule = ClipRule {
                invert: clip.inverted,
                boundary_included: true,
            };
            let mut next_segs = Vec::new();
            for chain in segs {
                let clipped = chain.clip_by_as::<i64>(&masks, FillRule::NonZero, rule);
                for sub in clipped {
                    if sub.len() >= 2 {
                        next_segs.push(sub);
                    }
                }
            }
            if next_segs.is_empty() {
                return None;
            }
            segs = next_segs;
        }
        let mut xmin = f64::INFINITY;
        let mut ymin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        let mut any = false;
        for chain in segs {
            for [x, y] in chain {
                if x.is_finite() && y.is_finite() {
                    xmin = xmin.min(x);
                    ymin = ymin.min(y);
                    xmax = xmax.max(x);
                    ymax = ymax.max(y);
                    any = true;
                }
            }
        }
        (any && xmin <= xmax && ymin <= ymax).then_some((xmin, ymin, xmax, ymax))
    }
}

/// Single shared annotative-scale visibility & full 2D affine placement-override evaluator
/// consumed by `scene_ir`, `rich_ir`, and `inspect_engine`.
///
/// Returns `None` when the entity is annotative and hidden at `active_scale_name`; otherwise
/// returns `Some(SceneMat2D)` encoding the full per-scale override transform (`override_location`,
/// `override_rotation`, and `override_scale_factor`) around the entity's base anchor point.
#[inline]
pub fn evaluate_entity_annotative_mat2d(
    doc: &CadDocument,
    e: &EntityType,
    active_scale_name: &str,
) -> Option<SceneMat2D> {
    let c: &EntityCommon = e.common();
    if c.xdictionary_handle.is_none() {
        return Some(SceneMat2D::identity());
    }
    let anno = crate::host_evaluate_annotative(doc, c, active_scale_name);
    if !anno.is_annotative {
        return Some(SceneMat2D::identity());
    }
    if !anno.visible {
        return None;
    }
    let base_info: Option<((f64, f64), f64, (f64, f64))> = match e {
        EntityType::Text(t) => Some(((t.insertion_point.x, t.insertion_point.y), t.rotation, (1.0, 1.0))),
        EntityType::MText(m) => Some((
            (m.insertion_point.x, m.insertion_point.y),
            crate::mtext_layout::mtext_rotation(m),
            (1.0, 1.0),
        )),
        other => cad_kernel::as_insert(other).map(|ins| {
            (
                (ins.insert_point.x, ins.insert_point.y),
                ins.rotation,
                (ins.x_scale(), ins.y_scale()),
            )
        }),
    };
    let Some(((bx, by), base_rot, (base_sx, base_sy))) = base_info else {
        return Some(SceneMat2D::identity());
    };
    let (tx_target, ty_target) = anno
        .override_location
        .filter(|loc| loc[0].is_finite() && loc[1].is_finite())
        .map(|loc| (loc[0], loc[1]))
        .unwrap_or((bx, by));
    let d_rot = anno
        .override_rotation
        .filter(|r| r.is_finite())
        .map(|r| r - base_rot)
        .unwrap_or(0.0);
    let (rsx, rsy) = anno
        .override_scale_factor
        .filter(|sf| sf[0].is_finite() && sf[1].is_finite() && sf[0].abs() > 1e-9 && sf[1].abs() > 1e-9)
        .map(|sf| {
            let sx = if base_sx.abs() > 1e-9 { sf[0] / base_sx } else { sf[0] };
            let sy = if base_sy.abs() > 1e-9 { sf[1] / base_sy } else { sf[1] };
            (sx, sy)
        })
        .unwrap_or((1.0, 1.0));
    let has_shift = (tx_target - bx).abs() > cad_kernel::ScaleContext::coord_eq_eps(tx_target, bx)
        || (ty_target - by).abs() > cad_kernel::ScaleContext::coord_eq_eps(ty_target, by);
    let has_rot = d_rot.abs() > 1e-9;
    let has_scale = (rsx - 1.0).abs() > 1e-9 || (rsy - 1.0).abs() > 1e-9;
    if !has_shift && !has_rot && !has_scale {
        return Some(SceneMat2D::identity());
    }
    let cr = d_rot.cos();
    let sr = d_rot.sin();
    // M = T(target) * R(d_rot) * S(rsx, rsy) * T(-base)
    let a = cr * rsx;
    let b = -sr * rsy;
    let c_m = sr * rsx;
    let d = cr * rsy;
    Some(SceneMat2D {
        a,
        b,
        c: c_m,
        d,
        tx: tx_target - (a * bx + b * by),
        ty: ty_target - (c_m * bx + d * by),
    })
}

/// Backward-compatible wrapper returning only the `(dx, dy)` translation component.
#[inline]
pub fn evaluate_entity_annotative_shift(
    doc: &CadDocument,
    e: &EntityType,
    active_scale_name: &str,
) -> Option<(f64, f64)> {
    evaluate_entity_annotative_mat2d(doc, e, active_scale_name).map(|m| (m.tx, m.ty))
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{LwPolyline, LwVertex, Viewport};
    use acadrust::types::Vector2;

    #[test]
    fn vpclip_polygon_area_preserves_precision_under_1e7_geodetic_offset() {
        // Two concentric clip polygons shifted to Gauss-Kruger scale (+1e7, +1e7).
        // An unshifted shoelace sum loses ~14 digits of precision at 1e7.
        let ox = 1.0e7_f64;
        let oy = 2.0e7_f64;
        let mut doc = CadDocument::new();
        let mut pl = LwPolyline::new();
        pl.is_closed = true;
        for (x, y) in [
            (ox, oy),
            (ox + 10.0, oy),
            (ox + 10.0, oy + 5.0),
            (ox, oy + 5.0),
        ] {
            pl.vertices.push(LwVertex::new(Vector2::new(x, y)));
        }
        let handle = doc.add_entity(EntityType::LwPolyline(pl)).unwrap();
        let mut vp = Viewport::new();
        vp.clip_boundary_handle = handle;
        let poly = extract_viewport_clip_polygon(&doc, &vp).expect("clip polygon extracted");
        let area = cad_kernel::geom2d::contour_signed_area(&poly).abs();
        assert!(
            (area - 50.0).abs() < 1e-6,
            "expected exact 50.0 area under +1e7 geodetic offset, got {area}"
        );
    }

    /// A VPCLIP boundary the loader probe counts as `invalid_coordinates` must clip nothing:
    /// a NaN/Inf bulge used to degrade to a chord, a NaN/Inf normal fell back to +Z, and an
    /// out-of-range center/radius/vertex Z was sampled, each silently clipping the viewport to
    /// a shape the boundary never named.
    #[test]
    fn vpclip_polygon_follows_the_probe_defined_geometry_rule() {
        use acadrust::entities::{
            Circle, Ellipse, Polyline2D, Polyline3D, Vertex2D, Vertex3DPolyline,
        };
        use acadrust::types::Vector3;
        use std::f64::consts::TAU;
        let max = cad_kernel::MAX_SAFE_COORD;
        let square = [(0., 0.), (10., 0.), (10., 10.), (0., 10.)];
        let lw = |bulge: f64, normal: Vector3| {
            let mut lp = LwPolyline::new();
            lp.is_closed = true;
            lp.normal = normal;
            lp.vertices = square
                .iter()
                .map(|&(x, y)| LwVertex::new(Vector2::new(x, y)))
                .collect();
            lp.vertices[0].bulge = bulge;
            EntityType::LwPolyline(lp)
        };
        let p2 = |z: f64, bulge: f64, normal: Vector3| {
            let mut p = Polyline2D::new();
            p.flags.set_closed(true);
            p.normal = normal;
            for &(x, y) in &square {
                p.vertices.push(Vertex2D::new(Vector3::new(x, y, 0.)));
            }
            p.vertices[0].location.z = z;
            p.vertices[0].bulge = bulge;
            EntityType::Polyline2D(Box::new(p))
        };
        let circle = |center: Vector3, radius: f64, normal: Vector3| {
            let mut ci = Circle::new();
            ci.center = center;
            ci.radius = radius;
            ci.normal = normal;
            EntityType::Circle(ci)
        };
        let ellipse = |normal: Vector3| {
            let mut el = Ellipse::new();
            el.normal = normal;
            el.major_axis = Vector3::new(10., 0., 0.);
            el.minor_axis_ratio = 0.5;
            el.start_parameter = 0.;
            el.end_parameter = TAU;
            EntityType::Ellipse(Box::new(el))
        };
        let p3 = |x0: f64| {
            let mut p = Polyline3D::new();
            p.vertices = [(x0, 0.), (10., 0.), (10., 10.), (0., 10.)]
                .into_iter()
                .map(|(x, y)| Vertex3DPolyline::new(Vector3::new(x, y, 0.)))
                .collect();
            EntityType::Polyline3D(Box::new(p))
        };
        let z = Vector3::new(0., 0., 1.);
        let o = Vector3::new(0., 0., 0.);
        let undefined: Vec<EntityType> = vec![
            lw(f64::NAN, z),
            lw(f64::INFINITY, z),
            lw(f64::NEG_INFINITY, z),
            lw(0., Vector3::new(0., 0., f64::NAN)),
            lw(0., Vector3::new(f64::INFINITY, 0., 1.)),
            p2(f64::INFINITY, 0., z),
            p2(1e300, 0., z),
            p2(0., f64::NAN, z),
            p2(0., 0., Vector3::new(0., f64::NEG_INFINITY, 1.)),
            circle(o, 5., Vector3::new(0., 0., f64::NAN)),
            circle(o, 5., Vector3::new(f64::INFINITY, 0., 1.)),
            circle(o, max * 10., z),
            circle(Vector3::new(max * 2., 0., 0.), 5., z),
            circle(Vector3::new(0., 0., f64::NAN), 5., z),
            ellipse(Vector3::new(f64::NAN, 0., 1.)),
            p3(f64::NAN),
        ];
        // Defined extremes: a finite bulge, a flipped or zero-length (+Z default) normal, a
        // stored vertex Z that differs from the elevation, and center/radius at the ceiling.
        let defined: Vec<EntityType> = vec![
            lw(0.5, z),
            lw(0., Vector3::new(0., 0., -1.)),
            lw(-1., Vector3::new(0., 0., f64::MAX)),
            p2(7., 0., z),
            p2(-max, 0.25, o),
            circle(o, 5., Vector3::new(0., 0., -1.)),
            circle(o, max, z),
            circle(Vector3::new(-max, max, 0.), 5., z),
            ellipse(Vector3::new(0., 0., -1.)),
            p3(0.),
        ];

        let mut doc = CadDocument::new();
        let mut clip = |e: EntityType| {
            let probe_invalid = crate::text_decode::entity_has_invalid_coords(&e);
            let mut vp = Viewport::new();
            vp.clip_boundary_handle = doc.add_entity(e).unwrap();
            (probe_invalid, extract_viewport_clip_polygon(&doc, &vp))
        };
        for (i, e) in undefined.into_iter().enumerate() {
            let (probe_invalid, poly) = clip(e);
            assert!(probe_invalid, "undefined #{i} must be counted by the probe");
            assert!(poly.is_none(), "undefined #{i} must not clip: {poly:?}");
        }
        for (i, e) in defined.into_iter().enumerate() {
            let (probe_invalid, poly) = clip(e);
            assert!(!probe_invalid, "defined #{i} must pass the probe");
            let poly = poly.unwrap_or_else(|| panic!("defined #{i} must clip"));
            assert!(poly.len() >= 3, "defined #{i}: {poly:?}");
            assert!(poly.iter().flatten().all(|v| v.is_finite()), "defined #{i}: {poly:?}");
        }
    }

    #[test]
    fn twisted_viewport_rotates_model_into_the_dcs_view_center_frame() {
        // DXF group 12 (view_center) is stored in the rotated view frame: a model point
        // (target.x, target.y + 5) rotated by +90deg lands 5 units to the left of the
        // stored center, so on paper it sits 5 units left of the viewport centre.
        let mut vp = Viewport::default();
        vp.center = acadrust::types::Vector3::new(100.0, 200.0, 0.0);
        vp.height = 50.0;
        vp.view_height = 50.0;
        vp.view_target = acadrust::types::Vector3::new(10.0, 0.0, 0.0);
        vp.view_center = acadrust::types::Vector3::new(5.0, 0.0, 0.0);
        vp.twist_angle = std::f64::consts::FRAC_PI_2;
        let m = viewport_model_to_paper_mat(&vp);
        let (px, py) = m.apply(10.0, 5.0);
        assert!((px - 90.0).abs() < 1e-6 && (py - 200.0).abs() < 1e-6, "got ({px}, {py})");
    }
}

