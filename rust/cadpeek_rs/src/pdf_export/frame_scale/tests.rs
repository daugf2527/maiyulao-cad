use crate::pdf_curves::PdfCurveMode;
use crate::pdf_ingest::{load_single_pdf_page_for_export, PdfScaleMode};
use acadrust::entities::{Circle, Line, LwPolyline, Text, Viewport};
use acadrust::objects::{Layout, ObjectType};
use acadrust::{CadDocument, DxfWriter, EntityType, Vector2, Vector3};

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
        vp.view_height = if id == 2 { 40000. } else { 80000. };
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

#[test]
fn sheet_scale_tracks_cropped_details_without_imposing_a_page_scale() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("sheets.dxf");
    let pdf = tmp.path().join("sheets.pdf");
    DxfWriter::new(&sheets()).write_to_file(&src).unwrap();
    // The unscaled control exactly fills the landscape drawing width
    // between the two 22 pt margins at one paper unit per millimetre.
    let unscaled_width = (1190.55 - 44.) * 25.4 / 72.;
    let frames = [
        ("first".to_string(), (0., 0., 841., 594.)),
        ("second".to_string(), (1000., 0., 1841., 594.)),
        ("portrait".to_string(), (90., -160., 750., 760.)),
        ("both".to_string(), (240., 0., 1800., 594.)),
        (
            "control".to_string(),
            (220., 160., 220. + unscaled_width, 440.),
        ),
        ("edge".to_string(), (0., 0., 1120., 594.)),
    ];
    super::super::export_pdf_frames(
        src.to_str().unwrap(),
        pdf.to_str().unwrap(),
        "Layout1",
        false,
        "color",
        &frames,
        None,
        None,
    )
    .unwrap();
    for page in [1, 2, 3, 5, 6] {
        let imported =
            load_single_pdf_page_for_export(&pdf, page, PdfScaleMode::Auto, PdfCurveMode::Native)
                .unwrap();
        let lengths: Vec<_> = imported
            .doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Line(l) => Some((l.end.x - l.start.x).hypot(l.end.y - l.start.y)),
                _ => None,
            })
            .collect();
        let diameters: Vec<_> = imported
            .doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Circle(c) => Some(2. * c.radius),
                _ => None,
            })
            .collect();
        assert!(
            lengths.iter().any(|l| (l - 20000.).abs() < 1.),
            "page {page}: {lengths:?}, {diameters:?}, {}",
            imported.scale_source
        );
        assert!(
            diameters.iter().any(|d| (d - 2000.).abs() < 1.),
            "page {page}: {diameters:?}"
        );
        assert_eq!(imported.scale_source, "pdf_vp_measure");
        assert_eq!(imported.doc.header.insertion_units, 4);
        if page == 5 {
            assert!((imported.scale_ratio.unwrap() - 100.).abs() < 0.01);
        }
    }
    let mixed =
        load_single_pdf_page_for_export(&pdf, 4, PdfScaleMode::Auto, PdfCurveMode::Native).unwrap();
    assert_eq!(mixed.scale_ratio, None);
    assert_eq!(mixed.scale_source, "frame_viewport_uncalibrated");
    assert_eq!(mixed.doc.header.insertion_units, 0);
    assert_detail_extents(&pdf);
}

fn assert_detail_extents(pdf: &std::path::Path) {
    // The left viewport is clipped by 120 paper units, the right one is intact.
    let parsed = lopdf::Document::load(pdf).unwrap();
    let page = parsed.get_dictionary(parsed.get_pages()[&4]).unwrap();
    let entries = page
        .get(b"VP")
        .expect("missing per-view measurements")
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), 2);
    let mut spans = Vec::new();
    for entry in entries {
        let dict = entry.as_dict().unwrap();
        let bbox = dict.get(b"BBox").unwrap().as_array().unwrap();
        let width = bbox[2].as_float_f64().unwrap() - bbox[0].as_float_f64().unwrap();
        let height = bbox[3].as_float_f64().unwrap() - bbox[1].as_float_f64().unwrap();
        let measure = parsed
            .get_dictionary(dict.get(b"Measure").unwrap().as_reference().unwrap())
            .unwrap();
        let unit = measure.get(b"X").unwrap().as_array().unwrap()[0]
            .as_dict()
            .unwrap();
        let k = unit.get(b"C").unwrap().as_float_f64().unwrap();
        // ISO 32000-1/2 §12.9 Table 262: /D is relative to /X[0] and /A to /X[0]^2.
        let dist = measure.get(b"D").unwrap().as_array().unwrap()[0]
            .as_dict()
            .unwrap();
        let area = measure.get(b"A").unwrap().as_array().unwrap()[0]
            .as_dict()
            .unwrap();
        assert_eq!(dist.get(b"U").unwrap().as_str().unwrap(), b"mm");
        assert_eq!(area.get(b"U").unwrap().as_str().unwrap(), b"sq mm");
        let c_d = dist.get(b"C").unwrap().as_float_f64().unwrap();
        let c_a = area.get(b"C").unwrap().as_float_f64().unwrap();
        assert!((c_d - 1.0).abs() < 1e-12, "expected /D C=1, got {c_d}");
        assert!((c_a - 1.0).abs() < 1e-12, "expected /A C=1, got {c_a}");
        spans.push((width * k * c_d, height * k * c_d));
    }
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    for ((width, height), (w, h)) in spans.into_iter().zip([(48000., 40000.), (120000., 80000.)]) {
        assert!((width - w).abs() < 1., "{width}");
        assert!((height - h).abs() < 1., "{height}");
    }
}

