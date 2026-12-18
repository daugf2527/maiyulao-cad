//! Preserve first-seen scene and page order independently of union rank.
pub(crate) type UnionFind = petgraph::unionfind::UnionFind<usize>;

pub(crate) fn first_members(sets: UnionFind) -> Vec<usize> {
    let mut labels = sets.into_labeling();
    // The representative's slot can double as the first-member lookup.
    // When visited later it already points to the first member, a fixed point.
    for i in 0..labels.len() {
        let representative = labels[i];
        let first = i.min(labels[representative]);
        labels[representative] = first;
        labels[i] = first;
    }
    labels
}

/// Reuse the label array as the dense group index after visiting each root.
pub(crate) fn groups(sets: UnionFind) -> Vec<Vec<usize>> {
    groups_with_singles(sets, true)
}

/// Avoid a heap allocation per isolated edge when only connected jobs matter.
pub(crate) fn groups_with_singles(sets: UnionFind, singles: bool) -> Vec<Vec<usize>> {
    let mut ids = first_members(sets);
    let mut shared = Vec::new();
    if !singles {
        shared.resize(ids.len(), false);
        for (i, &root) in ids.iter().enumerate() {
            if root != i {
                shared[root] = true;
            }
        }
    }
    let mut out: Vec<Vec<usize>> = Vec::new();
    for i in 0..ids.len() {
        let first = ids[i];
        if !singles && !shared[first] {
            continue;
        }
        if first == i {
            ids[i] = out.len();
            out.push(Vec::new());
        }
        out[ids[first]].push(i);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn component_order_does_not_depend_on_union_rank() {
        assert!(groups(UnionFind::new(0)).is_empty());
        let pairs = [(8, 7), (6, 4), (3, 8), (7, 0), (1, 6), (8, 3), (2, 2)];
        for reverse in [false, true] {
            let mut sets = UnionFind::new(9);
            for i in 0..pairs.len() {
                let (a, b) = pairs[if reverse { pairs.len() - 1 - i } else { i }];
                if reverse {
                    sets.union(b, a);
                } else {
                    sets.union(a, b);
                }
            }
            assert_eq!(first_members(sets.clone()), [0, 1, 2, 0, 1, 5, 1, 0, 0]);
            assert_eq!(groups_with_singles(sets.clone(), false), [vec![0, 3, 7, 8], vec![1, 4, 6]]);
            assert_eq!(
                groups(sets),
                [vec![0, 3, 7, 8], vec![1, 4, 6], vec![2], vec![5]]
            );
        }
    }
}
