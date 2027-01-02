use acadrust::{
    entities::Insert, tables::BlockRecord, CadDocument, DxfWriter, EntityType, Line, Vector3,
};

fn drawing(nested: &str, missing: bool) -> CadDocument {
    let mut doc = CadDocument::new();
    for name in ["OUTER", "LEAF"] {
        let mut block = BlockRecord::new(name);
        block.handle = doc.allocate_handle();
        doc.block_records.add(block).unwrap();
    }
    let mut child = Insert::new(nested, Vector3::ZERO);
    child.common.owner_handle = doc.block_records.get("OUTER").unwrap().handle;
    doc.add_entity(EntityType::Insert(Box::new(child))).unwrap();
    let mut line = Line::from_coords(0., 0., 0., 0., 5., 0.);
    line.common.owner_handle = doc.block_records.get("LEAF").unwrap().handle;
    doc.add_entity(EntityType::Line(line)).unwrap();
    doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 10., 0., 0.)))
        .unwrap();
    for x in [10., 20.] {
        doc.add_entity(EntityType::Insert(Box::new(Insert::new(
            "OUTER",
            Vector3::new(x, 0., 0.),
        ))))
        .unwrap();
    }
    if missing {
        doc.add_entity(EntityType::Insert(Box::new(Insert::new(
            "MISSING_TOP",
            Vector3::ZERO,
        ))))
        .unwrap();
    }
    doc
}

#[test]
fn unresolved_inserts_report_visible_references_and_distinct_names() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("missing.dxf");
    let doc = drawing("MISSING_NESTED", true);
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let file = path.to_str().unwrap();
    let inspected = crate::inspect_impl(file, "Model", false).unwrap();
    let reason = "unresolved_block_refs(3)";
    assert_eq!(
        inspected.warning_counts.get("unresolved_block_refs"),
        Some(&3)
    );
    assert_eq!(
        inspected.warning_samples["unresolved_block_refs"],
        ["MISSING_NESTED", "MISSING_TOP"]
    );
    assert!(inspected.degraded && inspected.degraded_reasons.iter().any(|r| r == reason));
    assert_eq!(inspected.cycle_refs_count, 0);
    let stats = crate::stats_impl(file, "Model", false, None, None).unwrap();
    assert_eq!(stats.total_linear_length, 10.);
    assert_eq!(
        stats.unresolved_block_names,
        ["MISSING_NESTED", "MISSING_TOP"]
    );
    assert!(stats.degraded && stats.degraded_reasons.iter().any(|r| r == reason));
    assert_ne!(stats.area_certainty, crate::scene_ir::AreaCertainty::Exact);
    let audited = crate::topology::audit_impl(file, "Model", false).unwrap();
    assert!(audited.degradation.reasons().iter().any(|r| r == reason));
    assert_eq!(audited.unresolved_block_names, stats.unresolved_block_names);
    let rich =
        crate::rich_ir::normalize::build_rich_scene_ir(&doc, &path, "Model", false, None).unwrap();
    assert_eq!(rich.unresolved_block_refs, 3);
    assert!(rich
        .to_canonical_scene()
        .diagnostics
        .degraded_reasons
        .iter()
        .any(|r| r == reason));
    let rows = crate::scene_ir::query_scene_entities_rs(
        file,
        "Model",
        &crate::scene_ir::SceneQueryFilter::default(),
        false,
        50,
    )
    .unwrap();
    assert!(rows.degraded_reasons.iter().any(|r| r == reason));
}

