//! Canonical SE(3) / Aff(3) 4x4 homogeneous transform chain and single DAG entity walker.
//!
//! Strictly implements:
//! - Autodesk DXF Reference *Arbitrary Axis Algorithm* (`Mat4::from_ocs_arbitrary_axis`)
//! - Autodesk DXF Reference *Block Reference Transformation*:
//!   `M_child(r, c) = M_parent * M_OCS(N_ins) * T(P_ins) * R_z(theta_ins) * T(c * d_col, r * d_row, 0) * S(sx, sy, sz) * T(-(B_base + B_xref_insbase))`
//! - Attribute entity parent-OCS transform: `M_att = M_parent * M_OCS(N_att)` (while constant `ATTDEF`
//!   definitions live in block-local space and receive `M_child * M_OCS(N_attdef)`).

use acadrust::entities::{Insert, Viewport};
use acadrust::types::Vector3;

pub use crate::expander::WalkControl;

/// Row-major 4x4 homogeneous affine matrix (`m[row * 4 + col]`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat4(pub [f64; 16]);

impl Default for Mat4 {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat4 {
    pub const IDENTITY: Self = Self([
        1.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ]);

    #[inline]
    pub const fn translation(tx: f64, ty: f64, tz: f64) -> Self {
        Self([
            1.0, 0.0, 0.0, tx, //
            0.0, 1.0, 0.0, ty, //
            0.0, 0.0, 1.0, tz, //
            0.0, 0.0, 0.0, 1.0,
        ])
    }

    #[inline]
    pub fn rotation_z(rad: f64) -> Self {
        let (s, c) = rad.sin_cos();
        Self([
            c, -s, 0.0, 0.0, //
            s, c, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            0.0, 0.0, 0.0, 1.0,
        ])
    }

    #[inline]
    pub const fn scale(sx: f64, sy: f64, sz: f64) -> Self {
        Self([
            sx, 0.0, 0.0, 0.0, //
            0.0, sy, 0.0, 0.0, //
            0.0, 0.0, sz, 0.0, //
            0.0, 0.0, 0.0, 1.0,
        ])
    }

    /// Construct from a 2D affine `[a, b, c, d, tx, ty]` matrix embedded in the XY plane.
    #[inline]
    pub const fn from_affine2d(m: [f64; 6]) -> Self {
        Self([
            m[0], m[1], 0.0, m[4], //
            m[2], m[3], 0.0, m[5], //
            0.0, 0.0, 1.0, 0.0, //
            0.0, 0.0, 0.0, 1.0,
        ])
    }

    /// Project the XY-plane action to `[a, b, c, d, tx, ty]`.
    #[inline]
    pub const fn to_affine2d(&self) -> [f64; 6] {
        let m = &self.0;
        [m[0], m[1], m[4], m[5], m[3], m[7]]
    }

    /// Matrix multiplication `self * rhs`.
    #[inline]
    pub fn mul(&self, rhs: &Self) -> Self {
        let a = &self.0;
        let b = &rhs.0;
        let mut out = [0.0_f64; 16];
        for r in 0..4 {
            let r4 = r * 4;
            let a0 = a[r4];
            let a1 = a[r4 + 1];
            let a2 = a[r4 + 2];
            let a3 = a[r4 + 3];
            for c in 0..4 {
                out[r4 + c] = a0 * b[c] + a1 * b[4 + c] + a2 * b[8 + c] + a3 * b[12 + c];
            }
        }
        Self(out)
    }

    /// Autodesk DXF Reference *Arbitrary Axis Algorithm*:
    /// builds right-handed orthonormal basis `M_{OCS -> Parent}(N)` whose columns are `(Ax, Ay, N)`.
    /// Non-zero finite normals `(nx, ny, nz)` (`len > 1e-12`) are first normalized to unit length;
    /// degenerate zero-length or non-finite normals safely fall back to `+Z` (`Mat4::IDENTITY`).
    #[inline]
    pub fn from_ocs_arbitrary_axis(normal: Vector3) -> Self {
        let n = normalize_ocs_normal(normal);
        if n.x.abs() < 1e-12 && n.y.abs() < 1e-12 {
            if n.z < 0.0 {
                // Wy x (0, 0, -1) = (-1, 0, 0); (0, 0, -1) x (-1, 0, 0) = (0, 1, 0)
                return Self([
                    -1.0, 0.0, 0.0, 0.0, //
                    0.0, 1.0, 0.0, 0.0, //
                    0.0, 0.0, -1.0, 0.0, //
                    0.0, 0.0, 0.0, 1.0,
                ]);
            }
            return Self::IDENTITY;
        }
        let m = acadrust::types::Matrix3::arbitrary_axis(n).m;
        Self([
            m[0][0], m[0][1], m[0][2], 0.0, //
            m[1][0], m[1][1], m[1][2], 0.0, //
            m[2][0], m[2][1], m[2][2], 0.0, //
            0.0, 0.0, 0.0, 1.0,
        ])
    }

