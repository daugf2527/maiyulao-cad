//! Native PDF `ShadingPattern`, `TilingPattern`, and constant-width ribbon `LwPolyline`
//! recovery for vector PDF ingestion (`pdf_ingest.rs`).
//!
//! Eliminates lossy degradation across three high-frequency CAD PDF constructs:
//! 1. Axial & radial PDF shadings (`/ShadingType 2` & `3`) -> native `HatchGradientPattern`
//!    (`LINEAR`, `CYLINDER`, `SPHERICAL`), while mesh/patch shadings still fail closed.
//! 2. Linear/crosshatch PDF tiling patterns (`/PatternType 1`) -> native `HatchPatternLine`
//!    families via unimodular $GL_2(\mathbb{Z})$ Bravais lattice reduction, while pictorial or
//!    filled wallpaper tiles fail closed.
//! 3. Stroked constant-width polyline ribbons (closed 2-loop hollow frames and open `2M`-vertex
//!    mitered butt-cap bars within CAD pen-width bounds) -> `LwPolyline { constant_width }`.

use std::f64::consts::{PI, TAU};

use acadrust::entities::hatch::{
    BoundaryEdge, BoundaryPath, BoundaryPathFlags, Hatch as CadHatch, HatchGradientPattern,
    HatchPattern, HatchPatternLine, HatchStyleType, PolylineEdge,
};
use acadrust::{Color, Vector2, Vector3};
use hayro_interpret::encode::EncodedShadingType;
use hayro_interpret::font::GlyphRun;
use hayro_interpret::gradient::{SvgGradientKind, SvgGradientStop};
use hayro_interpret::hayro_syntax::object::Dict;
use hayro_interpret::kurbo::{Affine, BezPath, PathEl, Point};
use hayro_interpret::pattern::{ShadingPattern, TilingPattern};
use hayro_interpret::{
    BlendMode, ClipPath, Device, DrawMode, DrawProps, Image, ImageDrawProps, Paint, SoftMask,
};

use crate::pdf_curves::classify_loop_external_flags;

/// Maximum paper-space ribbon width (mm) eligible for pen-width `LwPolyline` recovery.
/// Architectural concrete/masonry walls on `1:100` plans (`>= 2.0 mm` paper, `>= 100 mm` world)
/// exceed these bounds and stay `SolidHatch` so virtual room extraction sees wall faces.
const MAX_RIBBON_PAPER_WIDTH_MM: f64 = 1.5;
const MIN_RIBBON_PAPER_WIDTH_MM: f64 = 0.03;
const MAX_RIBBON_WORLD_WIDTH_MM: f64 = 10.0;

#[derive(Debug, Clone)]
pub(crate) struct PdfGradientSpec {
    pub name: String,
    pub angle_rad: f64,
    pub color0: [u8; 3],
    pub color1: [u8; 3],
}

#[derive(Debug, Clone)]
pub(crate) struct PdfPatternLineSpec {
    pub angle_rad: f64,
    pub base_mm: [f64; 2],
    pub offset_mm: [f64; 2],
    pub dashes_mm: Vec<f64>,
    pub rgb: Option<[u8; 3]>,
    pub alpha: u8,
}

