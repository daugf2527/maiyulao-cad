#![cfg(feature = "cli")]
//! End-to-end tests for stacked fraction bars in MTEXT across SVG, PNG, PDF, and DIMFRAC (#778).

use _rust_core::pdf_export::{export_pdf_to_vec, PdfExportMemOpts};
use _rust_core::render::render_file_ex;
use _rust_core::svg_labels::{export_svg_to_vec, SvgExportMemOpts};
use acadrust::entities::{Insert, MText};
use acadrust::entities::mtext::AttachmentPoint;
use acadrust::tables::{BlockRecord, DimStyle};
use acadrust::types::{Transparency, Vector3};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfWriter, EntityType};
use serde_json::json;
use std::path::Path;

#[derive(Debug, Clone)]
struct SvgSegment {
    p0: (f64, f64),
    p1: (f64, f64),
    stroke: String,
    attrs: String,
}

#[derive(Debug, Clone)]
struct SvgText {
    x: f64,
    y: f64,
    fill: String,
    text: String,
}

fn export_svg_str(path: &Path, bbox: Option<(f64, f64, f64, f64)>) -> String {
    let (_outcome, bytes) = export_svg_to_vec(&SvgExportMemOpts {
        path: path.to_str().unwrap(),
        layout: "Model",
        auto_rotate: false,
        theme: "light",
        bbox_override: bbox,
        max_px: 800,
        ctb_path: None,
        layers: None,
        font_path: None,
        shx_dir: None,
    })
    .expect("export SVG");
    String::from_utf8(bytes).expect("valid UTF-8 SVG")
}