    /// Exact local-to-parent homogeneous transform for an `INSERT` / `MINSERT(row, col)` / `XREF`:
    ///
    /// `M_local(r, c) = M_OCS(N_ins) * T(P_ins) * R_z(theta_ins) * T(c * d_col, r * d_row, 0) * S(sx, sy, sz) * T(-(B_base + B_xref))`
    #[inline]
    pub fn from_insert_cell(
        ins: &Insert,
        block_base_point: Vector3,
        row_idx: u16,
        col_idx: u16,
        xref_insbase: Option<Vector3>,
    ) -> Self {
        let sx = ins.x_scale();
        let sy = ins.y_scale();
        let sz = ins.z_scale();
        let xb = xref_insbase.unwrap_or(Vector3::ZERO);
        let bx = block_base_point.x + xb.x;
        let by = block_base_point.y + xb.y;
        let bz = block_base_point.z + xb.z;
        let ox = (col_idx as f64) * ins.column_spacing - sx * bx;
        let oy = (row_idx as f64) * ins.row_spacing - sy * by;
        let oz = -sz * bz;
        let (s, c) = if ins.rotation == 0.0 {
            (0.0, 1.0)
        } else {
            ins.rotation.sin_cos()
        };
        let inner = Self([
            c * sx,
            -s * sy,
            0.0,
            ins.insert_point.x + c * ox - s * oy,
            s * sx,
            c * sy,
            0.0,
            ins.insert_point.y + s * ox + c * oy,
            0.0,
            0.0,
            sz,
            ins.insert_point.z + oz,
            0.0,
            0.0,
            0.0,
            1.0,
        ]);
        let n = normalize_ocs_normal(ins.normal);
        if n.x.abs() < 1e-12 && n.y.abs() < 1e-12 && n.z > 0.0 {
            return inner;
        }
        Self::from_ocs_arbitrary_axis(n).mul(&inner)
    }

    /// Compose `self * M_local(r, c)` for descending into a block or XREF instance.
    #[inline]
    pub fn child_insert_matrix(
        &self,
        ins: &Insert,
        block_base_point: Vector3,
        row_idx: u16,
        col_idx: u16,
        xref_insbase: Option<Vector3>,
    ) -> Self {
        self.mul(&Self::from_insert_cell(
            ins,
            block_base_point,
            row_idx,
            col_idx,
            xref_insbase,
        ))
    }

    /// Parent-space translation carrying `MINSERT` cell `(0, 0)` onto cell `(row, col)`:
    ///
    /// `T_cell(r, c) = M_OCS(N_ins) * R_z(theta_ins) * (c * d_col, r * d_row, 0)`
    ///
    /// This is exactly `M_local(r, c) * M_local(0, 0)^-1` of [`Self::from_insert_cell`]: row and
    /// column spacing live in the rotated INSERT OCS and are not scaled, so the offset does not
    /// depend on the block base point, XREF `$INSBASE` or the X/Y/Z scale factors. Attached
    /// `ATTRIB`s are stored once in parent space for cell `(0, 0)`; AutoCAD (and ezdxf
    /// `Insert.multi_insert`) shows them in every cell moved by this offset, insertion and
    /// alignment points alike. Cell `(0, 0)` returns `IDENTITY` exactly.
    #[inline]
    pub fn minsert_cell_offset(ins: &Insert, row_idx: u16, col_idx: u16) -> Self {
        if row_idx == 0 && col_idx == 0 {
            return Self::IDENTITY;
        }
        let ox = f64::from(col_idx) * ins.column_spacing;
        let oy = f64::from(row_idx) * ins.row_spacing;
        let (s, c) = if ins.rotation == 0.0 {
            (0.0, 1.0)
        } else {
            ins.rotation.sin_cos()
        };
        let local = Vector3::new(c * ox - s * oy, s * ox + c * oy, 0.0);
        let n = normalize_ocs_normal(ins.normal);
        let v = if n.x.abs() < 1e-12 && n.y.abs() < 1e-12 && n.z > 0.0 {
            local
        } else {
            Self::from_ocs_arbitrary_axis(n).transform_point(local)
        };
        Self::translation(v.x, v.y, v.z)
    }

    /// Parent-space matrix of the attached `ATTRIB`s shown in `MINSERT` cell `(row, col)`:
    /// `self * T_cell(r, c)` (see [`Self::minsert_cell_offset`]); `self` unchanged for `(0, 0)`.
    #[inline]
    pub fn minsert_cell_attrib_matrix(&self, ins: &Insert, row_idx: u16, col_idx: u16) -> Self {
        if row_idx == 0 && col_idx == 0 {
            return *self;
        }
        self.mul(&Self::minsert_cell_offset(ins, row_idx, col_idx))
    }

    /// Transform for `INSERT.attributes` (which per DXF spec are stored in parent space OCS).
    #[inline]
    pub fn attrib_ocs_matrix(&self, att_normal: Vector3) -> Self {
        self.mul(&Self::from_ocs_arbitrary_axis(att_normal))
    }

    #[inline]
    pub fn transform_point(&self, p: Vector3) -> Vector3 {
        let m = &self.0;
        Vector3::new(
            m[0] * p.x + m[1] * p.y + m[2] * p.z + m[3],
            m[4] * p.x + m[5] * p.y + m[6] * p.z + m[7],
            m[8] * p.x + m[9] * p.y + m[10] * p.z + m[11],
        )
    }

    #[inline]
    pub fn apply_xyz_xy(&self, x: f64, y: f64, z: f64) -> (f64, f64) {
        let m = &self.0;
        (
            m[0] * x + m[1] * y + m[2] * z + m[3],
            m[4] * x + m[5] * y + m[6] * z + m[7],
        )
    }

