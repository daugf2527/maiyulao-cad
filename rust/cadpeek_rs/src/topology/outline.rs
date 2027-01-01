//! Distinct opposite-side evidence for straight edges: one mate per edge, no line shared.
//!
//! Both users pair segments through this one matcher, so alignment evidence and the final
//! diff accept the same correspondences: `exploded_support` (one exploded outline against
//! unmatched LINEs) and Tier 3 of the diff (every straight segment of a layer, grouped by
//! entity).

use std::collections::HashMap;
use std::ops::Range;

/// A matching grown one group of edges at a time. A group is kept only when every edge in it
/// gets a distinct line; otherwise the matching returns to its state before the group, so an
/// incomplete entity never holds lines another entity needs.
///
/// Each edge is covered by a breadth-first search over alternating paths, so a free neighbor
/// wins immediately, an earlier flexible edge can hand its line to a later edge with no other
/// choice, and a long chain never uses the call stack. Only one mate per edge is stored, never
/// the potentially quadratic list of tolerance neighbors; callers cap the edge count at
/// `DiffSegmentBudget::LIMIT`.
pub(super) struct DistinctMatching {
    /// line -> edge that holds it.
    owner: HashMap<usize, usize>,
    mate: Vec<Option<usize>>,
    /// (search stamp, predecessor edge): visit marker and back pointer of the current search.
    path: Vec<(usize, usize)>,
    /// Edges a failed search reached from the matching as it then stood. Every line next to
    /// them is held by one of them, so no later augmenting path can pass through them and
    /// they stay dead. Only recorded when the failure left nothing to roll back.
    dead: Vec<bool>,
    stamp: usize,
    queue: Vec<usize>,
    /// (edge, its previous mate, line, its previous owner) for the group being tried.
    undo: Vec<(usize, Option<usize>, usize, Option<usize>)>,
}

impl DistinctMatching {
    pub(super) fn new(edge_count: usize) -> Self {
        Self {
            owner: HashMap::new(),
            mate: vec![None; edge_count],
            path: vec![(0, 0); edge_count],
            dead: vec![false; edge_count],
            stamp: 0,
            queue: Vec::new(),
            undo: Vec::new(),
        }
    }

    pub(super) fn mate(&self, edge: usize) -> Option<usize> {
        self.mate.get(edge).copied().flatten()
    }

    /// Cover every edge of `edges`, or none of them. Lines held by earlier groups may move
    /// to other lines of theirs, but an earlier group never loses its coverage.
    pub(super) fn cover_group<I, F>(&mut self, edges: Range<usize>, candidates: F) -> bool
    where
        I: Iterator<Item = usize>,
        F: Fn(usize) -> I,
    {
        self.undo.clear();
        for edge in edges {
            if !self.cover(edge, &candidates) {
                while let Some((edge, mate, line, owner)) = self.undo.pop() {
                    self.mate[edge] = mate;
                    match owner {
                        Some(owner) => self.owner.insert(line, owner),
                        None => self.owner.remove(&line),
                    };
                }
                return false;
            }
        }
        true
    }

    fn cover<I, F>(&mut self, root: usize, candidates: &F) -> bool
    where
        I: Iterator<Item = usize>,
        F: Fn(usize) -> I,
    {
        if self.mate[root].is_some() {
            return true;
        }
        if self.dead[root] {
            return false;
        }
        self.stamp += 1;
        let stamp = self.stamp;
        self.queue.clear();
        self.queue.push(root);
        self.path[root] = (stamp, root);
        let mut next = 0;
        let found = 'search: loop {
            let Some(&edge) = self.queue.get(next) else { break None };
            next += 1;
            for line in candidates(edge) {
                let Some(&other) = self.owner.get(&line) else {
                    break 'search Some((edge, line));
                };
                if self.path[other].0 != stamp && !self.dead[other] {
                    self.path[other] = (stamp, edge);
                    self.queue.push(other);
                }
            }
        };
        let Some((mut edge, mut line)) = found else {
            if self.undo.is_empty() {
                for &edge in &self.queue {
                    self.dead[edge] = true;
                }
            }
            return false;
        };
        // Flip the path from the free line back to the newly covered root.
        loop {
            let owner = self.owner.insert(line, edge);
            let mate = self.mate[edge].replace(line);
            self.undo.push((edge, mate, line, owner));
            match mate {
                Some(previous) if edge != root => {
                    line = previous;
                    edge = self.path[edge].1;
                }
                _ => return true,
            }
        }
    }
}