#[test]
fn sheet_scale_uses_the_millimetres_measure_reads_under_a_template_inch_header() {
    let fixture = super::super::tests::fake_inch_fixture();
    let (mut doc, _) = crate::doc_loader::load_cad_doc(&fixture).unwrap();
    assert_eq!(doc.header.insertion_units, 1);
    let mut vp = Viewport::with_size(Vector3::new(420., 300., 0.), 600., 400.);
    vp.id = 2;
    vp.view_center = Vector3::new(2500., 1500., 0.);
    vp.view_height = 8000.;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
        .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("fake_inch_sheet.dxf");
    let pdf = tmp.path().join("fake_inch_sheet.pdf");
    DxfWriter::new(&doc).write_to_file(&src).unwrap();
    super::super::export_pdf_frames(
        src.to_str().unwrap(),
        pdf.to_str().unwrap(),
        "Layout1",
        false,
        "color",
        &[("sheet".to_string(), (0., 0., 841., 594.))],
        None,
        None,
    )
    .unwrap();
    let back =
        load_single_pdf_page_for_export(&pdf, 1, PdfScaleMode::Auto, PdfCurveMode::Native).unwrap();
    assert_eq!(back.scale_source, "pdf_vp_measure");
    assert_eq!(back.doc.header.insertion_units, 4);
    // The 5000 mm wall, not 127 000 mm as the inch header would make it.
    let mut lengths = Vec::new();
    for entity in back.doc.entities() {
        match entity {
            EntityType::Line(l) => lengths.push((l.end.x - l.start.x).hypot(l.end.y - l.start.y)),
            EntityType::LwPolyline(p) => lengths.extend(p.vertices.windows(2).map(|w| {
                (w[1].location.x - w[0].location.x).hypot(w[1].location.y - w[0].location.y)
            })),
            _ => {}
        }
    }
    assert!(lengths.iter().any(|l| (l - 5000.).abs() < 1.), "{lengths:?}");
    assert!(lengths.iter().all(|l| *l < 10000.), "{lengths:?}");
}

#[test]
fn pdf_vp_measure_rejects_anisotropic_y_and_d_only_fallback() {
    let build = |measure: &str| {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"%PDF-1.6\n");
        let objs = [
            "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n".to_owned(),
            "2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n".to_owned(),
            format!(
                "3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R \
                 /VP [<< /Type /Viewport /BBox [0 0 200 200] /Measure {measure} >>] >> endobj\n"
            ),
            "4 0 obj << /Length 14 >> stream\n0 0 m 10 0 l S\nendstream endobj\n".to_owned(),
        ];
        let mut offs = vec![0usize];
        for o in &objs {
            offs.push(buf.len());
            buf.extend_from_slice(o.as_bytes());
        }
        let xref = buf.len();
        buf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for off in &offs[1..] {
            buf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        buf.extend_from_slice(
            format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1)
                .as_bytes(),
        );
        buf
    };
    let tmp = tempfile::tempdir().unwrap();
    let aniso = tmp.path().join("aniso_y.pdf");
    std::fs::write(
        &aniso,
        build(
            "<< /Type /Measure /Subtype /RL /R (1:1) \
             /X [<< /Type /NumberFormat /U (mm) /C 1.0 >>] \
             /Y [<< /Type /NumberFormat /U (mm) /C 2.0 >>] >>",
        ),
    )
    .unwrap();
    let imp_aniso = load_single_pdf_page_for_export(&aniso, 1, PdfScaleMode::Auto, PdfCurveMode::Native).unwrap();
    assert_eq!(imp_aniso.scale_source, "anisotropic_vp_uncalibrated");
    assert_eq!(imp_aniso.scale_ratio, None);

    let d_only = tmp.path().join("d_only.pdf");
    std::fs::write(
        &d_only,
        build(
            "<< /Type /Measure /Subtype /RL /R (1:1) \
             /D [<< /Type /NumberFormat /U (mm) /C 1.0 >>] >>",
        ),
    )
    .unwrap();
    let imp_d = load_single_pdf_page_for_export(&d_only, 1, PdfScaleMode::Auto, PdfCurveMode::Native).unwrap();
    assert_ne!(imp_d.scale_source, "pdf_vp_measure");
}

#[test]
fn sheet_scale_split_pdf_survives_page_fit_and_honours_explicit_import() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("two.dxf");
    DxfWriter::new(&sheets()).write_to_file(&src).unwrap();
    let split = crate::batch_frames::split_frames_export_rs(
        src.to_str().unwrap(),
        tmp.path().to_str().unwrap(),
        "Layout1",
        false,
        "color",
        800,
        100,
        true,
        None,
        None,
        false,
    )
    .unwrap();
    assert_eq!(split.items.len(), 2);
    let path = std::path::Path::new(split.items[0].pdf_path.as_deref().unwrap());
    let read = |mode| load_single_pdf_page_for_export(path, 1, mode, PdfCurveMode::Native).unwrap();
    let auto = read(PdfScaleMode::Auto);
    let paper = read(PdfScaleMode::Paper);
    let fixed = read(PdfScaleMode::Fixed(100.));
    let length = |doc: &CadDocument| {
        doc.entities()
            .find_map(|e| match e {
                EntityType::Line(l) => Some((l.end.x - l.start.x).hypot(l.end.y - l.start.y)),
                _ => None,
            })
            .unwrap()
    };
    assert!((length(&auto.doc) - 20000.).abs() < 1.);
    assert_eq!(paper.scale_ratio, None);
    assert_eq!(fixed.scale_source, "explicit");
    assert!((length(&fixed.doc) - 100. * length(&paper.doc)).abs() < 0.01);
    assert!((length(&fixed.doc) - 9201.36).abs() < 1.);
}

