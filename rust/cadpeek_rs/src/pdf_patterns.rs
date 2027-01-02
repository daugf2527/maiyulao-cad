//! Native PDF `ShadingPattern`, `TilingPattern`, and constant-width ribbon `LwPolyline`
//! recovery for vector PDF ingestion (`pdf_ingest.rs`).
//!
//! Eliminates lossy degradation across three high-frequency CAD PDF constructs:
//! 1. Axial & radial PDF shadings (`/ShadingType 2` & `3`) -> native `HatchGradientPattern`
//!    (`LINEAR`, `CYLINDER`, `SPHERICAL`, `INVSPHERICAL`), while mesh/patch shadings still fail closed.
//! 2. Linear/crosshatch PDF tiling patterns (`/PatternType 1`) -> native `HatchPatternLine`
//!    families via unimodular $GL_2(\mathbb{Z})$ Bravais lattice reduction, honouring stroke dash
//!    arrays, the tile `/BBox` and rectangular clips, while pictorial or filled wallpaper tiles and
//!    non-rectangular clips fail closed.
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
use hayro_interpret::kurbo::{Affine, BezPath, Cap, PathEl, Point, Shape};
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
        SvgGradientKind::Radial { start_radius, end_radius, .. } => {
            // SPHERICAL has color1 in the center, a PDF shading that grows has its first color there.
            let name = if start_radius <= end_radius { "INVSPHERICAL" } else { "SPHERICAL" };
            let color1 = if rgb_max_diff(c_first, c_last) <= 4 && visible.len() >= 3 {
                c_mid
            } else {
                c_last
            };
            Some(PdfGradientSpec {
                name: name.to_string(),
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

/// Most visible stroke pieces one tile may contribute before the tile fails closed.
const MAX_TILE_SEGMENTS: usize = 32;
/// Most dash steps walked over all strokes of one tile (counted in
/// [`TilingProbeDevice::dash_steps`]); a dash array too fine to walk fails the tile closed.
const MAX_DASH_STEPS: usize = 4096;
/// `hayro-interpret` 0.10 stores every dash entry that is exactly `0` (the `d` operator and an
/// ExtGState `/D`) as this `f32`, because kurbo cannot dash zero lengths.
const HAYRO_ZERO_DASH: f32 = 0.01;

/// Whether a dash entry, as `hayro` hands it over, is a zero-length dash: an exact `0` or the
/// exact value `hayro` substitutes for one. A genuine short dash keeps its length.
fn is_zero_dash(d: f32) -> bool {
    d == 0.0 || d.to_bits() == HAYRO_ZERO_DASH.to_bits()
}

#[derive(Default)]
struct TilingProbeDevice {
    segments: Vec<TilingProbeSeg>,
    /// Dash steps walked so far over every stroke of this tile, capped by [`MAX_DASH_STEPS`].
    dash_steps: usize,
    /// Axis-aligned clip rectangles `[x0, y0, x1, y1]` in pattern space, innermost last: the
    /// tile's `/BBox` (pushed by `TilingPattern::interpret`) intersected with every `re W n`.
    clips: Vec<[f64; 4]>,
    saw_non_line: bool,
}

/// `[x0, y0, x1, y1]` of a single closed axis-aligned rectangle, or `None` for any other clip.
///
/// Repeated vertices and vertices on a straight run of a side are ignored, so a rectangle drawn
/// with extra points still counts. Any other clip (a rectangle rotated by `cm`, a clip of two
/// subpaths, a general polygon) returns `None` and fails the tile closed, which counts it in
/// `unsupported_patterns`.
fn axis_aligned_clip_rect(path: &BezPath) -> Option<[f64; 4]> {
    let mut pts: Vec<Point> = Vec::with_capacity(5);
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) if pts.is_empty() => pts.push(p),
            PathEl::LineTo(p) if !pts.is_empty() => pts.push(p),
            PathEl::ClosePath => {}
            _ => return None,
        }
    }
    let bb = path.bounding_box();
    if !bb.is_finite() {
        return None;
    }
    let eps = 1e-6 * bb.width().max(bb.height()).max(1.0);
    pts.dedup_by(|b, a| (*b - *a).hypot() <= eps);
    while pts.len() > 1 && (pts[0] - pts[pts.len() - 1]).hypot() <= eps {
        pts.pop();
    }
    drop_straight_run_vertices(&mut pts, eps);
    if pts.len() != 4 {
        return None;
    }
    let near = |a: f64, b: f64| (a - b).abs() <= eps;
    for (i, &a) in pts.iter().enumerate() {
        let b = pts[(i + 1) % 4];
        let on_corner = (near(a.x, bb.x0) || near(a.x, bb.x1)) && (near(a.y, bb.y0) || near(a.y, bb.y1));
        if !on_corner || !(near(a.x, b.x) || near(a.y, b.y)) {
            return None;
        }
    }
    Some([bb.x0, bb.y0, bb.x1, bb.y1])
}