    #[inline]
    pub fn apply_xy(&self, x: f64, y: f64) -> (f64, f64) {
        let m = &self.0;
        (m[0] * x + m[1] * y + m[3], m[4] * x + m[5] * y + m[7])
    }

    /// Whether local Z contributes to the projected XY plane (tilted OCS / 3D rotation).
    #[inline]
    pub fn projects_z(&self) -> bool {
        self.0[2] != 0.0 || self.0[6] != 0.0
    }

    /// Transform an entity-local OCS point `(x, y, elevation)` with extrusion `normal` through `self`.
    #[inline]
    pub fn apply_ocs_xy(&self, normal: Vector3, x: f64, y: f64, elevation: f64) -> (f64, f64) {
        let w = Self::from_ocs_arbitrary_axis(normal).transform_point(Vector3::new(x, y, elevation));
        self.apply_xyz_xy(w.x, w.y, w.z)
    }

    /// Mean linear scale factor in the XY plane (`0.5 * (||col0_xy|| + ||col1_xy||)`).
    #[inline]
    pub fn linear_scale_est(&self) -> f64 {
        let m = &self.0;
        0.5 * (m[0].hypot(m[4]) + m[1].hypot(m[5]))
    }

    /// Whether the XY linear part reverses orientation (`det_2x2 < 0`).
    #[inline]
    pub fn is_mirrored_2d(&self) -> bool {
        let m = &self.0;
        m[0] * m[5] - m[1] * m[4] < 0.0
    }

    #[inline]
    pub fn rotation_rad_2d(&self) -> f64 {
        self.0[4].atan2(self.0[0])
    }

    /// Transform a 3D direction vector (linear part only, ignoring translation).
    #[inline]
    pub fn transform_vector(&self, v: Vector3) -> Vector3 {
        let m = &self.0;
        Vector3::new(
            m[0] * v.x + m[1] * v.y + m[2] * v.z,
            m[4] * v.x + m[5] * v.y + m[6] * v.z,
            m[8] * v.x + m[9] * v.y + m[10] * v.z,
        )
    }

    /// Strict 2D conformality (similarity) test on the XY 2x2 submatrix:
    /// requires BOTH equal column norms (`|norm(u) - norm(v)| <= 1e-6 * s`)
    /// AND column orthogonality (`|u · v| <= 1e-6 * s^2`).
    /// Prevents sheared circles (e.g. `S(2,1) * R(45°)`) from being misclassified as uniform circles.
    #[inline]
    pub fn is_conformal_xy(&self) -> bool {
        let m = &self.0;
        let (a, b, c, d) = (m[0], m[1], m[4], m[5]);
        let nu = a.hypot(c);
        let nv = b.hypot(d);
        let s = nu.max(nv).max(1e-12);
        let dot = a * b + c * d;
        (nu - nv).abs() <= 1e-6 * s && dot.abs() <= 1e-6 * s * s
    }

    /// Exact analytic XY bounding box of an OCS circle `(center, radius, normal)` mapped by `self`.
    ///
    /// Maps the circle to an affine ellipse `P(t) = C + u*cos(t) + v*sin(t)` in WCS XY,
    /// whose exact tight extrema are `Cx ± hypot(u_x, v_x)` and `Cy ± hypot(u_y, v_y)`
    /// (zero tessellation error and zero rotated-AABB 41.4% bloat).
    #[inline]
    pub fn transform_circle_bbox_xy(
        &self,
        ocs_center: Vector3,
        radius: f64,
        normal: Vector3,
    ) -> Option<(f64, f64, f64, f64)> {
        self.project_circle(ocs_center, radius, normal, 0.0, std::f64::consts::TAU)?.bbox()
    }

    pub fn transform_arc_bbox_xy(
        &self,
        ocs_center: Vector3,
        radius: f64,
        start_angle: f64,
        end_angle: f64,
        normal: Vector3,
    ) -> Option<(f64, f64, f64, f64)> {
        self.project_circle(ocs_center, radius, normal, start_angle, end_angle)?.bbox()
    }

    /// DXF circles and arcs are in OCS. Apply the arbitrary axes before the parent transform.
    pub fn project_circle(
        &self, center: Vector3, radius: f64, normal: Vector3, start: f64, end: f64,
    ) -> Option<ProjectedArc> {
        self.place_circle(center, radius, normal, start, end)?.xy()
    }

    pub fn place_circle(
        &self, center: Vector3, radius: f64, normal: Vector3, start: f64, end: f64,
    ) -> Option<PlacedConic> {
        let m = self.mul(&Self::from_ocs_arbitrary_axis(normal));
        m.place_axes(center, Vector3::new(radius.abs(), 0.0, 0.0),
            Vector3::new(0.0, radius.abs(), 0.0), start, end)
    }

    pub fn transform_ellipse_bbox_xy(
        &self, center: Vector3, major: Vector3, ratio: f64, normal: Vector3,
        start: f64, end: f64,
    ) -> Option<(f64, f64, f64, f64)> {
        self.place_ellipse_axes(center, major, ratio, normal, start, end)?.xy()?.bbox()
    }

