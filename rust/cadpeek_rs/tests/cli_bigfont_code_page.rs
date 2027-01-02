#![cfg(feature = "cli")]
//! #1758: a Big5 / Shift-JIS / EUC-KR big font is read at the code of the drawing's
//! `$DWGCODEPAGE`, not at the GB18030 code, which there numbers an unrelated glyph.

use acadrust::entities::{MText, Text};
use acadrust::tables::TextStyle;
use acadrust::{CadDocument, DxfWriter, EntityType, Vector3};
use serde_json::Value;
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// An upright stroke 8 units high, advancing 6.
const UPRIGHT: &[u8] = &[0x00, 0x01, 0x84, 0x02, 0x08, 6, (-8i8) as u8, 0x00];
/// A bar 40 units wide, advancing 50: the glyph at the character's GB18030 code.
const BAR: &[u8] = &[0x00, 0x02, 0x08, 0, 4, 0x01, 0x08, 40, 0, 0x02, 0x08, 10, (-4i8) as u8, 0x00];

fn bigfont(glyphs: &[(u16, &[u8])]) -> Vec<u8> {
    let mut buf = b"AutoCAD-86 bigfont 1.0\r\n\x1a".to_vec();
    let info: &[u8] = b"CJK\x00\x08\x00\x00\x00";
    let count = glyphs.len() + 1;
    for v in [8u16, count as u16, 1, 0x8140, 0xFEFE] {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    let mut offset = buf.len() + count * 8;
    let mut blobs = Vec::new();
    for &(code, raw) in [(0u16, info)].iter().chain(glyphs) {
        buf.extend_from_slice(&code.to_le_bytes());
        buf.extend_from_slice(&(raw.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += raw.len();
        blobs.extend_from_slice(raw);
    }
    buf.extend_from_slice(&blobs);
    buf
}

fn unifont() -> Vec<u8> {
    let info: &[u8] = b"Prim\x00\x08\x00\x00\x00";
    let mut buf = b"AutoCAD-86 unifont 1.0\r\n\x1a".to_vec();
    buf.extend_from_slice(&2u32.to_le_bytes());
    buf.extend_from_slice(&(info.len() as u16).to_le_bytes());
    buf.extend_from_slice(info);
    buf.extend_from_slice(&0x41u16.to_le_bytes());
    buf.extend_from_slice(&(UPRIGHT.len() as u16).to_le_bytes());
    buf.extend_from_slice(UPRIGHT);
    buf
}

fn code_in(enc: &'static encoding_rs::Encoding, ch: char) -> u16 {
    let mut utf8 = [0u8; 4];
    let (bytes, _, unmappable) = enc.encode(ch.encode_utf8(&mut utf8));
    assert!(!unmappable && bytes.len() == 2, "{ch} in {}", enc.name());
    u16::from_be_bytes([bytes[0], bytes[1]])
}

fn run(dir: &Path, args: &[&str]) -> Value {
    let out = hermetic_cmd().current_dir(dir).args(args).arg("--json").output().unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

/// A drawing in `code_page` whose text style `BF` pairs the test unifont with the big font.
fn styled_doc(code_page: &str) -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.code_page = code_page.into();
    let mut style = TextStyle::new("BF");
    style.font_file = "prim_t.shx".into();
    style.big_font_file = "bf_t.shx".into();
    doc.text_styles.add(style).unwrap();
    doc
}

/// Label box of a TEXT `ch` in the PNG's sidecar and the query bbox of an MTEXT `ch`, drawn
/// from a big font holding `glyphs` under `code_page`. The query box is the MTEXT's: a TEXT's
/// query bbox is a font-independent width estimate, while MTEXT bounds are laid out with the
/// style's SHX advances through the document's decode context.
fn measure(code_page: &str, ch: char, glyphs: &[(u16, &[u8])]) -> (Vec<f64>, Vec<f64>) {
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    std::fs::write(dir.join("prim_t.shx"), unifont()).unwrap();
    std::fs::write(dir.join("bf_t.shx"), bigfont(glyphs)).unwrap();
    let mut doc = styled_doc(code_page);
    // An ASCII anchor far away fixes the view, so both drawings map world to pixels alike.
    for (value, at) in [(ch.to_string(), 100.0), ("A".to_string(), 2000.0)] {
        let mut text = Text::with_value(&value, Vector3::new(at, at, 0.)).with_height(100.);
        text.style = "BF".into();
        doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    }
    let source = dir.join("cjk.dxf");
    DxfWriter::new(&doc).write_to_file(&source).unwrap();

    run(dir, &["render", path_str(&source), "-o", "cjk.png", "--labels-json", "labels.json"]);
    let labels: Value = serde_json::from_slice(&std::fs::read(dir.join("labels.json")).unwrap()).unwrap();
    let label = labels["labels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["text"] == ch.to_string().as_str())
        .unwrap_or_else(|| panic!("{code_page}: no label for {ch}: {labels}"));
    let pixel: Vec<f64> = label["pixel_bbox"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();

    let mut mdoc = styled_doc(code_page);
    let mut mtext = MText::with_value(&ch.to_string(), Vector3::new(100., 100., 0.)).with_height(100.);
    mtext.style = "BF".into();
    mdoc.add_entity(EntityType::MText(Box::new(mtext))).unwrap();
    let msource = dir.join("cjk_mtext.dxf");
    DxfWriter::new(&mdoc).write_to_file(&msource).unwrap();
    let query = run(dir, &["query", path_str(&msource), "--type", "MTEXT"]);
    let entity = query["entities"]
        .as_array()
        .unwrap()
        .first()
        .unwrap_or_else(|| panic!("{code_page}: no MTEXT {ch}: {query}"));
    let bbox: Vec<f64> = entity["bbox"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    (pixel, bbox)
}

#[test]
fn big_font_glyph_follows_the_drawing_code_page() {
    for (code_page, enc, ch) in [
        ("ANSI_950", encoding_rs::BIG5, '中'),
        ("ANSI_932", encoding_rs::SHIFT_JIS, '門'),
        ("ANSI_949", encoding_rs::EUC_KR, '中'),
    ] {
        let native = code_in(enc, ch);
        let gb = code_in(encoding_rs::GB18030, ch);
        let (alone_px, alone_bbox) = measure(code_page, ch, &[(native, UPRIGHT)]);
        let (both_px, both_bbox) = measure(code_page, ch, &[(native, UPRIGHT), (gb, BAR)]);
        assert_eq!(both_px, alone_px, "{code_page}: label box took the GB18030 glyph");
        assert_eq!(both_bbox, alone_bbox, "{code_page}: query bbox took the GB18030 glyph");
        // The boxes do follow the glyph: the bar at the character's own code measures wider.
        let (bar_px, bar_bbox) = measure(code_page, ch, &[(native, BAR)]);
        assert!(bar_px[2] - bar_px[0] > alone_px[2] - alone_px[0] + 1.0, "{code_page}: {bar_px:?} vs {alone_px:?}");
        assert!(bar_bbox[2] - bar_bbox[0] > alone_bbox[2] - alone_bbox[0] + 1.0, "{code_page}: {bar_bbox:?} vs {alone_bbox:?}");
    }
}
