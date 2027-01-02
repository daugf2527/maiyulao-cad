use super::*;
use acadrust::entities::UnknownEntity;
use acadrust::tables::{LineTypeComplexContent, LineTypeComplexData, LineTypeElement};
use std::f64::consts::FRAC_PI_2;

fn proxy(class: &str, raw: &str) -> EntityType {
    let mut obj = UnknownEntity::new(class);
    obj.common.handle = Handle::new(0xA1);
    obj.raw_dxf_codes = Some(vec![
        (10, "20".into()),
        (20, "40".into()),
        (40, "10".into()),
        (1, raw.into()),
    ]);
    EntityType::Unknown(Box::new(obj))
}

#[test]
fn proxy_elevation_is_one_clean_label_at_the_placed_anchor() {
    let doc = CadDocument::new();
    let entity = proxy("TCH_ELEVATION", r"{\C1;+3.200}");
    let mat = Mat4::translation(100., 0., 0.).mul(&Mat4::rotation_z(FRAC_PI_2));
    let walk = WalkCtx {
        mat: &mat,
        parent_color: ResolvedColor::Aci(7),
        parent_lt: "continuous",
        parent_layer: "0",
        clip_id: Some(3),
        depth: 1,
    };
    for text_only in [false, true] {
        let mut ctx = test_context(&doc);
        ctx.text_only = text_only;
        ctx.visit_entity(&entity, walk, &mut Vec::new());
        let texts: Vec<_> = ctx
            .primitives
            .iter()
            .filter_map(|p| match p {
                RichPrimitive::PositionedText(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(texts.len(), 1, "do not repeat the decoded label");
        let label = texts[0];
        assert!(label.is_label);
        assert_eq!(label.text, "+3.200");
        assert_eq!(label.handle.as_deref(), Some("A1"));
        assert_eq!(label.etype, "ACAD_PROXY_TEXT");
        assert_eq!(label.clip_id, Some(3));
        assert!((label.anchor_world[0] - 60.).abs() < 1e-10);
        assert!((label.anchor_world[1] - 20.).abs() < 1e-10);
        assert!((label.rotation_rad - FRAC_PI_2).abs() < 1e-10);
    }
}

#[test]
fn banners_placeholders_and_linetype_decorations_stay_out_of_labels() {
    let doc = CadDocument::new();
    let mut lt = LineType::new("GAS_LINE");
    let mut gap = LineTypeElement::space(1.);
    gap.complex = Some(LineTypeComplexData {
        content: LineTypeComplexContent::Text { text: "GAS".into() },
        scale: 0.4,
        ..Default::default()
    });
    lt.add_element(LineTypeElement::dash(2.));
    lt.add_element(gap);
    lt.pattern_length = 3.;
    let mut ctx = test_context(&doc);
    let walk = WalkCtx {
        mat: &Mat4::IDENTITY,
        parent_color: ResolvedColor::Aci(7),
        parent_lt: "continuous",
        parent_layer: "0",
        clip_id: None,
        depth: 0,
    };
    let banner = proxy("CUSTOM_NOTE", r"{\C1;CUSTOM_NOTE}");
    ctx.visit_entity(&banner, walk, &mut Vec::new());
    assert!(!ctx
        .primitives
        .iter()
        .any(|p| matches!(p, RichPrimitive::PositionedText(_))));

    let placeholder = crate::fidelity_ext::ProxyFallback {
        class_name: "CUSTOM_NOTE".into(),
        bounds: Some(((0., 0.), (120., 60.))),
        is_placeholder: true,
        polylines: Vec::new(),
        texts: Vec::new(),
        placeholder_label: None,
    };
    ctx.emit_proxy_placeholder_bounds(&placeholder, SceneMat2D::identity(), "0", None);
    ctx.expand_complex_linetypes = true;
    ctx.complex_linetypes = Arc::new(HashMap::from([("gas_line".into(), &lt)]));
    let style = ctx.intern_fixed_style("0", [255; 3]);
    ctx.emit_polyline_with_linetype(
        vec![[0., 0.], [15., 0.]],
        false,
        PolylineStyle::new(style, "GAS_LINE", 1., None),
    );
    let mut kinds = Vec::new();
    for p in &ctx.primitives {
        if let RichPrimitive::PositionedText(t) = p {
            assert!(!t.is_label, "{}", t.text);
            kinds.push(t.etype);
        }
    }
    assert!(kinds.contains(&"PLACEHOLDER"));
    assert!(kinds.contains(&"LINETYPE"));
}
