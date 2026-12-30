//! Reuse the extraction sampler for native curve evidence.
use crate::scene_ir::PolyCurveSeg;
use acadrust::types::Vector3;
use cad_kernel::transform::Mat4;
use serde::Deserialize;
use serde_json::Value;

pub(super) fn arc_points(row: &Value) -> Option<Vec<[f64; 2]>> {
    let native = &row["native_geometry"];
    let matrix = Mat4(<[f64; 16]>::deserialize(&row["placement"]).ok()?);
    let [x, y, z] = <[f64; 3]>::deserialize(&native["center"]).ok()?;
    let [a, b, c] = <[f64; 3]>::deserialize(&native["normal"]).ok()?;
    let [start, end] = <[f64; 2]>::deserialize(&native["angles"]).ok()?;
    let arc = matrix.place_circle(
        Vector3::new(x, y, z), native["radius"].as_f64()?, Vector3::new(a, b, c), start, end,
    )?.xy()?;
    let width = row["wall_sampling_width"].as_f64()?;
    (width > 0.).then(|| sample_projected_arc(&arc, width))
}

pub(super) fn planar_curve(
    row: &Value, vertices: &[[f64; 3]], matrix: Mat4, normal: Vector3, elevation: f64,
) -> Option<Vec<[f64; 2]>> {
    use crate::scene_ir::{build_poly_curve_segments, tessellate_poly_world_with_curvatures, SceneMat2D};
    let closed = row["native_geometry"]["closed"].as_bool()?;
    let plane = cad_kernel::entity_geom::polyline::ocs_plane_matrix(&matrix, normal, elevation)?;
    let mat = SceneMat2D::projected(plane);
    let raw: Vec<_> = vertices.iter().map(|&[x,y,b]| ((x,y),b)).collect();
    if let Some(width) = row.get("wall_sampling_width") {
        let width = width.as_f64()?;
        let parts = build_poly_curve_segments(&raw, closed, &mat)?;
        return (width > 0.).then(|| wall_points(&parts, closed, width));
    }
    (row["scene_sampling"] == true).then(|| {
        tessellate_poly_world_with_curvatures(&raw, closed, Vector3::UNIT_Z, &mat).0
    })
}

pub(crate) fn sample_projected_arc(pa: &cad_kernel::transform::ProjectedArc, w_min: f64) -> Vec<[f64; 2]> {
    let sweep_abs = pa.sweep.abs();
    if !(sweep_abs.is_finite() && sweep_abs > 1e-9) {
        return Vec::new();
    }
    let r = 0.5 * (pa.u.0.hypot(pa.u.1) + pa.v.0.hypot(pa.v.1));
    let max_steps = (r * sweep_abs / w_min.max(1e-6)).floor().max(1.0) as usize;
    let steps = ((sweep_abs / 0.02).ceil() as usize).clamp(1, 320).min(max_steps);
    (0..=steps)
        .map(|k| pa.point(pa.start + pa.sweep * (k as f64 / steps as f64)).into())
        .collect()
}

pub(crate) fn wall_points(csegs: &[PolyCurveSeg], closed: bool, w_min: f64) -> Vec<[f64; 2]> {
    let mut refined = Vec::new();
    for cs in csegs {
        match cs {
            PolyCurveSeg::Line(p0, p1) => {
                if refined.last() != Some(p0) {
                    refined.push(*p0);
                }
                refined.push(*p1);
            }
            PolyCurveSeg::Arc(pa) | PolyCurveSeg::Shallow(pa, _) => {
                let arc_pts = sample_projected_arc(pa, w_min);
                for pt in arc_pts {
                    if refined.last() != Some(&pt) {
                        refined.push(pt);
                    }
                }
            }
        }
    }
    if closed && refined.len() > 2 {
        if let (Some(&first), Some(&last)) = (refined.first(), refined.last()) {
            if (first[0] - last[0]).hypot(first[1] - last[1]) <= 1e-6 {
                refined.pop();
            }
        }
    }
    refined
}
