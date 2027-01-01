use super::*;
use acadrust::entities::multileader::{LeaderLine, LeaderRoot};
use acadrust::entities::{LeaderLinePropertyOverrideFlags, MultiLeader};

#[test]
fn multileader_arrowheads_use_each_transformed_first_segment() {
    let doc = CadDocument::new();
    let mut ml = MultiLeader::new();
    ml.context.arrowhead_size = 2.5;
    let mut root = LeaderRoot::new(0);
    root.connection_point = Vector3::new(40., 40., 0.);
    let line = |index, x, y| {
        let mut line = LeaderLine::new(index);
        line.points = vec![Vector3::new(0., 0., 0.), Vector3::new(x, y, 0.)];
        line
    };
    let mut custom = line(3, -20., 0.);
    custom.override_flags = LeaderLinePropertyOverrideFlags::ARROWHEAD_SIZE;
    custom.arrowhead_size = 4.;
    // A repeated first vertex has no head. The remaining lines share the same tip.
    root.lines = vec![line(0, 0., 0.), line(1, 12., 16.), line(2, 0., 2.), custom];
    ml.context.leader_roots = vec![root];
    let entity = EntityType::MultiLeader(Box::new(ml));

    for scale in [1., 0.25, 4.] {
        let mut ctx = test_context(&doc);
        ctx.visit_entity(
            &entity,
            WalkCtx {
                mat: &Mat4::scale(scale, scale, 1.),
                parent_color: ResolvedColor::Aci(7),
                parent_lt: "continuous",
                parent_layer: "0",
                clip_id: None,
                depth: 1,
            },
            &mut Vec::new(),
        );
        // Measure the rendered triangle from tip to base midpoint, including direction.
        let mut heads = Vec::new();
        for primitive in &ctx.primitives {
            if let RichPrimitive::FilledContours { contours, .. } = primitive {
                let [tip, a, b] = contours[0].as_slice() else {
                    panic!("expected a triangular head")
                };
                heads.push([
                    (a[0] + b[0]) / 2. - tip[0],
                    (a[1] + b[1]) / 2. - tip[1],
                ]);
            }
        }
        // Long diagonal uses size 2.5, short leg caps at 35% of 2, last line overrides size.
        let expected = [[1.5, 2.], [0., 0.7], [-4., 0.]];
        assert_eq!(heads.len(), expected.len());
        for ([x, y], [u, v]) in heads.into_iter().zip(expected) {
            assert!((x - u * scale).hypot(y - v * scale) < 1e-9, "{scale}: {x}, {y}");
        }
    }
}
