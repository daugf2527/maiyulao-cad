//! Canonical SE(3) / Aff(3) 4x4 homogeneous transform chain and single DAG entity walker.
//!
//! Strictly implements:
//! - Autodesk DXF Reference *Arbitrary Axis Algorithm* (`Mat4::from_ocs_arbitrary_axis`)
//! - Autodesk DXF Reference *Block Reference Transformation*:
//!   `M_child(r, c) = M_parent * M_OCS(N_ins) * T(P_ins) * R_z(theta_ins) * T(c * d_col, r * d_row, 0) * S(sx, sy, sz) * T(-(B_base + B_xref_insbase))`
//! - Attribute entity parent-OCS transform: `M_att = M_parent * M_OCS(N_att)` (while constant `ATTDEF`
//!   definitions live in block-local space and receive `M_child * M_OCS(N_attdef)`).

use std::collections::HashMap;

use acadrust::entities::Insert;
use acadrust::types::Vector3;
use acadrust::{CadDocument, EntityType};

use crate::expander::{as_insert, check_block_expand, BlockExpandGuard, LayerState};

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
    /// When `|Nx| < 1/64 && |Ny| < 1/64`, `Ax = normalize(Wy x N)`, else `Ax = normalize(Wz x N)`,
    /// and `Ay = normalize(N x Ax)`.
    #[inline]
    pub fn from_ocs_arbitrary_axis(normal: Vector3) -> Self {
        let nx = normal.x;
        let ny = normal.y;
        let nz = normal.z;
        if nx.abs() < 1e-12 && ny.abs() < 1e-12 {
            if nz < -0.5 {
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
        let len_sq = nx * nx + ny * ny + nz * nz;
        if !len_sq.is_finite() || len_sq <= 1e-24 {
            return Self::IDENTITY;
        }
        let inv = 1.0 / len_sq.sqrt();
        let (azx, azy, azz) = (nx * inv, ny * inv, nz * inv);
        const THRESH: f64 = 1.0 / 64.0;
        let (ax0, ay0, az0) = if azx.abs() < THRESH && azy.abs() < THRESH {
            // Wy (0, 1, 0) x N = (azz, 0, -azx)
            (azz, 0.0, -azx)
        } else {
            // Wz (0, 0, 1) x N = (-azy, azx, 0)
            (-azy, azx, 0.0)
        };
        let alen = (ax0 * ax0 + ay0 * ay0 + az0 * az0).sqrt();
        if !alen.is_finite() || alen <= 1e-15 {
            return Self::IDENTITY;
        }
        let (axx, axy, axz) = (ax0 / alen, ay0 / alen, az0 / alen);
        // Ay = N x Ax
        let ay0x = azy * axz - azz * axy;
        let ay0y = azz * axx - azx * axz;
        let ay0z = azx * axy - azy * axx;
        let aylen = (ay0x * ay0x + ay0y * ay0y + ay0z * ay0z).sqrt();
        let (ayx, ayy, ayz) = if aylen.is_finite() && aylen > 1e-15 {
            (ay0x / aylen, ay0y / aylen, ay0z / aylen)
        } else {
            (0.0, 1.0, 0.0)
        };
        Self([
            axx, ayx, azx, 0.0, //
            axy, ayy, azy, 0.0, //
            axz, ayz, azz, 0.0, //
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
        let m_ocs = Self::from_ocs_arbitrary_axis(ins.normal);
        let t_ins = Self::translation(ins.insert_point.x, ins.insert_point.y, ins.insert_point.z);
        let r_ins = Self::rotation_z(ins.rotation);
        let t_grid = Self::translation(
            (col_idx as f64) * ins.column_spacing,
            (row_idx as f64) * ins.row_spacing,
            0.0,
        );
        let s_ins = Self::scale(ins.x_scale(), ins.y_scale(), ins.z_scale());
        let xb = xref_insbase.unwrap_or(Vector3::ZERO);
        let t_base = Self::translation(
            -(block_base_point.x + xb.x),
            -(block_base_point.y + xb.y),
            -(block_base_point.z + xb.z),
        );
        m_ocs
            .mul(&t_ins)
            .mul(&r_ins)
            .mul(&t_grid)
            .mul(&s_ins)
            .mul(&t_base)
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
        let r = radius.abs();
        if !r.is_finite() {
            return None;
        }
        let m_tot = self.mul(&Self::from_ocs_arbitrary_axis(normal));
        let c = m_tot.transform_point(ocs_center);
        let u = m_tot.transform_vector(Vector3::new(r, 0.0, 0.0));
        let v = m_tot.transform_vector(Vector3::new(0.0, r, 0.0));
        let hx = u.x.hypot(v.x);
        let hy = u.y.hypot(v.y);
        let b = (c.x - hx, c.y - hy, c.x + hx, c.y + hy);
        if b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite() {
            Some(b)
        } else {
            None
        }
    }

    /// Exact analytic XY bounding box of an OCS circular arc `(center, radius, start, end, normal)`
    /// mapped by `self` (endpoints + exact stationary angles `atan2(v_x, u_x)` and `atan2(v_y, u_y)`).
    pub fn transform_arc_bbox_xy(
        &self,
        ocs_center: Vector3,
        radius: f64,
        start_angle: f64,
        end_angle: f64,
        normal: Vector3,
    ) -> Option<(f64, f64, f64, f64)> {
        use std::f64::consts::{PI, TAU};
        let r = radius.abs();
        if !r.is_finite() || !start_angle.is_finite() || !end_angle.is_finite() {
            return None;
        }
        let mut sweep = (end_angle - start_angle).rem_euclid(TAU);
        if sweep < 1e-9 {
            return self.transform_circle_bbox_xy(ocs_center, r, normal);
        }
        if sweep > TAU - 1e-9 {
            return self.transform_circle_bbox_xy(ocs_center, r, normal);
        }
        let m_tot = self.mul(&Self::from_ocs_arbitrary_axis(normal));
        let c = m_tot.transform_point(ocs_center);
        let u = m_tot.transform_vector(Vector3::new(r, 0.0, 0.0));
        let v = m_tot.transform_vector(Vector3::new(0.0, r, 0.0));

        let mut xmin = f64::INFINITY;
        let mut ymin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        let mut eval = |ang: f64| {
            let (s, co) = ang.sin_cos();
            let px = c.x + u.x * co + v.x * s;
            let py = c.y + u.y * co + v.y * s;
            if px.is_finite() && py.is_finite() {
                xmin = xmin.min(px);
                ymin = ymin.min(py);
                xmax = xmax.max(px);
                ymax = ymax.max(py);
            }
        };
        eval(start_angle);
        eval(start_angle + sweep);
        let tx = v.x.atan2(u.x);
        let ty = v.y.atan2(u.y);
        for base_ang in [tx, tx + PI, ty, ty + PI] {
            let delta = (base_ang - start_angle).rem_euclid(TAU);
            if delta > 0.0 && delta < sweep {
                eval(start_angle + delta);
            }
        }
        sweep = sweep.max(0.0);
        let _ = sweep;
        if xmin.is_finite() && ymin.is_finite() && xmax.is_finite() && ymax.is_finite() {
            Some((xmin, ymin, xmax, ymax))
        } else {
            None
        }
    }

    /// Exact analytic XY bounding box of a 3D `ELLIPSE` mapped by `self`.
    pub fn transform_ellipse_bbox_xy(
        &self,
        center: Vector3,
        major_axis: Vector3,
        radius_ratio: f64,
        normal: Vector3,
        start_param: f64,
        end_param: f64,
    ) -> Option<(f64, f64, f64, f64)> {
        use std::f64::consts::{PI, TAU};
        let n_len = (normal.x * normal.x + normal.y * normal.y + normal.z * normal.z).sqrt();
        let n = if n_len > 1e-12 {
            Vector3::new(normal.x / n_len, normal.y / n_len, normal.z / n_len)
        } else {
            Vector3::new(0.0, 0.0, 1.0)
        };
        let minor_axis = Vector3::new(
            (n.y * major_axis.z - n.z * major_axis.y) * radius_ratio,
            (n.z * major_axis.x - n.x * major_axis.z) * radius_ratio,
            (n.x * major_axis.y - n.y * major_axis.x) * radius_ratio,
        );
        let c = self.transform_point(center);
        let u = self.transform_vector(major_axis);
        let v = self.transform_vector(minor_axis);
        let raw_span = (end_param - start_param).abs();
        if raw_span < 1e-9 || (raw_span - TAU).abs() < 1e-6 || raw_span >= TAU {
            let hx = u.x.hypot(v.x);
            let hy = u.y.hypot(v.y);
            let b = (c.x - hx, c.y - hy, c.x + hx, c.y + hy);
            return (b.0.is_finite() && b.1.is_finite() && b.2.is_finite() && b.3.is_finite())
                .then_some(b);
        }
        let sweep = (end_param - start_param).rem_euclid(TAU);
        let mut xmin = f64::INFINITY;
        let mut ymin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        let mut eval = |ang: f64| {
            let (s, co) = ang.sin_cos();
            let px = c.x + u.x * co + v.x * s;
            let py = c.y + u.y * co + v.y * s;
            if px.is_finite() && py.is_finite() {
                xmin = xmin.min(px);
                ymin = ymin.min(py);
                xmax = xmax.max(px);
                ymax = ymax.max(py);
            }
        };
        eval(start_param);
        eval(start_param + sweep);
        let tx = v.x.atan2(u.x);
        let ty = v.y.atan2(u.y);
        for base_ang in [tx, tx + PI, ty, ty + PI] {
            let delta = (base_ang - start_param).rem_euclid(TAU);
            if delta > 0.0 && delta < sweep {
                eval(start_param + delta);
            }
        }
        (xmin.is_finite() && ymin.is_finite() && xmax.is_finite() && ymax.is_finite())
            .then_some((xmin, ymin, xmax, ymax))
    }
}

/// Map a point `(x, y, elevation)` from entity OCS (`normal`) directly into WCS 2D `(wx, wy)`.
#[inline]
pub fn ocs_to_wcs_2d(normal: Vector3, x: f64, y: f64, elevation: f64) -> (f64, f64) {
    let p = Mat4::from_ocs_arbitrary_axis(normal).transform_point(Vector3::new(x, y, elevation));
    (p.x, p.y)
}

/// Options controlling the single canonical DAG block/XREF traversal.
#[derive(Clone, Copy, Debug)]
pub struct DagWalkOpts {
    pub max_depth: usize,
    pub max_entities: usize,
    pub max_minsert_dim: u16,
}

impl Default for DagWalkOpts {
    fn default() -> Self {
        Self {
            max_depth: 12,
            max_entities: 200_000,
            max_minsert_dim: 64,
        }
    }
}

/// Single authoritative DAG walker over entities and nested `INSERT` / `MINSERT` blocks using `Mat4`.
///
/// Handles layer `"0"` inheritance, visibility filtering, block cycle guards, `BlockRecord.base_point`,
/// 3D OCS normals via Arbitrary Axis Algorithm, and `MINSERT` grids in one place.
pub fn walk_entity_dag_with_mat4<'a, F>(
    doc: &'a CadDocument,
    ents: &[&'a EntityType],
    layer_states: &HashMap<String, LayerState>,
    root_mat: Mat4,
    opts: DagWalkOpts,
    visitor: &mut F,
) where
    F: FnMut(&'a CadDocument, &'a EntityType, &Mat4, &str, usize),
{
    fn rec<'a, F>(
        doc: &'a CadDocument,
        e: &'a EntityType,
        layer_states: &HashMap<String, LayerState>,
        mat: Mat4,
        parent_layer: &str,
        depth: usize,
        opts: DagWalkOpts,
        stack: &mut Vec<String>,
        seen: &mut usize,
        visitor: &mut F,
    ) where
        F: FnMut(&'a CadDocument, &'a EntityType, &Mat4, &str, usize),
    {
        if depth > opts.max_depth || *seen >= opts.max_entities {
            return;
        }
        let raw_ly = e.common().layer.as_str();
        let eff_ly = if depth > 0 && (raw_ly.is_empty() || raw_ly == "0") && !parent_layer.is_empty()
        {
            parent_layer
        } else {
            raw_ly
        };
        if e.common().invisible
            || !layer_states
                .get(&eff_ly.to_ascii_lowercase())
                .map(|ls| ls.visible)
                .unwrap_or(true)
        {
            return;
        }
        *seen += 1;
        visitor(doc, e, &mat, eff_ly, depth);

        if let Some(ins) = as_insert(e) {
            if depth < opts.max_depth
                && check_block_expand(depth, &ins.block_name, stack) == BlockExpandGuard::Allow
            {
                if let Some(br) = doc.block_records.get(&ins.block_name) {
                    let rows = ins.row_count.max(1).min(opts.max_minsert_dim);
                    let cols = ins.column_count.max(1).min(opts.max_minsert_dim);
                    stack.push(ins.block_name.clone());
                    for r in 0..rows {
                        for c in 0..cols {
                            if *seen >= opts.max_entities {
                                break;
                            }
                            let child_mat =
                                mat.child_insert_matrix(ins, br.base_point, r, c, None);
                            for &bh in &br.entity_handles {
                                if *seen >= opts.max_entities {
                                    break;
                                }
                                if let Some(be) = doc.get_entity(bh) {
                                    rec(
                                        doc,
                                        be,
                                        layer_states,
                                        child_mat,
                                        eff_ly,
                                        depth + 1,
                                        opts,
                                        stack,
                                        seen,
                                        visitor,
                                    );
                                }
                            }
                        }
                    }
                    stack.pop();
                }
            }
        }
    }

    let mut stack: Vec<String> = Vec::with_capacity(opts.max_depth + 2);
    let mut seen = 0usize;
    for &e in ents {
        if seen >= opts.max_entities {
            break;
        }
        rec(
            doc,
            e,
            layer_states,
            root_mat,
            "",
            0,
            opts,
            &mut stack,
            &mut seen,
            visitor,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::FRAC_PI_2;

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
}