#[test]
fn sheet_scale_fitted_label_alone_cannot_calibrate_unitless_geometry() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("unitless.dxf");
    let pdf = tmp.path().join("unitless.pdf");
    let mut doc = sheets();
    doc.header.insertion_units = 0;
    DxfWriter::new(&doc).write_to_file(&src).unwrap();
    super::super::export_pdf_impl(
        src.to_str().unwrap(),
        pdf.to_str().unwrap(),
        "Layout1",
        false,
        "color",
        Some((1000., 0., 1841., 594.)),
        None,
        None,
        false,
    )
    .unwrap();
    let back =
        load_single_pdf_page_for_export(&pdf, 1, PdfScaleMode::Auto, PdfCurveMode::Native).unwrap();
    assert_eq!(back.scale_ratio, None);
    assert_eq!(back.doc.header.insertion_units, 0);
    assert_eq!(back.scale_source, "frame_viewport_uncalibrated");
}

#[test]
fn sheet_scale_split_pdf_ignores_neighbor_viewport_inside_padding() {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    doc.add_entity(EntityType::Line(Line::from_coords(
        10000., 20000., 0., 30000., 20000., 0.,
    )))
    .unwrap();
    // Place Sheet B within Sheet A's 1.5% render padding (841 + 12.6 = 853.6),
    // with Sheet B's viewport starting at x = 845 so padded crop overlaps it
    // while unpadded frame [0, 0, 841, 594] excludes it cleanly.
    for (id, x, label, vh) in [
        (2, 0., "SHEET-A", 40000.),
        (3, 844., "SHEET-B", 80000.),
    ] {
        let mut frame = LwPolyline::new();
        frame.close();
        for (dx, y) in [(0., 0.), (841., 0.), (841., 594.), (0., 594.)] {
            frame.add_point(Vector2::new(x + dx, y));
        }
        doc.add_entity_to_layout(EntityType::LwPolyline(frame), "Layout1")
            .unwrap();
        let vp_x = if id == 2 { 639. } else { x + 201. };
        let mut vp = Viewport::with_size(Vector3::new(vp_x, 300., 0.), 400., 400.);
        vp.id = id;
        vp.view_center = Vector3::new(20000., 20000., 0.);
        vp.view_height = vh;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
            .unwrap();
        let text =
            Text::with_value(label.to_string(), Vector3::new(x + 620., 45., 0.)).with_height(10.);
        doc.add_entity_to_layout(EntityType::Text(Box::new(text)), "Layout1")
            .unwrap();
    }
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("tight.dxf");
    DxfWriter::new(&doc).write_to_file(&src).unwrap();
    let split = crate::batch_frames::split_frames_export_rs(
        src.to_str().unwrap(),
        tmp.path().to_str().unwrap(),
        "Layout1",
        false,
        "color",
        800,
        100,
        true,
        None,
        None,
        false,
    )
    .unwrap();
    assert_eq!(split.items.len(), 2);
    let line_len = |doc: &CadDocument| {
        doc.entities()
            .find_map(|e| match e {
                EntityType::Line(l) => Some((l.end.x - l.start.x).hypot(l.end.y - l.start.y)),
                _ => None,
            })
            .unwrap()
    };
    let mut single_ratios = Vec::new();
    let mut combined_ratios = Vec::new();
    let combined = std::path::Path::new(split.combined_pdf_path.as_deref().unwrap());
    for idx in 0..2 {
        let single_pdf = std::path::Path::new(split.items[idx].pdf_path.as_deref().unwrap());
        let parsed = lopdf::Document::load(single_pdf).unwrap();
        let vp_entries = parsed
            .get_dictionary(parsed.get_pages()[&1])
            .unwrap()
            .get(b"VP")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(vp_entries.len(), 1, "frame {idx} leaked neighbor viewport");
        let imported =
            load_single_pdf_page_for_export(single_pdf, 1, PdfScaleMode::Auto, PdfCurveMode::Native)
                .unwrap();
        assert_eq!(imported.scale_source, "pdf_vp_measure", "frame {idx}");
        assert!((line_len(&imported.doc) - 20000.).abs() < 1., "frame {idx}");
        single_ratios.push(imported.scale_ratio.unwrap());

        let combined_page = load_single_pdf_page_for_export(
            combined,
            idx + 1,
            PdfScaleMode::Auto,
            PdfCurveMode::Native,
        )
        .unwrap();
        assert_eq!(combined_page.scale_source, "pdf_vp_measure", "combined page {}", idx + 1);
        assert!((line_len(&combined_page.doc) - 20000.).abs() < 1., "combined {}", idx + 1);
        combined_ratios.push(combined_page.scale_ratio.unwrap());
    }
    assert!(
        (single_ratios[1] / single_ratios[0] - 2.).abs() < 1e-4,
        "single ratios: {single_ratios:?}"
    );
    assert!(
        (combined_ratios[1] / combined_ratios[0] - 2.).abs() < 1e-4,
        "combined ratios: {combined_ratios:?}"
    );
}

/// #1308: one A1 sheet on `Layout1` whose printed "1:50" disagrees with its views, drawn
/// with a 1:100 or 1:200 viewport per entry of `view_heights` (400 paper mm high each).
fn whole_sheet(units: i16, view_heights: &[f64]) -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = units;
    doc.add_entity(EntityType::Line(Line::from_coords(
        10000., 20000., 0., 30000., 20000., 0.,
    )))
    .unwrap();
    doc.add_entity(EntityType::Circle(Circle::from_coords(
        13000., 22000., 0., 1000.,
    )))
    .unwrap();
    let mut frame = LwPolyline::new();
    frame.close();
    for (x, y) in [(0., 0.), (841., 0.), (841., 594.), (0., 594.)] {
        frame.add_point(Vector2::new(x, y));
    }
    doc.add_entity_to_layout(EntityType::LwPolyline(frame), "Layout1")
        .unwrap();
    for ((id, x), &vh) in [(2, 210.), (3, 620.)].into_iter().zip(view_heights) {
        let mut vp = Viewport::with_size(Vector3::new(x, 300., 0.), 380., 400.);
        vp.id = id;
        vp.view_center = Vector3::new(20000., 20000., 0.);
        vp.view_height = vh;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
            .unwrap();
    }
    let text = Text::with_value("1:50".to_string(), Vector3::new(700., 20., 0.)).with_height(10.);
    doc.add_entity_to_layout(EntityType::Text(Box::new(text)), "Layout1")
        .unwrap();
    doc
}

