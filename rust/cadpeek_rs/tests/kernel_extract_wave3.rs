//! Cross-crate parity & contract tests for Wave 3 PR-3C-2:
//! `cad_kernel::mtext`, `cad_kernel::entity_geom::leader`, and `cad_kernel::entity_geom::dimension`.

use _rust_core::decode_ctx::DocDecodeCtx;
use _rust_core::scene_ir::build_normalized_scene_with_opts;
use _rust_core::strip_mtext_formatting;
use acadrust::entities::multileader::{LeaderLine, LeaderRoot};
use acadrust::entities::{
    Arc, Dimension, DimensionAngular2Ln, DimensionLinear, LeaderContentType,
    LeaderLinePropertyOverrideFlags, Line, LwPolyline, LwVertex, MultiLeader, Solid,
    TextAttachmentPointType,
};
use acadrust::tables::{BlockRecord, DimStyle};
use acadrust::types::{Vector2, Vector3};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, EntityType};
use cad_kernel::entity_geom::{dimension, leader};
use cad_kernel::mtext::{
    estimate_cad_text_width, parse_mtext_spans_with_decoder, plain_mtext, strip_mtext_codes,
};

#[test]
fn mtext_strip_codes_matches_cadpeek_decode_ctx_across_syntax_and_boundaries() {
    let ctx = DocDecodeCtx::default_western();
    let cases = [
        ("", ""),
        (r"Line1\PLine2", "Line1\nLine2"),
        (r"ABOVE\XBELOW", "ABOVE\nBELOW"),
        (
            r"{\Lunderlined\l} {\Ooverlined\o} {\Kstrike\k}",
            "underlined overlined strike",
        ),
        (
            r"{\fArial|b1|i0|c0|p34;Hello World}",
            "Hello World",
        ),
        (
            r"{\H0.7x;\W1.2;\T0.5;\Q15;\A1;\C1;2400}",
            "2400",
        ),
        (r"\c255;1234", "1234"),
        (r"\S1/2;", "1/2"),
        (r"\S12#34;", "12/34"),
        (r"\S3^ ;", "³"),
        (r"\S ^2;", "₂"),
        (r"\S+0.05^-0.05;", "±0.05"),
        (r"\S+0.05^-0.02;", "+0.05/-0.02"),
        (r"10\S1/2;", "10 1/2"),
        (r"\{braces\} and \\slash\\", "{braces} and \\slash\\"),
        (r"{{{nested {\H2x;deep} text}}}", "nested deep text"),
        (r"A\tB\~C", "A B C"),
        ("hello\r\nworld", "hello\nworld"),
        (r"COL1\NCOL2 TAIL", "COL1\nCOL2 TAIL"),
    ];

    for (raw, expected) in cases {
        let k = strip_mtext_codes(raw);
        let c = ctx.strip_mtext(raw, "");
        let f = strip_mtext_formatting(raw);
        assert_eq!(k, expected, "cad_kernel::mtext::strip_mtext_codes({raw:?})");
        assert_eq!(k, c, "kernel vs DocDecodeCtx parity for {raw:?}");
        assert_eq!(k, f, "kernel vs strip_mtext_formatting parity for {raw:?}");
    }

    // Verify span parser preserves paragraph/span structure and passes effective font to decoder
    let mut seen_fonts: Vec<String> = Vec::new();
    let doc = parse_mtext_spans_with_decoder(
        r"{\fSimSun|b0|i0;ALPHA}\P{\fArial|b1|i0;BETA}",
        "fallback.shx",
        None,
        |piece, font| {
            seen_fonts.push(font.to_string());
            piece.to_string()
        },
    );
    assert_eq!(plain_mtext(&doc), "ALPHA\nBETA");
    assert!(seen_fonts.iter().any(|f| f == "SimSun"));
    assert!(seen_fonts.iter().any(|f| f == "Arial"));
    assert!(estimate_cad_text_width("ABCD", 10.0, 1.0) > 0.0);
}

