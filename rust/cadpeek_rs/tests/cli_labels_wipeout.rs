#![cfg(feature = "cli")]

use _rust_core::svg_labels::{export_labels_json, SvgLabelOpts};
use acadrust::{
    entities::{Insert, MText, Text, Viewport, Wipeout},
    tables::BlockRecord,
    CadDocument, DxfWriter, EntityType, Vector2, Vector3,
};
use serde_json::Value;
use std::{fs, process::Command};

fn mask(x0: f64, x1: f64) -> EntityType {
    let ring = [(x0, -8.), (x1, -8.), (x1, 8.), (x0, 8.)].map(|(x, y)| Vector2::new(x, y));
    EntityType::Wipeout(Wipeout::polygonal(&ring, 0.))
}

fn drawing() -> CadDocument {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("NOTE");
    block.handle = doc.allocate_handle();
    let mut note = Text::with_value("OLD", Vector3::ZERO).with_height(2.);
    note.common.owner_handle = block.handle;
    doc.block_records.add(block).unwrap();
    doc.add_entity(EntityType::Text(note)).unwrap();
    let insert = |x| EntityType::Insert(Insert::new("NOTE", Vector3::new(x, 0., 0.)));
    doc.add_entity(insert(0.)).unwrap();
    // The first instance is covered jointly, the second is drawn over both masks.
    doc.add_entity(mask(-10., 2.)).unwrap();
    doc.add_entity(mask(2., 20.)).unwrap();
    doc.add_entity(insert(1.)).unwrap();
    // Only the left edge of this occurrence is covered.
    doc.add_entity(insert(50.)).unwrap();
    doc.add_entity(mask(42., 50.5)).unwrap();
    doc
}