/// Export `layout` without --bbox or a plot and return the PDF with the 1-based page of `Layout1`.
fn export_whole(
    tmp: &tempfile::TempDir,
    name: &str,
    doc: &CadDocument,
    layout: &str,
) -> (std::path::PathBuf, usize, super::super::PdfPageInfo) {
    let src = tmp.path().join(format!("{name}.dxf"));
    let pdf = tmp.path().join(format!("{name}.pdf"));
    DxfWriter::new(doc).write_to_file(&src).unwrap();
    let outcome = super::super::export_pdf_impl(
        src.to_str().unwrap(),
        pdf.to_str().unwrap(),
        layout,
        false,
        "color",
        None,
        None,
        None,
        false,
    )
    .unwrap();
    let idx = outcome
        .pages
        .iter()
        .position(|p| p.layout == "Layout1")
        .expect("Layout1 page");
    (pdf, idx + 1, outcome.pages[idx].clone())
}

fn page_dict_has(pdf: &std::path::Path, page: usize, key: &[u8]) -> bool {
    let parsed = lopdf::Document::load(pdf).unwrap();
    let id = parsed.get_pages()[&(page as u32)];
    parsed.get_dictionary(id).unwrap().has(key)
}

#[test]
fn whole_sheet_export_is_calibrated_by_its_view_like_a_crop() {
    let tmp = tempfile::tempdir().unwrap();
    for layout in ["Layout1", "all"] {
        let name = format!("whole-{layout}");
        let (pdf, page, info) = export_whole(&tmp, &name, &whole_sheet(4, &[40000.]), layout);
        assert!(!info.physical_plot);
        assert!(info.model_mm_per_paper_mm.is_some(), "{layout}");
        assert!(!info.ambiguous_frame_scale, "{layout}");
        let back =
            load_single_pdf_page_for_export(&pdf, page, PdfScaleMode::Auto, PdfCurveMode::Native)
                .unwrap();
        assert_eq!(back.scale_source, "pdf_vp_measure", "{layout}");
        assert_eq!(back.doc.header.insertion_units, 4);
        let lines: Vec<_> = back
            .doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Line(l) => Some((l.end.x - l.start.x).hypot(l.end.y - l.start.y)),
                _ => None,
            })
            .collect();
        let circles: Vec<_> = back
            .doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Circle(c) => Some(2. * c.radius),
                _ => None,
            })
            .collect();
        // The printed 1:50 would have scaled the fitted page instead of the view.
        assert!(lines.iter().any(|l| (l - 20000.).abs() < 1.), "{layout}: {lines:?}");
        assert!(circles.iter().any(|d| (d - 2000.).abs() < 1.), "{layout}: {circles:?}");
        if layout == "all" {
            let model = load_single_pdf_page_for_export(
                &pdf,
                if page == 1 { 2 } else { 1 },
                PdfScaleMode::Auto,
                PdfCurveMode::Native,
            )
            .unwrap();
            assert_eq!(model.scale_source, "pdf_vp_measure");
        }
    }
}

#[test]
fn whole_sheet_export_without_one_view_scale_drops_the_printed_scale() {
    let tmp = tempfile::tempdir().unwrap();
    // Two scales, or a scale without units: no single page /Measure, and never the 1:50.
    for (name, doc) in [
        ("mixed", whole_sheet(4, &[40000., 80000.])),
        ("unitless", whole_sheet(0, &[40000.])),
    ] {
        for layout in ["Layout1", "all"] {
            let (pdf, page, info) = export_whole(&tmp, &format!("{name}-{layout}"), &doc, layout);
            assert!(info.ambiguous_frame_scale, "{name} {layout}");
            assert_eq!(info.model_mm_per_paper_mm, None, "{name} {layout}");
            let back = load_single_pdf_page_for_export(
                &pdf,
                page,
                PdfScaleMode::Auto,
                PdfCurveMode::Native,
            )
            .unwrap();
            assert_eq!(back.scale_ratio, None, "{name} {layout}");
            assert_eq!(back.scale_source, "frame_viewport_uncalibrated", "{name} {layout}");
            assert_eq!(back.doc.header.insertion_units, 0);
            assert!(page_dict_has(&pdf, page, b"MaiyulaoUncalibratedFrame"));
        }
    }
}