fn parse_svg_segments(svg: &str) -> Vec<SvgSegment> {
    let path_re = regex::Regex::new(r#"<path([^>]*)/>"#).unwrap();
    let d_re = regex::Regex::new(r#"d="([^"]+)""#).unwrap();
    let stroke_re = regex::Regex::new(r#"stroke="([^"]+)""#).unwrap();
    let cmd_re = regex::Regex::new(r"[MHVL]|[-+]?\d+(?:\.\d+)?").unwrap();
    let mut out = Vec::new();
    for cap in path_re.captures_iter(svg) {
        let attrs = cap[1].to_string();
        let Some(d_cap) = d_re.captures(&attrs) else {
            continue;
        };
        let Some(stroke_cap) = stroke_re.captures(&attrs) else {
            continue;
        };
        let stroke = stroke_cap[1].to_string();
        if stroke == "none" {
            continue;
        }
        let tokens: Vec<&str> = cmd_re.find_iter(&d_cap[1]).map(|m| m.as_str()).collect();
        let mut i = 0usize;
        let mut cur = (0.0f64, 0.0f64);
        while i < tokens.len() {
            match tokens[i] {
                "M" if i + 2 < tokens.len() => {
                    cur = (tokens[i + 1].parse().unwrap(), tokens[i + 2].parse().unwrap());
                    i += 3;
                }
                "H" if i + 1 < tokens.len() => {
                    let next = (tokens[i + 1].parse().unwrap(), cur.1);
                    out.push(SvgSegment { p0: cur, p1: next, stroke: stroke.clone(), attrs: attrs.clone() });
                    cur = next;
                    i += 2;
                }
                "V" if i + 1 < tokens.len() => {
                    let next = (cur.0, tokens[i + 1].parse().unwrap());
                    out.push(SvgSegment { p0: cur, p1: next, stroke: stroke.clone(), attrs: attrs.clone() });
                    cur = next;
                    i += 2;
                }
                "L" if i + 2 < tokens.len() => {
                    let next = (tokens[i + 1].parse().unwrap(), tokens[i + 2].parse().unwrap());
                    out.push(SvgSegment { p0: cur, p1: next, stroke: stroke.clone(), attrs: attrs.clone() });
                    cur = next;
                    i += 3;
                }
                _ => i += 1,
            }
        }
    }
    out
}

fn parse_svg_texts(svg: &str) -> Vec<SvgText> {
    let re = regex::Regex::new(
        r#"<text x="([-\d.]+)" y="([-\d.]+)"[^>]*?fill="([^"]+)"[^>]*>([^<]*)</text>"#,
    )
    .unwrap();
    re.captures_iter(svg)
        .map(|c| SvgText {
            x: c[1].parse().unwrap(),
            y: c[2].parse().unwrap(),
            fill: c[3].to_string(),
            text: c[4].to_string(),
        })
        .collect()
}

fn write_mtext_dxf(dir: &Path, name: &str, m: MText) -> std::path::PathBuf {
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
    let path = dir.join(name);
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    path
}

fn simple_mtext(value: &str) -> MText {
    let mut m = MText::with_value(value.to_string(), Vector3::new(10.0, 20.0, 0.0));
    m.attachment_point = AttachmentPoint::TopLeft;
    m.height = 10.0;
    m.rectangle_width = 0.0;
    m
}

#[test]
fn svg_renders_horizontal_and_diagonal_bars_and_omits_tolerance_bar() {
    let dir = tempfile::tempdir().unwrap();
    let crop = Some((-5.0, -5.0, 60.0, 40.0));

    // Horizontal fraction: 1 horizontal stroked segment strictly between numerator and denominator.
    let horiz_path = write_mtext_dxf(dir.path(), "horiz.dxf", simple_mtext(r"12\S1/2;"));
    let horiz_svg = export_svg_str(&horiz_path, crop);
    let horiz_segs = parse_svg_segments(&horiz_svg);
    let horiz_texts = parse_svg_texts(&horiz_svg);
    assert_eq!(horiz_segs.len(), 1, "expected 1 horizontal bar, svg={horiz_svg}");
    let seg = &horiz_segs[0];
    assert!((seg.p0.1 - seg.p1.1).abs() < 0.05, "bar must be horizontal: {seg:?}");
    assert!((seg.p1.0 - seg.p0.0).abs() > 1.0, "bar must have positive length: {seg:?}");
    let num = horiz_texts.iter().find(|t| t.text == "1").expect("numerator text");
    let den = horiz_texts.iter().find(|t| t.text == "2").expect("denominator text");
    // In SVG Y-down coordinates, numerator sits at smaller Y than denominator.
    assert!(num.y < seg.p0.1 && seg.p0.1 < den.y, "bar must sit between num={num:?} and den={den:?}: {seg:?}");

    // Diagonal fraction: 1 ascending diagonal segment (dx > 0, dy < 0 in SVG Y-down coords).
    let diag_path = write_mtext_dxf(dir.path(), "diag.dxf", simple_mtext(r"12\S1#2;"));
    let diag_svg = export_svg_str(&diag_path, crop);
    let diag_segs = parse_svg_segments(&diag_svg);
    let diag_texts = parse_svg_texts(&diag_svg);
    assert_eq!(diag_segs.len(), 1, "expected 1 diagonal bar, svg={diag_svg}");
    let dseg = &diag_segs[0];
    assert!(dseg.p1.0 > dseg.p0.0 + 1.0 && dseg.p1.1 < dseg.p0.1 - 1.0, "expected ascending slash: {dseg:?}");
    let dnum = diag_texts.iter().find(|t| t.text == "1").expect("diag numerator");
    let dden = diag_texts.iter().find(|t| t.text == "2").expect("diag denominator");
    assert!(dnum.x < dden.x && dnum.y < dden.y, "numerator must be upper-left of denominator");

    // Tolerance stack (^): MUST NOT emit any bar.
    let tol_path = write_mtext_dxf(dir.path(), "tol.dxf", simple_mtext(r"12\S1^2;"));
    let tol_svg = export_svg_str(&tol_path, crop);
    assert!(
        parse_svg_segments(&tol_svg).is_empty(),
        "tolerance stack must emit zero bars, got {:?}",
        parse_svg_segments(&tol_svg)
    );

    // Empty numerator/denominator & spaces still emit a bar; inline color & transparency propagate.
    for (fname, raw) in [
        ("empty_num.dxf", r"\S/2;"),
        ("empty_den.dxf", r"\S1/;"),
        ("spaced.dxf", r"\S 1 / 2 ;"),
    ] {
        let p = write_mtext_dxf(dir.path(), fname, simple_mtext(raw));
        let segs = parse_svg_segments(&export_svg_str(&p, crop));
        assert_eq!(segs.len(), 1, "{raw} must emit 1 bar");
    }

    let mut colored = simple_mtext(r"{\C1;\S1/2;}");
    colored.common.transparency = Transparency::Explicit(128);
    let col_path = write_mtext_dxf(dir.path(), "colored.dxf", colored);
    let col_svg = export_svg_str(&col_path, crop);
    let col_segs = parse_svg_segments(&col_svg);
    let col_texts = parse_svg_texts(&col_svg);
    assert_eq!(col_segs.len(), 1);
    assert_eq!(col_segs[0].stroke, col_texts[0].fill, "bar must inherit inline run color");
    assert!(
        col_segs[0].attrs.contains("stroke-opacity="),
        "bar must inherit entity transparency: {}",
        col_segs[0].attrs
    );
}

#[test]
fn svg_transforms_fraction_bars_with_rotation_mirror_scale_and_wrap() {
    let dir = tempfile::tempdir().unwrap();
    let crop = Some((-80.0, -80.0, 120.0, 120.0));

    // 90-degree rotated horizontal fraction becomes a vertical stroke in SVG.
    let mut rot90 = simple_mtext(r"\S1/2;");
    rot90.rotation = std::f64::consts::FRAC_PI_2;
    let rot_path = write_mtext_dxf(dir.path(), "rot90.dxf", rot90);
    let rot_segs = parse_svg_segments(&export_svg_str(&rot_path, crop));
    assert_eq!(rot_segs.len(), 1);
    assert!(
        (rot_segs[0].p0.0 - rot_segs[0].p1.0).abs() < 0.05
            && (rot_segs[0].p1.1 - rot_segs[0].p0.1).abs() > 1.0,
        "90-deg rotated horizontal bar must be vertical: {:?}",
        rot_segs[0]
    );

    // Non-uniform INSERT scale (2x in X, 1x in Y) doubles the horizontal bar length.
    let build_insert_svg = |sx: f64, sy: f64, fname: &str| {
        let mut doc = CadDocument::new();
        let mut blk = BlockRecord::new("FRAC_BLK");
        blk.handle = doc.allocate_handle();
        let blk_h = blk.handle;
        doc.block_records.add(blk).unwrap();
        let mut m = MText::with_value(r"\S1/2;".to_string(), Vector3::ZERO);
        m.attachment_point = AttachmentPoint::TopLeft;
        m.height = 10.0;
        m.common.owner_handle = blk_h;
        doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
        let ins = Insert::new("FRAC_BLK", Vector3::new(10.0, 10.0, 0.0)).with_scale(sx, sy, 1.0);
        doc.add_entity(EntityType::Insert(ins)).unwrap();
        let p = dir.path().join(fname);
        DxfWriter::new(&doc).write_to_file(&p).unwrap();
        export_svg_str(&p, crop)
    };
    let s1 = parse_svg_segments(&build_insert_svg(1.0, 1.0, "ins_1x.dxf"));
    let s2 = parse_svg_segments(&build_insert_svg(2.0, 1.0, "ins_2x.dxf"));
    let sm = parse_svg_segments(&build_insert_svg(-1.0, 1.0, "ins_mir.dxf"));
    assert_eq!((s1.len(), s2.len(), sm.len()), (1, 1, 1));
    let len1 = (s1[0].p1.0 - s1[0].p0.0).abs();
    let len2 = (s2[0].p1.0 - s2[0].p0.0).abs();
    assert!((len2 / len1 - 2.0).abs() < 0.05, "2x X-scale should double bar length: {len1} vs {len2}");
    // Mirrored X reverses segment direction horizontally.
    assert!(sm[0].p1.0 < sm[0].p0.0 - 1.0, "X-mirrored INSERT should reverse bar X direction: {:?}", sm[0]);

    // Multi-line wrapped MTEXT places bars on separate vertical lines.
    let mut wrapped = simple_mtext(r"first \S1/2; second \S3#4;");
    wrapped.rectangle_width = 60.0;
    let wrap_path = write_mtext_dxf(dir.path(), "wrap.dxf", wrapped);
    let wrap_segs = parse_svg_segments(&export_svg_str(&wrap_path, crop));
    assert_eq!(wrap_segs.len(), 2, "expected 2 bars across wrapped lines: {wrap_segs:?}");
    let mid_y = |s: &SvgSegment| 0.5 * (s.p0.1 + s.p1.1);
    assert!((mid_y(&wrap_segs[0]) - mid_y(&wrap_segs[1])).abs() > 10.0);
}

#[test]
fn png_and_pdf_render_stacked_fraction_bars_and_omit_tolerance_bar() {
    let dir = tempfile::tempdir().unwrap();
    let crop = Some((0.0, 0.0, 40.0, 35.0));

    let horiz_path = write_mtext_dxf(dir.path(), "p_horiz.dxf", simple_mtext(r"\S1/2;"));
    let diag_path = write_mtext_dxf(dir.path(), "p_diag.dxf", simple_mtext(r"\S1#2;"));
    let tol_path = write_mtext_dxf(dir.path(), "p_tol.dxf", simple_mtext(r"\S1^2;"));

    // PNG pixel falsification: the vertical midpoint row between numerator and denominator
    // (world y = 20 - 5 = 15) must contain dark ink for \S1/2; and stay white for \S1^2;.
    let horiz_png = dir.path().join("horiz.png");
    let diag_png = dir.path().join("diag.png");
    let tol_png = dir.path().join("tol.png");
    for (src, out) in [(&horiz_path, &horiz_png), (&diag_path, &diag_png), (&tol_path, &tol_png)] {
        let res = render_file_ex(
            src.to_str().unwrap(),
            out.to_str().unwrap(),
            "Model",
            false,
            "light",
            crop,
            400,
            4096,
            None,
            None,
            false,
        )
        .expect("render PNG");
        assert!(res.width > 0 && res.height > 0);
    }
    let img_h = image::open(&horiz_png).expect("open horiz png").to_rgb8();
    let img_t = image::open(&tol_png).expect("open tol png").to_rgb8();
    assert_eq!(img_h.dimensions(), img_t.dimensions());
    let (w, h) = img_h.dimensions();
    // World y = 15 in [0, 35] maps to Y-down pixel fraction (35 - 15) / 35 = 20/35.
    let bar_py = ((20.0 / 35.0) * f64::from(h)).round() as u32;
    let count_dark_band = |img: &image::RgbImage| -> usize {
        let mut dark = 0usize;
        for y in bar_py.saturating_sub(2)..=(bar_py + 2).min(h - 1) {
            for x in 0..w {
                let p = img.get_pixel(x, y);
                if p[0] < 200 || p[1] < 200 || p[2] < 200 {
                    dark += 1;
                }
            }
        }
        dark
    };
    let dark_horiz = count_dark_band(&img_h);
    let dark_tol = count_dark_band(&img_t);
    assert!(dark_horiz > 20, "expected horizontal bar ink in PNG midpoint band, got {dark_horiz}");
    assert_eq!(dark_tol, 0, "expected no bar ink in tolerance stack PNG midpoint band, got {dark_tol}");

    // PDF export: / and # each draw 1 vector stroke primitive; ^ draws 0 vector strokes.
    for (path, expected_strokes) in [(&horiz_path, 1usize), (&diag_path, 1usize), (&tol_path, 0usize)] {
        let (outcome, bytes) = export_pdf_to_vec(&PdfExportMemOpts {
            path: path.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            theme: "light",
            bbox_opt: crop,
            font_path: None,
            ctb_path: None,
            coord_grid: false,
            layers: None,
            physical: false,
            stb_layers: None,
            shx_dir: None,
        })
        .expect("export PDF");
        assert!(bytes.starts_with(b"%PDF-"));
        assert_eq!(outcome.pages.len(), 1);
        let page = &outcome.pages[0];
        assert_eq!(page.text_drawn, 2, "{}: expected 2 text runs", path.display());
        assert_eq!(
            page.drawn_primitives,
            expected_strokes,
            "{}: drawn={} text={}",
            path.display(),
            page.drawn_primitives,
            page.text_drawn
        );
    }
}

#[test]
fn dimfrac_dimensions_draw_fraction_bars_and_keep_bounds_consistent() {
    let dir = tempfile::tempdir().unwrap();
    for (dimfrac, expected_code, expect_horizontal) in [
        (0i16, r"\S1/2;", true),
        (1i16, r"\S1#2;", false),
    ] {
        let src = dir.path().join(format!("dimfrac_{dimfrac}_src.dwg"));
        let out = dir.path().join(format!("dimfrac_{dimfrac}_out.dwg"));
        let mut doc = CadDocument::new();
        let mut style = DimStyle::new("ARCH_FRAC");
        style.dimlunit = 4;
        style.dimdec = 4;
        style.dimzin = 1;
        style.dimfrac = dimfrac;
        style.dimtxt = 6.0;
        doc.dim_styles.add(style).unwrap();
        DwgWriter::write_to_file(&src, &doc).unwrap();

        let ver = _rust_core::scene_ir::drawing_snapshot_version(&src).unwrap();
        let res = _rust_core::drawing::edit(
            src.to_str().unwrap(),
            &json!({
                "snapshot_version": ver,
                "operations": [{
                    "op": "add",
                    "type": "dimension",
                    "mode": "linear",
                    "axis": "x",
                    "layer": "0",
                    "style": "ARCH_FRAC",
                    "from": [0, 0],
                    "to": [102.5, 0],
                    "dim_line_point": [102.5, 24]
                }]
            }),
            out.to_str().unwrap(),
        )
        .expect("add DIMFRAC dimension");
        assert_eq!(res["readback_verified"], true, "{res}");

        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        let dim_hex = res["impact"]["added"][0].as_str().unwrap();
        let dim_h = acadrust::Handle::new(u64::from_str_radix(dim_hex, 16).unwrap());
        let EntityType::Dimension(dim) = saved.get_entity(dim_h).unwrap() else {
            panic!("expected DIMENSION");
        };
        let block = saved.block_records.get(&dim.base().block_name).unwrap();
        let mtext = block
            .entity_handles
            .iter()
            .find_map(|&h| match saved.get_entity(h) {
                Some(EntityType::MText(t)) => Some(t),
                _ => None,
            })
            .expect("dimension MTEXT");
        assert!(
            mtext.value.contains(expected_code),
            "DIMFRAC={dimfrac} expected {expected_code}, got {:?}",
            mtext.value
        );

        let svg = export_svg_str(&out, None);
        let texts = parse_svg_texts(&svg);
        let segs = parse_svg_segments(&svg);
        let num = texts.iter().find(|t| t.text == "1").expect("dim fraction numerator");
        let den = texts.iter().find(|t| t.text == "2").expect("dim fraction denominator");
        let bar_found = segs.iter().any(|s| {
            let mx = 0.5 * (s.p0.0 + s.p1.0);
            let my = 0.5 * (s.p0.1 + s.p1.1);
            let near_frac = (mx - 0.5 * (num.x + den.x)).abs() < 40.0
                && my > num.y - 30.0
                && my < den.y + 30.0;
            let len = (s.p1.0 - s.p0.0).hypot(s.p1.1 - s.p0.1);
            if !near_frac || len <= 1.0 || len > 120.0 {
                return false;
            }
            if expect_horizontal {
                (s.p0.1 - s.p1.1).abs() < 0.1 && my > num.y && my < den.y
            } else {
                s.p1.0 > s.p0.0 + 1.0 && s.p1.1 < s.p0.1 - 1.0
            }
        });
        assert!(bar_found, "DIMFRAC={dimfrac}: expected fraction bar near num={num:?} den={den:?}; segs={segs:?}");

        // Verify inspect/query MTEXT bounds agree with rendered extent and encompass the fraction.
        let (svg_out, _) = export_svg_to_vec(&SvgExportMemOpts {
            path: out.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            theme: "light",
            bbox_override: None,
            max_px: 800,
            ctb_path: None,
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .expect("export SVG outcome");
        let svg_bbox = svg_out.bbox;
        let decode_ctx = _rust_core::decode_ctx::DocDecodeCtx::from_doc(&saved, Some(&out));
        let corners = cad_scene_ir::mtext_visual_corners_2d(
            mtext,
            cad_scene_ir::TextSource {
                doc: &saved,
                decode: &decode_ctx,
                linked_columns: &cad_scene_ir::mtext_layout::LinkedColumnWidths::new(),
            },
        )
        .expect("complete layout")
        .expect("mtext visual corners");
        for (cx, cy) in corners {
            assert!(
                cx >= svg_bbox[0] - 1e-3 && cx <= svg_bbox[2] + 1e-3
                    && cy >= svg_bbox[1] - 1e-3 && cy <= svg_bbox[3] + 1e-3,
                "DIMFRAC={dimfrac}: MTEXT corner ({cx}, {cy}) outside SVG bbox {svg_bbox:?}"
            );
        }
    }
}