    pub fn project_ellipse(&self, el: &acadrust::entities::Ellipse) -> Option<ProjectedArc> {
        self.place_ellipse_axes(el.center, el.major_axis, el.minor_axis_ratio,
            el.normal, el.start_parameter, el.end_parameter)?.xy()
    }

    /// DXF ellipse center and major axis are already in WCS.
    pub fn place_ellipse_axes(
        &self, center: Vector3, major: Vector3, ratio: f64, normal: Vector3,
        start: f64, end: f64,
    ) -> Option<PlacedConic> {
        let minor = normalize_ocs_normal(normal).cross(&major) * ratio.abs();
        if major.length() == 0.0 || minor.length() == 0.0 {
            return None;
        }
        self.place_axes(center, major, minor, start, end)
    }

    fn place_axes(&self, center: Vector3, major: Vector3, minor: Vector3, start: f64, end: f64)
        -> Option<PlacedConic>
    {
        let c = self.transform_point(center);
        let u = self.transform_vector(major);
        let v = self.transform_vector(minor);
        let sweep = positive_sweep(start, end)?;
        Some(PlacedConic { center: c, u, v, start, sweep })
    }
}

/// Both projections share the very same placed axes, including edge-on arcs.
#[derive(Clone, Copy, Debug)]
pub struct PlacedConic {
    pub center: Vector3,
    pub u: Vector3,
    pub v: Vector3,
    pub start: f64,
    pub sweep: f64,
}

impl PlacedConic {
    #[inline]
    pub fn full(&self) -> bool {
        self.sweep.abs() >= std::f64::consts::TAU
    }

    #[inline]
    pub fn radius_est(&self) -> f64 {
        self.u.length().max(self.v.length())
    }

    #[inline]
    pub fn steps(&self, policy: crate::curves::ArcStepPolicy) -> usize {
        policy.steps(self.sweep.abs(), self.radius_est())
    }

    #[inline]
    pub fn point(&self, t: f64) -> Vector3 {
        self.center + self.u * t.cos() + self.v * t.sin()
    }

    /// Iterate 3D points along this conic over `steps.max(1)` angular subdivisions.
    pub fn samples(&self, steps: usize, include_end: bool) -> impl Iterator<Item = Vector3> + '_ {
        let n = steps.max(1);
        (0..n + usize::from(include_end))
            .map(move |i| self.point(self.start + self.sweep * (i as f64) / (n as f64)))
    }

    /// Sample this 3D conic using `policy` and project each 3D point via `project`.
    pub fn sample_projected<T>(
        &self,
        policy: crate::curves::ArcStepPolicy,
        include_end: bool,
        mut project: impl FnMut(Vector3) -> Option<T>,
    ) -> Vec<T> {
        let steps = self.steps(policy);
        let mut out = Vec::with_capacity(steps + usize::from(include_end));
        for p in self.samples(steps, include_end) {
            if let Some(projected) = project(p) {
                out.push(projected);
            }
        }
        out
    }

    pub fn xy(self) -> Option<ProjectedArc> {
        let Self { center: c, u, v, start, sweep } = self;
        [c.x, c.y, u.x, u.y, v.x, v.y].iter().all(|n| n.is_finite()).then_some(ProjectedArc {
            center: (c.x, c.y), u: (u.x, u.y), v: (v.x, v.y), start, sweep,
        })
    }
}

/// Projected parametric ellipse, including non-orthogonal axes after a shear.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectedArc {
    pub center: (f64, f64),
    pub u: (f64, f64),
    pub v: (f64, f64),
    pub start: f64,
    pub sweep: f64,
}

impl ProjectedArc {
    /// Split at all intersections with the four supporting lines of a rectangle.
    /// Each remaining open interval is either entirely inside or entirely outside.
    pub fn intervals_in_rect(&self, rect: [f64; 4]) -> Vec<(f64, f64)> {
        use std::f64::consts::TAU;
        let start = self.start + self.sweep.min(0.0);
        let span = self.sweep.abs();
        let mut cuts = Vec::with_capacity(10);
        cuts.extend([0.0, span]);
        for (u, v, center, lo, hi) in [
            (self.u.0, self.v.0, self.center.0, rect[0], rect[2]),
            (self.u.1, self.v.1, self.center.1, rect[1], rect[3]),
        ] {
            let radius = u.hypot(v);
            if radius == 0.0 {
                continue;
            }
            let phase = v.atan2(u);
            for edge in [lo, hi] {
                let ratio = (edge - center) / radius;
                if ratio.abs() > 1.0 {
                    continue;
                }
                let delta = ratio.acos();
                for angle in [phase - delta, phase + delta] {
                    let dt = (angle - start).rem_euclid(TAU);
                    if dt > 0.0 && dt < span {
                        cuts.push(dt);
                    }
                }
            }
        }
        cuts.sort_unstable_by(f64::total_cmp);
        cuts.dedup();
        cuts.windows(2).filter_map(|ab| {
            let (x, y) = self.point(start + (ab[0] + ab[1]) * 0.5);
            (x >= rect[0] && x <= rect[2] && y >= rect[1] && y <= rect[3])
                .then_some((start + ab[0], ab[1] - ab[0]))
        }).collect()
    }

    pub fn full(&self) -> bool {
        self.sweep.abs() >= std::f64::consts::TAU
    }