/// Review of #1520: an unitless A1 sheet printing one drawing per plot size. The paper is A3
/// plot media (a half-size plot), so only the frame in paper millimetres says the sheet is A1.
fn sheet_bound_label(view_height: f64) -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 0;
    doc.add_entity(EntityType::Line(Line::from_coords(
        10000., 20000., 0., 30000., 20000., 0.,
    )))
    .unwrap();
    let mut frame = LwPolyline::new();
    frame.close();
    for (x, y) in [(0., 0.), (841., 0.), (841., 594.), (0., 594.)] {
        frame.add_point(Vector2::new(x, y));
    }
    doc.add_entity_to_layout(EntityType::LwPolyline(frame), "Layout1")
        .unwrap();
    let mut vp = Viewport::with_size(Vector3::new(210., 300., 0.), 380., 400.);
    vp.id = 2;
    vp.view_center = Vector3::new(20000., 20000., 0.);
    vp.view_height = view_height;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
        .unwrap();
    let label = "SCALE 1:100 @ A1 / 1:200 @ A3";
    let text = Text::with_value(label.to_string(), Vector3::new(430., 20., 0.)).with_height(10.);
    doc.add_entity_to_layout(EntityType::Text(Box::new(text)), "Layout1")
        .unwrap();
    let key = doc
        .objects
        .iter()
        .find_map(|(k, o)| match o {
            ObjectType::Layout(l) if l.name.eq_ignore_ascii_case("Layout1") => Some(*k),
            _ => None,
        })
        .expect("Layout1");
    let Some(ObjectType::Layout(layout)) = doc.objects.get_mut(&key) else {
        unreachable!("Layout1 is a layout");
    };
    layout.plot_paper_units = 1;
    layout.paper_width = 420.;
    layout.paper_height = 297.;
    doc
}

#[test]
fn unitless_sheet_bound_label_picks_the_frames_sheet_like_import() {
    let tmp = tempfile::tempdir().unwrap();
    // A 1:100 view agrees with the A1 alternative: the page gets its /Measure, as import
    // would read 1:100 from the same label on an A1 page.
    let (pdf, page, info) = export_whole(&tmp, "a1", &sheet_bound_label(40000.), "Layout1");
    assert!(!info.ambiguous_frame_scale);
    assert!(info.model_mm_per_paper_mm.is_some());
    let back =
        load_single_pdf_page_for_export(&pdf, page, PdfScaleMode::Auto, PdfCurveMode::Native).unwrap();
    assert_eq!(back.scale_source, "pdf_vp_measure");
    assert_eq!(back.doc.header.insertion_units, 4);
    let lines: Vec<_> = back
        .doc
        .entities()
        .filter_map(|e| match e {
            EntityType::Line(l) => Some((l.end.x - l.start.x).hypot(l.end.y - l.start.y)),
            _ => None,
        })
        .collect();
    assert!(lines.iter().any(|l| (l - 20000.).abs() < 1.), "{lines:?}");

    // A 1:200 view matches only the A3 alternative, which is not this sheet (nor is the A3
    // plot paper): no unit witness.
    let (_, _, info) = export_whole(&tmp, "a3", &sheet_bound_label(80000.), "Layout1");
    assert!(info.ambiguous_frame_scale);
    assert_eq!(info.model_mm_per_paper_mm, None);

    // A --bbox crop is no ISO sheet, so the alternatives abstain even if the crop happens to
    // have exact ISO A1 dimensions (841 x 594).
    let src = tmp.path().join("crop.dxf");
    let crop = tmp.path().join("crop.pdf");
    DxfWriter::new(&sheet_bound_label(40000.)).write_to_file(&src).unwrap();
    let outcome = super::super::export_pdf_impl(
        src.to_str().unwrap(),
        crop.to_str().unwrap(),
        "Layout1",
        false,
        "color",
        Some((0., 0., 700., 594.)),
        None,
        None,
        false,
    )
    .unwrap();
    assert!(outcome.pages[0].ambiguous_frame_scale);
    assert_eq!(outcome.pages[0].model_mm_per_paper_mm, None);

    let iso_crop = tmp.path().join("crop_a1_size.pdf");
    let outcome = super::super::export_pdf_impl(
        src.to_str().unwrap(),
        iso_crop.to_str().unwrap(),
        "Layout1",
        false,
        "color",
        Some((0., 0., 841., 594.)),
        None,
        None,
        false,
    )
    .unwrap();
    assert!(outcome.pages[0].ambiguous_frame_scale);
    assert_eq!(outcome.pages[0].model_mm_per_paper_mm, None);
}

#[test]
fn whole_sheet_export_without_views_is_left_as_it_was() {
    // Nothing on the sheet shows Model, so there is no view scale to write or to distrust.
    let tmp = tempfile::tempdir().unwrap();
    let (pdf, page, info) = export_whole(&tmp, "bare", &whole_sheet(4, &[]), "Layout1");
    assert!(!info.ambiguous_frame_scale);
    assert_eq!(info.model_mm_per_paper_mm, None);
    assert!(!page_dict_has(&pdf, page, b"VP"));
    assert!(!page_dict_has(&pdf, page, b"MaiyulaoUncalibratedFrame"));
}

/// #1308: a VIEWPORT left in Model (a malformed or converted file) shows nothing on the Model
/// page, so neither the whole Model page nor a --bbox crop of it may take that view's ratio.
fn model_with_stray_view(stray: bool) -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 10000., 0., 0.)))
        .unwrap();
    doc.add_entity(EntityType::Circle(Circle::from_coords(5000., 3000., 0., 1000.)))
        .unwrap();
    if stray {
        // 1:200 if it were believed: 80000 model units across 400 paper units.
        let mut vp = Viewport::with_size(Vector3::new(5000., 3000., 0.), 380., 400.);
        vp.id = 2;
        vp.view_center = Vector3::new(5000., 3000., 0.);
        vp.view_height = 80000.;
        doc.add_entity(EntityType::Viewport(Box::new(vp))).unwrap();
    }
    doc
}

