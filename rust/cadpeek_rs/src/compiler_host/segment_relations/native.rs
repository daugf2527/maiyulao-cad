//! Segment relations use source spans rather than display tessellation.
use super::{FlatSegment, HashSet, LayerAccum, NormalizedScene, RelationsCfg};
use crate::scene_ir::PolyCurveSeg;

pub(super) struct End {
    pub point: [f64; 2],
    pub direction: [f64; 2],
}

pub(super) struct Cap {
    pub line_index: Option<usize>,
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

/// Keep the public flat-segment audit unchanged. Only native straight spans
/// enter the collinear, parallel and cross-layer line indices.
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

pub(super) fn record_arc(
    layer: &str,
    part: PolyCurveSeg,
    cfg: &RelationsCfg,
    by_layer: &mut super::BTreeMap<String, LayerAccum>,
    caps: &mut Vec<Cap>,
) {
    let (arc, ends) = match part {
        PolyCurveSeg::Arc(arc) => (arc, None),
        PolyCurveSeg::Shallow(arc, ends) => (arc, Some(ends)),
        PolyCurveSeg::Line(..) => return,
    };
    let Some(source) = part.arc_length(None) else {
        return;
    };
    let visible = cfg
        .bbox
        .and_then(|bb| part.arc_length(Some(bb)))
        .unwrap_or(source);
    if !(source.is_finite() && source > 0. && visible.is_finite() && visible > 0.) {
        return;
    }
    let clipped = super::is_clipped(visible, source);
    let len = if clipped { visible } else { source };
    let acc = by_layer.entry(layer.to_owned()).or_default();
    acc.record_span(source, len, clipped, cfg.max_cap_len);
    if source > cfg.max_cap_len {
        // Collinear deduplication only applies to lines.
        acc.unique_count += 1;
        acc.unique_len += len;
        return;
    }
    // Test each original endpoint against real transverse linework using
    // the local tangent. A window cut cannot create a new connection.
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
    caps.push(Cap {
        line_index: None,
        layer: layer.to_owned(),
        ends: [endpoint(0, arc.start), endpoint(1, arc.start + arc.sweep)],
        len,
    });
}