/// Remove every vertex of closed polygon `pts` that sits on a straight run between its
/// neighbours (same direction in and out, within `eps` of the line through them).
fn drop_straight_run_vertices(pts: &mut Vec<Point>, eps: f64) {
    let mut i = 0;
    while pts.len() > 3 && i < pts.len() {
        let n = pts.len();
        let (a, b, c) = (pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]);
        let (u, v) = (b - a, c - b);
        let straight = (u.x * v.y - u.y * v.x).abs() <= eps * (u.hypot() + v.hypot())
            && u.x * v.x + u.y * v.y > 0.0;
        if straight {
            pts.remove(i);
            i = i.saturating_sub(1);
        } else {
            i += 1;
        }
    }
}

/// Liang-Barsky clip of segment `p0 -> p1` to rectangle `r`; `None` when nothing stays inside.
fn clip_segment_to_rect(p0: Point, p1: Point, r: [f64; 4]) -> Option<(Point, Point)> {
    let (dx, dy) = (p1.x - p0.x, p1.y - p0.y);
    let eps = 1e-9 * (r[2] - r[0]).abs().max((r[3] - r[1]).abs()).max(1.0);
    let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
    for (p, q) in [
        (-dx, p0.x - r[0]),
        (dx, r[2] - p0.x),
        (-dy, p0.y - r[1]),
        (dy, r[3] - p0.y),
    ] {
        if p.abs() <= 1e-15 {
            if q < -eps {
                return None;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
        }
    }
    (t0 < t1).then(|| (p0 + (p1 - p0) * t0, p0 + (p1 - p0) * t1))
}

/// Where a dash pattern stands while one subpath is walked (ISO 32000-1 §8.4.3.6): the pattern
/// restarts at `dash_offset` for every subpath and runs on across its corners.
struct DashCursor {
    pattern: Vec<f64>,
    /// Phase at which every subpath starts: `dash_offset` folded into one pattern period.
    start: f64,
    idx: usize,
    remaining: f64,
}

impl DashCursor {
    /// `None` for a solid stroke: an empty array, or one PDF viewers also draw solid (a negative,
    /// non-finite or all-zero entry list).
    fn new(dash_array: &[f32], dash_offset: f32) -> Option<Self> {
        let mut pattern: Vec<f64> = dash_array
            .iter()
            .map(|d| if is_zero_dash(*d) { 0.0 } else { *d as f64 })
            .collect();
        if pattern.is_empty() || pattern.iter().any(|d| !d.is_finite() || *d < 0.0) {
            return None;
        }
        if pattern.len() % 2 == 1 {
            // `[3]` means 3 on, 3 off.
            pattern.extend_from_within(..);
        }
        let total: f64 = pattern.iter().sum();
        if !total.is_finite() || pattern.iter().all(|d| *d <= 0.0) {
            return None;
        }
        let offset = dash_offset as f64;
        let mut cur = Self {
            pattern,
            start: if offset.is_finite() { offset.rem_euclid(total) } else { 0.0 },
            idx: 0,
            remaining: 0.0,
        };
        cur.restart_subpath();
        Some(cur)
    }

    fn restart_subpath(&mut self) {
        let mut phase = self.start;
        self.idx = 0;
        for _ in 0..self.pattern.len() {
            if phase < self.pattern[self.idx] {
                break;
            }
            phase -= self.pattern[self.idx];
            self.idx = (self.idx + 1) % self.pattern.len();
        }
        self.remaining = (self.pattern[self.idx] - phase).max(0.0);
    }

    /// Whether some "on" entry is a zero-length dash (a dot for round and square caps).
    fn has_dots(&self) -> bool {
        self.pattern.iter().step_by(2).any(|d| *d <= 0.0)
    }
}

impl TilingProbeDevice {
    /// Push the visible part of one pattern-space stroke piece, clipped to the current clip.
    fn push_piece(&mut self, p0: Point, p1: Point, rgb: Option<[u8; 3]>, alpha: u8) {
        let Some((q0, q1)) = (match self.clips.last() {
            Some(r) => clip_segment_to_rect(p0, p1, *r),
            None => Some((p0, p1)),
        }) else {
            return;
        };
        if (q1.x - q0.x).hypot(q1.y - q0.y) <= 1e-6 {
            return;
        }
        if self.segments.len() >= MAX_TILE_SEGMENTS {
            self.saw_non_line = true;
            return;
        }
        self.segments.push(TilingProbeSeg {
            p0: [q0.x, q0.y],
            p1: [q1.x, q1.y],
            rgb,
            alpha,
        });
    }
}

impl Device<'_> for TilingProbeDevice {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'_>, draw_mode: &DrawMode) {
        if self.saw_non_line {
            return;
        }
        let DrawMode::Stroke(stroke) = draw_mode else {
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
        let mut dash = DashCursor::new(&stroke.dash_array, stroke.dash_offset);
        let butt = matches!(stroke.line_cap, Cap::Butt);
        if dash.as_ref().is_some_and(|d| d.has_dots() && !butt) {
            // Round/square-capped zero-length dashes are dots, which no hatch line family draws.
            self.saw_non_line = true;
            return;
        }
        let mut cur: Option<Point> = None;
        let mut sub_start: Option<Point> = None;
        for el in path.elements() {
            // Dash in user space: affine maps keep ratios along a straight segment.
            let (a, b) = match *el {
                PathEl::MoveTo(p) => {
                    cur = Some(p);
                    sub_start = Some(p);
                    if let Some(d) = dash.as_mut() {
                        d.restart_subpath();
                    }
                    continue;
                }
                PathEl::LineTo(p) => {
                    let prev = cur.replace(p);
                    match prev {
                        Some(prev) => (prev, p),
                        None => continue,
                    }
                }
                PathEl::ClosePath => {
                    let (Some(prev), Some(st)) = (cur, sub_start) else {
                        continue;
                    };
                    cur = sub_start;
                    (prev, st)
                }
                PathEl::QuadTo(..) | PathEl::CurveTo(..) => {
                    self.saw_non_line = true;
                    return;
                }
            };
            let len = (b.x - a.x).hypot(b.y - a.y);
            if !len.is_finite() || len <= 1e-9 {
                continue;
            }
            let Some(d) = dash.as_mut() else {
                self.push_piece(props.transform * a, props.transform * b, rgb, alpha);
                if self.saw_non_line {
                    return;
                }
                continue;
            };
            let mut t = 0.0_f64;
            while t < len {
                self.dash_steps += 1;
                if self.dash_steps > MAX_DASH_STEPS {
                    self.saw_non_line = true;
                    return;
                }
                let step = d.remaining.min(len - t);
                // Even entries are "on"; a butt-capped zero-length dash paints nothing.
                if d.idx % 2 == 0 && d.pattern[d.idx] > 0.0 {
                    let pa = a + (b - a) * (t / len);
                    let pb = a + (b - a) * ((t + step) / len);
                    self.push_piece(props.transform * pa, props.transform * pb, rgb, alpha);
                    if self.saw_non_line {
                        return;
                    }
                }
                t += step;
                d.remaining -= step;
                if d.remaining <= 1e-12 {
                    d.idx = (d.idx + 1) % d.pattern.len();
                    d.remaining = d.pattern[d.idx];
                }
            }
        }
    }