#[test]
fn model_page_ignores_a_viewport_stored_in_model() {
    let tmp = tempfile::tempdir().unwrap();
    for bbox in [None, Some((-500., -500., 10500., 4500.))] {
        let mut ratios = Vec::new();
        for stray in [false, true] {
            let src = tmp.path().join(format!("m-{stray}-{}.dxf", bbox.is_some()));
            let pdf = src.with_extension("pdf");
            DxfWriter::new(&model_with_stray_view(stray))
                .write_to_file(&src)
                .unwrap();
            let outcome = super::super::export_pdf_impl(
                src.to_str().unwrap(),
                pdf.to_str().unwrap(),
                "Model",
                false,
                "color",
                bbox,
                None,
                None,
                false,
            )
            .unwrap();
            let info = &outcome.pages[0];
            assert!(!info.ambiguous_frame_scale, "stray={stray} bbox={bbox:?}");
            assert!(!page_dict_has(&pdf, 1, b"MaiyulaoUncalibratedFrame"));
            ratios.push(info.model_mm_per_paper_mm.expect("Model page ratio"));
            let back =
                load_single_pdf_page_for_export(&pdf, 1, PdfScaleMode::Auto, PdfCurveMode::Native)
                    .unwrap();
            assert_eq!(back.scale_source, "pdf_vp_measure", "stray={stray} bbox={bbox:?}");
            let lines: Vec<_> = back
                .doc
                .entities()
                .filter_map(|e| match e {
                    EntityType::Line(l) => Some((l.end.x - l.start.x).hypot(l.end.y - l.start.y)),
                    _ => None,
                })
                .collect();
            // Believing the stray 1:200 view would restore the 10 m line as 2 km.
            assert!(
                lines.iter().any(|l| (l - 10000.).abs() < 1.),
                "stray={stray} bbox={bbox:?}: {lines:?}"
            );
        }
        assert_eq!(ratios[0], ratios[1], "bbox={bbox:?}");
    }
}

/// #1719: a paper layout set up for a physical --plot on 420 x 297 mm media at
/// `numerator:denominator` paper units per millimetre (1:2 is a half-size plot).
fn plot_sheet(plot_scale: (f64, f64), views: &[((f64, f64), (f64, f64), f64)], label: Option<&str>) -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    for (x0, x1) in [(18000., 22000.), (42000., 43000.)] {
        doc.add_entity(EntityType::Line(Line::from_coords(x0, 20000., 0., x1, 20000., 0.)))
            .unwrap();
    }
    for (i, &(center, view_center, view_height)) in views.iter().enumerate() {
        let mut vp = Viewport::with_size(Vector3::new(center.0, center.1, 0.), 180., 200.);
        vp.id = if i == 0 { 2 } else { 3 };
        vp.view_center = Vector3::new(view_center.0, view_center.1, 0.);
        vp.view_height = view_height;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
            .unwrap();
    }
    if let Some(label) = label {
        let text = Text::with_value(label.to_string(), Vector3::new(20., 20., 0.)).with_height(5.);
        doc.add_entity_to_layout(EntityType::Text(Box::new(text)), "Layout1")
            .unwrap();
    }
    set_plot(&mut doc, plot_scale, |_| ());
    doc
}

/// Set `Layout1` up for a physical --plot on 420 x 297 mm media at `plot_scale`, exact layout
/// extents from the paper origin (no margins, offset or centring) unless `tweak` changes them.
fn set_plot(doc: &mut CadDocument, plot_scale: (f64, f64), tweak: impl FnOnce(&mut Layout)) {
    let key = doc
        .objects
        .iter()
        .find_map(|(k, o)| match o {
            ObjectType::Layout(l) if l.name.eq_ignore_ascii_case("Layout1") => Some(*k),
            _ => None,
        })
        .expect("Layout1");
    let Some(ObjectType::Layout(layout)) = doc.objects.get_mut(&key) else {
        unreachable!("Layout1 is a layout");
    };
    layout.paper_width = 420.;
    layout.paper_height = 297.;
    layout.plot_paper_units = 1;
    layout.plot_type = 5;
    layout.plot_rotation = 0;
    layout.plot_margin_left = 0.;
    layout.plot_margin_right = 0.;
    layout.plot_margin_top = 0.;
    layout.plot_margin_bottom = 0.;
    layout.plot_origin_x = 0.;
    layout.plot_origin_y = 0.;
    layout.plot_flags.plot_centered = false;
    layout.plot_flags.plot_plot_styles = false;
    layout.plot_style_sheet = String::new();
    layout.plot_scale_numerator = plot_scale.0;
    layout.plot_scale_denominator = plot_scale.1;
    tweak(layout);
}

/// Export `Layout1` as a fitted page or as a physical --plot.
fn export_page(
    tmp: &tempfile::TempDir,
    name: &str,
    doc: &CadDocument,
    physical: bool,
) -> (std::path::PathBuf, super::super::PdfPageInfo) {
    let src = tmp.path().join(format!("{name}.dxf"));
    DxfWriter::new(doc).write_to_file(&src).unwrap();
    let pdf = tmp.path().join(format!("{name}-{}.pdf", if physical { "plot" } else { "fit" }));
    let outcome = super::super::export_pdf(&super::super::PdfExportOpts {
        path: src.to_str().unwrap(),
        out_path: pdf.to_str().unwrap(),
        layout: "Layout1",
        auto_rotate: false,
        theme: "color",
        bbox_opt: None,
        font_path: None,
        ctb_path: None,
        coord_grid: false,
        layers: None,
        physical,
        stb_layers: None,
        shx_dir: None,
        lines_merge: false,
    })
    .unwrap();
    assert_eq!(outcome.pages.len(), 1, "{name}");
    assert_eq!(outcome.pages[0].physical_plot, physical, "{name}");
    (pdf, outcome.pages[0].clone())
}

/// Export `Layout1` as a fitted page and as a physical --plot.
fn export_fit_and_plot(
    tmp: &tempfile::TempDir,
    name: &str,
    doc: &CadDocument,
) -> [(std::path::PathBuf, super::super::PdfPageInfo); 2] {
    [false, true].map(|physical| export_page(tmp, name, doc, physical))
}