#[test]
fn wipeout_filters_individual_occurrences_in_both_label_exports() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join(".git")).unwrap();
    let path = root.join("notes.dxf");
    DxfWriter::new(&drawing()).write_to_file(&path).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .current_dir(root)
        .args([
            "render",
            "notes.dxf",
            "-o",
            "notes.png",
            "--labels-json",
            "labels.json",
            "--bbox=-15,-15,70,15",
            "--max-px",
            "850",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let png: Value = serde_json::from_slice(&fs::read(root.join("labels.json")).unwrap()).unwrap();
    let sidecar = root.join("only.json");
    let only = export_labels_json(&SvgLabelOpts {
        path: path.to_str().unwrap(),
        out_json_path: sidecar.to_str().unwrap(),
        layout: "Model",
        auto_rotate: false,
        bbox_override: Some((-15., -15., 70., 15.)),
        rendered_width: 850,
        rendered_height: 300,
        rendered_bbox: [-15., -15., 70., 15.],
        layers: None,
        font_path: None,
        shx_dir: None,
    })
    .unwrap();
    assert_eq!(only.label_count, 2);
    assert_eq!(png["label_count"], 2);
    for (i, x) in [1., 50.].into_iter().enumerate() {
        assert_eq!(only.labels[i].text, "OLD");
        assert_eq!(only.labels[i].world_xy, [x, 0.]);
        assert_eq!(png["labels"][i]["world_xy"][0], x);
    }
}

#[test]
fn only_visible_runs_count_toward_multiline_label_occlusion() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("lines.dxf");
    let output = dir.path().join("labels.json");
    for (y, masks, expected) in [
        // Only the first line intersects the viewport.
        (12., vec![(3., 20.)], 0),
        // The second and third lines remain visible.
        (100., vec![(86., 110.)], 1),
        // Each line is covered, with unmasked gaps between lines.
        (100., vec![(88., 107.), (54., 74.), (21., 41.)], 0),
    ] {
        let mut doc = CadDocument::new();
        doc.add_layout("Sheet").unwrap();
        let mut vp = Viewport::new();
        vp.id = 2;
        vp.dxf_status = Some(2);
        vp.center = Vector3::new(120., 200., 0.);
        vp.width = 150.;
        vp.height = 180.;
        vp.view_center = Vector3::ZERO;
        vp.view_target = Vector3::new(75., 90., 0.);
        vp.view_direction = Vector3::UNIT_Z;
        vp.view_height = 180.;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Sheet")
            .unwrap();

        let mut note = MText::new();
        note.value = r"FIRST\PSECOND\PTHIRD".into();
        note.insertion_point = Vector3::new(30., y, 0.);
        note.height = 5.;
        note.rectangle_width = 100.;
        note.line_spacing_factor = 4.;
        doc.add_entity(EntityType::MText(Box::new(note))).unwrap();
        for (lo, hi) in masks {
            let ring =
                [(15., lo), (130., lo), (130., hi), (15., hi)].map(|(x, y)| Vector2::new(x, y));
            doc.add_entity(EntityType::Wipeout(Wipeout::polygonal(&ring, 0.)))
                .unwrap();
        }
        DxfWriter::new(&doc).write_to_file(&input).unwrap();
        let result = export_labels_json(&SvgLabelOpts {
            path: input.to_str().unwrap(),
            out_json_path: output.to_str().unwrap(),
            layout: "Sheet",
            auto_rotate: false,
            bbox_override: Some((0., 0., 400., 400.)),
            rendered_width: 1200,
            rendered_height: 1200,
            rendered_bbox: [0., 0., 400., 400.],
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .unwrap();
        assert_eq!(result.labels.len(), expected, "anchor y={y}");
        if expected == 1 {
            assert_eq!(result.labels[0].text, "FIRST\nSECOND\nTHIRD");
        }
    }
}

fn rect_mask(x0: f64, y0: f64, x1: f64, y1: f64) -> EntityType {
    let ring = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(x, y)| Vector2::new(x, y));
    EntityType::Wipeout(Wipeout::polygonal(&ring, 0.))
}

#[test]
fn a_seam_between_masks_keeps_the_label() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("seam.dxf");
    let output = dir.path().join("labels.json");
    for (masks, expected) in [
        // A 0.1 px vertical seam through the glyphs.
        ([(-10., -8., 1., 8.), (1.01, -8., 20., 8.)], 1),
        // A 0.1 px horizontal seam through the glyphs.
        ([(-10., -8., 20., 1.), (-10., 1.01, 20., 8.)], 1),
        // The same masks overlapping instead leave nothing visible.
        ([(-10., -8., 1.01, 8.), (1., -8., 20., 8.)], 0),
        ([(-10., -8., 20., 1.01), (-10., 1., 20., 8.)], 0),
    ] {
        let mut doc = CadDocument::new();
        let note = Text::with_value("OLD", Vector3::ZERO).with_height(2.);
        doc.add_entity(EntityType::Text(note)).unwrap();
        for (x0, y0, x1, y1) in masks {
            doc.add_entity(rect_mask(x0, y0, x1, y1)).unwrap();
        }
        DxfWriter::new(&doc).write_to_file(&input).unwrap();
        let result = export_labels_json(&SvgLabelOpts {
            path: input.to_str().unwrap(),
            out_json_path: output.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            bbox_override: Some((-15., -15., 70., 15.)),
            rendered_width: 850,
            rendered_height: 300,
            rendered_bbox: [-15., -15., 70., 15.],
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .unwrap();
        assert_eq!(result.labels.len(), expected, "masks {masks:?}");
        if expected == 1 {
            assert_eq!(result.labels[0].text, "OLD");
        }
    }
}

fn star_mask(cx: f64, cy: f64, r: f64) -> EntityType {
    let ring: Vec<Vector2> = (0..5)
        .map(|k| {
            let t = std::f64::consts::FRAC_PI_2 + f64::from(k) * 4. * std::f64::consts::PI / 5.;
            Vector2::new(cx + r * t.cos(), cy + r * t.sin())
        })
        .collect();
    EntityType::Wipeout(Wipeout::polygonal(&ring, 0.))
}

#[test]
fn a_label_in_an_even_odd_wipeout_core_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("star.dxf");
    let output = dir.path().join("labels.json");
    // Every renderer fills WIPEOUT masks under the even-odd rule, so the winding-2
    // core of a one-ring pentagram is painted empty and the label there stays visible.
    for (patched, expected) in [(false, 1), (true, 0)] {
        let mut doc = CadDocument::new();
        let note = Text::with_value("OLD", Vector3::ZERO).with_height(2.);
        doc.add_entity(EntityType::Text(note)).unwrap();
        doc.add_entity(star_mask(2., 1., 40.)).unwrap();
        if patched {
            doc.add_entity(rect_mask(-8., -8., 12., 10.)).unwrap();
        }
        DxfWriter::new(&doc).write_to_file(&input).unwrap();
        let result = export_labels_json(&SvgLabelOpts {
            path: input.to_str().unwrap(),
            out_json_path: output.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            bbox_override: Some((-50., -50., 50., 50.)),
            rendered_width: 1000,
            rendered_height: 1000,
            rendered_bbox: [-50., -50., 50., 50.],
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .unwrap();
        assert_eq!(result.labels.len(), expected, "patched={patched}");
        if expected == 1 {
            assert_eq!(result.labels[0].text, "OLD");
        }
    }
}