    fn push_clip_path(&mut self, clip: &ClipPath) {
        let parent = self.clips.last().copied();
        let Some(r) = axis_aligned_clip_rect(&clip.path) else {
            // A non-rectangular clip would cut the strokes into shapes a hatch cannot carry.
            self.saw_non_line = true;
            self.clips.push(parent.unwrap_or([f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY]));
            return;
        };
        let r = match parent {
            Some(p) => [r[0].max(p[0]), r[1].max(p[1]), r[2].min(p[2]), r[3].min(p[3])],
            None => r,
        };
        self.clips.push(r);
    }
    fn pop_clip(&mut self) {
        self.clips.pop();
    }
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

/// Whether `d` is an integer combination of the tile steps `a1`, `a2` (`det = a1 x a2`).
fn is_lattice_vector(d: [f64; 2], a1: [f64; 2], a2: [f64; 2], det: f64) -> bool {
    let c1 = (d[0] * a2[1] - d[1] * a2[0]) / det;
    let c2 = (a1[0] * d[1] - a1[1] * d[0]) / det;
    (c1 - c1.round()).abs() <= 2e-3 && (c2 - c2.round()).abs() <= 2e-3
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
        let eff_alpha = (((seg.alpha as f32) / 255.0) * pat_opacity * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        // A family repeats a stroke only when it draws the very same marks: a solid line on the
        // same lattice line, or a dash of the same length shifted by a whole lattice vector. A
        // second collinear dash elsewhere on the period, or another colour, is a new family.
        // The later paint of the same marks lies on top, so it takes the earlier one's place.
        let dup = out.iter().position(|prev| {
            let da = (prev.angle_rad - angle_rad).abs();
            let same_ang = da <= 2e-3 || (PI - da).abs() <= 2e-3;
            if !same_ang || prev.rgb != seg.rgb || prev.alpha != eff_alpha {
                return false;
            }
            match (prev.dashes_mm.is_empty(), dashes_mm.is_empty()) {
                (true, true) => {
                    let prev_phase =
                        (prev.base_mm[0] * n[0] + prev.base_mm[1] * n[1]).rem_euclid(d_perp);
                    let dp = (prev_phase - phase_perp).abs();
                    dp <= 2e-3 * d_perp || (d_perp - dp).abs() <= 2e-3 * d_perp
                }
                (false, false) => {
                    // Across the 0/π wrap the two strokes run opposite ways, so this dash
                    // starts, in `prev`'s direction, at its far end.
                    let start = if da <= 2e-3 {
                        base
                    } else {
                        [base[0] + u[0] * seg_len, base[1] + u[1] * seg_len]
                    };
                    prev.dashes_mm.len() == dashes_mm.len()
                        && prev
                            .dashes_mm
                            .iter()
                            .zip(&dashes_mm)
                            .all(|(a, b)| (a - b).abs() <= 2e-3 * l_along)
                        && is_lattice_vector(
                            [start[0] - prev.base_mm[0], start[1] - prev.base_mm[1]],
                            a1,
                            a2,
                            det,
                        )
                }
                _ => false,
            }
        });
        if let Some(prev) = dup {
            out.remove(prev);
        }
        out.push(PdfPatternLineSpec {
            angle_rad,
            base_mm: base,
            offset_mm,
            dashes_mm,
            rgb: seg.rgb,
            alpha: eff_alpha,
        });
    }
    fuse_dashes_covering_their_line(&mut out);
    drop_repeated_solid_families(&mut out);
    (!out.is_empty()).then_some(out)
}

/// Whether solid families `a` and `b` draw the very same line: one colour, one direction (either
/// side of the 0/π wrap) and the same lattice line.
fn same_solid_line(a: &PdfPatternLineSpec, b: &PdfPatternLineSpec) -> bool {
    if !a.dashes_mm.is_empty() || !b.dashes_mm.is_empty() || a.rgb != b.rgb || a.alpha != b.alpha {
        return false;
    }
    let da = (a.angle_rad - b.angle_rad).abs();
    if da > 2e-3 && (PI - da).abs() > 2e-3 {
        return false;
    }
    let n = [-b.angle_rad.sin(), b.angle_rad.cos()];
    let dot = |v: [f64; 2]| v[0] * n[0] + v[1] * n[1];
    let d_perp = dot(b.offset_mm).abs();
    if d_perp <= 1e-9 {
        return false;
    }
    let dp = (dot(a.base_mm) - dot(b.base_mm)).rem_euclid(d_perp);
    dp <= 2e-3 * d_perp || d_perp - dp <= 2e-3 * d_perp
}

/// A fused solid family can land on a lattice line an earlier solid family already draws: keep
/// only the last of them, since it is the one painted on top.
fn drop_repeated_solid_families(out: &mut Vec<PdfPatternLineSpec>) {
    let mut k = 0;
    while k < out.len() {
        if out[k + 1..].iter().any(|later| same_solid_line(&out[k], later)) {
            out.remove(k);
        } else {
            k += 1;
        }
    }
}

/// Clipping a tile to its `/BBox` cuts a line that crosses the tile edge into dashes on one
/// lattice line; when those dashes together paint (nearly) the whole period, as a single
/// unclipped stroke would, keep them as one solid family. Near-horizontal families either side
/// of the 0/π wrap run opposite ways and are fused too. The solid family takes the place of the
/// last dash it replaces, the one painted on top.
fn fuse_dashes_covering_their_line(out: &mut Vec<PdfPatternLineSpec>) {
    let dot = |a: [f64; 2], b: [f64; 2]| a[0] * b[0] + a[1] * b[1];
    let mut i = 0;
    while i < out.len() {
        let a = out[i].clone();
        let u = [a.angle_rad.cos(), a.angle_rad.sin()];
        let n = [-u[1], u[0]];
        let d_perp = dot(a.offset_mm, n);
        let l_along: f64 = a.dashes_mm.iter().map(|d| d.abs()).sum();
        if a.dashes_mm.len() != 2 || d_perp <= 1e-9 || l_along <= 1e-9 {
            i += 1;
            continue;
        }
        let perp_a = dot(a.base_mm, n);
        let mut members = vec![i];
        let mut spans = vec![(dot(a.base_mm, u), a.dashes_mm[0])];
        let par_a = dot(a.offset_mm, u);
        for (j, b) in out.iter().enumerate().skip(i + 1) {
            let da = (b.angle_rad - a.angle_rad).abs();
            let flip = if da <= 2e-3 {
                1.0
            } else if (PI - da).abs() <= 2e-3 {
                -1.0
            } else {
                continue;
            };
            // `b`'s step to its next line, turned to run along `a`; its part along the line only
            // matters up to a whole period.
            let b_off = [flip * b.offset_mm[0], flip * b.offset_mm[1]];
            let dpar = (dot(b_off, u) - par_a).rem_euclid(l_along);
            let same_family = b.dashes_mm.len() == 2
                && b.rgb == a.rgb
                && b.alpha == a.alpha
                && (dot(b_off, n) - d_perp).abs() <= 2e-3 * d_perp
                && (dpar <= 2e-3 * l_along || l_along - dpar <= 2e-3 * l_along)
                && (b.dashes_mm.iter().map(|d| d.abs()).sum::<f64>() - l_along).abs()
                    <= 2e-3 * l_along;
            if !same_family {
                continue;
            }
            // Step `b` across its family's lines onto the lattice line through `a`.
            let k = ((perp_a - dot(b.base_mm, n)) / d_perp).round();
            let shifted = [b.base_mm[0] + k * b_off[0], b.base_mm[1] + k * b_off[1]];
            if (dot(shifted, n) - perp_a).abs() > 2e-3 * d_perp {
                continue;
            }
            // A flipped dash runs backwards from its base along `a`.
            let back = if flip < 0.0 { b.dashes_mm[0] } else { 0.0 };
            let start = dot(shifted, u) - back;
            members.push(j);
            spans.push((start, b.dashes_mm[0]));
        }
        if members.len() > 1 && covered_share_of_period(&spans, l_along) >= 0.96 {
            let top = members[members.len() - 1];
            out[top] = PdfPatternLineSpec {
                dashes_mm: Vec::new(),
                offset_mm: [n[0] * d_perp, n[1] * d_perp],
                ..a
            };
            for j in members[..members.len() - 1].iter().rev() {
                out.remove(*j);
            }
            // `out[i]` now holds the next unvisited family.
            continue;
        }
        i += 1;
    }
}

/// Share of one period `[0, period)` covered by dashes `(start, length)` repeated every `period`.
fn covered_share_of_period(spans: &[(f64, f64)], period: f64) -> f64 {
    let mut ivs: Vec<(f64, f64)> = Vec::with_capacity(spans.len() * 2);
    for &(start, len) in spans {
        let s = start.rem_euclid(period);
        let e = s + len.clamp(0.0, period);
        if e <= period {
            ivs.push((s, e));
        } else {
            ivs.push((s, period));
            ivs.push((0.0, e - period));
        }
    }
    ivs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut covered, mut reach) = (0.0_f64, 0.0_f64);
    for (s, e) in ivs {
        let s = s.max(reach);
        if e > s {
            covered += e - s;
            reach = e;
        }
    }
    covered / period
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
    let a0 = cad_kernel::geom2d::contour_signed_area(&loops[0]).abs();
    let a1 = cad_kernel::geom2d::contour_signed_area(&loops[1]).abs();
    let (outer, inner) = if a0 >= a1 {
        (&loops[0], &loops[1])
    } else {
        (&loops[1], &loops[0])
    };
    if !(3..=1024).contains(&outer.len()) || !(3..=1024).contains(&inner.len()) || a1.min(a0) <= 0.0 {
        return None;
    }
    let p_out = cad_kernel::geom2d::polyline_perimeter(outer, true);
    let p_in = cad_kernel::geom2d::polyline_perimeter(inner, true);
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
