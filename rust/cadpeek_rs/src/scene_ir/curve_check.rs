//! Associate a two-curve candidate with the actual source chords of a face.
use super::{ClosedLoopRow, LoopOrigins, NormalizedScene};
use crate::curves::ArcLens;

#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum BoundaryCheck {
    Unverified {
        reason: &'static str,
    },
    TwoCrossings {
        arc_source_ref: String,
        spline_source_ref: String,
        spline_span: usize,
        spline_chords: usize,
        hits_scene_xy: [crate::curves::ArcCrossing; 2],
        max_vertex_residual_scene: f64,
        scaled_area_before_union: f64,
    },
}

struct Boundary {
    lens: ArcLens,
    arc: usize,
    spline: usize,
    span: usize,
    chords: usize,
    residual: f64,
}

impl ClosedLoopRow {
    pub(super) fn boundary_check(
        &self,
        scene: &NormalizedScene,
        factor: f64,
    ) -> Option<Box<BoundaryCheck>> {
        let result =
            self.origins
                .check_boundary(scene, self.vertices.len(), Some(&self.vertices))?;
        let report = result.and_then(|checked| {
            let source = |row| LoopOrigins::source_ref(scene, row).ok_or("unresolved_source_ref");
            let area = checked.lens.area * factor * factor;
            if !area.is_finite() || area <= 0. {
                return Err("invalid_scaled_area");
            }
            Ok(BoundaryCheck::TwoCrossings {
                arc_source_ref: source(checked.arc)?,
                spline_source_ref: source(checked.spline)?,
                spline_span: checked.span,
                spline_chords: checked.chords,
                hits_scene_xy: checked.lens.hits,
                max_vertex_residual_scene: checked.residual,
                scaled_area_before_union: area,
            })
        });
        Some(Box::new(report.unwrap_or_else(|reason| {
            BoundaryCheck::Unverified { reason }
        })))
    }
}

// Fractions must meet exactly on the same chord or traverse an adjacent
// sample boundary in the same direction. Never bridge missing samples.
pub(super) fn continues(prev: super::EdgeSource, next: super::EdgeSource) -> bool {
    let forward = prev.interval[1] > prev.interval[0];
    if prev.chord[0] != next.chord[0] || forward != (next.interval[1] > next.interval[0]) {
        return false;
    }
    if prev.chord == next.chord {
        return prev.interval[1] == next.interval[0];
    }
    if forward {
        prev.chord[1].checked_add(1) == Some(next.chord[1])
            && prev.interval[1] == 1.
            && next.interval[0] == 0.
    } else {
        next.chord[1].checked_add(1) == Some(prev.chord[1])
            && prev.interval[1] == 0.
            && next.interval[0] == 1.
    }
}

impl ClosedLoopRow {
    pub fn check_arc_spline(
        &self,
        scene: &NormalizedScene,
    ) -> Option<Result<ArcLens, &'static str>> {
        // The layer probe inventories each span separately for multi-chord
        // inputs. Its versioned format only accepts single-chord pairs.
        let result = self.origins.check_arc_spline(scene, self.vertices.len())?;
        if result.is_ok() || matches!(result, Err("multiple_spline_spans")) {
            let mut chords = self.origins.edges.iter().filter_map(|(_, s)| {
                scene.entities[s.chord[0]]
                    .spline_map
                    .as_ref()
                    .map(|_| s.chord)
            });
            if let Some(first) = chords.next() {
                if chords.any(|c| c != first) {
                    return Some(Err("multiple_spline_chords"));
                }
            }
        }
        Some(result)
    }
}

