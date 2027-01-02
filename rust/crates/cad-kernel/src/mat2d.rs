//! Pure 2D affine matrix (`KernelMat2D`) and OCS/bulge/text-rotation helpers.
//!
//! All `INSERT` / `MINSERT` transforms delegate to [`crate::transform::Mat4::from_insert_cell`]
//! so 2D scene pipelines remain mathematically locked to the canonical SE(3) chain.

use crate::transform::{ocs_to_wcs_2d, Mat4};
use acadrust::entities::Insert;
use acadrust::types::Vector3;

/// Pure 2D affine transformation `[x', y']^T = [[a, b], [c, d]] * [x, y]^T + [tx, ty]^T`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KernelMat2D {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub tx: f64,
    pub ty: f64,
}

impl KernelMat2D {
    #[inline]
    pub fn from_array(arr: [f64; 6]) -> Self {
        Self {
            a: arr[0],
            b: arr[1],
            c: arr[2],
            d: arr[3],
            tx: arr[4],
            ty: arr[5],
        }
    }

    #[inline]
    pub fn to_array(self) -> [f64; 6] {
        [self.a, self.b, self.c, self.d, self.tx, self.ty]
    }

    #[inline]
    pub fn projected(m: Mat4) -> Self {
        Self::from_array(m.to_affine2d())
    }

    #[inline]
    pub fn embedded(self) -> Mat4 {
        Mat4::from_affine2d(self.to_array())
    }

    #[inline]
    pub fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }

    #[inline]
    pub fn is_identity(&self) -> bool {
        (self.a - 1.0).abs() <= 1e-12
            && self.b.abs() <= 1e-12
            && self.c.abs() <= 1e-12
            && (self.d - 1.0).abs() <= 1e-12
            && self.tx.abs() <= 1e-12
            && self.ty.abs() <= 1e-12
    }

    #[inline]
    pub fn det(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    #[inline]
    pub fn is_mirrored(&self) -> bool {
        self.det() < 0.0
    }

    #[inline]
    pub fn rotation_rad(&self) -> f64 {
        self.c.atan2(self.a)
    }

    #[inline]
    pub fn scale_est(&self) -> f64 {
        0.5 * (self.a.hypot(self.c) + self.b.hypot(self.d))
    }

    /// True iff the 2x2 linear part is a non-degenerate similarity (orthogonal columns of equal norm).
    #[inline]
    pub fn is_conformal(&self) -> bool {
        let scale = self
            .a
            .abs()
            .max(self.c.abs())
            .max(self.b.abs())
            .max(self.d.abs());
        if scale == 0.0 || !scale.is_finite() {
            return false;
        }
        let ux = self.a / scale;
        let uy = self.c / scale;
        let vx = self.b / scale;
        let vy = self.d / scale;
        let uu = ux * ux + uy * uy;
        let vv = vx * vx + vy * vy;
        let uv = ux * vx + uy * vy;
        let tol = 16.0 * f64::EPSILON * uu.max(vv);
        uu > 0.0 && vv > 0.0 && (uu - vv).abs() <= tol && uv.abs() <= tol
    }

    #[inline]
    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.b * y + self.tx,
            self.c * x + self.d * y + self.ty,
        )
    }

    /// Transform a free 2D vector `(vx, vy)` by the linear 2x2 part (without translation).
    #[inline]
    pub fn apply_vec(&self, vx: f64, vy: f64) -> (f64, f64) {
        (self.a * vx + self.b * vy, self.c * vx + self.d * vy)
    }

    /// Invert this 2D affine matrix (`None` if degenerate or non-finite).
    #[inline]
    pub fn try_inverse(&self) -> Option<Self> {
        if !self.is_finite() {
            return None;
        }
        let det = self.a * self.d - self.b * self.c;
        if !det.is_finite() || det.abs() <= 1e-18 {
            return None;
        }
        let inv_det = 1.0 / det;
        let a = self.d * inv_det;
        let b = -self.b * inv_det;
        let c = -self.c * inv_det;
        let d = self.a * inv_det;
        let tx = -(a * self.tx + b * self.ty);
        let ty = -(c * self.tx + d * self.ty);
        let inv = Self { a, b, c, d, tx, ty };
        inv.is_finite().then_some(inv)
    }

    #[inline]
    pub fn is_finite(&self) -> bool {
        self.a.is_finite()
            && self.b.is_finite()
            && self.c.is_finite()
            && self.d.is_finite()
            && self.tx.is_finite()
            && self.ty.is_finite()
    }

    /// Identity compatibility accessor for transitional `SceneMat2D::as_kernel` callers.
    #[inline]
    pub fn as_kernel(self) -> Self {
        self
    }

    #[inline]
    pub fn mul(&self, other: &Self) -> Self {
        Self {
            a: self.a * other.a + self.b * other.c,
            b: self.a * other.b + self.b * other.d,
            c: self.c * other.a + self.d * other.c,
            d: self.c * other.b + self.d * other.d,
            tx: self.a * other.tx + self.b * other.ty + self.tx,
            ty: self.c * other.tx + self.d * other.ty + self.ty,
        }
    }

    /// Build block-definition -> parent transform for an `Insert` via the canonical SE(3) `Mat4`
    /// chain (Arbitrary Axis OCS, `base_pt` offset, and `MINSERT` `(row_idx, col_idx)` grid spacing).
    pub fn from_insert(ins: &Insert, base_pt: (f64, f64), row_idx: u16, col_idx: u16) -> Self {
        let m4 = Mat4::from_insert_cell(
            ins,
            Vector3::new(base_pt.0, base_pt.1, 0.0),
            row_idx,
            col_idx,
            None,
        );
        Self::projected(m4)
    }

    /// Build block-definition -> parent transform for an `Insert` with optional XREF `$INSBASE`.
    pub fn from_insert_with_xref(
        ins: &Insert,
        base_pt: Vector3,
        row_idx: u16,
        col_idx: u16,
        xref_insbase: Option<Vector3>,
    ) -> Self {
        let m4 = Mat4::from_insert_cell(ins, base_pt, row_idx, col_idx, xref_insbase);
        Self::projected(m4)
    }
}