fn stop_to_rgb8(stop: &SvgGradientStop) -> [u8; 3] {
    let to_u8 = |v: f32| {
        if v.is_finite() {
            (v.clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            0
        }
    };
    [to_u8(stop.color[0]), to_u8(stop.color[1]), to_u8(stop.color[2])]
}

fn rgb_max_diff(a: [u8; 3], b: [u8; 3]) -> u8 {
    a[0].abs_diff(b[0])
        .max(a[1].abs_diff(b[1]))
        .max(a[2].abs_diff(b[2]))
}

/// Decode an axial or radial PDF [`ShadingPattern`] into a native CAD [`PdfGradientSpec`].
/// Returns `None` for Coons/Tensor/Gouraud mesh shadings or malformed functions so callers fail closed.
pub(crate) fn extract_pdf_gradient_spec(sp: &ShadingPattern) -> Option<PdfGradientSpec> {
    let enc = sp.encode();
    let EncodedShadingType::RadialAxial(ref ra) = enc.shading_type else {
        return None;
    };
    let grad = ra.as_svg_gradient(&enc, 0.01)?;
    let visible: Vec<&SvgGradientStop> = grad
        .stops
        .iter()
        .filter(|s| s.color[3].is_finite() && s.color[3] > 0.01)
        .collect();
    if visible.len() < 2 {
        return None;
    }
    let c_first = stop_to_rgb8(visible[0]);
    let c_last = stop_to_rgb8(visible[visible.len() - 1]);
    let c_mid = stop_to_rgb8(visible[visible.len() / 2]);
    let is_symmetric_cylinder = visible.len() >= 3
        && rgb_max_diff(c_first, c_last) <= 4
        && rgb_max_diff(c_first, c_mid) >= 12;

    match grad.kind {
        SvgGradientKind::Linear { start, end } => {
            let p0 = grad.transform * start;
            let p1 = grad.transform * end;
            let dx = p1.x - p0.x;
            let dy = p1.y - p0.y;
            if !dx.is_finite() || !dy.is_finite() || dx.hypot(dy) <= 1e-9 {
                return None;
            }
            let angle_rad = dy.atan2(dx).rem_euclid(TAU);
            let (name, color1) = if is_symmetric_cylinder {
                ("CYLINDER".to_string(), c_mid)
            } else {
                ("LINEAR".to_string(), c_last)
            };
            Some(PdfGradientSpec {
                name,
                angle_rad,
                color0: c_first,
                color1,
            })
        }
        SvgGradientKind::Radial { .. } => {
            let color1 = if rgb_max_diff(c_first, c_last) <= 4 && visible.len() >= 3 {
                c_mid
            } else {
                c_last
            };
            Some(PdfGradientSpec {
                name: "SPHERICAL".to_string(),
                angle_rad: 0.0,
                color0: c_first,
                color1,
            })
        }
    }
}

fn add_hatch_loops(hatch: &mut CadHatch, loops: Vec<Vec<[f64; 2]>>, coord_scale: f64) {
    let external_flags = classify_loop_external_flags(&loops);
    for (lp, is_ext) in loops.into_iter().zip(external_flags) {
        let mut flags = BoundaryPathFlags::POLYLINE;
        flags.set_external(is_ext);
        let mut bp = BoundaryPath::with_flags(flags);
        let verts: Vec<Vector3> = lp
            .into_iter()
            .map(|p| Vector3::new(p[0] * coord_scale, p[1] * coord_scale, 0.0))
            .collect();
        bp.add_edge(BoundaryEdge::Polyline(PolylineEdge {
            vertices: verts,
            is_closed: true,
        }));
        hatch.add_path(bp);
    }
}

pub(crate) fn build_gradient_hatch(
    loops: Vec<Vec<[f64; 2]>>,
    spec: &PdfGradientSpec,
    coord_scale: f64,
) -> CadHatch {
    let mut hatch = CadHatch::solid();
    hatch.style = HatchStyleType::Normal;
    add_hatch_loops(&mut hatch, loops, coord_scale);
    let mut gp = HatchGradientPattern::new();
    gp.enabled = true;
    gp.name = spec.name.clone();
    gp.angle = spec.angle_rad;
    gp.shift = 0.0;
    gp.is_single_color = false;
    gp.add_color(
        0.0,
        Color::from_rgb(spec.color0[0], spec.color0[1], spec.color0[2]),
    );
    gp.add_color(
        1.0,
        Color::from_rgb(spec.color1[0], spec.color1[1], spec.color1[2]),
    );
    hatch.gradient_color = gp;
    hatch
}

pub(crate) fn build_pattern_hatch(
    loops: Vec<Vec<[f64; 2]>>,
    lines: &[PdfPatternLineSpec],
    coord_scale: f64,
) -> CadHatch {
    let mut pat = HatchPattern::new("USER_PDF");
    for ln in lines {
        pat.add_line(HatchPatternLine {
            angle: ln.angle_rad,
            base_point: Vector2::new(ln.base_mm[0] * coord_scale, ln.base_mm[1] * coord_scale),
            offset: Vector2::new(ln.offset_mm[0] * coord_scale, ln.offset_mm[1] * coord_scale),
            dash_lengths: ln.dashes_mm.iter().map(|d| *d * coord_scale).collect(),
        });
    }
    let mut hatch = CadHatch::with_pattern(pat);
    hatch.is_solid = false;
    hatch.style = HatchStyleType::Normal;
    add_hatch_loops(&mut hatch, loops, coord_scale);
    hatch
}

struct TilingProbeSeg {
    p0: [f64; 2],
    p1: [f64; 2],
    rgb: Option<[u8; 3]>,
    alpha: u8,
}

#[derive(Default)]
struct TilingProbeDevice {
    segments: Vec<TilingProbeSeg>,
    saw_non_line: bool,
}

impl Device<'_> for TilingProbeDevice {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'_>, draw_mode: &DrawMode) {
        if self.saw_non_line {
            return;
        }
        let DrawMode::Stroke(_) = draw_mode else {
            self.saw_non_line = true;
            return;
        };
        let (rgb, alpha) = match &props.paint {
            Paint::Color(c) => {
                let [r, g, b, a] = c.to_rgba().to_rgba8();
                (Some([r, g, b]), a)
            }
            Paint::Pattern(_) => {
                self.saw_non_line = true;
                return;
            }
        };
        let mut cur: Option<Point> = None;
        let mut sub_start: Option<Point> = None;
        for el in path.elements() {
            match *el {
                PathEl::MoveTo(p) => {
                    let tp = props.transform * p;
                    cur = Some(tp);
                    sub_start = Some(tp);
                }
                PathEl::LineTo(p) => {
                    let tp = props.transform * p;
                    if let Some(prev) = cur {
                        if (tp.x - prev.x).hypot(tp.y - prev.y) > 1e-6 {
                            if self.segments.len() >= 32 {
                                self.saw_non_line = true;
                                return;
                            }
                            self.segments.push(TilingProbeSeg {
                                p0: [prev.x, prev.y],
                                p1: [tp.x, tp.y],
                                rgb,
                                alpha,
                            });
                        }
                    }
                    cur = Some(tp);
                }
                PathEl::ClosePath => {
                    if let (Some(prev), Some(st)) = (cur, sub_start) {
                        if (st.x - prev.x).hypot(st.y - prev.y) > 1e-6 {
                            if self.segments.len() >= 32 {
                                self.saw_non_line = true;
                                return;
                            }
                            self.segments.push(TilingProbeSeg {
                                p0: [prev.x, prev.y],
                                p1: [st.x, st.y],
                                rgb,
                                alpha,
                            });
                        }
                    }
                    cur = sub_start;
                }
                PathEl::QuadTo(..) | PathEl::CurveTo(..) => {
                    self.saw_non_line = true;
                    return;
                }
            }
        }
    }

    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn pop_clip(&mut self) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'_>>, _: BlendMode, _: bool, _: bool) {}
    fn pop_transparency_group(&mut self) {}
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, '_>, _: DrawProps<'_>, _: &DrawMode) {
        self.saw_non_line = true;
    }
    fn draw_image(&mut self, _: Image<'_, '_>, _: ImageDrawProps<'_>) {
        self.saw_non_line = true;
    }
    fn begin_marked_content(&mut self, _: &[u8], _: Option<&Dict<'_>>) {}
    fn end_marked_content(&mut self) {}
}