/// Distinct lines for every edge of one outline, or `None` when some edge cannot get one.
pub(super) fn distinct_lines<I: Iterator<Item = usize>>(
    edge_count: usize,
    candidates: impl Fn(usize) -> I,
) -> Option<Vec<usize>> {
    let mut matching = DistinctMatching::new(edge_count);
    if !matching.cover_group(0..edge_count, candidates) {
        return None;
    }
    matching.mate.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::super::{exploded_support, extract_diff_entities_aligned};
    use super::DistinctMatching;
    use acadrust::{
        entities::{Line, LwPolyline},
        types::Vector2,
        CadDocument, EntityType,
    };

    #[test]
    fn reassigns_every_link_back_to_the_free_line() {
        let choices: [&[usize]; 4] = [&[0, 1], &[1, 2], &[2, 3], &[0]];
        let mates = super::distinct_lines(4, |i| choices[i].iter().copied());
        assert_eq!(mates, Some(vec![1, 2, 3, 0]));
    }

    /// #1667 review: Tier 3 groups segments by entity. A later single-edge entity may take
    /// the line of an earlier one that has another choice; both stay covered.
    #[test]
    fn a_later_group_can_move_an_earlier_group_to_its_other_line() {
        let orders: [[&[usize]; 2]; 2] = [[&[0, 1], &[0]], [&[1, 0], &[0]]];
        for choices in orders {
            let mut m = DistinctMatching::new(2);
            assert!(m.cover_group(0..1, |i| choices[i].iter().copied()));
            assert!(m.cover_group(1..2, |i| choices[i].iter().copied()));
            assert_eq!((m.mate(0), m.mate(1)), (Some(1), Some(0)));
        }
    }

    /// A group that cannot be covered whole returns every line it took, including lines it
    /// obtained by moving an earlier group, and the earlier group keeps its coverage.
    #[test]
    fn a_failed_group_releases_its_lines_and_restores_earlier_groups() {
        let choices: [&[usize]; 4] = [&[0, 1], &[0], &[2], &[1]];
        let mut m = DistinctMatching::new(4);
        assert!(m.cover_group(0..1, |i| choices[i].iter().copied()));
        assert_eq!(m.mate(0), Some(0));
        // Edge 1 moves edge 0 to line 1 and edge 2 takes line 9, but edge 3 has no line.
        let group: [&[usize]; 4] = [&[0, 1], &[0], &[9], &[]];
        assert!(!m.cover_group(1..4, |i| group[i].iter().copied()));
        assert_eq!((m.mate(0), m.mate(1), m.mate(2), m.mate(3)), (Some(0), None, None, None));
        // Line 1 and line 9 are free again.
        let later: [&[usize]; 4] = [&[0, 1], &[0], &[9], &[1]];
        assert!(m.cover_group(3..4, |i| later[i].iter().copied()));
        assert_eq!(m.mate(3), Some(1));
        assert_eq!(m.mate(0), Some(0));
    }

    /// An edge a failed search proved dead is skipped later without changing the outcome.
    #[test]
    fn dead_edges_do_not_hide_an_augmenting_path() {
        // Edge 1 fails (line 0 is edge 0's only line); edges 0 and 1 become dead.
        // Edge 2 still finds line 1 directly, edge 3 competes with it and must fail.
        let choices: [&[usize]; 4] = [&[0], &[0], &[1, 0], &[1]];
        let mut m = DistinctMatching::new(4);
        assert!(m.cover_group(0..1, |i| choices[i].iter().copied()));
        assert!(!m.cover_group(1..2, |i| choices[i].iter().copied()));
        assert!(m.cover_group(2..3, |i| choices[i].iter().copied()));
        assert!(!m.cover_group(3..4, |i| choices[i].iter().copied()));
        assert_eq!(m.mate(0), Some(0));
        assert_eq!(m.mate(2), Some(1));
        assert_eq!(m.mate(3), None);
    }

    #[test]
    fn exploded_support_only_commits_a_complete_outline_once() {
        let extract = |doc: &CadDocument| {
            extract_diff_entities_aligned(doc, None, "Model", false, None, 1000.)
                .unwrap()
                .1
        };
        let mut joined = CadDocument::new();
        for last in [55., 60., 60.] {
            let mut poly = LwPolyline::new();
            for (x, y) in [(0., 60.4), (10., 60.4), (0., last)] {
                poly.add_point(Vector2::new(x, y));
            }
            joined.add_entity(EntityType::LwPolyline(poly)).unwrap();
        }
        let polys = extract(&joined);
        for order in [[60., 60.8], [60.8, 60.]] {
            let mut split = CadDocument::new();
            for y in order {
                let line = Line::from_coords(0., y, 0., 10., 60.4, 0.);
                split.add_entity(EntityType::Line(line)).unwrap();
            }
            let lines = extract(&split);
            // The incomplete first outline must release its line. Only one of
            // the two complete copies can use the remaining pair.
            let mut used = [false; 2];
            assert_eq!(exploded_support(&polys, &[false; 3], &lines, &mut used, 0.5), 1);
            assert_eq!(used, [true; 2]);
            let mut locked = [true, false];
            assert_eq!(exploded_support(&polys, &[false; 3], &lines, &mut locked, 0.5), 0);
            assert_eq!(locked, [true, false]);
        }
    }
}