    pub fn det(&self) -> f64 {
        self.u.0 * self.v.1 - self.u.1 * self.v.0
    }

    pub fn point(&self, t: f64) -> (f64, f64) {
        let (s, c) = t.sin_cos();
        (self.center.0 + self.u.0 * c + self.v.0 * s,
         self.center.1 + self.u.1 * c + self.v.1 * s)
    }

    #[inline]
    pub fn radius_est(&self) -> f64 {
        self.u.0.hypot(self.u.1).max(self.v.0.hypot(self.v.1))
    }

    #[inline]
    pub fn steps(&self, policy: crate::curves::ArcStepPolicy) -> usize {
        policy.steps(self.sweep.abs(), self.radius_est())
    }

    pub fn samples(&self, steps: usize, include_end: bool) -> impl Iterator<Item = (f64, f64)> + '_ {
        let n = steps.max(1);
        (0..n + usize::from(include_end))
            .map(move |i| self.point(self.start + self.sweep * i as f64 / n as f64))
    }

    /// Sample this 2D projected conic using `steps.max(1)` angular subdivisions, keeping finite points.
    pub fn sample_with_steps(&self, steps: usize, include_end: bool) -> Vec<[f64; 2]> {
        self.samples(steps, include_end)
            .filter_map(|(x, y)| (x.is_finite() && y.is_finite()).then_some([x, y]))
            .collect()
    }

    /// Sample this 2D projected conic according to `policy`, keeping finite points.
    pub fn sample(&self, policy: crate::curves::ArcStepPolicy, include_end: bool) -> Vec<[f64; 2]> {
        let steps = self.steps(policy);
        self.sample_with_steps(steps, include_end)
    }

    pub fn bbox(&self) -> Option<(f64, f64, f64, f64)> {
        use std::f64::consts::{PI, TAU};
        let (cx, cy) = self.center;
        let bounds = if self.full() {
            let hx = self.u.0.hypot(self.v.0);
            let hy = self.u.1.hypot(self.v.1);
            (cx - hx, cy - hy, cx + hx, cy + hy)
        } else {
            let lo = self.start + self.sweep.min(0.0);
            let p = self.point(lo);
            let q = self.point(lo + self.sweep.abs());
            let mut b = (p.0.min(q.0), p.1.min(q.1), p.0.max(q.0), p.1.max(q.1));
            let tx = self.v.0.atan2(self.u.0);
            let ty = self.v.1.atan2(self.u.1);
            for t in [tx, tx + PI, ty, ty + PI] {
                if (t - lo).rem_euclid(TAU) <= self.sweep.abs() {
                    let (x, y) = self.point(t);
                    b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
                }
            }
            b
        };
        [bounds.0, bounds.1, bounds.2, bounds.3].iter().all(|n| n.is_finite()).then_some(bounds)
    }
}

/// Preserve representable arcs, even when their angular span is tiny.
/// Equal parameters have no span. A nonzero integral turn is a complete circle,
/// snapping IEEE-754 degree-to-radian ULP drift (`±k * TAU`) cleanly to `TAU`.
pub fn positive_sweep(start: f64, end: f64) -> Option<f64> {
    use std::f64::consts::TAU;
    let span = end - start;
    if !span.is_finite() || span == 0.0 {
        return None;
    }
    let abs_span = span.abs();
    let turns = (abs_span / TAU).round();
    let turn_eps = 32.0 * f64::EPSILON * abs_span.max(start.abs()).max(end.abs()).max(TAU);
    if turns >= 1.0 && (abs_span - turns * TAU).abs() <= turn_eps {
        return Some(TAU);
    }
    let delta = span.rem_euclid(TAU);
    Some(if delta == 0.0 { TAU } else { delta })
}

/// Whether an OCS extrusion `normal` names a direction the arbitrary-axis algorithm can use:
/// every component finite.
///
/// Only the direction matters, so a finite magnitude is never range-checked:
/// [`normalize_ocs_normal`] rescales huge components before normalizing, and a zero-length
/// normal takes the kernel-wide `+Z` default (the DXF default extrusion). A NaN/Inf component
/// names no direction at all: [`normalize_ocs_normal`] only falls back to `+Z` there so that a
/// transform never carries `NaN`, which must not turn an undefined entity into a measured one.
///
/// Single defined-geometry rule for every OCS entity whose validity the loader probe
/// (`entity_has_invalid_coords`) and the extractors share: `CIRCLE`/`ARC`/`ELLIPSE`
/// ([`crate::entity_geom::conic`]) and `LWPOLYLINE`/`POLYLINE2D`
/// ([`crate::entity_geom::polyline`]).
#[inline]
pub fn ocs_normal_is_defined(normal: &Vector3) -> bool {
    normal.x.is_finite() && normal.y.is_finite() && normal.z.is_finite()
}