#[test]
fn hybrid_inspect_merges_paper_space_unresolved_inserts_only_when_paper_is_merged() {
    use acadrust::objects::{Layout, ObjectType};
    let mut doc = drawing("LEAF", false);
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("MISSING_TOP", Vector3::ZERO))))
        .unwrap();
    let ps_h = doc.block_records.get("*Paper_Space").unwrap().handle;
    if !doc.objects.values().any(|o| {
        matches!(o, ObjectType::Layout(l) if l.block_record == ps_h)
    }) {
        let ly_h = doc.allocate_handle();
        let mut ly = Layout::new("Layout1");
        ly.handle = ly_h;
        ly.block_record = ps_h;
        doc.objects.insert(ly_h, ObjectType::Layout(Box::new(ly)));
    }
    // Case-variant of a Model-space name plus a paper-only name: references are counted per
    // INSERT, while samples stay deduplicated across both walks.
    let mut paper = Vec::new();
    for name in ["missing_top", "MISSING_PAPER"] {
        paper.push(
            doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::new(5., 5., 0.)))))
                .unwrap(),
        );
    }
    paper.push(
        doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 50., 0., 0.)))
            .unwrap(),
    );
    let note = acadrust::entities::Text::with_value("SHEET NOTE".to_string(), Vector3::ZERO)
        .with_height(2.5);
    paper.push(doc.add_entity(EntityType::Text(Box::new(note))).unwrap());
    if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
        ms.entity_handles.retain(|h| !paper.contains(h));
    }
    doc.block_records
        .iter_mut()
        .find(|br| br.handle == ps_h)
        .unwrap()
        .entity_handles
        .extend(paper);

    let unresolved = |out: &crate::InspectOutput| {
        let reasons: Vec<_> = out
            .degraded_reasons
            .iter()
            .filter(|r| r.starts_with("unresolved_block_refs("))
            .cloned()
            .collect();
        assert!(
            !out.degraded_reasons.iter().any(|r| r == "titleblock_pslg_budget_capped"),
            "{:?}",
            out.degraded_reasons
        );
        (
            out.warning_counts.get("unresolved_block_refs").copied(),
            out.warning_samples.get("unresolved_block_refs").cloned(),
            reasons,
        )
    };
    let hybrid =
        crate::inspect_doc_rs("hybrid.dxf", &doc, crate::ProbeInfo::default(), "auto", false)
            .unwrap();
    assert_eq!(hybrid.paper_layouts_summary.len(), 1, "Model must stay active");
    let (count, names, reasons) = unresolved(&hybrid);
    assert_eq!(count, Some(3));
    assert_eq!(names.unwrap(), ["MISSING_TOP", "MISSING_PAPER"]);
    assert_eq!(reasons, ["unresolved_block_refs(3)"]);
    assert!(hybrid.degraded);

    let model =
        crate::inspect_doc_rs("hybrid.dxf", &doc, crate::ProbeInfo::default(), "Model", false)
            .unwrap();
    let (count, names, reasons) = unresolved(&model);
    assert_eq!(count, Some(1), "explicit Model never merges PaperSpace content");
    assert_eq!(names.unwrap(), ["MISSING_TOP"]);
    assert_eq!(reasons, ["unresolved_block_refs(1)"]);
}

#[test]
fn unresolved_inserts_exclude_valid_children_and_cycles() {
    let tmp = tempfile::tempdir().unwrap();
    for (nested, cycles) in [("LEAF", false), ("OUTER", true)] {
        let path = tmp.path().join(format!("{nested}.dxf"));
        DxfWriter::new(&drawing(nested, false))
            .write_to_file(&path)
            .unwrap();
        let file = path.to_str().unwrap();
        let inspected = crate::inspect_impl(file, "Model", false).unwrap();
        assert_eq!(inspected.cycle_refs_count > 0, cycles);
        assert!(!inspected
            .warning_counts
            .contains_key("unresolved_block_refs"));
        let stats = crate::stats_impl(file, "Model", false, None, None).unwrap();
        assert!(!stats
            .degraded_reasons
            .iter()
            .any(|r| r.starts_with("unresolved_block_refs(")));
        if !cycles {
            assert_eq!(stats.total_linear_length, 20.);
        }
    }
}

#[test]
fn unresolved_inserts_limit_examples_but_count_all_visible_references() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("many.dxf");
    let mut doc = drawing("LEAF", false);
    for i in 0..15 {
        let mut ins = Insert::new(format!("MISSING_{i}"), Vector3::ZERO);
        ins.common.invisible = i == 0;
        doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
    }
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let inspected = crate::inspect_impl(path.to_str().unwrap(), "Model", false).unwrap();
    assert_eq!(inspected.warning_counts["unresolved_block_refs"], 14);
    let names = &inspected.warning_samples["unresolved_block_refs"];
    assert_eq!(names.len(), 8);
    assert!(!names.iter().any(|n| n == "MISSING_0"));
}