/// Transitional Z-only OCS wrapper routed through canonical [`ocs_to_wcs_2d`].
#[inline]
pub fn ocs_xy(normal_z: f64, x: f64, y: f64) -> (f64, f64) {
    ocs_to_wcs_2d(Vector3::new(0.0, 0.0, normal_z), x, y, 0.0)
}

/// Negate polyline bulge under reflection so arc curvature stays on the mirrored side.
#[inline]
pub fn effective_bulge(bulge: f64, mirrored: bool) -> f64 {
    if mirrored {
        -bulge
    } else {
        bulge
    }
}

/// Compute exact world baseline text angle (radians) under full 3D entity OCS `ent_normal`
/// ([`ocs_to_wcs_2d`]) and parent [`KernelMat2D`].
pub fn effective_text_rotation_wcs_rad(
    mat: &KernelMat2D,
    ent_normal: Vector3,
    local_rot: f64,
) -> f64 {
    let (ux, uy) = ocs_to_wcs_2d(ent_normal, local_rot.cos(), local_rot.sin(), 0.0);
    let wx = mat.a * ux + mat.b * uy;
    let wy = mat.c * ux + mat.d * uy;
    if wx.hypot(wy) < 1e-12 {
        0.0
    } else {
        wy.atan2(wx)
    }
}

/// Readable WCS baseline of OCS-placed single-line text (`TEXT` / `ATTRIB` / `ATTDEF`).
///
/// The true advance of the glyphs is the OCS X axis turned by `rotation`. Under a mirroring
/// OCS (any normal whose arbitrary-axis frame reverses XY orientation, e.g. `(0, 0, -1)`), that
/// advance runs against the reading direction. Like AutoCAD with `MIRRTEXT = 0`, the text is
/// shown readable: the baseline is turned around (`dir = -advance`) while the up direction stays
/// the true OCS Y image, and the horizontal justification swaps (left ↔ right) so the text
/// still occupies the true advance side of its anchor. Bounds and rendering must both read
/// this one frame, otherwise the box lands on the opposite side of the insertion point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReadableTextBaseline {
    /// Unit readable baseline direction in WCS (glyph up is its left normal).
    pub dir: (f64, f64),
    /// `dir` is opposite to the true advance, so the horizontal justification swaps.
    pub reversed: bool,
}