impl LoopOrigins {
    pub(super) fn check_arc_spline(
        &self,
        scene: &NormalizedScene,
        vertices: usize,
    ) -> Option<Result<ArcLens, &'static str>> {
        self.check_boundary(scene, vertices, None)
            .map(|r| r.map(|b| b.lens))
    }

    fn check_boundary(
        &self,
        scene: &NormalizedScene,
        vertices: usize,
        points: Option<&[[f64; 2]]>,
    ) -> Option<Result<Boundary, &'static str>> {
        let edges = &self.edges;
        let mut spline = None;
        let mut spline_count = 0;
        let mut arc_row = None;
        let mut disconnected = false;
        let mut spline_row = None;
        let mut multiple_curves = false;
        for (k, (_, source)) in edges.iter().enumerate() {
            let row = source.chord[0];
            let e = scene.entities.get(row)?;
            if e.spline_map.is_some() {
                multiple_curves |= spline_row.replace(row).is_some_and(|old| old != row);
                spline_count += 1;
                let prev = edges[(k + edges.len() - 1) % edges.len()].1;
                if prev.chord[0] != source.chord[0] {
                    disconnected |= spline.replace(k).is_some();
                } else {
                    disconnected |= !continues(prev, *source);
                }
            } else if e.projected_arc.is_some() {
                if arc_row.replace(row).is_some_and(|old| old != row) {
                    multiple_curves = true;
                }
            } else {
                return None;
            }
        }
        spline_row?;
        let arc_row = arc_row?;
        let arc_entity = scene.entities.get(arc_row)?;
        let arc = arc_entity.projected_arc.as_deref()?;
        if !self.duplicates.is_empty() {
            return Some(Err("merged_contours"));
        }
        if edges.len() > vertices {
            return Some(Err("multiple_contributors"));
        }
        if edges.len() != vertices || edges.iter().enumerate().any(|(i, (e, _))| i != *e) {
            return Some(Err("edge_order"));
        }
        if multiple_curves {
            return Some(Err("multiple_curves"));
        }
        if disconnected {
            return Some(Err("spline_order"));
        }
        let k = spline?;
        let source = edges[k].1;
        let [row, chord] = source.chord;
        let result = (|| {
            let map = scene.entities[row]
                .spline_map
                .as_deref()
                .ok_or("missing_spline_map")?;
            let range = map
                .interval(chord, [0., 1.])
                .ok_or("missing_spline_interval")?;
            let span = map
                .spans
                .binary_search_by_key(&range.span, |s| s.index)
                .map_err(|_| "missing_spline_span")?;
            let n = edges.len();
            let tail = edges[(k + spline_count - 1) % n].1;
            let end_range = map
                .interval(tail.chord[1], [0., 1.])
                .ok_or("missing_spline_interval")?;
            if range.span != end_range.span {
                return Err("multiple_spline_spans");
            }
            super::polygonize::plane(
                [
                    scene.entities[row].source_z_bounds(),
                    arc_entity.source_z_bounds(),
                ]
                .into_iter(),
            )?;
            let lens = map.spans[span].arc_lens(arc)?;
            let [a, b] = lens.hits;
            let eps = 64. * f64::EPSILON;
            let [first, last] = if source.interval[0] < source.interval[1] {
                [a, b]
            } else {
                [b, a]
            };
            let contains =
                |interval: [f64; 2], t: f64| interval[0] - eps <= t && t <= interval[1] + eps;
            if !contains(range.local, first.local) || !contains(end_range.local, last.local) {
                return Err("outside_spline_chord");
            }
            let segments = arc_entity
                .points
                .len()
                .checked_sub(1)
                .filter(|&n| n > 0)
                .ok_or("missing_arc_interval")?;
            let step = arc.sweep / segments as f64;
            let ascending = (first.angle - last.angle) / step > 0.;
            for i in spline_count..n {
                let part = edges[(k + i) % n].1;
                let j = part.chord[1];
                if j >= segments || (part.interval[1] > part.interval[0]) != ascending {
                    return Err("arc_order");
                }
                if i > spline_count && !continues(edges[(k + i - 1) % n].1, part) {
                    return Err("arc_order");
                }
                let within = |angle: f64| {
                    let t = (angle - arc.start) / step - j as f64;
                    (-eps * segments as f64..=1. + eps * segments as f64).contains(&t)
                };
                if (i == spline_count && !within(last.angle))
                    || (i == n - 1 && !within(first.angle))
                {
                    return Err("outside_arc_chord");
                }
            }
            let mut residual = 0_f64;
            if let Some(points) = points {
                // A chord hit is only a candidate. Check both native parameters
                // and the actual face vertices before reporting a solved pair.
                let radius = arc.u.0.hypot(arc.u.1).max(arc.v.0.hypot(arc.v.1));
                let tol =
                    256. * f64::EPSILON * radius.max(arc.center.0.abs()).max(arc.center.1.abs());
                for (hit, pos, spline_part, arc_part, end) in [
                    (first, k, source, edges[(k + n - 1) % n].1, 0),
                    (
                        last,
                        (k + spline_count) % n,
                        tail,
                        edges[(k + spline_count) % n].1,
                        1,
                    ),
                ] {
                    let t = spline_part
                        .spline_parameters(scene)
                        .ok_or("missing_spline_interval")?;
                    let sub = super::arc_sample_interval(*arc, arc_part.chord[1], segments);
                    let angle = arc_part
                        .arc_parameters(&sub)
                        .ok_or("missing_arc_interval")?[1 - end];
                    if (t.local[end] - hit.local).abs() > eps
                        || (angle - hit.angle).abs() > eps * segments as f64
                    {
                        return Err("unrefined_parameters");
                    }
                    let [x, y] = points[pos];
                    let distance = (x - hit.point[0]).hypot(y - hit.point[1]);
                    if !distance.is_finite() || distance > tol {
                        return Err("displaced_crossing");
                    }
                    residual = residual.max(distance);
                }
            }
            Ok(Boundary {
                lens,
                arc: arc_row,
                spline: row,
                span: range.span,
                chords: chord.abs_diff(tail.chord[1]) + 1,
                residual,
            })
        })();
        Some(result)
    }
}