fn ext_gcd(a: i32, b: i32) -> (i32, i32, i32) {
    if b == 0 {
        (a.abs(), a.signum(), 0)
    } else {
        let (g, x1, y1) = ext_gcd(b, a % b);
        (g, y1, x1 - (a / b) * y1)
    }
}

/// Find a unimodular $GL_2(\mathbb{Z})$ basis `(b_along, b_across)` of lattice `Z*a1 + Z*a2`
/// where `b_along` is parallel to `u` (`|b_along · n| <= 2e-3 * |b_along|`).
fn reduce_lattice_along_dir(
    a1: [f64; 2],
    a2: [f64; 2],
    u: [f64; 2],
    n: [f64; 2],
) -> Option<([f64; 2], [f64; 2])> {
    let mut best: Option<(i32, i32, f64)> = None;
    for p in -8_i32..=8 {
        for q in -8_i32..=8 {
            if p == 0 && q == 0 {
                continue;
            }
            let (g, _, _) = ext_gcd(p.abs(), q.abs());
            if g != 1 || (p < 0 || (p == 0 && q < 0)) {
                continue;
            }
            let bx = (p as f64) * a1[0] + (q as f64) * a2[0];
            let by = (p as f64) * a1[1] + (q as f64) * a2[1];
            let blen = bx.hypot(by);
            if blen <= 1e-7 {
                continue;
            }
            let perp = (bx * n[0] + by * n[1]).abs();
            if perp <= 2e-3 * blen && best.is_none_or(|(_, _, prev)| blen < prev) {
                best = Some((p, q, blen));
            }
        }
    }
    let (p, q, _) = best?;
    let (_, x, y) = ext_gcd(p, q);
    // p * x + q * y == 1 => p * x - q * (-y) == 1 => r = -y, s = x gives det = p*s - q*r = 1
    let (r, s) = (-y, x);
    let mut b_along = [(p as f64) * a1[0] + (q as f64) * a2[0], (p as f64) * a1[1] + (q as f64) * a2[1]];
    if b_along[0] * u[0] + b_along[1] * u[1] < 0.0 {
        b_along = [-b_along[0], -b_along[1]];
    }
    let mut b_across = [(r as f64) * a1[0] + (s as f64) * a2[0], (r as f64) * a1[1] + (s as f64) * a2[1]];
    if b_across[0] * n[0] + b_across[1] * n[1] < 0.0 {
        b_across = [-b_across[0], -b_across[1]];
    }
    Some((b_along, b_across))
}

