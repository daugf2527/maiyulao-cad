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

/// Transitional Z-only wrapper delegating to [`effective_text_rotation_wcs_rad`].
pub fn effective_text_rotation_rad(mat: &KernelMat2D, ent_normal_z: f64, local_rot: f64) -> f64 {
    effective_text_rotation_wcs_rad(mat, Vector3::new(0.0, 0.0, ent_normal_z), local_rot)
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
