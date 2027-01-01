#![cfg(feature = "cli")]
//! A font selected for painting must also determine the automatic sheet (#1327).
use acadrust::{entities::MText, tables::TextStyle, CadDocument, DxfWriter, EntityType, Vector3};
use serde_json::Value;
use std::path::Path;
mod support;
use support::{hermetic_cmd, hermetic_tempdir};

// Synthetic SHX, 10 units high. A is an 8-unit stroke and a 1-unit pen lift.
fn wide_font() -> Vec<u8> {
    let info = b"WIDE\x00\x0a\x02\x00\x00";
    let space = [0x00, 0x02, 0x60, 0x00];
    let bar = [0x00, 0x01, 0x80, 0x02, 0x10, 0x00];
    let mut buf = b"AutoCAD-86 shapes 1.1\r\n\x1a".to_vec();
    for v in [
        0u16,
        255,
        3,
        0,
        info.len() as u16,
        32,
        space.len() as u16,
        65,
        bar.len() as u16,
    ] {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    buf.extend_from_slice(info);
    buf.extend_from_slice(&space);
    buf.extend_from_slice(&bar);
    buf
}

fn drawing(path: &Path, value: &str, width: f64, in_block: bool) {
    let mut doc = CadDocument::new();
    let mut style = TextStyle::new("CUSTOM");
    style.font_file = "sheet1327.shx".into();
    doc.text_styles.add(style).unwrap();
    let mut m = MText::with_value(value, Vector3::ZERO).with_height(10.);
    m.rectangle_width = width;
    m.style = "CUSTOM".into();
    if in_block {
        use acadrust::{entities::Insert, tables::BlockRecord};
        let mut block = BlockRecord::new("LABEL");
        block.handle = doc.allocate_handle();
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        m.common.owner_handle = block.handle;
        doc.block_records.add(block).unwrap();
        let insert = Insert::new("LABEL", Vector3::new(100., 20., 0.));
        doc.add_entity(EntityType::Insert(insert)).unwrap();
    }
    doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

fn frame(path: &Path, fonts: Option<&Path>, format: &str) -> [f64; 4] {
    let output = path.with_extension(format);
    let mut cmd = hermetic_cmd();
    cmd.arg("render")
        .arg(path)
        .args(["--layout", "Model", "--json"])
        .arg("-o")
        .arg(&output);
    if let Some(dir) = fonts {
        cmd.arg("--shx-dir").arg(support::path_str(dir));
    }
    let result = cmd.output().unwrap();
    assert!(result.status.success(), "{result:?}");
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert!(output.metadata().unwrap().len() > 0);
    serde_json::from_value(report["bbox"].clone()).unwrap()
}

#[test]
fn explicit_shx_advances_determine_the_sheet() {
    let dir = hermetic_tempdir();
    let fonts = hermetic_tempdir();
    let path = dir.path().join("label.dxf");
    drawing(&path, "AAAAAA", 0., false);
    std::fs::write(fonts.path().join("sheet1327.shx"), wide_font()).unwrap();
    for format in ["svg", "pdf"] {
        let actual = frame(&path, Some(fonts.path()), format);
        // Six 9-unit advances at the standard MTEXT width factor of 0.78.
        assert!(
            (actual[2] - actual[0] - 42.12).abs() < 1e-6,
            "{format}: {actual:?}"
        );
    }
}

fn png(path: &Path, fonts: Option<&Path>) -> [f64; 4] {
    use _rust_core::render::{render_scene_to_png_bytes, RenderMemOpts};
    let opts = RenderMemOpts {
        path: support::path_str(path),
        layout: "Model",
        auto_rotate: false,
        theme: "color",
        bbox_override: None,
        max_px: 512,
        font_path: None,
        ctb_path: None,
        coord_grid: false,
        revcloud_boxes: &[],
        shx_dir: fonts.map(support::path_str),
        layers: None,
        renderer: Default::default(),
    };
    let (result, image) = render_scene_to_png_bytes(&opts).unwrap();
    assert!(image.starts_with(b"\x89PNG"));
    result.bbox
}

#[test]
fn cached_drawing_does_not_keep_the_previous_font_directory() {
    let dir = hermetic_tempdir();
    let fonts = hermetic_tempdir();
    let empty = hermetic_tempdir();
    let path = dir.path().join("cache.dxf");
    drawing(&path, "AAA AAA", 41., false);
    std::fs::write(fonts.path().join("sheet1327.shx"), wide_font()).unwrap();
    // Default metrics fit a single line. The wide glyphs force a second baseline.
    let fallback = png(&path, None);
    let wrapped = png(&path, Some(fonts.path()));
    assert!(
        wrapped[3] - wrapped[1] > fallback[3] - fallback[1],
        "{wrapped:?} vs {fallback:?}"
    );
    assert_eq!(png(&path, Some(empty.path())), fallback);
    assert_eq!(png(&path, None), fallback);
    assert_eq!(png(&path, Some(fonts.path())), wrapped);
    let svg = frame(&path, Some(fonts.path()), "svg");
    for (coord, expected) in svg.into_iter().zip(wrapped) {
        assert!((coord - expected).abs() < 1e-6, "{svg:?} vs {wrapped:?}");
    }
}

#[test]
fn block_text_uses_drawing_and_explicit_font_directories_consistently() {
    let dir = hermetic_tempdir();
    let bundled = hermetic_tempdir();
    let path = dir.path().join("insert.dxf");
    drawing(&path, "AAAAAA", 0., true);
    let copy = bundled.path().join("copy.dxf");
    std::fs::copy(&path, &copy).unwrap();
    std::fs::write(bundled.path().join("sheet1327.shx"), wide_font()).unwrap();
    let explicit = frame(&path, Some(bundled.path()), "svg");
    let automatic = frame(&copy, None, "svg");
    assert_eq!(explicit, automatic);
    assert!(
        (explicit[0] - 100.).abs() < 1e-6 && (explicit[2] - 142.12).abs() < 1e-6,
        "{explicit:?}"
    );
}
