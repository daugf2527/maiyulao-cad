use crate::batch_frames::export_frames_unified_with_cad_rs;
use acadrust::entities::{Circle, Line, LwPolyline, Text, Viewport};
use acadrust::{CadDocument, DxfWriter, EntityType, Handle, Vector2, Vector3};

fn sheets() -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    doc.add_entity(EntityType::Line(Line::from_coords(
        10000., 20000., 0., 30000., 20000., 0.,
    )))
    .unwrap();
    doc.add_entity(EntityType::Circle(Circle::from_coords(
        13000., 22000., 0., 1000.,
    )))
    .unwrap();
    doc.add_entity(EntityType::Text(
        Box::new(Text::with_value("MODEL-ONLY".to_string(), Vector3::new(12000., 16500., 0.))
            .with_height(500.)),
    ))
    .unwrap();
    for (id, x, label) in [(2, 0., "SHEET-A"), (3, 1000., "SHEET-B")] {
        let mut frame = LwPolyline::new();
        frame.close();
        for (dx, y) in [(0., 0.), (841., 0.), (841., 594.), (0., 594.)] {
            frame.add_point(Vector2::new(x + dx, y));
        }
        doc.add_entity_to_layout(EntityType::LwPolyline(frame), "Layout1")
            .unwrap();
        let mut vp = Viewport::with_size(Vector3::new(x + 420., 300., 0.), 600., 400.);
        vp.id = id;
        vp.view_center = Vector3::new(20000., 20000., 0.);
        vp.view_height = 40000.;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
            .unwrap();
        for (y, value) in [(20., "1:100"), (45., label), (70., "PLAN")] {
            let text =
                Text::with_value(value.to_string(), Vector3::new(x + 620., y, 0.)).with_height(10.);
            doc.add_entity_to_layout(EntityType::Text(Box::new(text)), "Layout1")
                .unwrap();
        }
    }
    doc
}

fn clipped_sheets() -> (CadDocument, Handle, Handle) {
    let mut doc = sheets();
    let mut layer = acadrust::Layer::new("HIDDEN");
    layer.handle = doc.allocate_handle();
    let frozen = layer.handle;
    doc.layers.add(layer).unwrap();
    let clip = doc
        .add_entity_to_layout(
            EntityType::Circle(Circle::from_coords(420., 300., 0., 180.)),
            "Layout1",
        )
        .unwrap();
    for entity in doc.entities_mut() {
        if let EntityType::Viewport(v) = entity {
            if v.id == 2 {
                v.clip_boundary_handle = clip;
                v.status.non_rectangular_clipping = true;
                v.freeze_layer(frozen);
            }
        }
    }
    (doc, clip, frozen)
}

fn add_hidden_inserts(doc: &mut CadDocument) {
    use acadrust::{entities::Insert, tables::BlockRecord, Layer};
    for name in ["OFF", "FROZEN"] {
        let mut layer = Layer::new(name);
        layer.handle = doc.allocate_handle();
        layer.flags.off = name == "OFF";
        layer.flags.frozen = name == "FROZEN";
        doc.layers.add(layer).unwrap();
    }
    for name in ["ALL_OFF", "ALL_FROZEN", "MIXED"] {
        let mut block = BlockRecord::new(name);
        block.handle = doc.allocate_handle();
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        let owner = block.handle;
        doc.block_records.add(block).unwrap();
        let mut hidden = Line::from_coords(0., 0., 0., 10., 10., 0.);
        hidden.common.layer = if name == "ALL_OFF" { "OFF" } else { "FROZEN" }.into();
        hidden.common.owner_handle = owner;
        doc.add_entity(EntityType::Line(hidden)).unwrap();
        if name == "MIXED" {
            // Only the frozen child intersects the sheet and the projected model window.
            let mut visible = Line::from_coords(0., 60000., 0., 10., 60010., 0.);
            visible.common.owner_handle = owner;
            doc.add_entity(EntityType::Line(visible)).unwrap();
        }
        let at = |x, y| EntityType::Insert(Box::new(Insert::new(name, Vector3::new(x, y, 0.))));
        doc.add_entity_to_layout(at(200., 250.), "Layout1").unwrap();
        doc.add_entity(at(20000., 20000.)).unwrap();
        doc.add_entity(at(20000., 120000.)).unwrap();
    }
}