#[test]
fn unresolved_inserts_degrade_vector_outputs_without_discarding_valid_geometry() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("export.dxf");
    let mut doc = drawing("MISSING_NESTED", true);
    doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 0., 10., 0.)))
        .unwrap();
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let path = path.to_str().unwrap();
    let reason = "unresolved_block_refs(3)";
    let (svg, bytes) = crate::svg_labels::export_svg_to_vec(&crate::svg_labels::SvgExportMemOpts {
        path,
        layout: "Model",
        auto_rotate: false,
        theme: "light",
        bbox_override: None,
        max_px: 300,
        ctb_path: None,
        layers: None,
        font_path: None,
        shx_dir: None,
    })
    .unwrap();
    assert!(svg.degraded && svg.degraded_reasons.iter().any(|r| r == reason));
    assert!(svg.elements_written > 0 && !bytes.is_empty());
    let (pdf, bytes) = crate::pdf_export::export_pdf_to_vec(&crate::pdf_export::PdfExportMemOpts {
        path,
        layout: "Model",
        auto_rotate: false,
        theme: "light",
        bbox_opt: None,
        font_path: None,
        ctb_path: None,
        coord_grid: false,
        layers: None,
        physical: false,
        stb_layers: None,
        shx_dir: None,
    })
    .unwrap();
    assert!(pdf.degraded && pdf.degraded_reasons.iter().any(|r| r == reason));
    assert_eq!(pdf.total_pages, 1);
    assert!(bytes.starts_with(b"%PDF-"));
}

/// A missing block definition withholds geometry exactly like a missing XREF, so `measure` and
/// `audit` must withdraw net, gross and closed areas the same way and keep only the lower bound.
#[test]
fn unresolved_inserts_withdraw_areas_like_missing_xrefs() {
    use acadrust::entities::{LwPolyline, LwVertex};
    let tmp = tempfile::tempdir().unwrap();
    let mut areas = Vec::new();
    for case in ["clean", "missing_block", "missing_xref"] {
        let mut doc = CadDocument::new();
        let mut square = LwPolyline::new();
        square.is_closed = true;
        square.vertices = [(0., 0.), (10., 0.), (10., 10.), (0., 10.)]
            .into_iter()
            .map(|(x, y)| LwVertex::from_coords(x, y))
            .collect();
        doc.add_entity(EntityType::LwPolyline(square)).unwrap();
        if case == "missing_xref" {
            let mut xr = BlockRecord::new("XR");
            xr.handle = doc.allocate_handle();
            xr.flags.is_xref = true;
            xr.xref_path = "absent_reference.dxf".to_string();
            doc.block_records.add(xr).unwrap();
        }
        let target = if case == "missing_block" { "GONE" } else { "XR" };
        if case != "clean" {
            doc.add_entity(EntityType::Insert(Box::new(Insert::new(target, Vector3::new(20., 0., 0.)))))
                .unwrap();
        }
        let path = tmp.path().join(format!("{case}.dxf"));
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        let file = path.to_str().unwrap();
        let stats = crate::stats_impl(file, "Model", false, None, None).unwrap();
        let audit = crate::topology::audit_impl(file, "Model", false).unwrap();
        areas.push((
            case,
            stats.total_net_area,
            stats.total_gross_area,
            stats.total_gross_area_lower_bound,
            stats.total_closed_area,
            stats.loops_incomplete,
            audit.total_net_area_cad,
            audit.total_gross_area_cad,
            audit.total_gross_area_cad_lower_bound,
            audit.loops_incomplete,
        ));
    }
    let exact = Some(100.);
    assert_eq!(
        areas[0],
        ("clean", exact, exact, None, exact, false, exact, exact, None, false)
    );
    for case in &areas[1..] {
        assert_eq!(
            (case.1, case.2, case.3, case.4, case.5),
            (None, None, exact, None, true),
            "measure {}",
            case.0
        );
        assert_eq!(
            (case.6, case.7, case.8, case.9),
            (None, None, exact, true),
            "audit {}",
            case.0
        );
    }
}