/// Normalize a non-zero finite extrusion/normal vector `(nx, ny, nz)` (`len > 1e-12`) to unit length.
/// Degenerate zero-length (`len <= 1e-12`) or non-finite vectors safely fall back to `+Z`, never producing `NaN`.
/// The non-finite fallback only keeps transforms NaN-free; whether such an entity is defined
/// geometry is decided by [`ocs_normal_is_defined`], which rejects it.
#[inline]
pub fn normalize_ocs_normal(normal: Vector3) -> Vector3 {
    let (nx, ny, nz) = (normal.x, normal.y, normal.z);
    if !nx.is_finite() || !ny.is_finite() || !nz.is_finite() {
        return Vector3::UNIT_Z;
    }
    let len_sq = nx * nx + ny * ny + nz * nz;
    if len_sq.is_finite() {
        let len = len_sq.sqrt();
        if len <= 1e-12 {
            return Vector3::UNIT_Z;
        }
        return Vector3::new(nx / len, ny / len, nz / len);
    }
    let m = nx.abs().max(ny.abs()).max(nz.abs());
    if m <= 1e-12 || !m.is_finite() {
        return Vector3::UNIT_Z;
    }
    let (sx, sy, sz) = (nx / m, ny / m, nz / m);
    let slen = (sx * sx + sy * sy + sz * sz).sqrt();
    if !slen.is_finite() || slen == 0.0 {
        return Vector3::UNIT_Z;
    }
    Vector3::new(sx / slen, sy / slen, sz / slen)
}

/// Unit-normalized Z component of an OCS extrusion normal (`+1.0` fallback for degenerate normals).
#[inline]
pub fn normalized_ocs_z(normal: Vector3) -> f64 {
    normalize_ocs_normal(normal).z
}

/// Whether `normal` normalizes to the standard `+Z` OCS direction `(0, 0, +1)` within `1e-12`.
#[inline]
pub fn is_ocs_normal_standard_z(normal: Vector3) -> bool {
    let n = normalize_ocs_normal(normal);
    n.x.abs() < 1e-12 && n.y.abs() < 1e-12 && n.z > 0.0
}

/// `deg` wrapped into the half-open turn `[0, 360)`.
///
/// `f64::rem_euclid` alone can round a tiny negative angle up to exactly `360.0`
/// (`(-1e-17_f64).to_degrees().rem_euclid(360.0) == 360.0`, or the -Z mirror
/// `180.0 - 180.00000000000003`), and keeps the sign of `-0.0`; both are the
/// plan-view angle 0 and fold to `+0.0` here. Every other value, NaN included,
/// is left as `rem_euclid` gives it, so callers can still reject a non-finite
/// angle. Shared by every exported `rotation_deg` (block defs, decompile, MTEXT)
/// so they report one range.
#[inline]
pub fn wrap_deg(deg: f64) -> f64 {
    let m = deg.rem_euclid(360.0);
    if m == 360.0 || m == 0.0 {
        0.0
    } else {
        m
    }
}

/// Map a point `(x, y, elevation)` from entity OCS (`normal`) directly into WCS 2D `(wx, wy)`.
#[inline]
pub fn ocs_to_wcs_2d(normal: Vector3, x: f64, y: f64, elevation: f64) -> (f64, f64) {
    let p = Mat4::from_ocs_arbitrary_axis(normal).transform_point(Vector3::new(x, y, elevation));
    (p.x, p.y)
}

/// 3D-to-2D orthographic projection camera for non-top-view 3D viewports.
#[derive(Debug, Clone, Copy)]
pub struct OrthoCamera3D {
    pub right: [f64; 3],
    pub up: [f64; 3],
    pub view_dir: [f64; 3],
    pub is_top_down: bool,
}

impl OrthoCamera3D {
    /// Linear rows of the composed block transform. Translation is added after projection.
    pub fn from_linear_transform(world: &Mat4) -> Self {
        let m = &world.0;
        Self {
            right: [m[0], m[1], m[2]],
            up: [m[4], m[5], m[6]],
            view_dir: [m[8], m[9], m[10]],
            is_top_down: false,
        }
    }