#[test]
fn leader_kernel_extractor_matches_scene_ir_and_handles_overrides() {
    let mut ml = MultiLeader::new();
    ml.content_type = LeaderContentType::MText;
    ml.context.has_text_contents = true;
    ml.context.text_string = r"{\H0.8x;\C1;CALLOUT 42}\PNOTE".to_string();
    ml.context.text_height = 4.0;
    ml.context.text_location = Vector3::new(35.0, 20.0, 0.0);
    ml.context.text_attachment_point = TextAttachmentPointType::MiddleLeft;
    ml.context.arrowhead_size = 2.0;

    let mut l1 = LeaderLine::new(0);
    l1.points = vec![Vector3::new(0.0, 0.0, 0.0), Vector3::new(10.0, 10.0, 0.0)];

    let mut l2 = LeaderLine::new(1);
    l2.points = vec![Vector3::new(0.0, 20.0, 0.0), Vector3::new(10.0, 20.0, 0.0)];
    l2.override_flags = LeaderLinePropertyOverrideFlags::ARROWHEAD_SIZE;
    l2.arrowhead_size = 3.5;

    let mut root = LeaderRoot::new(0);
    root.connection_point = Vector3::new(25.0, 20.0, 0.0);
    root.direction = Vector3::new(1.0, 0.0, 0.0);
    root.landing_distance = 6.0;
    root.lines = vec![l1, l2];
    ml.context.leader_roots = vec![root];

    let ctx = DocDecodeCtx::default_western();
    let k_ex = leader::extract_multileader_with_decoder(
        &ml,
        1.0,
        |raw| ctx.strip_mtext(raw, ""),
        |x, y| (x, y),
    )
    .expect("kernel extract");
    let k_stateless = leader::extract_multileader(&ml, 1.0, |x, y| (x, y)).expect("stateless");
    assert_eq!(k_ex.text, "CALLOUT 42\nNOTE");
    assert_eq!(k_ex.text, k_stateless.text);
    assert_eq!(k_ex.bbox, k_stateless.bbox);
    assert_eq!(k_ex.geom.attachment_point, Some("middle_left"));
    assert_eq!(k_ex.geom.arrowheads.len(), 2);
    assert!((k_ex.geom.arrowheads[0].size - 2.0).abs() < 1e-9);
    assert!((k_ex.geom.arrowheads[1].size - 3.5).abs() < 1e-9);

    let corners = leader::leader_text_box(&ml, &k_ex.text).expect("text box");
    for (cx, cy) in corners {
        assert!(cx >= k_ex.bbox[0] - 1e-9 && cx <= k_ex.bbox[2] + 1e-9);
        assert!(cy >= k_ex.bbox[1] - 1e-9 && cy <= k_ex.bbox[3] + 1e-9);
    }

    // Verify end-to-end parity with cadpeek_rs SceneBuilder (which consumes cad_kernel via thin adapter)
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::MultiLeader(Box::new(ml.clone())))
        .expect("add multileader");
    let scene =
        build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).expect("scene");
    let ml_ent = scene
        .entities
        .iter()
        .find(|e| e.etype == "MULTILEADER")
        .expect("scene multileader");
    assert_eq!(ml_ent.text.as_deref(), Some("CALLOUT 42\nNOTE"));
    for i in 0..4 {
        assert!(
            (ml_ent.bbox[i] - k_ex.bbox[i]).abs() < 1e-9,
            "bbox[{i}] mismatch: scene={} kernel={}",
            ml_ent.bbox[i],
            k_ex.bbox[i]
        );
    }
    let sg = ml_ent.multileader.as_ref().expect("scene multileader geom");
    assert_eq!(sg.content_type, k_ex.geom.content_type);
    assert_eq!(sg.content_at, k_ex.geom.content_at);
    assert_eq!(sg.attachment_point, k_ex.geom.attachment_point);
    assert_eq!(sg.roots.len(), k_ex.geom.roots.len());
    assert_eq!(sg.arrowheads.len(), k_ex.geom.arrowheads.len());
    let projected = _rust_core::scene_ir::model_vp_cache::transform_scene_entity_similarity(
        ml_ent, 2., 5., -3., "Paper",
    );
    let heads = projected.multileader.unwrap().arrowheads;
    assert_eq!(heads[1].tip, [5., 37.]);
    assert_eq!(heads[1].next, [25., 37.]);
    assert_eq!(heads[1].direction, [1., 0.]);
    assert_eq!(heads[1].size, 7.);
    assert_eq!(
        serde_json::to_value(&heads[1]).unwrap(),
        serde_json::json!({"tip": [5., 37.], "direction": [1., 0.], "size": 7.})
    );

    // Block-content multileader emits empty text and block_content_location anchor
    let mut blk_ml = MultiLeader::new();
    blk_ml.content_type = LeaderContentType::Block;
    blk_ml.context.has_block_contents = true;
    blk_ml.context.block_content_location = Vector3::new(100.0, 50.0, 0.0);
    let blk_ex = leader::extract_multileader(&blk_ml, 1.0, |x, y| (x, y)).expect("block ml");
    assert!(!blk_ex.has_text);
    assert!(blk_ex.text.is_empty());
    assert_eq!(blk_ex.geom.content_type, "block");
    assert_eq!(blk_ex.geom.content_at, Some([100.0, 50.0]));
}

