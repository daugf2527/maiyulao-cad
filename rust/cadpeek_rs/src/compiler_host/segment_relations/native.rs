//! Segment relations use source spans rather than display tessellation.
use super::{FlatSegment, HashSet, NormalizedScene};
use crate::scene_ir::PolyCurveSeg;

#[derive(Debug, Clone)]
pub(super) struct End {
    pub point: [f64; 2],
    pub direction: [f64; 2],
}

#[derive(Debug, Clone)]
pub(super) struct Cap {
    pub line_index: Option<usize>,
    /// Index of the cap's own arc among the unclipped arc strands.
    pub arc_index: Option<usize>,
    pub layer: String,
    pub ends: [End; 2],
    pub len: f64,
}

impl Cap {
    pub(super) fn line(index: usize, source: &FlatSegment, visible: &super::SegVec) -> Self {
        let dx = source.x2 - source.x1;
        let dy = source.y2 - source.y1;
        let direction = [dx / visible.src_len, dy / visible.src_len];
        Self {
            line_index: Some(index),
            arc_index: None,
            layer: visible.layer.clone(),
            ends: [
                End {
                    point: [source.x1, source.y1],
                    direction,
                },
                End {
                    point: [source.x2, source.y2],
                    direction,
                },
            ],
            len: visible.len,
        }
    }
}

/// Keep the public flat-segment audit unchanged. Native straight spans become flat
/// segments; native arcs go to `on_arc` with their exact geometry.
pub(super) fn extract(
    scene: &NormalizedScene,
    layers: &HashSet<String>,
    mut on_arc: impl FnMut(&str, PolyCurveSeg),
) -> Vec<FlatSegment> {
    let mut lines = Vec::new();
    for e in &scene.entities {
        if !layers.is_empty() && !layers.contains(&e.layer.to_ascii_lowercase()) {
            continue;
        }
        if e.etype.eq_ignore_ascii_case("ARC") {
            if let Some(arc) = e.projected_arc.as_deref() {
                on_arc(&e.layer, PolyCurveSeg::Arc(*arc));
            }
            continue;
        }
        if let Some(parts) = e.curve_segments.as_deref() {
            if matches!(
                e.etype.to_ascii_uppercase().as_str(),
                "LWPOLYLINE" | "POLYLINE" | "POLYLINE2D"
            ) {
                for &part in parts {
                    match part {
                        PolyCurveSeg::Line(a, b) => lines.extend(FlatSegment::from_points(e, a, b)),
                        _ => on_arc(&e.layer, part),
                    }
                }
                continue;
            }
        }
        super::super::geometry_audit::append_flat_segments(e, &mut lines);
    }
    lines
}

impl Cap {
    /// A short native arc: its two real ends with the local tangent. A window cut cannot
    /// create a new connection, so the ends are those of the unclipped arc.
    pub(super) fn arc(index: usize, layer: &str, part: PolyCurveSeg, len: f64) -> Option<Self> {
        let (arc, ends) = match part {
            PolyCurveSeg::Arc(arc) => (arc, None),
            PolyCurveSeg::Shallow(arc, ends) => (arc, Some(ends)),
            PolyCurveSeg::Line(..) => return None,
        };
        let endpoint = |i: usize, t: f64| {
            let (sin, cos) = t.sin_cos();
            let dx = arc.v.0 * cos - arc.u.0 * sin;
            let dy = arc.v.1 * cos - arc.u.1 * sin;
            let length = dx.hypot(dy);
            let point = ends.map_or_else(|| arc.point(t).into(), |points| points[i]);
            let direction = if length > 0. {
                [dx / length, dy / length]
            } else {
                [0., 0.]
            };
            End { point, direction }
        };
        Some(Self {
            line_index: None,
            arc_index: Some(index),
            layer: layer.to_owned(),
            ends: [endpoint(0, arc.start), endpoint(1, arc.start + arc.sweep)],
            len,
        })
    }
}
