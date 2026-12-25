//! Model review only. Keep IDs local to one evaluation of the whole space.
use super::*;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Space {
    pub space: String,
    pub factor: f64,
    pub inputs: usize,
    pub components: Vec<Component>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub boundaries: Vec<Boundary>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub selected: BTreeMap<usize, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Boundary {
    pub key: String,
    pub moved: usize,
    pub sample: Option<[usize; 2]>,
    pub sources: usize,
}

pub fn digest(value: &impl Serialize) -> String {
    let bytes = serde_json::to_vec(value)
        .unwrap_or_else(|err| format!("serialize_err:{err}").into_bytes());
    format!("{:032x}", xxhash_rust::xxh3::xxh3_128(&bytes))
}

impl Boundary {
    pub fn capture(origins: &LoopOrigins, points: &[[f64; 2]]) -> Self {
        Self {
            key: digest(&(origins, points)),
            moved: origins.cluster.as_ref().map_or(0, |c| c.moved_edges),
            sample: origins.cluster.as_ref().and_then(|c| c.sample),
            sources: origins.contours.len() + origins.edges.len(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Component {
    pub inputs: Vec<usize>,
    pub groups: Vec<Group>,
    pub duplicates: Vec<[usize; 2]>,
    pub excluded: Vec<Exclusion>,
    pub net: Option<f64>,
    pub gross: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Exclusion {
    pub input: usize,
    pub reason: &'static str,
    pub area: Option<f64>,
    pub threshold: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Group {
    pub depth: usize,
    pub members: Vec<(usize, f64)>,
    pub area: f64,
    pub method: &'static str,
}

impl Component {
    pub(super) fn record(
        &mut self,
        depth: usize,
        nodes: &[&ContourNode],
        area: f64,
        method: &'static str,
    ) {
        let members = nodes
            .iter()
            .map(|n| (self.inputs[n.input], n.area))
            .collect();
        self.groups.push(Group {
            depth,
            members,
            area,
            method,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

#[test]
fn indexed_layer_preserves_holes_repeats_and_original_input_ids() {
    let square = |x: f64, w: f64| -> AreaContour {
        (
            vec![[x, x], [x + w, x], [x + w, x + w], [x, x + w]],
            None, None, None, false, Default::default(),
        )
    };
    let inputs = [
        square(0., 10.), square(20., 3.), square(1., 2.), square(40., 4.),
    ];
    let whole = partitioned_area(&inputs[..3], None);
    assert_eq!(whole.0, 105.);
    let mut trace = Space::default();
    let layer = partitioned_area_indices(&inputs, [2, 0, 0, 3].into_iter(), None, &mut OverlayError::default(), &super::super::OverlayBudget::default(), Some(&mut trace));
    assert_eq!(layer.0, 112.);
    assert!(!layer.3);
    let mut ids: Vec<_> = trace.components.iter().flat_map(|c| c.inputs.iter().copied()).collect();
    ids.sort_unstable();
    assert_eq!(ids, [0, 0, 2, 3]);
    assert_eq!(trace.components.iter().map(|c| c.duplicates.len()).sum::<usize>(), 1);
    assert_eq!(partitioned_area(&inputs[..3], None), whole);
}

#[test]
fn enclosing_frame_does_not_erase_a_resolvable_hole() {
    for size in [20_000., 42_000., 60_000.] {
        let square = |x: f64, w: f64| -> AreaContour {
            (
                vec![[x, x], [x + w, x], [x + w, x + w], [x, x + w]],
                None,
                None,
                None,
                false,
                Default::default(),
            )
        };
        let inputs = [square(0., size), square(10., 0.05)];
        let mut trace = Space::default();
        let (net, gross, _, incomplete, _) = partitioned_area(&inputs, Some(&mut trace));
        assert!(!incomplete);
        assert!(trace.components[0].excluded.is_empty());
        assert!((gross - net - 0.0025).abs() < 1e-6, "{size} {net} {gross}");
    }
}

#[test]
fn nested_overlap_duplicate_and_island() {
    let rect = |x: f64, y: f64, w: f64, h: f64| -> AreaContour {
        (
            vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]],
            None,
            None,
            None,
            false,
            Default::default(),
        )
    };
    let inputs = [
        rect(0., 0., 10., 10.),
        rect(8., 0., 4., 10.),
        rect(0., 0., 10., 10.),
        rect(2., 2., 4., 4.),
        rect(3., 3., 1., 1.),
        rect(30., 0., 2., 2.),
    ];
    let mut trace = Space::default();
    let result = partitioned_area(&inputs, Some(&mut trace));
    assert_eq!(result, strictly_nested_net_and_gross_partitioned(&inputs));
    assert!((result.0 - 109.).abs() < 1e-6 && (result.1 - 124.).abs() < 1e-6);
    assert_eq!(trace.components.len(), 2);
    let main = trace
        .components
        .iter()
        .find(|c| c.inputs.len() == 5)
        .unwrap();
    assert_eq!(main.duplicates.len(), 1);
    assert_eq!(main.groups.len(), 3);
    for (depth, expected) in [120., 16., 1.].into_iter().enumerate() {
        let g = &main.groups[depth];
        assert_eq!(g.depth, depth);
        assert!((g.area - expected).abs() < 1e-6);
    }
    assert_eq!(main.groups[0].members.len(), 2);
    assert_eq!(main.groups[0].method, "union");
}

#[test]
fn corrected_pair_requires_disjoint_interiors_and_no_native_arc() {
    let square = |x: f64, y: f64| {
        let mut n = ContourNode::new(
            vec![[x, y], [x + 1., y], [x + 1., y + 1.], [x, y + 1.]],
            [x, y, x + 1., y + 1.], 1.125, None, 1e-9,
        );
        n.is_curved = true;
        n
    };
    let left = square(0., 0.);
    let check = |other: &ContourNode, expected: f64, tolerance: f64| {
        for pair in [[&left, other], [other, &left]] {
            let mut stats = OverlayError::default();
            let (area, _, approx) = union_area_of_level(&pair, &mut stats, &super::super::OverlayBudget::default(), None, 0).unwrap();
            assert_eq!(stats.union_calls, usize::from(expected != 2.25));
            assert!((area - expected).abs() <= tolerance, "{area} vs {expected}");
            assert!(approx);
        }
    };
    check(&square(1., 1.), 2.25, 0.);
    check(&square(1., 0.), 2.25, 0.);
    check(&square(1. - 1e-8, 0.), 2. - 1e-8, 1e-8);
    check(&square(0.25, 0.5), 1.625, 1e-8);
    let arc = crate::transform::ProjectedArc {
        center: (1.5, 0.5), u: (0.5, 0.), v: (0., 0.5), start: 0., sweep: TAU,
    };
    let circle = ContourNode::new(
        overlay_conic(&arc, 32), [1., 0., 2., 1.], TAU / 8., Some(arc), 1e-9,
    );
    check(&circle, 1. + TAU / 8., 2e-6);
}

#[test]
fn area_decisions_survive_scale_reversal_and_order() {
    for scale in [0.01, 1., 1000.] {
        let rect = |x: f64, y: f64, w: f64, h: f64| -> AreaContour {
            let points = [[x, y], [x + w, y], [x + w, y + h], [x, y + h]]
                .map(|p| p.map(|v| v * scale))
                .to_vec();
            (points, None, None, None, false, Default::default())
        };
        // Two overlapping shells, duplicate shell, overlapping holes,
        // one island, and a hole below the local area floor.
        let mut input = vec![
            rect(0., 0., 10., 10.),
            rect(8., 0., 4., 10.),
            rect(0., 0., 10., 10.),
            rect(1., 1., 4., 4.),
            rect(3., 1., 4., 4.),
            rect(2., 2., 0.5, 0.5),
            rect(1., 7., 5., 1e-13),
        ];
        for _ in 0..2 {
            let mut trace = Space::default();
            let (net, gross, _, incomplete, _) = partitioned_area(&input, Some(&mut trace));
            assert!(!incomplete);
            assert!((gross / scale.powi(2) - 120.).abs() < 1e-6);
            assert!(
                (net / scale.powi(2) - 96.25).abs() < 1e-6,
                "{net} {trace:?}"
            );
            assert_eq!(trace.components.len(), 1);
            let c = &trace.components[0];
            assert_eq!(c.duplicates.len(), 1);
            assert_eq!(c.excluded.len(), 1);
            assert_eq!(c.excluded[0].reason, "area_threshold");
            assert!(c.excluded[0].area.unwrap() <= c.excluded[0].threshold);
            assert_eq!(c.groups.len(), 3);
            for (depth, expected) in [120., 24., 0.25].into_iter().enumerate() {
                assert_eq!(c.groups[depth].depth, depth);
                assert!((c.groups[depth].area / scale.powi(2) - expected).abs() < 1e-6);
            }
            input.reverse();
            for row in &mut input {
                row.0.reverse();
            }
        }
    }
}
}