/// One paper layout must report the same number of unresolved references from `stats`, the
/// Rich IR used by renders, SVG and PDF, whether each viewport's ModelSpace comes from a shared
/// snapshot, a snapshot that cannot be translated exactly (the spline forces a fresh walk) or a
/// walk of its own (a different frozen set gives the second viewport its own signature).
#[test]
fn paper_layout_unresolved_counts_agree_across_stats_rich_ir_and_exports() {
    use acadrust::entities::{Spline, Viewport};
    use acadrust::tables::Layer;
    let tmp = tempfile::tempdir().unwrap();
    let expected = "unresolved_block_refs(2)";
    let unresolved = |reasons: &[String], what: &str, case: &str| {
        let found: Vec<_> =
            reasons.iter().filter(|r| r.starts_with("unresolved_block_refs(")).collect();
        assert!(
            !found.is_empty() && found.iter().all(|r| *r == expected),
            "{what} {case}: {reasons:?}"
        );
    };
    for (spline, share) in [(false, true), (true, true), (false, false), (true, false)] {
        let case = format!("spline={spline} share={share}");
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 10., 0., 0.)))
            .unwrap();
        doc.add_entity(EntityType::Insert(Box::new(Insert::new("MISSING", Vector3::new(2., 2., 0.)))))
            .unwrap();
        if spline {
            let mut s = Spline::new();
            s.degree = 1;
            s.control_points = vec![Vector3::new(0., 5., 0.), Vector3::new(10., 5., 0.)];
            s.knots = vec![0., 0., 1., 1.];
            doc.add_entity(EntityType::Spline(Box::new(s))).unwrap();
        }
        let mut decoy = Layer::new("DECOY");
        decoy.handle = doc.allocate_handle();
        let decoy_h = decoy.handle;
        doc.layers.add(decoy).unwrap();
        for (id, x) in [(2, 50.), (3, 150.)] {
            let mut vp = Viewport::with_size(Vector3::new(x, 50., 0.), 40., 40.);
            vp.id = id;
            vp.view_center = Vector3::new(5., 0., 0.);
            vp.view_height = 40.;
            if !share && id == 3 {
                vp.frozen_layers.push(decoy_h);
            }
            doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
                .unwrap();
        }
        let path = tmp.path().join(format!("paper_{spline}_{share}.dxf"));
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        let file = path.to_str().unwrap();

        let stats = crate::stats_impl(file, "Layout1", false, None, None).unwrap();
        unresolved(&stats.degraded_reasons, "stats", &case);
        assert_eq!(stats.unresolved_block_names, ["MISSING"], "{case}");

        let (loaded, _, _) = crate::doc_loader::load_cached_doc(&path).unwrap();
        let rich =
            crate::rich_ir::normalize::build_rich_scene_ir(&loaded, &path, "Layout1", false, None)
                .unwrap();
        assert_eq!(rich.unresolved_block_refs, 2, "rich {case}");

        let (svg, _) = crate::svg_labels::export_svg_to_vec(&crate::svg_labels::SvgExportMemOpts {
            path: file,
            layout: "Layout1",
            auto_rotate: false,
            theme: "light",
            bbox_override: None,
            max_px: 300,
            ctb_path: None,
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .unwrap();
        unresolved(&svg.degraded_reasons, "svg", &case);
        let (pdf, _) = crate::pdf_export::export_pdf_to_vec(&crate::pdf_export::PdfExportMemOpts {
            path: file,
            layout: "Layout1",
            auto_rotate: false,
            theme: "light",
            bbox_opt: None,
            font_path: None,
            ctb_path: None,
            coord_grid: false,
            layers: None,
            physical: false,
            stb_layers: None,
            shx_dir: None,
        })
        .unwrap();
        unresolved(&pdf.degraded_reasons, "pdf", &case);
    }
}