#[test]
fn dimension_kernel_extractor_matches_cadpeek_core_and_scene_ir() {
    let mut doc = CadDocument::new();

    // Named DimStyle with DIMLFAC = 2.0
    let mut style = DimStyle::new("METRIC_2X");
    style.dimlfac = 2.0;
    style.dimpost = "<>mm".to_string();
    doc.dim_styles.add(style).expect("add style");

    // Anonymous *D1 block with Line, LwPolyline, Solid, and Arc
    let mut br = BlockRecord::new("*D1");
    br.handle = doc.allocate_handle();
    br.block_entity_handle = doc.allocate_handle();
    br.block_end_handle = doc.allocate_handle();
    br.flags.anonymous = true;
    let blk_handle = br.handle;
    doc.block_records.add(br).expect("add *D1");

    let ln = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
    let mut pl = LwPolyline::new();
    pl.vertices = vec![
        LwVertex {
            location: Vector2::new(0.0, 0.0),
            bulge: 0.0,
            start_width: 0.0,
            end_width: 0.0,
            vertex_id: 0,
        },
        LwVertex {
            location: Vector2::new(0.0, 10.0),
            bulge: 0.0,
            start_width: 0.0,
            end_width: 0.0,
            vertex_id: 0,
        },
    ];
    let so = Solid::new(
        Vector3::new(0.0, 0.0, 0.0),
        Vector3::new(3.0, 1.0, 0.0),
        Vector3::new(3.0, -1.0, 0.0),
        Vector3::new(3.0, -1.0, 0.0),
    );
    let mut ar = Arc::new();
    ar.center = Vector3::new(50.0, 0.0, 0.0);
    ar.radius = 5.0;
    ar.start_angle = 0.0;
    ar.end_angle = std::f64::consts::FRAC_PI_2;

    for mut ent in [
        EntityType::Line(ln),
        EntityType::LwPolyline(pl),
        EntityType::Solid(Box::new(so)),
        EntityType::Arc(ar),
    ] {
        ent.common_mut().owner_handle = blk_handle;
        doc.add_entity(ent).expect("add block entity");
    }

    let mut dl = DimensionLinear::new(
        Vector3::new(0.0, 0.0, 0.0),
        Vector3::new(100.0, 0.0, 0.0),
    );
    dl.base.style_name = "METRIC_2X".to_string();
    dl.base.block_name = "*D1".to_string();
    dl.base.text_middle_point = Vector3::new(50.0, 12.0, 0.0);
    dl.base.normal = Vector3::new(0.0, 0.0, -1.0);
    // XData DSTYLE override setting DIMLFAC = 3.5
    let mut rec = ExtendedDataRecord::new("ACAD");
    rec.add_value(XDataValue::String("DSTYLE".to_string()));
    rec.add_value(XDataValue::ControlString("{".to_string()));
    rec.add_value(XDataValue::Integer16(144));
    rec.add_value(XDataValue::Real(3.5));
    rec.add_value(XDataValue::ControlString("}".to_string()));
    dl.base.common.extended_data.add_record(rec);

    // Verify dimension_text_middle_wcs transforms flipped -Z OCS correctly
    let dim = Dimension::Linear(dl);
    assert_eq!(dimension::dimension_text_middle_wcs(&dim), Some((-50.0, 12.0)));

    assert_eq!(dimension::resolve_dimlfac(&doc, &dim), Some(3.5));

    let k_geom = dimension::extract_dimension_geometry(
        &doc,
        &dim,
        100.0,
        None,
        true,
        |x, y| Some([x, y]),
        |dx, dy| {
            let l = dx.hypot(dy);
            (l > 1e-12).then_some([dx / l, dy / l])
        },
    );
    assert_eq!(k_geom.dimension_type, "linear");
    assert_eq!(k_geom.dimlfac, Some(3.5));
    assert_eq!(k_geom.text_middle_point, Some([-50.0, 12.0]));
    let gfx = k_geom.graphics.as_ref().expect("graphics");
    assert_eq!(gfx.lines.len(), 2); // 1 Line + 1 LwPolyline segment
    assert_eq!(gfx.solids.len(), 1);
    assert_eq!(gfx.arcs.len(), 1);

    // Add to document and verify NormalizedScene builds the exact same DimensionGeometry type
    doc.add_entity(EntityType::Dimension(Box::new(dim)))
        .expect("add dimension");
    let scene =
        build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).expect("scene");
    let dim_ent = scene
        .entities
        .iter()
        .find(|e| e.etype == "DIMENSION")
        .expect("scene dimension");
    let s_geom: &dimension::DimensionGeometry =
        dim_ent.dimension.as_deref().expect("scene dim geom");
    assert_eq!(s_geom.dimension_type, k_geom.dimension_type);
    assert_eq!(s_geom.dimlfac, k_geom.dimlfac);
    assert_eq!(s_geom.text_middle_point, k_geom.text_middle_point);
    assert_eq!(s_geom.defpoint1, k_geom.defpoint1);
    assert_eq!(s_geom.defpoint2, k_geom.defpoint2);

    // Angular dimensions never resolve linear DIMLFAC
    let ang = Dimension::Angular2Ln(DimensionAngular2Ln::new(
        Vector3::new(0.0, 0.0, 0.0),
        Vector3::new(10.0, 0.0, 0.0),
        Vector3::new(0.0, 10.0, 0.0),
    ));
    let ang_geom = dimension::extract_dimension_geometry(
        &doc,
        &ang,
        90.0,
        None,
        false,
        |x, y| Some([x, y]),
        |_, _| None,
    );
    assert_eq!(ang_geom.dimension_type, "angular_2ln");
    assert_eq!(ang_geom.dimlfac, None);
    assert_eq!(ang_geom.angle_deg, Some(90.0));
}