fn transform_vec(aff: Affine, v: [f64; 2]) -> [f64; 2] {
    let [a, b, c, d, _, _] = aff.as_coeffs();
    [a * v[0] + c * v[1], b * v[0] + d * v[1]]
}

/// Extract exact vector [`PdfPatternLineSpec`] families from a PDF [`TilingPattern`].
/// Returns `None` if the tile contains non-stroke primitives, curved motifs, or non-lattice strokes.
pub(crate) fn extract_tiling_pattern_lines<'a>(
    tp: &TilingPattern<'a>,
    group_opacity: f32,
) -> Option<Vec<PdfPatternLineSpec>> {
    let mut probe = TilingProbeDevice::default();
    tp.interpret(&mut probe, Affine::IDENTITY)?;
    if probe.saw_non_line || probe.segments.is_empty() {
        return None;
    }
    let a1 = transform_vec(tp.matrix, [tp.x_step as f64, 0.0]);
    let a2 = transform_vec(tp.matrix, [0.0, tp.y_step as f64]);
    let det = a1[0] * a2[1] - a1[1] * a2[0];
    if !det.is_finite() || det.abs() <= 1e-9 {
        return None;
    }
    let pat_opacity = (tp.opacity * group_opacity).clamp(0.0, 1.0);
    let mut out: Vec<PdfPatternLineSpec> = Vec::new();

    for seg in &probe.segments {
        let q0_pt = tp.matrix * Point::new(seg.p0[0], seg.p0[1]);
        let q1_pt = tp.matrix * Point::new(seg.p1[0], seg.p1[1]);
        let vx = q1_pt.x - q0_pt.x;
        let vy = q1_pt.y - q0_pt.y;
        let seg_len = vx.hypot(vy);
        if !seg_len.is_finite() || seg_len <= 1e-5 {
            continue;
        }
        let mut u = [vx / seg_len, vy / seg_len];
        let mut base = [q0_pt.x, q0_pt.y];
        if u[1] < -1e-9 || (u[1].abs() <= 1e-9 && u[0] < 0.0) {
            u = [-u[0], -u[1]];
            base = [q1_pt.x, q1_pt.y];
        }
        let n = [-u[1], u[0]];
        let (b_along, b_across) = reduce_lattice_along_dir(a1, a2, u, n)?;
        let l_along = (b_along[0] * u[0] + b_along[1] * u[1]).abs();
        let d_perp = b_across[0] * n[0] + b_across[1] * n[1];
        if l_along <= 1e-5 || d_perp <= 1e-5 {
            return None;
        }
        let is_continuous = seg_len >= 0.96 * l_along;
        let dashes_mm = if is_continuous {
            Vec::new()
        } else {
            vec![seg_len, -(l_along - seg_len)]
        };
        let d_par = if is_continuous {
            0.0
        } else {
            (b_across[0] * u[0] + b_across[1] * u[1]).rem_euclid(l_along)
        };
        let offset_mm = [
            u[0] * d_par + n[0] * d_perp,
            u[1] * d_par + n[1] * d_perp,
        ];
        let angle_rad = u[1].atan2(u[0]).rem_euclid(PI);
        let phase_perp = (base[0] * n[0] + base[1] * n[1]).rem_euclid(d_perp);
        let dup = out.iter().any(|prev| {
            let da = (prev.angle_rad - angle_rad).abs();
            let same_ang = da <= 2e-3 || (PI - da).abs() <= 2e-3;
            let prev_phase = (prev.base_mm[0] * n[0] + prev.base_mm[1] * n[1]).rem_euclid(d_perp);
            let dp = (prev_phase - phase_perp).abs();
            same_ang
                && prev.dashes_mm.is_empty() == dashes_mm.is_empty()
                && (dp <= 2e-3 * d_perp || (d_perp - dp).abs() <= 2e-3 * d_perp)
        });
        if dup {
            continue;
        }
        let eff_alpha = (((seg.alpha as f32) / 255.0) * pat_opacity * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        out.push(PdfPatternLineSpec {
            angle_rad,
            base_mm: base,
            offset_mm,
            dashes_mm,
            rgb: seg.rgb,
            alpha: eff_alpha,
        });
    }
    (!out.is_empty()).then_some(out)
}

fn unsigned_polygon_area(pts: &[[f64; 2]]) -> f64 {
    let n = pts.len();
    if n < 3 {
        return 0.0;
    }
    0.5 * (0..n)
        .map(|i| {
            let a = pts[i];
            let b = pts[(i + 1) % n];
            a[0] * b[1] - b[0] * a[1]
        })
        .sum::<f64>()
        .abs()
}

fn median_of(vals: &mut [f64]) -> f64 {
    vals.sort_by(f64::total_cmp);
    vals[vals.len() / 2]
}

fn width_within_pen_bounds(w_paper: f64, coord_scale: f64) -> bool {
    w_paper.is_finite()
        && (MIN_RIBBON_PAPER_WIDTH_MM..=MAX_RIBBON_PAPER_WIDTH_MM).contains(&w_paper)
        && (w_paper * coord_scale) <= MAX_RIBBON_WORLD_WIDTH_MM
}

fn ring_perimeter(pts: &[[f64; 2]]) -> f64 {
    let n = pts.len();
    if n < 2 {
        return 0.0;
    }
    (0..n)
        .map(|i| {
            let a = pts[i];
            let b = pts[(i + 1) % n];
            (b[0] - a[0]).hypot(b[1] - a[1])
        })
        .sum()
}

fn closest_point_on_closed_ring(pt: [f64; 2], ring: &[[f64; 2]]) -> ([f64; 2], f64) {
    let n = ring.len();
    let mut best_pt = ring[0];
    let mut best_d2 = f64::INFINITY;
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len2 = dx * dx + dy * dy;
        let t = if len2 > 1e-18 {
            (((pt[0] - a[0]) * dx + (pt[1] - a[1]) * dy) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let proj = [a[0] + t * dx, a[1] + t * dy];
        let d2 = (pt[0] - proj[0]).powi(2) + (pt[1] - proj[1]).powi(2);
        if d2 < best_d2 {
            best_d2 = d2;
            best_pt = proj;
        }
    }
    (best_pt, best_d2.sqrt())
}

fn recover_closed_frame_ribbon(
    loops: &[Vec<[f64; 2]>],
    coord_scale: f64,
) -> Option<(Vec<[f64; 2]>, bool, f64)> {
    let a0 = unsigned_polygon_area(&loops[0]);
    let a1 = unsigned_polygon_area(&loops[1]);
    let (outer, inner) = if a0 >= a1 {
        (&loops[0], &loops[1])
    } else {
        (&loops[1], &loops[0])
    };
    if !(3..=1024).contains(&outer.len()) || !(3..=1024).contains(&inner.len()) || a1.min(a0) <= 0.0 {
        return None;
    }
    let p_out = ring_perimeter(outer);
    let p_in = ring_perimeter(inner);
    let p_mid = 0.5 * (p_out + p_in);
    if p_mid <= 1e-3 {
        return None;
    }
    let w_est = (a0.max(a1) - a0.min(a1)) / p_mid;
    if !width_within_pen_bounds(w_est, coord_scale) || p_mid < 6.0 * w_est {
        return None;
    }
    let tol = (0.04_f64).max(0.10 * w_est);
    let miter_max = (2.6 * w_est).max(w_est + tol);

    let mut in_match = 0usize;
    let mut in_total = 0usize;
    for i in 0..inner.len() {
        let a = inner[i];
        let b = inner[(i + 1) % inner.len()];
        for sample in [a, [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])]] {
            let (_, d) = closest_point_on_closed_ring(sample, outer);
            if d < 0.5 * w_est || d > miter_max {
                return None;
            }
            if (d - w_est).abs() <= tol {
                in_match += 1;
            }
            in_total += 1;
        }
    }
    if in_total == 0 || (in_match * 10) < (in_total * 8) {
        return None;
    }

    for i in 0..outer.len() {
        let a = outer[i];
        let b = outer[(i + 1) % outer.len()];
        let (_, dv) = closest_point_on_closed_ring(a, inner);
        if dv < 0.5 * w_est || dv > miter_max {
            return None;
        }
        if (b[0] - a[0]).hypot(b[1] - a[1]) > 2.5 * w_est {
            let mid_e = [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])];
            let (_, dm) = closest_point_on_closed_ring(mid_e, inner);
            if (dm - w_est).abs() > tol {
                return None;
            }
        }
    }

    let dedup_eps = (1e-4_f64).max(0.01 * w_est);
    let mut mid: Vec<[f64; 2]> = Vec::with_capacity(outer.len());
    for &p in outer {
        let (q, _) = closest_point_on_closed_ring(p, inner);
        let mpt = [0.5 * (p[0] + q[0]), 0.5 * (p[1] + q[1])];
        if mid
            .last()
            .is_none_or(|prev| (prev[0] - mpt[0]).hypot(prev[1] - mpt[1]) > dedup_eps)
        {
            mid.push(mpt);
        }
    }
    if mid.len() >= 2 {
        let first = mid[0];
        if let Some(&last) = mid.last() {
            if (first[0] - last[0]).hypot(first[1] - last[1]) <= dedup_eps {
                mid.pop();
            }
        }
    }
    (mid.len() >= 3).then_some((mid, true, w_est * coord_scale))
}