impl ReadableTextBaseline {
    /// Readable baseline of text with OCS `ent_normal` and OCS rotation `local_rot` (radians).
    /// A baseline that projects to a point (text seen edge-on) keeps `local_rot` unreversed.
    pub fn of_ocs(ent_normal: Vector3, local_rot: f64) -> Self {
        let (ux, uy) = ocs_to_wcs_2d(ent_normal, local_rot.cos(), local_rot.sin(), 0.0);
        let len = ux.hypot(uy);
        if !len.is_finite() || len <= 1e-12 {
            return Self { dir: (local_rot.cos(), local_rot.sin()), reversed: false };
        }
        let reversed = Mat4::from_ocs_arbitrary_axis(ent_normal).is_mirrored_2d();
        let sign = if reversed { -1.0 } else { 1.0 };
        Self { dir: (sign * ux / len, sign * uy / len), reversed }
    }

    /// Readable baseline angle in WCS (radians).
    #[inline]
    pub fn rotation_rad(&self) -> f64 {
        self.dir.1.atan2(self.dir.0)
    }

    /// Horizontal justification fraction along [`Self::dir`] (`0` left, `0.5` center, `1` right)
    /// for the entity's own fraction `align_x` measured along its true advance.
    #[inline]
    pub fn align_x(&self, align_x: f64) -> f64 {
        if self.reversed {
            1.0 - align_x
        } else {
            align_x
        }
    }

    /// The four corners `(left-bottom, right-bottom, right-top, left-top)` of a `w` × `h` text box
    /// justified by the entity's own fractions `(align_x, align_y)` at WCS `anchor`.
    pub fn box_corners(
        &self,
        anchor: (f64, f64),
        (align_x, align_y): (f64, f64),
        (w, h): (f64, f64),
    ) -> [(f64, f64); 4] {
        let ax = self.align_x(align_x);
        let (cr, sr) = self.dir;
        let (ox, oy) = anchor;
        let (lx0, lx1) = (-ax * w, (1.0 - ax) * w);
        let (ly0, ly1) = (-align_y * h, (1.0 - align_y) * h);
        let at = |lx: f64, ly: f64| (ox + lx * cr - ly * sr, oy + lx * sr + ly * cr);
        [at(lx0, ly0), at(lx1, ly0), at(lx1, ly1), at(lx0, ly1)]
    }
}

/// Transitional Z-only wrapper delegating to [`effective_text_rotation_wcs_rad`].
pub fn effective_text_rotation_rad(mat: &KernelMat2D, ent_normal_z: f64, local_rot: f64) -> f64 {
    effective_text_rotation_wcs_rad(mat, Vector3::new(0.0, 0.0, ent_normal_z), local_rot)
}

/// World glyph height of a text row under entity OCS `ent_normal` and parent [`KernelMat2D`].
///
/// The height is the distance from the transformed baseline to the transformed top of a
/// nominal `height` glyph, measured along the baseline normal. A nonuniform parent can shear
/// a rotated glyph, so the transformed up vector is projected onto that normal rather than
/// measured whole: `|height * det(M_b, M_u)| / |M_b|`. This uses the same baseline as
/// [`effective_text_rotation_wcs_rad`], so the reported height, rotation and transformed
/// bbox agree. Reflections keep the height positive; a collapsed baseline or a nonfinite
/// result yields `0.0`.
pub fn effective_text_height_wcs(
    mat: &KernelMat2D,
    ent_normal: Vector3,
    local_rot: f64,
    height: f64,
) -> f64 {
    oriented_text_height_wcs(mat, ent_normal, local_rot, height).abs()
}