    /// Canonical XY top-down camera (`+Z` view direction).
    pub fn top_down() -> Self {
        Self {
            right: [1.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
            view_dir: [0.0, 0.0, 1.0],
            is_top_down: true,
        }
    }

    /// Build an orthographic camera from a PaperSpace `Viewport`'s `view_direction`
    /// using the canonical [`Mat4::from_ocs_arbitrary_axis`] DCS basis.
    ///
    /// Note: `vp.twist_angle` is applied in the 2D paper-space transform matrix, so it is
    /// intentionally not baked into `right`/`up` here to avoid double rotation.
    pub fn from_viewport(vp: &Viewport) -> Self {
        let dir = vp.view_direction;
        if !dir.x.is_finite() || !dir.y.is_finite() || !dir.z.is_finite() {
            return Self::top_down();
        }
        let len_sq = dir.length_squared();
        if !len_sq.is_finite() || len_sq <= 1e-18 {
            return Self::top_down();
        }
        let d = normalize_ocs_normal(dir);
        if d.x.abs() < 1e-6 && d.y.abs() < 1e-6 && d.z > 0.999_999 {
            return Self::top_down();
        }

        let basis = Mat4::from_ocs_arbitrary_axis(d);
        Self {
            right: [basis.0[0], basis.0[4], basis.0[8]],
            up: [basis.0[1], basis.0[5], basis.0[9]],
            view_dir: [d.x, d.y, d.z],
            is_top_down: false,
        }
    }

    /// Orthographically project a 3D world point `(x, y, z)` onto the 2D view plane.
    #[inline]
    pub fn project(&self, x: f64, y: f64, z: f64) -> (f64, f64) {
        if self.is_top_down {
            return (x, y);
        }
        (
            x * self.right[0] + y * self.right[1] + z * self.right[2],
            x * self.up[0] + y * self.up[1] + z * self.up[2],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::FRAC_PI_2;

    #[test]
    fn wrap_deg_reports_one_half_open_turn_with_a_positive_zero() {
        // `rem_euclid` alone gives exactly 360.0 or -0.0 for these; all are plan-view 0.
        assert_eq!((-1e-17_f64).to_degrees().rem_euclid(360.0), 360.0);
        assert!((-0.0_f64).rem_euclid(360.0).is_sign_negative());
        for v in [
            (-1e-17_f64).to_degrees(), -1e-14, -1e-300, -f64::MIN_POSITIVE, -0.0, 0.0, 360.0,
            -360.0, 720.0, 180.0 - 180.00000000000003,
        ] {
            assert_eq!(wrap_deg(v).to_bits(), 0f64.to_bits(), "{v}");
        }
        // Ordinary angles and the largest value below a full turn pass through unchanged.
        for (v, want) in [(30.0, 30.0), (-90.0, 270.0), (725.0, 5.0), (359.5, 359.5), (-5.684341886080802e-14, 359.99999999999994)] {
            assert_eq!(wrap_deg(v), want, "{v}");
        }
        // A non-finite angle stays non-finite so callers can still reject it.
        assert!(wrap_deg(f64::NAN).is_nan() && wrap_deg(f64::INFINITY).is_nan());
    }

    #[test]
    fn clip_conic_across_zero_tangent_and_shear() {
        let mut arc = ProjectedArc {
            center: (0., 0.), u: (10., 0.), v: (0., 5.),
            start: -0.25, sweep: 0.5,
        };
        assert!(arc.intervals_in_rect([10., -1., 11., 1.]).is_empty());
        let visible = arc.intervals_in_rect([9., -1., 12., 1.]);
        assert_eq!(visible.len(), 1);
        assert!((visible[0].1 - 2. * 0.2f64.asin()).abs() < 1e-14);
        arc.start = 0.;
        arc.sweep = std::f64::consts::TAU;
        arc.v.0 = 3.;
        let cuts = arc.intervals_in_rect([-20., -1., 20., 1.]);
        assert_eq!(cuts.len(), 3);
        assert!((cuts.iter().map(|p| p.1).sum::<f64>() - 4. * 0.2f64.asin()).abs() < 1e-14);
        let thin = arc.intervals_in_rect([9., 0., 11., 1e-8]);
        assert!((thin[0].1 - 2e-9).abs() < 1e-15);
    }

    #[test]
    fn test_arbitrary_axis_standard_and_flipped_normals() {
        let id = Mat4::from_ocs_arbitrary_axis(Vector3::UNIT_Z);
        assert_eq!(id, Mat4::IDENTITY);

        let flip = Mat4::from_ocs_arbitrary_axis(Vector3::new(0.0, 0.0, -1.0));
        let p = flip.transform_point(Vector3::new(10.0, 20.0, 5.0));
        assert!((p.x - (-10.0)).abs() < 1e-12);
        assert!((p.y - 20.0).abs() < 1e-12);
        assert!((p.z - (-5.0)).abs() < 1e-12);

        // Tilted normal (1, 0, 0): Ax = Wz x (1,0,0) = (0,1,0), Ay = (1,0,0) x (0,1,0) = (0,0,1)
        let m_x = Mat4::from_ocs_arbitrary_axis(Vector3::UNIT_X);
        let q = m_x.transform_point(Vector3::new(3.0, 4.0, 5.0));
        assert!((q.x - 5.0).abs() < 1e-12);
        assert!((q.y - 3.0).abs() < 1e-12);
        assert!((q.z - 4.0).abs() < 1e-12);

        // Non-unit negative-Z extrusions must all mirror identically (#28)
        for nz in [-0.1, -1.0, -2.0, -1e-6, -1e6] {
            let m = Mat4::from_ocs_arbitrary_axis(Vector3::new(0.0, 0.0, nz));
            assert_eq!(m, flip, "nz={nz} must match unit -Z OCS basis");
            let mut ins = Insert::new("BLK", Vector3::new(2.0, 3.0, 0.0));
            ins.normal = Vector3::new(0.0, 0.0, nz);
            let mc = Mat4::from_insert_cell(&ins, Vector3::ZERO, 0, 0, None);
            let (wx, wy) = mc.apply_xy(0.0, 0.0);
            assert!((wx - (-2.0)).abs() < 1e-12 && (wy - 3.0).abs() < 1e-12, "nz={nz}");
        }

        // Non-unit tilted normal must depend only on direction, never magnitude
        let t1 = Mat4::from_ocs_arbitrary_axis(Vector3::new(0.01, 0.0, -0.1));
        let t2 = Mat4::from_ocs_arbitrary_axis(Vector3::new(0.2, 0.0, -2.0));
        for k in 0..16 {
            assert!((t1.0[k] - t2.0[k]).abs() < 1e-12);
        }

        // Degenerate zero or non-finite normals safely fall back to +Z without NaN
        for deg in [
            Vector3::ZERO,
            Vector3::new(0.0, 0.0, -1e-15),
            Vector3::new(f64::NAN, 0.0, -1.0),
            Vector3::new(0.0, f64::INFINITY, -1.0),
        ] {
            assert_eq!(Mat4::from_ocs_arbitrary_axis(deg), Mat4::IDENTITY);
        }
    }

    /// #1371: `T_cell(r, c)` is exactly `M_local(r, c) * M_local(0, 0)^-1` for any rotation,
    /// mirror/scale, base point, XREF `$INSBASE` and OCS normal, and `IDENTITY` for cell (0, 0).
    #[test]
    fn test_minsert_cell_offset_matches_cell_matrix_delta() {
        let normals = [
            Vector3::new(0.0, 0.0, 1.0),
            Vector3::new(0.0, 0.0, -1.0),
            Vector3::new(0.3, -0.4, 0.866),
        ];
        for normal in normals {
            let mut ins = Insert::new("GRID", Vector3::new(100.0, -50.0, 7.0));
            ins.normal = normal;
            ins.rotation = 0.7;
            ins.set_x_scale(-2.5);
            ins.set_y_scale(0.4);
            ins.set_z_scale(3.0);
            ins.row_count = 4;
            ins.column_count = 5;
            ins.row_spacing = -12.0;
            ins.column_spacing = 30.0;
            let base = Vector3::new(11.0, -3.0, 2.0);
            let insbase = Some(Vector3::new(-4.0, 9.0, 0.5));
            assert_eq!(Mat4::minsert_cell_offset(&ins, 0, 0), Mat4::IDENTITY);
            let first = Mat4::from_insert_cell(&ins, base, 0, 0, insbase);
            assert_eq!(first.minsert_cell_attrib_matrix(&ins, 0, 0), first);
            for (r, c) in [(0u16, 1u16), (3, 0), (3, 4), (2, 3)] {
                let cell = Mat4::from_insert_cell(&ins, base, r, c, insbase);
                let moved = Mat4::minsert_cell_offset(&ins, r, c).mul(&first);
                for k in 0..16 {
                    assert!(
                        (cell.0[k] - moved.0[k]).abs() < 1e-9,
                        "normal={normal:?} cell=({r},{c}) k={k}: {} != {}",
                        cell.0[k],
                        moved.0[k]
                    );
                }
                let t = Mat4::minsert_cell_offset(&ins, r, c);
                let (s, co) = ins.rotation.sin_cos();
                let (ox, oy) = (f64::from(c) * 30.0, f64::from(r) * -12.0);
                assert!(
                    (t.0[3].hypot(t.0[7]).hypot(t.0[11]) - ox.hypot(oy)).abs() < 1e-9,
                    "offset length is the unscaled spacing distance"
                );
                if normal.z == 1.0 {
                    assert!((t.0[3] - (co * ox - s * oy)).abs() < 1e-12);
                    assert!((t.0[7] - (s * ox + co * oy)).abs() < 1e-12);
                }
            }
        }
    }

    #[test]
    fn test_insert_cell_base_point_and_xref_insbase() {
        let mut ins = Insert::new("XBASE", Vector3::new(100.0, 200.0, 0.0));
        ins.rotation = FRAC_PI_2;
        ins.set_x_scale(2.0);
        ins.set_y_scale(3.0);
        let m = Mat4::from_insert_cell(
            &ins,
            Vector3::new(10.0, 20.0, 0.0),
            0,
            0,
            Some(Vector3::new(5000.0, 3000.0, 0.0)),
        );
        // Point at (base_point + insbase) must land exactly on insert_point (100, 200)
        let p0 = m.apply_xy(5010.0, 3020.0);
        assert!((p0.0 - 100.0).abs() < 1e-9);
        assert!((p0.1 - 200.0).abs() < 1e-9);
        // Point displaced by (+1, 0) in local block -> scaled (+2, 0) -> rotated 90 deg -> (0, +2)
        let p1 = m.apply_xy(5011.0, 3020.0);
        assert!((p1.0 - 100.0).abs() < 1e-9);
        assert!((p1.1 - 202.0).abs() < 1e-9);
    }

    #[test]
    fn test_positive_sweep_full_circle_and_zero_span_boundaries() {
        use std::f64::consts::TAU;
        // Zero-span degenerate arcs must return None
        assert_eq!(positive_sweep(0.0, 0.0), None);
        assert_eq!(positive_sweep(45_f64.to_radians(), 45_f64.to_radians()), None);

        // Full-circle 360-degree arcs across ULP boundaries (e.g. 20..380 has +1 ULP > TAU)
        for (s_deg, e_deg) in [
            (0.0_f64, 360.0_f64),
            (20.0, 380.0),
            (380.0, 20.0),
            (-180.0, 180.0),
            (1000.0, 1360.0),
            (0.0, 720.0),
        ] {
            let sw = positive_sweep(s_deg.to_radians(), e_deg.to_radians());
            assert_eq!(sw, Some(TAU), "({s_deg}, {e_deg}) must snap cleanly to full TAU");
        }

        // Genuinely tiny non-zero sweeps and open almost-full sweeps remain open (< TAU)
        let tiny = positive_sweep(0.0, 1e-12).unwrap();
        assert!((tiny - 1e-12).abs() < 1e-20);
        let almost_full = positive_sweep(0.0, 359.999_f64.to_radians()).unwrap();
        assert!(almost_full < TAU - 1e-6);
    }
}