fn insert_names<'a>(entities: &[&'a EntityType]) -> Vec<&'a str> {
    let mut names: Vec<_> = entities
        .iter()
        .filter_map(|e| cad_kernel::as_insert(e).map(|i| i.block_name.as_str()))
        .collect();
    names.sort_unstable();
    names
}

#[test]
fn split_frames_paper_viewports_keep_model_and_isolate_sheets() {
    use acadrust::{DwgReader, DxfReader};
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("sheets.dxf");
    let (mut doc, clip, frozen) = clipped_sheets();
    add_hidden_inserts(&mut doc);
    doc.add_entity(EntityType::Text(
        Box::new(Text::with_value("OUTSIDE".to_string(), Vector3::new(100000., 100000., 0.))
            .with_height(500.)),
    ))
    .unwrap();
    DxfWriter::new(&doc).write_to_file(&src).unwrap();
    for format in ["dxf", "dwg"] {
        let result = export_frames_unified_with_cad_rs(
            src.to_str().unwrap(),
            "Layout1",
            false,
            None,
            None,
            tmp.path().to_str(),
            format,
            "color",
            800,
            100,
            None,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(result.items.len(), 2);
        for item in result.items {
            assert!(item.error.is_none(), "{format}: {:?}", item.error);
            let path = item.cad_path.unwrap();
            let saved = if format == "dwg" {
                DwgReader::from_file(path).unwrap().read().unwrap()
            } else {
                DxfReader::from_file(path).unwrap().read().unwrap()
            };
            let states = crate::build_layer_states(&saved);
            let (_, _, paper, _) =
                crate::resolve_active_layout(&saved, "Layout1", &states).unwrap();
            let (_, _, model, _) = crate::resolve_active_layout(&saved, "Model", &states).unwrap();
            let first = item.bbox[0] < 500.;
            assert!(states["frozen"].frozen && states["off"].off, "{format}");
            let blocks = ["ALL_FROZEN", "ALL_OFF", "MIXED"];
            assert_eq!(insert_names(&model), blocks, "{format} model");
            let expected: &[&str] = if first { &blocks } else { &[] };
            assert_eq!(insert_names(&paper), expected, "{format} paper");
            let views: Vec<_> = paper
                .iter()
                .filter_map(|e| match e {
                    EntityType::Viewport(vp) if vp.id >= 2 => Some(vp),
                    _ => None,
                })
                .collect();
            assert_eq!(views.len(), 1, "{format}: missing or foreign viewport");
            assert_eq!(views[0].center.x, if first { 420. } else { 1420. });
            assert_eq!(views[0].view_height, 40000.);
            if first {
                assert_eq!(views[0].frozen_layers, [frozen]);
                assert_eq!(views[0].clip_boundary_handle, clip);
                assert!(
                    matches!(saved.get_entity(clip), Some(EntityType::Circle(c)) if c.radius == 180.)
                );
            } else {
                assert!(views[0].clip_boundary_handle.is_null());
                assert!(views[0].frozen_layers.is_empty());
                assert!(saved.get_entity(clip).is_none());
            }
            for (name, here) in [("SHEET-A", first), ("SHEET-B", !first), ("PLAN", true)] {
                assert_eq!(
                    paper
                        .iter()
                        .any(|e| matches!(e, EntityType::Text(t) if t.value == name)),
                    here
                );
            }
            assert!(model
                .iter()
                .any(|e| matches!(e, EntityType::Line(l) if l.end.x - l.start.x == 20000.)));
            assert!(model
                .iter()
                .any(|e| matches!(e, EntityType::Circle(c) if c.radius == 1000.)));
            assert!(model
                .iter()
                .any(|e| matches!(e, EntityType::Text(t) if t.value == "MODEL-ONLY")));
            assert!(!model
                .iter()
                .any(|e| matches!(e, EntityType::Text(t) if t.value == "OUTSIDE")));
        }
    }
}

#[test]
fn split_readback_rejects_changed_geometry_even_when_the_handles_survive() {
    let doc = sheets();
    let layers = crate::build_layer_states(&doc);
    let (_, paper, ents, _) = crate::resolve_active_layout(&doc, "Layout1", &layers).unwrap();
    let views = super::FrameViews::build(&doc, &ents, &layers, (1., 0.)).unwrap();
    let selected = views.select([0., 0., 841., 594.]).unwrap();
    selected.verify(&doc, &doc, paper).unwrap();

    for change in ["radius", "endpoint", "label", "layer", "visibility"] {
        let mut changed = doc.clone();
        for e in changed.entities_mut() {
            match (change, e) {
                ("radius", EntityType::Circle(c)) => c.radius *= 2.,
                ("endpoint", EntityType::Line(l)) => l.end.x -= 100.,
                ("label", EntityType::Text(t)) if t.value == "MODEL-ONLY" => t.value.clear(),
                ("layer", EntityType::Line(l)) => l.common.layer = "other".into(),
                ("visibility", EntityType::Line(l)) => l.common.invisible = true,
                _ => {}
            }
        }
        assert!(
            selected.verify(&doc, &changed, paper).is_err(),
            "accepted changed {change}"
        );
    }
}

#[test]
fn split_readback_rejects_a_changed_clip_before_replacing_an_existing_file() {
    let (doc, clip, _) = clipped_sheets();
    let layers = crate::build_layer_states(&doc);
    let (_, paper, ents, _) = crate::resolve_active_layout(&doc, "Layout1", &layers).unwrap();
    let views = super::FrameViews::build(&doc, &ents, &layers, (1., 0.)).unwrap();
    let selected = views.select([0., 0., 841., 594.]).unwrap();
    selected.verify(&doc, &doc, paper).unwrap();
    let mut changed = doc.clone();
    if let Some(EntityType::Circle(boundary)) = changed.get_entity_mut(clip) {
        boundary.radius *= 0.5;
    }
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("sheet.dxf");
    std::fs::write(&path, b"prior output").unwrap();
    let failed = crate::writeback::publish_document_checked_typed(
        &path,
        false,
        crate::writeback::PublishMode::Replace,
        None,
        &changed,
        |saved| selected.verify(&doc, saved, paper),
    )
    .unwrap_err();
    assert!(failed.message().contains("changed viewport"), "{failed:?}");
    assert_eq!(std::fs::read(&path).unwrap(), b"prior output");
}

#[test]
fn touching_sheet_viewport_on_shared_border_is_excluded() {
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Line(Line::from_coords(
        10000., 20000., 0., 30000., 20000., 0.,
    )))
    .unwrap();
    for (id, vp_x) in [(2, 420.), (3, 1041.)] {
        let mut vp = Viewport::with_size(Vector3::new(vp_x, 300., 0.), 400., 400.);
        vp.id = id;
        vp.view_center = Vector3::new(20000., 20000., 0.);
        vp.view_height = 40000.;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
            .unwrap();
    }
    let layers = crate::build_layer_states(&doc);
    let (_, _, ents, _) = crate::resolve_active_layout(&doc, "Layout1", &layers).unwrap();
    let views = super::FrameViews::build(&doc, &ents, &layers, (1., 0.)).unwrap();
    let selected = views.select([0., 0., 841., 594.]).unwrap();
    assert_eq!(selected.views.len(), 1);
    assert_eq!(selected.views[0].id, 2);
}