/// Perpendicular height signed by the projected baseline/up frame. A negative sign means
/// the next line lies to the left of the baseline instead of the right. The entity's
/// height sign does not change the frame. Degenerate projections still return zero.
pub fn oriented_text_height_wcs(
    mat: &KernelMat2D,
    ent_normal: Vector3,
    local_rot: f64,
    height: f64,
) -> f64 {
    let (sin, cos) = local_rot.sin_cos();
    let (bx0, by0) = ocs_to_wcs_2d(ent_normal, cos, sin, 0.0);
    let (ux0, uy0) = ocs_to_wcs_2d(ent_normal, -sin, cos, 0.0);
    let (bx, by) = mat.apply_vec(bx0, by0);
    let (ux, uy) = mat.apply_vec(ux0, uy0);
    let length = bx.hypot(by);
    if length == 0.0 || !length.is_finite() {
        return 0.0;
    }
    let world = height.abs() * ((bx / length) * uy - (by / length) * ux);
    if world.is_finite() {
        world
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
        assert!(
            (actual - expected).abs() <= tol,
            "{label}: actual={actual}, expected={expected}, diff={}",
            (actual - expected).abs()
        );
    }

    #[test]
    fn identity_rotation_conformal_and_reflection() {
        let id = KernelMat2D::identity();
        assert!(id.is_identity());
        assert!(id.is_conformal());
        assert!(!id.is_mirrored());
        assert_close(id.det(), 1.0, 1e-12, "id.det");
        assert_eq!(id.apply(3.5, -7.25), (3.5, -7.25));

        let (s, c) = 30.0_f64.to_radians().sin_cos();
        let rot = KernelMat2D {
            a: c,
            b: -s,
            c: s,
            d: c,
            tx: 10.0,
            ty: -4.0,
        };
        assert!(rot.is_conformal());
        assert!(!rot.is_mirrored());
        assert_close(rot.scale_est(), 1.0, 1e-12, "rot.scale_est");
        assert_close(rot.rotation_rad(), 30.0_f64.to_radians(), 1e-12, "rot.angle");

        let non_conf = KernelMat2D {
            a: 2.0,
            b: 0.0,
            c: 0.0,
            d: 3.0,
            tx: 0.0,
            ty: 0.0,
        };
        assert!(!non_conf.is_conformal());
        assert_close(non_conf.det(), 6.0, 1e-12, "non_conf.det");

        let mirror = KernelMat2D {
            a: -1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        };
        assert!(mirror.is_mirrored());
        assert!(mirror.is_conformal());
        assert_eq!(effective_bulge(0.5, mirror.is_mirrored()), -0.5);
        assert_eq!(effective_bulge(0.5, false), 0.5);
    }

    fn box_x_range(corners: [(f64, f64); 4]) -> (f64, f64, f64, f64) {
        let xs = corners.map(|c| c.0);
        let ys = corners.map(|c| c.1);
        let min = |v: [f64; 4]| v.iter().copied().fold(f64::INFINITY, f64::min);
        let max = |v: [f64; 4]| v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (min(xs), min(ys), max(xs), max(ys))
    }

    #[test]
    fn readable_baseline_mirrored_ocs_keeps_text_on_true_advance_side() {
        let neg_z = Vector3::new(0.0, 0.0, -1.0);
        let pos_z = Vector3::new(0.0, 0.0, 1.0);
        // Positive case: +Z is the identity frame, nothing reverses.
        let up = ReadableTextBaseline::of_ocs(pos_z, 0.0);
        assert!(!up.reversed);
        assert_close(up.rotation_rad(), 0.0, 1e-12, "+Z rot");
        assert_eq!(up.align_x(0.0), 0.0);
        let b = box_x_range(up.box_corners((50.0, 0.0), (0.0, 0.0), (13.0, 2.0)));
        assert_close(b.0, 50.0, 1e-12, "+Z x0");
        assert_close(b.2, 63.0, 1e-12, "+Z x1");

        // -Z: true advance is WCS -X, so a left-justified box must lie at x <= anchor.
        let m = ReadableTextBaseline::of_ocs(neg_z, 0.0);
        assert!(m.reversed);
        assert_close(m.rotation_rad(), 0.0, 1e-12, "-Z readable rot");
        let (x0, y0, x1, y1) = box_x_range(m.box_corners((-50.0, 0.0), (0.0, 0.0), (13.0, 2.0)));
        assert_close(x0, -63.0, 1e-12, "-Z left x0");
        assert_close(x1, -50.0, 1e-12, "-Z left x1");
        assert_close(y0, 0.0, 1e-12, "-Z left y0");
        assert_close(y1, 2.0, 1e-12, "-Z left y1 (up stays +Y)");
        // Right justification swaps to the +X side; center stays symmetric.
        let r = box_x_range(m.box_corners((-50.0, 0.0), (1.0, 0.0), (13.0, 2.0)));
        assert_close(r.0, -50.0, 1e-12, "-Z right x0");
        assert_close(r.2, -37.0, 1e-12, "-Z right x1");
        let c = box_x_range(m.box_corners((-50.0, 0.0), (0.5, 0.0), (13.0, 2.0)));
        assert_close(c.0, -56.5, 1e-12, "-Z center x0");
        assert_close(c.2, -43.5, 1e-12, "-Z center x1");

        // Rotated: the box spans the true advance (150°) and the true OCS Y image (60°).
        let r30 = 30.0_f64.to_radians();
        let m30 = ReadableTextBaseline::of_ocs(neg_z, r30);
        assert!(m30.reversed);
        let true_rot = effective_text_rotation_wcs_rad(&KernelMat2D::identity(), neg_z, r30);
        assert_close(true_rot.to_degrees(), 150.0, 1e-9, "true advance");
        let corners = m30.box_corners((-50.0, 0.0), (0.0, 0.0), (10.0, 2.0));
        // Readable left-bottom corner = anchor + w * true advance; right-bottom is the anchor.
        assert_close(corners[0].0, -50.0 + 10.0 * true_rot.cos(), 1e-9, "-Z rot30 end x");
        assert_close(corners[0].1, 10.0 * true_rot.sin(), 1e-9, "-Z rot30 end y");
        assert_close(corners[1].0, -50.0, 1e-9, "-Z rot30 anchor x");
        assert_close(corners[1].1, 0.0, 1e-9, "-Z rot30 anchor y");
        // Readable right-top corner = anchor + h * true OCS Y image (sin30, cos30).
        assert_close(corners[2].0, -50.0 + 2.0 * r30.sin(), 1e-9, "-Z rot30 top x");
        assert_close(corners[2].1, 2.0 * r30.cos(), 1e-9, "-Z rot30 top y");

        // Extreme scales: the frame is scale-free, so micro and huge boxes stay on the same side.
        for (w, h) in [(1e-9, 1e-10), (1e9, 1e8)] {
            let (x0, _, x1, _) = box_x_range(m.box_corners((-50.0, 0.0), (0.0, 0.0), (w, h)));
            assert!(x1 <= -50.0 + w * 1e-9 && x0 < x1, "w={w}: [{x0}, {x1}]");
        }
        // Non-unit negative normals mirror the same way.
        let tiny = ReadableTextBaseline::of_ocs(Vector3::new(0.0, 0.0, -1e-6), 0.0);
        assert!(tiny.reversed);
        assert_close(tiny.dir.0, m.dir.0, 1e-12, "-1e-6 Z dir.x");
        assert_close(tiny.dir.1, m.dir.1, 1e-12, "-1e-6 Z dir.y");
        // Edge-on text (normal +X, rotation 90°: baseline is WCS Z) keeps its raw angle unreversed.
        let edge = ReadableTextBaseline::of_ocs(Vector3::new(1.0, 0.0, 0.0), 90.0_f64.to_radians());
        assert!(!edge.reversed);
        assert_close(edge.rotation_rad().to_degrees(), 90.0, 1e-9, "edge-on rot");
        assert_eq!(edge.align_x(0.0), 0.0);
    }

    #[test]
    fn text_height_follows_the_baseline_normal_under_nonuniform_scale() {
        let up = Vector3::new(0.0, 0.0, 1.0);
        let m = KernelMat2D { a: 2.0, b: 0.0, c: 0.0, d: 0.5, tx: 100.0, ty: 100.0 };
        // Horizontal text keeps |sy|, vertical text keeps |sx| (#1057).
        assert_close(effective_text_height_wcs(&m, up, 0.0, 2.5), 1.25, 1e-12, "rot0");
        assert_close(
            effective_text_height_wcs(&m, up, std::f64::consts::FRAC_PI_2, 2.5),
            5.0,
            1e-12,
            "rot90",
        );
        // 45 degrees: |det| / |M b| = 1 / sqrt((4 + 0.25) / 2).
        let expected45 = 2.5 * 1.0 / ((4.0_f64 + 0.25) / 2.0).sqrt();
        assert_close(
            effective_text_height_wcs(&m, up, std::f64::consts::FRAC_PI_4, 2.5),
            expected45,
            1e-12,
            "rot45",
        );
        // The mean column scale used before differs whenever sx != sy.
        assert!((effective_text_height_wcs(&m, up, 0.0, 2.5) - 2.5 * m.scale_est()).abs() > 1.0);
    }

    #[test]
    fn text_height_matches_scale_for_conformal_and_reflected_parents() {
        let up = Vector3::new(0.0, 0.0, 1.0);
        let (s, c) = 0.7_f64.sin_cos();
        let conformal = KernelMat2D {
            a: 3.0 * c,
            b: -3.0 * s,
            c: 3.0 * s,
            d: 3.0 * c,
            tx: 0.0,
            ty: 0.0,
        };
        for rot in [0.0, 0.3, 1.2, -2.0] {
            let h = effective_text_height_wcs(&conformal, up, rot, 2.0);
            assert_close(h, 6.0, 1e-12, "conformal");
        }
        let mirrored = KernelMat2D { a: -2.0, b: 0.0, c: 0.0, d: 0.5, tx: 0.0, ty: 0.0 };
        assert_close(effective_text_height_wcs(&mirrored, up, 0.0, 2.5), 1.25, 1e-12, "mirror x");
        // Extrusion (0,0,-1) mirrors the OCS; height stays positive.
        let down = Vector3::new(0.0, 0.0, -1.0);
        let m = KernelMat2D { a: 2.0, b: 0.0, c: 0.0, d: 0.5, tx: 0.0, ty: 0.0 };
        assert_close(effective_text_height_wcs(&m, down, 0.0, 2.5), 1.25, 1e-12, "ocs -z");
        // Negative stored height is still a positive world height.
        assert_close(effective_text_height_wcs(&m, up, 0.0, -2.5), 1.25, 1e-12, "neg height");
    }

    #[test]
    fn oriented_text_height_signs_the_projected_frame() {
        let up = Vector3::new(0.0, 0.0, 1.0);
        let down = Vector3::new(0.0, 0.0, -1.0);
        let m = KernelMat2D { a: 2.0, b: 0.0, c: 0.0, d: 0.5, tx: 0.0, ty: 0.0 };
        let mirrored = KernelMat2D { a: -2.0, ..m };
        // Up on the left of the baseline (the authored frame) stays positive.
        assert_close(oriented_text_height_wcs(&m, up, 0.0, 2.5), 1.25, 1e-12, "plain");
        // sx = -1: the parent reflection moves up to the right of the baseline.
        assert_close(oriented_text_height_wcs(&mirrored, up, 0.0, 2.5), -1.25, 1e-12, "sx=-1");
        let rotated = oriented_text_height_wcs(&m, up, 0.7, 2.5);
        assert!(rotated > 0.0);
        assert_close(oriented_text_height_wcs(&mirrored, up, 0.7, 2.5), -rotated, 1e-12, "sx=-1 rot");
        // Extrusion -Z reflects the OCS by itself, and composes with a parent reflection.
        assert_close(oriented_text_height_wcs(&m, down, 0.0, 2.5), -1.25, 1e-12, "normal -z");
        assert_close(oriented_text_height_wcs(&mirrored, down, 0.0, 2.5), 1.25, 1e-12, "-z and sx=-1");
        // A stored negative height does not flip the frame.
        assert_close(oriented_text_height_wcs(&m, up, 0.0, -2.5), 1.25, 1e-12, "neg height");
        assert_close(oriented_text_height_wcs(&mirrored, up, 0.0, -2.5), -1.25, 1e-12, "neg height, sx=-1");
        assert_close(oriented_text_height_wcs(&m, down, 0.0, -2.5), -1.25, 1e-12, "neg height, -z");
        // A half-turn is a rotation, not a reflection.
        let half_turn = KernelMat2D { a: -1.0, b: 0.0, c: 0.0, d: -1.0, tx: 0.0, ty: 0.0 };
        assert_close(oriented_text_height_wcs(&half_turn, up, 0.3, 2.5), 2.5, 1e-12, "half turn");
        // The unsigned wrapper is the magnitude of the signed value.
        for (mat, normal, h) in [(&mirrored, up, 2.5), (&m, down, -2.5), (&m, up, 2.5)] {
            let signed = oriented_text_height_wcs(mat, normal, 0.4, h);
            assert_eq!(effective_text_height_wcs(mat, normal, 0.4, h), signed.abs());
        }
        // Degenerate input is zero either way.
        let flat_x = KernelMat2D { a: 0.0, b: 0.0, c: 0.0, d: 1.0, tx: 0.0, ty: 0.0 };
        assert_eq!(oriented_text_height_wcs(&flat_x, up, 0.0, 2.5), 0.0);
        assert_eq!(oriented_text_height_wcs(&KernelMat2D::identity(), up, 0.0, f64::NAN), 0.0);
    }

    #[test]
    fn text_height_is_zero_for_collapsed_or_nonfinite_input() {
        let up = Vector3::new(0.0, 0.0, 1.0);
        let flat_x = KernelMat2D { a: 0.0, b: 0.0, c: 0.0, d: 1.0, tx: 0.0, ty: 0.0 };
        assert_eq!(effective_text_height_wcs(&flat_x, up, 0.0, 2.5), 0.0);
        let flat_y = KernelMat2D { a: 1.0, b: 0.0, c: 0.0, d: 0.0, tx: 0.0, ty: 0.0 };
        assert_eq!(effective_text_height_wcs(&flat_y, up, 0.0, 2.5), 0.0);
        let id = KernelMat2D::identity();
        assert_eq!(effective_text_height_wcs(&id, up, 0.0, f64::NAN), 0.0);
        assert_eq!(effective_text_height_wcs(&id, up, 0.0, f64::INFINITY), 0.0);
        assert_eq!(effective_text_height_wcs(&id, up, f64::NAN, 2.5), 0.0);
    }

    #[test]
    fn ocs_and_text_rotation_and_insert_roundtrip() {
        let (x, y) = ocs_xy(-1.0, 5.0, 2.0);
        assert_close(x, -5.0, 1e-12, "ocs_xy.x");
        assert_close(y, 2.0, 1e-12, "ocs_xy.y");

        let rot_neg = effective_text_rotation_wcs_rad(
            &KernelMat2D::identity(),
            Vector3::new(0.0, 0.0, -1.0),
            30.0_f64.to_radians(),
        );
        assert_close(rot_neg.to_degrees(), 150.0, 1e-9, "text_rot_neg_z");

        let mut ins = Insert::new("BLK", Vector3::new(100.0, 50.0, 0.0));
        ins.set_x_scale(-2.0);
        ins.set_y_scale(3.0);
        ins.rotation = 45.0_f64.to_radians();
        ins.row_count = 3;
        ins.column_count = 2;
        ins.row_spacing = 10.0;
        ins.column_spacing = 25.0;
        let m = KernelMat2D::from_insert(&ins, (4.0, -2.0), 2, 1);
        let roundtrip = KernelMat2D::projected(m.embedded());
        assert_eq!(m.to_array(), roundtrip.to_array());
        assert_eq!(m.as_kernel(), m);
        assert!(m.is_finite());
        let (p0x, p0y) = m.apply(0.0, 0.0);
        let (p1x, p1y) = m.apply(3.0, -5.0);
        let (vx, vy) = m.apply_vec(3.0, -5.0);
        assert_close(vx, p1x - p0x, 1e-12, "apply_vec.x");
        assert_close(vy, p1y - p0y, 1e-12, "apply_vec.y");
        let bad = KernelMat2D {
            tx: f64::NAN,
            ..m
        };
        assert!(!bad.is_finite());
        assert!(m.is_mirrored());
    }
}
