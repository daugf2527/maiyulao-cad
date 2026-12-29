//! A path budget can discard geometry without dropping the entire source entity.
use crate::transform::Mat4;
use acadrust::entities::BoundaryPath;
use acadrust::Handle;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Count a source handle once across INSERTs, viewports and pages. Handles in
/// different XREFs are independent. Source paths stay internal.
#[derive(Clone, Debug, Default)]
pub(crate) struct HatchLimits(HashMap<PathBuf, HashSet<Handle>>);

impl HatchLimits {
    pub(super) fn record(&mut self, source: &Path, handle: Handle) {
        if let Some(handles) = self.0.get_mut(source) {
            handles.insert(handle);
        } else {
            self.0.insert(source.to_owned(), HashSet::from([handle]));
        }
    }

    pub(crate) fn include(&mut self, page: &Self) {
        for (path, handles) in &page.0 {
            self.0.entry(path.clone()).or_default().extend(handles);
        }
    }

    pub(crate) fn append_reason(&self, reasons: &mut Vec<String>) {
        let count: usize = self.0.values().map(HashSet::len).sum();
        if count != 0 {
            reasons.push(format!("hatch_path_limit({count})"));
        }
    }
}

/// Project boundary loops under an accepted-loop budget, as the renderer always
/// has, and report whether the budget dropped geometry the caller would draw.
///
/// The budget counts every loop the projector accepts, including short rings the
/// caller then discards for having fewer than `min_points` points. Geometry is
/// only lost when a path past the budget projects to a drawable ring, so the
/// remaining paths are probed until the first one does. Each path is projected
/// at most once, so the probe stays linear in the parsed input.
pub(super) fn project_within_budget(
    paths: &[BoundaryPath],
    plane: &Mat4,
    limit: usize,
    min_points: usize,
) -> (Vec<Vec<[f64; 2]>>, bool) {
    let mut next = 0;
    let loops = crate::project_hatch_loops(paths, plane, limit, |_, n| n, |i| next = i + 1);
    if loops.len() < limit {
        return (loops, false);
    }
    let mut rest = paths.get(next..).unwrap_or_default();
    while !rest.is_empty() {
        let mut taken = rest.len();
        let probe = crate::project_hatch_loops(rest, plane, 1, |_, n| n, |i| taken = i + 1);
        match probe.first() {
            Some(ring) if ring.len() >= min_points => return (loops, true),
            Some(_) => rest = &rest[taken..],
            None => break,
        }
    }
    (loops, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::hatch::{BoundaryEdge, BoundaryPathFlags, LineEdge, PolylineEdge};
    use acadrust::types::Vector2;

    fn triangle() -> BoundaryPath {
        let mut ring = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
        let points = vec![Vector2::new(0., 0.), Vector2::new(3., 0.), Vector2::new(3., 4.)];
        ring.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(points, true)));
        ring
    }

    /// One line edge projects to a two-point ring with a non-zero extent.
    fn segment() -> BoundaryPath {
        let mut path = BoundaryPath::new();
        path.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(0., 0.),
            end: Vector2::new(5., 0.),
        }));
        path
    }

    #[test]
    fn hatch_limit_counts_distinct_sources_across_pages() {
        let mut page = HatchLimits::default();
        let mut book = HatchLimits::default();
        let mut reasons = Vec::new();
        book.append_reason(&mut reasons);
        assert!(reasons.is_empty(), "an empty book reports nothing");
        page.record(Path::new("a.dxf"), Handle::new(7));
        book.include(&page);
        // The same handle on a second page, in another INSERT or another viewport.
        page.record(Path::new("a.dxf"), Handle::new(7));
        book.include(&page);
        book.include(&page);
        book.append_reason(&mut reasons);
        assert_eq!(reasons, ["hatch_path_limit(1)"]);
        // Equal handles in an XREF are other entities; a new handle is another entity.
        page.record(Path::new("b.dxf"), Handle::new(7));
        page.record(Path::new("b.dxf"), Handle::new(8));
        book.include(&page);
        reasons.clear();
        book.append_reason(&mut reasons);
        assert_eq!(reasons, ["hatch_path_limit(3)"]);
    }

    #[test]
    fn budget_reports_only_drawable_loops_past_the_limit() {
        let plane = Mat4::IDENTITY;
        let run = |paths: Vec<BoundaryPath>, min_points| {
            let (loops, lost) = project_within_budget(&paths, &plane, 4, min_points);
            (loops.len(), lost)
        };
        let rings = |n| vec![triangle(); n];
        // Below, at and just over the budget.
        assert_eq!(run(rings(3), 3), (3, false));
        assert_eq!(run(rings(4), 3), (4, false));
        assert_eq!(run(rings(5), 3), (4, true));
        // A zero-extent path is never accepted, so it neither uses nor exceeds the budget.
        let mut degenerate = rings(4);
        degenerate.insert(1, BoundaryPath::new());
        degenerate.push(BoundaryPath::new());
        assert_eq!(run(degenerate, 3), (4, false));
        // A two-point ring past the budget is discarded by a filled HATCH anyway...
        let mut short_tail = rings(4);
        short_tail.extend([segment(), BoundaryPath::new(), segment()]);
        assert_eq!(run(short_tail.clone(), 3), (4, false));
        // ...but MPOLYGON invalid loops stroke two-point rings, so it is lost there.
        assert_eq!(run(short_tail.clone(), 2), (4, true));
        // A drawable ring behind short ones is still lost.
        short_tail.push(triangle());
        assert_eq!(run(short_tail, 3), (4, true));
        // Short rings inside the budget use it up, exactly as before.
        let mut short_head = vec![segment(); 4];
        short_head.push(triangle());
        assert_eq!(run(short_head, 3), (4, true));
        // A zero budget loses every drawable ring.
        let (loops, lost) = project_within_budget(&rings(1), &plane, 0, 3);
        assert_eq!((loops.len(), lost), (0, true));
        assert!(!project_within_budget(&[], &plane, 0, 3).1);
    }
}
