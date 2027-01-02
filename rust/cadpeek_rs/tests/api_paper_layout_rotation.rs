//! #1483: the frame must retain the viewport, even if its labels dominate the sheet.
use _rust_core::{
    batch_frames::detect_frames_from_loaded, inspect_doc_rs, load_cad_doc, ProbeInfo,
};
use acadrust::entities::{Text, Viewport};
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, EntityType, Vector3};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};
use std::path::Path;

fn sheet(plot_rotation: i16, width: f64, angle: f64) -> CadDocument {
    let mut doc = CadDocument::new();
    let handle = doc.add_layout("Print").unwrap();
    let ObjectType::Layout(layout) = doc.objects.get_mut(&handle).unwrap() else {
        unreachable!()
    };
    layout.paper_width = width;
    layout.paper_height = 297.;
    layout.plot_paper_units = 1;
    layout.plot_rotation = plot_rotation;

    let mut vp = Viewport::with_size(Vector3::new(100., 70., 0.), 180., 120.);
    vp.id = 2;
    vp.view_height = 120.;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Print")
        .unwrap();
    let mut text = Text::with_value("A long rotated column heading", Vector3::new(80., 60., 0.));
    text.rotation = angle;
    doc.add_entity_to_layout(EntityType::Text(Box::new(text.clone())), "Print")
        .unwrap();
    doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    doc
}

#[test]
fn physical_paper_rejects_oblique_votes_but_model_and_unsized_layouts_still_rotate() {
    for plot in 0..=3 {
        let doc = sheet(plot, 210., FRAC_PI_4);
        let out = inspect_doc_rs("sheet.dxf", &doc, ProbeInfo::default(), "Print", false).unwrap();
        assert_eq!(out.layout_rot_rad, 0., "plot {plot}");
    }
    let doc = sheet(1, 0., FRAC_PI_4);
    for layout in ["Model", "Print"] {
        let out = inspect_doc_rs("sheet.dxf", &doc, ProbeInfo::default(), layout, false).unwrap();
        assert!(
            (out.layout_rot_rad - FRAC_PI_4).abs() < 1e-12,
            "{layout}: {}",
            out.layout_rot_rad
        );
    }
}

#[test]
fn quarter_turn_preserves_the_viewport_in_the_canonical_frame() {
    for (plot, angle) in [(1, FRAC_PI_2), (2, PI), (3, -FRAC_PI_2)] {
        let doc = sheet(plot, 210., angle);
        let out = inspect_doc_rs("sheet.dxf", &doc, ProbeInfo::default(), "Print", false).unwrap();
        assert!((out.layout_rot_rad - angle).cos() > 1. - f64::EPSILON);
        let b = out.sheet_bbox.unwrap();
        assert!(b.width >= 180. && b.height >= 120.);
        let c = out.layout_canon_bbox.unwrap();
        let expected = match plot {
            1 => [b.ymin, -b.xmax, b.ymax, -b.xmin],
            2 => [-b.xmax, -b.ymax, -b.xmin, -b.ymin],
            _ => [-b.ymax, b.xmin, -b.ymin, b.xmax],
        };
        assert_eq!([c.xmin, c.ymin, c.xmax, c.ymax], expected);
    }
}

#[test]
fn fill_patterns_and_grayscales_keep_the_entire_sheet() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/plot_screening_and_fill_patterns.dwg");
    let (doc, probe) = load_cad_doc(&path).unwrap();
    let path = path.to_str().unwrap();
    for layout in ["Fill Patterns", "Grayscales"] {
        for auto in [true, false] {
            let out = inspect_doc_rs(path, &doc, probe.clone(), layout, auto).unwrap();
            let frames = detect_frames_from_loaded(path, &doc, &out, layout, auto).unwrap();
            let b = out.sheet_bbox.unwrap();
            assert_eq!(frames.frames.len(), 1);
            assert_eq!(
                frames.frames[0].bbox,
                [b.xmin, b.ymin, b.xmax, b.ymax],
                "{layout}, auto={auto}"
            );
            assert_eq!(out.layout_rot_rad, 0.);
        }
    }
}