fn recover_open_bar_ribbon(
    pts: &[[f64; 2]],
    coord_scale: f64,
) -> Option<(Vec<[f64; 2]>, bool, f64)> {
    let k = pts.len();
    if k < 4 || k > 256 || k % 2 != 0 {
        return None;
    }
    let m = k / 2;
    let edge_len = |idx: usize| {
        let a = pts[idx % k];
        let b = pts[(idx + 1) % k];
        (b[0] - a[0]).hypot(b[1] - a[1])
    };
    let s = (0..m).min_by(|&i, &j| (edge_len(i) + edge_len(i + m)).total_cmp(&(edge_len(j) + edge_len(j + m))))?;
    let cap0 = edge_len(s);
    let cap1 = edge_len(s + m);
    let left: Vec<[f64; 2]> = (0..m).map(|i| pts[(s + 1 + i) % k]).collect();
    let right: Vec<[f64; 2]> = (0..m).map(|i| pts[(s + k - i) % k]).collect();
    if cap0 <= 1e-5 || cap1 <= 1e-5 {
        return None;
    }
    let unit_between = |a: [f64; 2], b: [f64; 2]| -> Option<([f64; 2], f64)> {
        let d = (b[0] - a[0]).hypot(b[1] - a[1]);
        (d > 1e-5).then_some(([(b[0] - a[0]) / d, (b[1] - a[1]) / d], d))
    };
    let (u_cap0, _) = unit_between(right[0], left[0])?;
    let (u_cap1, _) = unit_between(right[m - 1], left[m - 1])?;
    let (u_first, _) = unit_between(left[0], left[1])?;
    let (u_last, _) = unit_between(left[m - 2], left[m - 1])?;
    if (u_cap0[0] * u_first[0] + u_cap0[1] * u_first[1]).abs() > 0.06
        || (u_cap1[0] * u_last[0] + u_cap1[1] * u_last[1]).abs() > 0.06
    {
        return None;
    }
    let mut widths = Vec::with_capacity(m + 1);
    widths.push(cap0);
    widths.push(cap1);
    for j in 0..(m - 1) {
        let (ul, _) = unit_between(left[j], left[j + 1])?;
        let (ur, _) = unit_between(right[j], right[j + 1])?;
        if ul[0] * ur[0] + ul[1] * ur[1] < 0.997 {
            return None;
        }
        let w_j = ((right[j][0] - left[j][0]) * ul[1] - (right[j][1] - left[j][1]) * ul[0]).abs();
        widths.push(w_j);
    }
    let mut w_copy = widths.clone();
    let w_med = median_of(&mut w_copy);
    if !width_within_pen_bounds(w_med, coord_scale) {
        return None;
    }
    let tol = (0.03_f64).max(0.06 * w_med);
    if widths.iter().any(|w| (*w - w_med).abs() > tol) {
        return None;
    }
    let mid: Vec<[f64; 2]> = (0..m)
        .map(|i| [0.5 * (left[i][0] + right[i][0]), 0.5 * (left[i][1] + right[i][1])])
        .collect();
    let total_len: f64 = mid
        .windows(2)
        .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
        .sum();
    if total_len < 4.0 * w_med {
        return None;
    }
    Some((mid, false, w_med * coord_scale))
}

/// Recover constant-width pen ribbons exported as filled PDF polygons back into
/// `(midline_points_paper_mm, is_closed, constant_width_world)` for `LwPolyline`.
pub(crate) fn try_recover_wide_ribbon_polyline(
    loops: &[Vec<[f64; 2]>],
    coord_scale: f64,
) -> Option<(Vec<[f64; 2]>, bool, f64)> {
    match loops.len() {
        1 => recover_open_bar_ribbon(&loops[0], coord_scale),
        2 => recover_closed_frame_ribbon(loops, coord_scale),
        _ => None,
    }
}