/// Round-trip page 1 through import-pdf: line lengths, scale ratio, scale source, $INSUNITS.
fn import_page(pdf: &std::path::Path) -> (Vec<f64>, Option<f64>, &'static str, i16) {
    let back = load_single_pdf_page_for_export(pdf, 1, PdfScaleMode::Auto, PdfCurveMode::Native).unwrap();
    let lines = back
        .doc
        .entities()
        .filter_map(|e| match e {
            EntityType::Line(l) => Some((l.end.x - l.start.x).hypot(l.end.y - l.start.y)),
            _ => None,
        })
        .collect();
    (lines, back.scale_ratio, back.scale_source, back.doc.header.insertion_units)
}

#[test]
fn plot_pages_are_calibrated_by_their_views_like_fitted_pages() {
    let tmp = tempfile::tempdir().unwrap();
    // A half-size plot of a 1:50 sheet: the page is 1:100, so the printed 1:50 would halve
    // the 4 m line. An exact-size 1:50 sheet without a printed scale has no witness at all.
    let half = plot_sheet((1., 2.), &[((420., 300.), (20000., 20000.), 10000.)], Some("SCALE 1:50"));
    let bare = plot_sheet((1., 1.), &[((200., 150.), (20000., 20000.), 10000.)], None);
    for (name, doc) in [("half-size", half), ("no-label", bare)] {
        for (pdf, info) in export_fit_and_plot(&tmp, name, &doc) {
            let mode = if info.physical_plot { "plot" } else { "fit" };
            assert!(!info.ambiguous_frame_scale, "{name} {mode}");
            assert!(info.model_mm_per_paper_mm.is_some(), "{name} {mode}");
            assert!(page_dict_has(&pdf, 1, b"VP"), "{name} {mode}");
            let (lines, _, source, units) = import_page(&pdf);
            assert_eq!(source, "pdf_vp_measure", "{name} {mode}");
            assert_eq!(units, 4, "{name} {mode}");
            assert!(lines.iter().any(|l| (l - 4000.).abs() < 1.), "{name} {mode}: {lines:?}");
        }
    }
}

#[test]
fn mixed_scale_plot_page_drops_the_printed_scale_like_a_fitted_page() {
    let tmp = tempfile::tempdir().unwrap();
    // An exact-size plot with a 1:50 plan and a 1:20 detail under a title block reading 1:50:
    // applying it to the whole page would enlarge the detail 2.5 times.
    let doc = plot_sheet(
        (1., 1.),
        &[((110., 150.), (20000., 20000.), 10000.), ((310., 150.), (42500., 20000.), 4000.)],
        Some("SCALE 1:50"),
    );
    for (pdf, info) in export_fit_and_plot(&tmp, "mixed", &doc) {
        let mode = if info.physical_plot { "plot" } else { "fit" };
        assert!(info.ambiguous_frame_scale, "{mode}");
        assert_eq!(info.detail_measures.len(), 2, "{mode}");
        assert_eq!(info.model_mm_per_paper_mm, None, "{mode}");
        assert!(page_dict_has(&pdf, 1, b"MaiyulaoUncalibratedFrame"), "{mode}");
        let (_, ratio, source, units) = import_page(&pdf);
        assert_eq!(ratio, None, "{mode}");
        assert_eq!(source, "frame_viewport_uncalibrated", "{mode}");
        assert_eq!(units, 0, "{mode}");
    }
}

#[test]
fn page_paper_bounds_inverts_world_to_pt_on_both_axes() {
    // A fitted page's pad is non-zero: each corner of the bounds must land on the page corner
    // `world_to_pt_f64` puts it at, with y flipped (PDF y grows upwards from the bottom edge).
    let page = super::super::PdfViewport {
        lineweights: false,
        to_scale: false,
        xmin: 100.,
        ymin: -50.,
        scale: 2.5,
        pad: 22.,
        width_pt: 600.,
        height_pt: 400.,
        do_rot: false,
        cos_a: 1.,
        sin_a: 0.,
    };
    let [l, b, r, t] = super::page_paper_bounds(page);
    assert!(l < r && b < t, "{:?}", [l, b, r, t]);
    for ((wx, wy), (px, py)) in [
        ((l, b), (0., 400.)),
        ((r, b), (600., 400.)),
        ((l, t), (0., 0.)),
        ((r, t), (600., 0.)),
    ] {
        let (qx, qy) = page.world_to_pt_f64(wx, wy);
        assert!((qx - px).abs() < 1e-9 && (qy - py).abs() < 1e-9, "({wx}, {wy}) -> ({qx}, {qy})");
    }
}

#[test]
fn unitless_plot_page_reads_a_sheet_bound_label_on_the_plotted_sheet() {
    let tmp = tempfile::tempdir().unwrap();
    // An unitless A1 sheet plotted half-size onto A3 media: the page shows 840 x 594 paper mm,
    // so `SCALE 1:100 @ A1 / 1:200 @ A3` binds 1:100, which the 1:100 view agrees with.
    let mut a1 = sheet_bound_label(40000.);
    set_plot(&mut a1, (1., 2.), |_| ());
    let (pdf, info) = export_page(&tmp, "unitless-a1", &a1, true);
    assert!(!info.ambiguous_frame_scale);
    assert!(info.model_mm_per_paper_mm.is_some());
    assert!(page_dict_has(&pdf, 1, b"VP"));
    let (lines, _, source, units) = import_page(&pdf);
    assert_eq!(source, "pdf_vp_measure");
    assert_eq!(units, 4);
    assert!(lines.iter().any(|l| (l - 20000.).abs() < 1.), "{lines:?}");

    // A 1:200 view matches only the A3 alternative. A3 is the plot media, not the plotted
    // sheet, so the label is no witness and the page stays uncalibrated.
    let mut a3 = sheet_bound_label(80000.);
    set_plot(&mut a3, (1., 2.), |_| ());
    let (pdf, info) = export_page(&tmp, "unitless-a3", &a3, true);
    assert!(info.ambiguous_frame_scale);
    assert_eq!(info.model_mm_per_paper_mm, None);
    assert!(page_dict_has(&pdf, 1, b"MaiyulaoUncalibratedFrame"));
    let (_, ratio, source, units) = import_page(&pdf);
    assert_eq!(ratio, None);
    assert_eq!(source, "frame_viewport_uncalibrated");
    assert_eq!(units, 0);
}

