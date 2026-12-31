#![cfg(feature = "cli")]
//! The text of a new MULTILEADER sits beside its leader lines: the stored corner is on the side
//! of the lines, the picture shows it there, and the bounds hold it.

use acadrust::{
    entities::{
        multileader::{TextAlignmentType as Align, TextAttachmentPointType as Corner, TextAttachmentType as At},
        MultiLeader,
    },
    CadDocument, DwgReader, DxfReader, EntityType,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run(args: &[&str]) -> Value {
    let out = hermetic_cmd().args(args).arg("--json").output().expect("run CLI");
    let result: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("{args:?}: {}", String::from_utf8_lossy(&out.stderr)));
    let ok = if args[0] == "inspect" { &result["inspect"]["ok"] } else { &result["ok"] };
    assert_eq!(*ok, true, "{args:?}: {result}");
    result
}

fn read(path: &Path) -> CadDocument {
    if path.extension().is_some_and(|e| e == "dwg") {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

fn multileaders(doc: &CadDocument) -> Vec<MultiLeader> {
    let in_blocks = doc.block_records.iter().flat_map(|b| &b.entity_handles).filter_map(|h| doc.get_entity(*h));
    let all = in_blocks.filter_map(|e| match e {
        EntityType::MultiLeader(m) => Some((**m).clone()),
        _ => None,
    });
    all.collect()
}

fn create(dir: &Path, name: &str, entities: Value) -> PathBuf {
    let (input, out) = (dir.join("create.json"), dir.join(name));
    std::fs::write(&input, json!({"units": "mm", "entities": entities}).to_string()).unwrap();
    run(&["annotate", "--create", path_str(&input), "-o", path_str(&out)]);
    out
}

const AT: [f64; 2] = [100., 50.];
const HEIGHT: f64 = 5.;
/// The space between the end of the lines and the text.
const GAP: f64 = 2.;

/// Tips, and whether the text is to the left of `AT`.
fn cases() -> Vec<(Value, bool)> {
    vec![
        (json!([[60, 20]]), false),
        (json!([[60, 20], [70, 80], [80, 50]]), false),
        (json!([[140, 20]]), true),
        (json!([[140, 20], [130, 80], [120, 50]]), true),
        // Tips on both sides or straight above: the text stays on the right.
        (json!([[60, 20], [140, 20]]), false),
        (json!([[100, 90]]), false),
        (json!([[100, 90], [140, 20]]), false),
        // Almost straight above, by rounding or by hand.
        (json!([[100.0000001, 90]]), false),
        (json!([[101.9, 90]]), false),
        (json!([[102.1, 90]]), true),
    ]
}

fn callout(tips: &Value, value: &str) -> Value {
    json!({"type": "multileader", "points": tips, "at": AT, "value": value, "height": HEIGHT})
}

#[test]
fn the_stored_corner_is_beside_the_lines() {
    for ext in ["dwg", "dxf"] {
        for (tips, on_left) in cases() {
            let dir = hermetic_tempdir();
            let out = create(dir.path(), &format!("new.{ext}"), json!([callout(&tips, "NOTE")]));
            let [m] = &multileaders(&read(&out))[..] else { panic!("{tips}") };
            let c = &m.context;
            let (corner, align, side) =
                if on_left { (Corner::TopRight, Align::Right, -1.) } else { (Corner::TopLeft, Align::Left, 1.) };
            assert_eq!((c.text_attachment_point, m.text_attachment_point), (corner, corner), "{ext} {tips}");
            assert_eq!((c.text_alignment, m.text_alignment), (align, align), "{ext} {tips}");
            assert_eq!(c.leader_roots.len(), 1);
            let root = &c.leader_roots[0];
            assert_eq!((root.direction.x, root.direction.y), (side, 0.), "{ext} {tips}");
            assert_eq!((root.connection_point.x, root.connection_point.y), (AT[0], AT[1]));
            assert_eq!(root.lines.len(), tips.as_array().unwrap().len());
            // Attached at the middle of its first line, which for one line is the middle of the
            // text: it reaches as far above the lines as below. Not at the middle of the whole
            // text, so `set` with `value` can add lines (#1338).
            let top = At::MiddleOfTopLine;
            assert_eq!((c.text_left_attachment, c.text_right_attachment), (top, top), "{ext} {tips}");
            assert_eq!((m.text_left_attachment, m.text_right_attachment), (top, top), "{ext} {tips}");
            assert_eq!((c.text_location.x, c.text_location.y), (AT[0] + side * GAP, AT[1] + HEIGHT / 2.));
            assert_eq!(c.landing_gap, GAP, "{ext} {tips}");
        }
    }
}

/// More than one line: the lines end at the middle of the first line, which is the corner the
/// file stores minus half a line, the same place and attachment as for one line. At the middle of
/// the whole text, AutoCAD would move the text down, and `set` with `value` refuses such a leader
/// (#1338).
#[test]
fn a_multi_line_text_is_attached_at_its_first_line() {
    for ext in ["dwg", "dxf"] {
        for (tips, on_left) in cases() {
            let dir = hermetic_tempdir();
            let out = create(dir.path(), &format!("new.{ext}"), json!([callout(&tips, "FIRST\nSECOND")]));
            let [m] = &multileaders(&read(&out))[..] else { panic!("{tips}") };
            let c = &m.context;
            assert_eq!(c.text_string, r"FIRST\PSECOND", "{ext} {tips}");
            let corner = if on_left { Corner::TopRight } else { Corner::TopLeft };
            assert_eq!((c.text_attachment_point, m.text_attachment_point), (corner, corner), "{ext} {tips}");
            let top = At::MiddleOfTopLine;
            assert_eq!((c.text_left_attachment, c.text_right_attachment), (top, top), "{ext} {tips}");
            assert_eq!((m.text_left_attachment, m.text_right_attachment), (top, top), "{ext} {tips}");
            let side = if on_left { -1. } else { 1. };
            assert_eq!((c.text_location.x, c.text_location.y), (AT[0] + side * GAP, AT[1] + HEIGHT / 2.));
        }
    }
}

const WINDOW: [f64; 4] = [0., 0., 200., 100.];

fn picture(src: &Path, name: &str) -> (image::GrayImage, Value) {
    let out = src.with_file_name(name);
    let window = WINDOW.map(|v| v.to_string()).join(",");
    let result = run(&["render", path_str(src), "--bbox", &window, "--theme", "bw", "-o", path_str(&out)]);
    (image::open(out).unwrap().to_luma8(), result)
}

/// Bounds of the text in drawing units: the pixels that change with its words.
fn drawn_text(src: &Path) -> [f64; 4] {
    let mut doc = read(src);
    for m in multileaders(&doc) {
        let Some(EntityType::MultiLeader(other)) = doc.get_entity_mut(m.common.handle) else { unreachable!() };
        other.common.raw_record = None;
        other.context.text_string = String::new();
    }
    let bare = src.with_file_name("bare.dwg");
    acadrust::DwgWriter::write_to_file(&bare, &doc).unwrap();
    let ((with, result), (without, _)) = (picture(src, "with.png"), picture(&bare, "without.png"));
    assert_eq!(with.dimensions(), without.dimensions());
    let number = |v: &Value| v.as_f64().unwrap();
    let scale = [number(&result["pixel_basis"][0][0]), number(&result["pixel_basis"][1][1])];
    let to_drawing = |i: usize, pixel: u32| {
        number(&result["scene_anchor"][i]) + (f64::from(pixel) - number(&result["pixel_anchor"][i])) / scale[i]
    };
    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for (x, y, pixel) in with.enumerate_pixels() {
        if pixel.0[0].abs_diff(without.get_pixel(x, y).0[0]) > 64 {
            let (x, y) = (to_drawing(0, x), to_drawing(1, y));
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
    }
    assert!(b[2] > b[0] && b[3] > b[1], "no text in the picture");
    b
}

fn bounds(src: &Path) -> [f64; 4] {
    let result = run(&["query", path_str(src), "--type", "MULTILEADER"]);
    let bbox = &result["entities"][0]["bbox"];
    std::array::from_fn(|i| bbox[i].as_f64().unwrap())
}

/// The width in the bounds is an estimate, because the font of the picture can differ.
#[track_caller]
fn assert_inside(text: [f64; 4], all: [f64; 4]) {
    let wide = 0.5 + 0.15 * (text[2] - text[0]);
    let inside = text[0] > all[0] - wide && text[2] < all[2] + wide && text[1] > all[1] - 0.5 && text[3] < all[3] + 0.5;
    assert!(inside, "{text:?} not in {all:?}");
}

/// The picture shows the text beside the lines, and the bounds hold it, for short and long text.
#[test]
fn the_picture_shows_the_text_beside_the_lines() {
    for (tips, on_left) in cases() {
        for value in ["ABC", "A MUCH LONGER TEXT"] {
            let dir = hermetic_tempdir();
            let src = create(dir.path(), "new.dwg", json!([callout(&tips, value)]));
            let (text, all) = (drawn_text(&src), bounds(&src));
            let near = if on_left { AT[0] - GAP - text[2] } else { text[0] - AT[0] - GAP };
            assert!((-0.5..1.5).contains(&near), "{tips} {value}: {text:?}");
            let middle = (text[1] + text[3]) / 2.;
            assert!((middle - AT[1]).abs() < 1., "{tips} {value}: {text:?}");
            assert_inside(text, all);
            // The bounds have no empty space where the text is not.
            let far = if on_left { all[2] } else { all[0] };
            let ends = tips.as_array().unwrap().iter().map(|t| t[0].as_f64().unwrap()).chain([AT[0]]);
            let lines = if on_left { ends.fold(f64::MIN, f64::max) } else { ends.fold(f64::MAX, f64::min) };
            assert!((far - lines).abs() < 1e-6, "{tips} {value}: {all:?}");
        }
    }
}

/// AutoCAD Web draws the text from the stored corner, also when the alignment does not agree, as in
/// the files that `add` made in 12.5.0 and before.
#[test]
fn the_picture_follows_the_stored_corner() {
    let cases = [
        (Corner::TopLeft, 0., 1.),
        (Corner::TopCenter, 0.5, 1.),
        (Corner::TopRight, 1., 1.),
        (Corner::MiddleLeft, 0., 0.5),
        (Corner::BottomRight, 1., 0.),
    ];
    let dir = hermetic_tempdir();
    let src = create(dir.path(), "new.dwg", json!([callout(&json!([[60, 20]]), "SOME TEXT")]));
    let original = read(&src);
    for (corner, x, y) in cases {
        let mut doc = original.clone();
        let h = multileaders(&doc)[0].common.handle;
        let Some(EntityType::MultiLeader(m)) = doc.get_entity_mut(h) else { unreachable!() };
        m.common.raw_record = None;
        m.context.text_attachment_point = corner;
        let at = m.context.text_location;
        acadrust::DwgWriter::write_to_file(&src, &doc).unwrap();
        let (text, all) = (drawn_text(&src), bounds(&src));
        let held = [text[0] + x * (text[2] - text[0]), text[1] + y * (text[3] - text[1])];
        assert!((held[0] - at.x).abs() < 1. && (held[1] - at.y).abs() < 1., "{corner:?}: {text:?}");
        assert_inside(text, all);
    }
}

/// Text in a turned or mirrored block stays on its side of the lines, inside the bounds.
#[test]
fn the_text_stays_beside_the_lines_in_a_block() {
    let near = |a: f64, b: f64| (a - b).abs() < 1.5;
    for (tip, on_left) in [([-40, -30], false), ([40, -30], true)] {
        for (turn, mirror) in [(0, 1), (90, 1), (180, 1), (270, 1), (0, -1), (90, -1)] {
            let dir = hermetic_tempdir();
            let item = json!({"type": "multileader", "points": [tip], "at": [0, 0], "value": "SOME TEXT", "height": HEIGHT});
            let spec = json!({"units": "mm", "blocks": [{"name": "NOTE", "entities": [item]}],
                "entities": [{"type": "insert", "block": "NOTE", "at": AT, "rotation_deg": turn, "scale_x": mirror, "scale_y": 1}]});
            let (input, src) = (dir.path().join("create.json"), dir.path().join("new.dwg"));
            std::fs::write(&input, spec.to_string()).unwrap();
            run(&["annotate", "--create", path_str(&input), "-o", path_str(&src)]);
            let text = drawn_text(&src);
            let all = bounds(&src);
            // The bounds of the drawing hold the text in the block as well.
            let inspect = run(&["inspect", path_str(&src)])["inspect"]["bbox"].clone();
            for (k, v) in ["xmin", "ymin", "xmax", "ymax"].iter().zip(all) {
                assert!((inspect[k].as_f64().unwrap() - v).abs() < 0.01, "{turn} {mirror}: {inspect} {all:?}");
            }
            let case = format!("{tip:?} {turn} {mirror}: {text:?} in {all:?}");
            // The direction from the lines to the text.
            let side = if on_left { -f64::from(mirror) } else { f64::from(mirror) };
            let (dx, dy) = match turn { 0 => (side, 0.), 90 => (0., side), 180 => (-side, 0.), _ => (0., -side) };
            if dx != 0. {
                assert!(near(if dx > 0. { text[0] } else { text[2] }, AT[0] + dx * GAP), "{case}");
                assert!(near((text[1] + text[3]) / 2., AT[1]), "{case}");
            } else {
                assert!(near(if dy > 0. { text[1] } else { text[3] }, AT[1] + dy * GAP), "{case}");
                assert!(near((text[0] + text[2]) / 2., AT[0]), "{case}");
            }
            let wide = 0.5 + 0.15 * (text[2] - text[0]).max(text[3] - text[1]);
            assert!(text[0] > all[0] - wide && text[1] > all[1] - wide && text[2] < all[2] + wide && text[3] < all[3] + wide, "{case}");
        }
    }
}

/// An empty text in a block has no place, so its unused zero point does not stretch the bounds.
#[test]
fn a_leader_without_text_does_not_stretch_the_bounds() {
    let dir = hermetic_tempdir();
    let item = json!({"type": "multileader", "points": [[1000, 1000]], "at": [1040, 1020], "value": "NOTE", "height": HEIGHT});
    let spec = json!({"units": "mm", "blocks": [{"name": "NOTE", "entities": [item]}],
        "entities": [{"type": "insert", "block": "NOTE", "at": [5000, 5000]}]});
    let (input, src) = (dir.path().join("create.json"), dir.path().join("new.dwg"));
    std::fs::write(&input, spec.to_string()).unwrap();
    run(&["annotate", "--create", path_str(&input), "-o", path_str(&src)]);
    let mut doc = read(&src);
    let h = multileaders(&doc)[0].common.handle;
    let Some(EntityType::MultiLeader(m)) = doc.get_entity_mut(h) else { unreachable!() };
    m.common.raw_record = None;
    m.context.text_string = String::new();
    m.context.text_location = acadrust::Vector3::ZERO;
    acadrust::DwgWriter::write_to_file(&src, &doc).unwrap();
    let bbox = &run(&["inspect", path_str(&src)])["inspect"]["bbox"];
    assert_eq!((&bbox["xmin"], &bbox["ymin"]), (&json!(6000.), &json!(6000.)), "{bbox}");
}

/// The text of a multileader belongs to its own lines. A nearer one is no label for this block leader.
#[test]
fn a_leader_keeps_the_label_next_to_it() {
    let dir = hermetic_tempdir();
    let name = "architectural_-_annotation_scaling_and_multileaders.dwg";
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/annotations").join(name);
    let src = dir.path().join("public.dwg");
    std::fs::copy(from, &src).unwrap();
    let result = run(&["audit", path_str(&src)]);
    let bindings = result["leader_bindings"].as_array().unwrap();
    let at = |b: &&Value| (b["tip"][0].as_f64().unwrap() - 445.31).abs() < 0.01 && (b["tip"][1].as_f64().unwrap() - 262.11).abs() < 0.01;
    assert_eq!(bindings.iter().find(at).unwrap()["text"], "SEE");
}

/// `B24` hangs from its right corner, at the right end of this group of 14 texts.
#[test]
fn a_right_corner_keeps_the_text_in_its_view() {
    let dir = hermetic_tempdir();
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs/sample_AC1018.dwg");
    let src = dir.path().join("public.dwg");
    std::fs::copy(from, &src).unwrap();
    let view = run(&["inspect", path_str(&src)])["inspect"]["sub_views"][0].clone();
    assert_eq!((&view["text_count"], &view["bbox"][2]), (&json!(14), &json!(1784.45)), "{view}");
}
