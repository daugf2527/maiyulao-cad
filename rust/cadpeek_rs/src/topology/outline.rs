//! Distinct LINE evidence within a single exploded polyline.

use std::collections::HashMap;

/// Try one more edge at a time. Search alternating paths breadth first, so
/// a free neighbor wins immediately and a long chain never uses the call stack.
/// The caller caps the outline at DiffSegmentBudget::LIMIT. Store one mate per
/// edge, never the potentially quadratic list of tolerance neighbors.
pub(super) fn distinct_lines<I: Iterator<Item = usize>>(
    edge_count: usize,
    candidates: impl Fn(usize) -> I,
) -> Option<Vec<usize>> {
    let mut owner = HashMap::<usize, usize>::new();
    let mut mates = Vec::with_capacity(edge_count);
    let mut queue = Vec::new();
    // (search root, predecessor). Only earlier edges can be reached via a line.
    let mut path = vec![(usize::MAX, 0); edge_count];
    for root in 0..edge_count {
        queue.clear();
        queue.push(root);
        let mut next = 0;
        let (mut edge, mut line) = 'search: loop {
            let &edge = queue.get(next)?;
            next += 1;
            for line in candidates(edge) {
                let Some(&other) = owner.get(&line) else {
                    break 'search (edge, line);
                };
                if path[other].0 != root {
                    path[other] = (root, edge);
                    queue.push(other);
                }
            }
        };

        // Flip the path from the free line back to the newly covered edge.
        while edge != root {
            owner.insert(line, edge);
            line = std::mem::replace(&mut mates[edge], line);
            edge = path[edge].1;
        }
        owner.insert(line, root);
        mates.push(line);
    }
    Some(mates)
}

#[cfg(test)]
mod tests {
    use super::super::{exploded_support, extract_diff_entities_aligned};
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
