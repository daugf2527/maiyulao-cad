//! Simple linetypes for wide polylines. Uniform widths use the backend's
//! dashed stroke. Tapers need the gaps cut before the outline is filled.
use super::{LwPolyline, Mat4, RichBuildCtx, StyleId, THIN_WIDTH};
use crate::render::{resolve_linetype_pattern, DashPattern, LinetypeScaleCtx};
use acadrust::Vector3;
use WideDashFallback::{CutBudget, PatternUnresolved};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WideDashFallbacks {
    cut_budget: bool,
    pattern_unresolved: bool,
}

#[derive(Debug)]
pub(super) enum WideDashFallback {
    CutBudget,
    PatternUnresolved,
}

impl WideDashFallbacks {
    pub(super) fn record(&mut self, reason: WideDashFallback) {
        match reason {
            CutBudget => self.cut_budget = true,
            PatternUnresolved => self.pattern_unresolved = true,
        }
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.cut_budget |= other.cut_budget;
        self.pattern_unresolved |= other.pattern_unresolved;
    }

    pub(crate) fn append_reasons(&self, reasons: &mut Vec<String>) {
        if self.cut_budget {
            reasons.push("wide_dash_cut_budget".into());
        }
        if self.pattern_unresolved {
            reasons.push("wide_dash_pattern_unresolved".into());
        }
    }
}

type Vertex = (f64, f64, f64, f64);

/// Width belongs to the outgoing segment, so the final vertex of an open
/// polyline may have no width even when all its segments are identical.
pub(super) fn stroke_width(lp: &LwPolyline, dashed: bool) -> f64 {
    if lp.constant_width.is_finite() && lp.constant_width.abs() > THIN_WIDTH {
        return lp.constant_width.abs();
    }
    if !dashed || !lp.constant_width.is_finite() || lp.vertices.len() < 2 {
        return 0.0;
    }
    let n = lp.vertices.len() - usize::from(!lp.is_closed);
    let width = lp.vertices[0].start_width.abs();
    if width.is_finite()
        && width > THIN_WIDTH
        && lp.vertices[..n]
            .iter()
            .all(|v| v.start_width.abs() == width && v.end_width.abs() == width)
    {
        width
    } else {
        0.0
    }
}

impl RichBuildCtx<'_> {
    pub(super) fn dashed_vertices(
        &self,
        verts: &[Vertex],
        closed: bool,
        edges: &Mat4,
        style_id: StyleId,
    ) -> Result<Option<Vec<Vertex>>, WideDashFallback> {
        let style = self.styles.get(style_id).ok_or(PatternUnresolved)?;
        let header = &self.doc.header;
        let pattern = match resolve_linetype_pattern(&LinetypeScaleCtx {
            linetypes: &self.merged_linetypes,
            lt_lower: &style.linetype_name,
            world_lt_scale: style.world_lt_scale(),
            pt_per_world_unit: self.px_per_unit,
            stroke_width_pt: 1.0,
            path_len_pt: 0.0,
            paper_space_linetype_scaling: header.paper_space_linetype_scaling,
            measurement_metric: header.measurement != 0
                || matches!(header.insertion_units, 4 | 5 | 6 | 7 | 13 | 14),
            fallback_scale: if self.pdf.is_some() { 0.68 } else { 1.0 },
        }) {
            DashPattern::Solid => return Ok(None),
            DashPattern::Dashes(v) => v,
            DashPattern::Unresolved => return Err(PatternUnresolved),
        };
        let lengths: Vec<_> = pattern
            .iter()
            .map(|&d| f64::from(d) / self.px_per_unit)
            .collect();
        split_dashes(verts, closed, edges, &lengths).map(Some)
    }
}

/// Keep a single phase across vertices, bulge samples and the closing edge.
/// Only polylines whose widths vary come here. AutoCAD documents that linetype
/// generation (PLINEGEN) does not apply to tapered segments, so this path keeps
/// one phase whatever the flag says; the thin and evenly wide stroke path is the
/// one that restarts the pattern at each vertex when PLINEGEN is off.
/// Zero-width intervals leave gaps in the existing trapezoid union, including
/// where multiple dashes overlap at a sharp turn.
fn split_dashes(
    verts: &[Vertex],
    closed: bool,
    edges: &Mat4,
    lengths: &[f64],
) -> Result<Vec<Vertex>, WideDashFallback> {
    if verts.len() < 2 || lengths.is_empty() || lengths.iter().any(|d| !d.is_finite() || *d <= 0.) {
        return Err(PatternUnresolved);
    }
    // Bound the extra geometry even for named fallbacks and long patterns.
    // Keep the original outline on overflow instead of truncating the path.
    let mut cuts_left = 20_000usize;
    let mut out = Vec::with_capacity(verts.len());
    let mut part = 0;
    let mut remaining = lengths[0];
    for i in 0..verts.len() - usize::from(!closed) {
        let (x, y, w0, w1) = verts[i];
        let (u, v, _, _) = verts[(i + 1) % verts.len()];
        // Under uneven INSERT scaling the width is local but the dash length
        // is measured on the transformed centerline, without translation.
        let delta = edges.transform_vector(Vector3::new(u - x, v - y, 0.0));
        let len = delta.x.hypot(delta.y);
        if !len.is_finite() || !w0.is_finite() || !w1.is_finite() {
            return Err(PatternUnresolved);
        }
        let mut pos = 0.0;
        while pos < len {
            let step = remaining.min(len - pos);
            let end = (pos + step).min(len);
            if end <= pos {
                return Err(PatternUnresolved);
            }
            let t = pos / len;
            let (a, b) = if part % 2 == 0 {
                (w0 + (w1 - w0) * t, w0 + (w1 - w0) * (end / len))
            } else {
                (0.0, 0.0)
            };
            out.push((x + (u - x) * t, y + (v - y) * t, a, b));
            pos = end;
            remaining -= step;
            if remaining <= 0.0 {
                cuts_left = cuts_left.checked_sub(1).ok_or(CutBudget)?;
                part = (part + 1) % lengths.len();
                remaining = lengths[part];
            }
        }
    }
    if !closed {
        out.push(*verts.last().ok_or(PatternUnresolved)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_budget_includes_the_last_allowed_interval() {
        let split = |end| {
            let verts = [(0., 0., 2., 6.), (end, 0., 0., 0.)];
            split_dashes(&verts, false, &Mat4::IDENTITY, &[1., 1.])
        };
        assert_eq!(split(20_000.).unwrap().len(), 20_001);
        assert!(matches!(split(20_001.), Err(CutBudget)));
    }
}