#[test]
fn rotated_plot_pages_clip_views_in_the_rotated_paper_frame() {
    let tmp = tempfile::tempdir().unwrap();
    // A 1:50 view on the paper and a 1:20 view past its right edge: only the rotated paper
    // frame keeps the first and drops the second, so the page is calibrated, not mixed or bare.
    // Rotation 2 (cos = -1) keeps the paper's shape but flips both axes through the same
    // min/max ordering, so it must drop the off-paper view just the same.
    for rotation in [1, 2, 3] {
        let mut doc = plot_sheet(
            (1., 1.),
            &[((200., 150.), (20000., 20000.), 10000.), ((700., 150.), (42500., 20000.), 4000.)],
            None,
        );
        set_plot(&mut doc, (1., 1.), |l| l.plot_rotation = rotation);
        let (pdf, info) = export_page(&tmp, &format!("rot{rotation}"), &doc, true);
        let w_mm = info.width_pt as f64 * 25.4 / 72.;
        let want_w_mm = if rotation == 2 { 420. } else { 297. };
        assert!((w_mm - want_w_mm).abs() < 0.5, "rotation {rotation}: {w_mm} mm wide");
        assert!(!info.ambiguous_frame_scale, "rotation {rotation}");
        assert!(info.detail_measures.is_empty(), "rotation {rotation}");
        assert!(info.model_mm_per_paper_mm.is_some(), "rotation {rotation}");
        assert!(page_dict_has(&pdf, 1, b"VP"), "rotation {rotation}");
        let (lines, _, source, units) = import_page(&pdf);
        assert_eq!(source, "pdf_vp_measure", "rotation {rotation}");
        assert_eq!(units, 4, "rotation {rotation}");
        assert!(lines.iter().any(|l| (l - 4000.).abs() < 1.), "rotation {rotation}: {lines:?}");
    }
}

#[test]
fn window_plot_page_is_calibrated_by_the_views_on_its_paper_only() {
    let tmp = tempfile::tempdir().unwrap();
    // The mixed 1:50 + 1:20 sheet plotted through a window inside the 1:20 detail: the paper
    // starts at the window, so the 1:50 plan falls off it and the detail calibrates the page.
    let mut doc = plot_sheet(
        (1., 1.),
        &[((110., 150.), (20000., 20000.), 10000.), ((310., 150.), (42500., 20000.), 4000.)],
        Some("SCALE 1:50"),
    );
    set_plot(&mut doc, (1., 1.), |l| {
        l.plot_type = 4;
        l.plot_window_min_x = 230.;
        l.plot_window_min_y = 60.;
        l.plot_window_max_x = 390.;
        l.plot_window_max_y = 240.;
    });
    let [(_, fit), (pdf, plot)] = export_fit_and_plot(&tmp, "window", &doc);
    assert!(fit.ambiguous_frame_scale, "the fitted sheet still shows both views");
    assert!(!plot.ambiguous_frame_scale);
    assert!(plot.detail_measures.is_empty());
    assert!(plot.model_mm_per_paper_mm.is_some());
    assert!(page_dict_has(&pdf, 1, b"VP"));
    let (lines, _, source, units) = import_page(&pdf);
    assert_eq!(source, "pdf_vp_measure");
    assert_eq!(units, 4);
    assert!(lines.iter().any(|l| (l - 1000.).abs() < 1.), "{lines:?}");
}

#[test]
fn unitless_region_plots_do_not_pass_their_paper_off_as_the_sheet() {
    let tmp = tempfile::tempdir().unwrap();
    // The unitless A1 sheet whose layout plot is calibrated above, plotted half-size through a
    // window, then through limits, covering exactly the 841 x 594 frame. The page then shows the
    // same 840 x 594 paper mm as the layout plot, but a region is no sheet frame: the
    // `@ A1` alternative has no witness and the page stays uncalibrated.
    let region_plots: [(&str, fn(&mut Layout)); 2] = [
        ("window", |l| {
            l.plot_type = 4;
            l.plot_window_min_x = 0.;
            l.plot_window_min_y = 0.;
            l.plot_window_max_x = 841.;
            l.plot_window_max_y = 594.;
        }),
        ("limits", |l| {
            l.plot_type = 2;
            l.min_limits.0 = 0.;
            l.min_limits.1 = 0.;
            l.max_limits.0 = 841.;
            l.max_limits.1 = 594.;
        }),
    ];
    for (name, region) in region_plots {
        let mut doc = sheet_bound_label(40000.);
        set_plot(&mut doc, (1., 2.), region);
        let (pdf, info) = export_page(&tmp, &format!("unitless-{name}"), &doc, true);
        assert!(info.ambiguous_frame_scale, "{name}");
        assert_eq!(info.model_mm_per_paper_mm, None, "{name}");
        assert!(page_dict_has(&pdf, 1, b"MaiyulaoUncalibratedFrame"), "{name}");
        let (_, ratio, source, units) = import_page(&pdf);
        assert_eq!(ratio, None, "{name}");
        assert_eq!(source, "frame_viewport_uncalibrated", "{name}");
        assert_eq!(units, 0, "{name}");
    }
}
