#![cfg(feature = "cli")]
//! The embedded viewer writes edits and notes in WCS, so every coordinate the page reads must be
//! WCS too, also when the drawing's UCS is turned and its texts follow it. The plan here is a
//! 10000 x 6000 rectangle with four labels, turned 30 degrees about the origin; its file differs
//! between the two cases only in `$UCSXDIR` / `$UCSYDIR`, so both must read exactly the same.
//! Finished PDF / SVG / PNG exports keep turning the sheet upright.
use _rust_core::pdf_export::{export_pdf_to_vec, PdfExportMemOpts};
use _rust_core::render::{render_scene_to_png_bytes, RenderMemOpts};
use _rust_core::render_vello::RenderBackend;
use _rust_core::scene_ir::load_or_build_scene_with_rotate;
use _rust_core::svg_labels::{export_svg_to_vec, SvgExportMemOpts};
use _rust_core::web_host::NativeWebBackend;
use acadrust::entities::{Circle, Dimension, DimensionAligned, Insert, Line, Text};
use acadrust::tables::BlockRecord;
use acadrust::{CadDocument, DwgReader, DxfReader, DxfWriter, EntityType, Vector3};
use cad_web::{picture_box, WebCadBackend, WebDrawingSvg, WebExportKind, WebExportRequest, WebNoteText};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

const TURN_DEG: f64 = 30.0;
const WIDTH: f64 = 10_000.0;
const DEPTH: f64 = 6_000.0;
const TEXT_HEIGHT: f64 = 300.0;
const CORNERS: [[f64; 2]; 4] = [[0.0, 0.0], [WIDTH, 0.0], [WIDTH, DEPTH], [0.0, DEPTH]];
/// Index of the edge from (10000, 6000) to (0, 6000) in drawing order.
const TOP: usize = 2;

/// Full-precision answers: far above f64 noise (2e-12 at these coordinates), far below the
/// hundreds of units a turned answer is off.
const TOL: f64 = 1e-6;
/// Sheet, room and loop boxes, audited dimensions and grid lines are rounded to two decimals.
const ROUNDED_TOL: f64 = 0.01;
/// Picked shapes are stored as f32 offsets from the sheet centre: one step below 16384.
const PICK_TOL: f64 = 1.0 / 1024.0;
/// SVG coordinates are printed with two decimals.
const PIXEL_TOL: f64 = 0.01;

/// Where a point of the upright plan is stored in the file.
fn wcs([x, y]: [f64; 2]) -> [f64; 2] {
    let (sin, cos) = TURN_DEG.to_radians().sin_cos();
    [x * cos - y * sin, x * sin + y * cos]
}

fn wcs3(p: [f64; 2]) -> Vector3 {
    let [x, y] = wcs(p);
    Vector3::new(x, y, 0.0)
}

fn edge(i: usize) -> [[f64; 2]; 2] {
    [wcs(CORNERS[i]), wcs(CORNERS[(i + 1) % 4])]
}

fn label_at(i: usize) -> [f64; 2] {
    wcs([1000.0, 1000.0 + 1000.0 * i as f64])
}

fn bounds(points: &[[f64; 2]]) -> [f64; 4] {
    points.iter().fold(
        [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
        |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])],
    )
}

fn sheet_bounds() -> [f64; 4] {
    bounds(&CORNERS.map(wcs))
}

fn assert_near(actual: &[f64], expected: &[f64], tol: f64, what: &str) {
    assert!(
        actual.len() == expected.len()
            && actual.iter().zip(expected).all(|(a, e)| (a - e).abs() <= tol),
        "{what}: got {actual:?}, WCS is {expected:?}"
    );
}

struct Plan {
    dir: TempDir,
    file: PathBuf,
    backend: Arc<NativeWebBackend>,
}

fn plan_doc(ucs_deg: f64) -> CadDocument {
    let mut doc = CadDocument::new();
    let (sin, cos) = ucs_deg.to_radians().sin_cos();
    doc.header.model_space_ucs_x_axis = Vector3::new(cos, sin, 0.0);
    doc.header.model_space_ucs_y_axis = Vector3::new(-sin, cos, 0.0);
    for i in 0..4 {
        let line = Line::from_points(wcs3(CORNERS[i]), wcs3(CORNERS[(i + 1) % 4]));
        doc.add_entity(EntityType::Line(line)).expect("edge");
    }
    for i in 0..4 {
        let [x, y] = label_at(i);
        let mut text = Text::with_value(format!("Room {i}"), Vector3::new(x, y, 0.0))
            .with_height(TEXT_HEIGHT);
        text.rotation = TURN_DEG.to_radians();
        doc.add_entity(EntityType::Text(Box::new(text))).expect("label");
    }
    doc
}

/// A 500-long block along the WCS X axis, and a bottom dimension that shows 9000 for 10000.
fn add_block_and_wrong_dimension(doc: &mut CadDocument) {
    let mut block = BlockRecord::new("CHAIR");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let mut seat = Line::from_points(Vector3::ZERO, Vector3::new(500.0, 0.0, 0.0));
    seat.common.owner_handle = block.handle;
    doc.block_records.add(block).expect("block");
    doc.add_entity(EntityType::Line(seat)).expect("block line");
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("CHAIR", wcs3([8000.0, 2000.0]))))).expect("insert");

    let mut dim = DimensionAligned::new(wcs3(CORNERS[0]), wcs3(CORNERS[1]));
    dim.definition_point = wcs3([WIDTH, -500.0]);
    dim.base.definition_point = dim.definition_point;
    dim.base.text_middle_point = wcs3([5000.0, -500.0]);
    dim.base.text = "9000".to_string();
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim)))).expect("dimension");
}

/// Three grid lines each way, 5000 apart, with a labelled bubble below or left of each.
fn add_grid(doc: &mut CadDocument) {
    for (i, labels) in [["1", "A"], ["2", "B"], ["3", "C"]].into_iter().enumerate() {
        let at = 5000.0 * i as f64;
        let ends = [[[at, -1000.0], [at, 11_000.0]], [[-1000.0, at], [11_000.0, at]]];
        let bubbles = [[at, -1400.0], [-1400.0, at]];
        for ((label, [a, b]), bubble) in labels.into_iter().zip(ends).zip(bubbles) {
            let mut text = Text::with_value(label, wcs3(bubble)).with_height(TEXT_HEIGHT);
            text.rotation = TURN_DEG.to_radians();
            for mut entity in [
                EntityType::Line(Line::from_points(wcs3(a), wcs3(b))),
                EntityType::Circle(Circle::from_center_radius(wcs3(bubble), 400.0)),
                EntityType::Text(Box::new(text)),
            ] {
                entity.common_mut().layer = "AXIS".to_string();
                doc.add_entity(entity).expect("grid");
            }
        }
    }
}

impl Plan {
    fn save(doc: &CadDocument) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        // Stops project-context discovery at the test's own directory.
        std::fs::create_dir(dir.path().join(".git")).expect("discovery boundary");
        let file = dir.path().join("plan.dxf");
        DxfWriter::new(doc).write_to_file(&file).expect("write plan");
        Self { dir, file, backend: NativeWebBackend::new_shared() }
    }

    fn new(ucs_deg: f64) -> Self {
        Self::save(&plan_doc(ucs_deg))
    }

    fn with_block_and_dimension(ucs_deg: f64) -> Self {
        let mut doc = plan_doc(ucs_deg);
        add_block_and_wrong_dimension(&mut doc);
        Self::save(&doc)
    }

    fn path(&self) -> &str {
        self.file.to_str().expect("utf-8 path")
    }

    fn edit(&self, operation: Value) -> PathBuf {
        let out = self.dir.path().join("edited.dxf");
        let version = self.backend.fingerprint(&self.file).expect("fingerprint");
        self.backend.apply_edit_json(&self.file, &version, &[operation], &out).expect("edit");
        out
    }

    fn export(&self, kind: WebExportKind, notes: Vec<WebNoteText>) -> Vec<u8> {
        let request = WebExportRequest { kind, layout: "Model".to_string(), notes, include_audit: false };
        self.backend.export(&self.file, &request).expect("export").data
    }
}

fn numbers<const N: usize>(v: &Value) -> [f64; N] {
    let list = v.as_array().unwrap_or_else(|| panic!("no numbers in {v}"));
    assert_eq!(list.len(), N, "{v}");
    std::array::from_fn(|i| list[i].as_f64().expect("number"))
}

fn xy(v: &Value) -> [f64; 2] {
    [&v["x"], &v["y"]].map(|n| n.as_f64().unwrap_or_else(|| panic!("no x / y in {v}")))
}

/// Snap segments as `(owner handle, end points)`, in drawing order.
fn snap_lines(snap: &Value) -> Vec<(String, [[f64; 2]; 2])> {
    let edges = snap["edges"].as_array().expect("edges");
    edges
        .iter()
        .map(|e| {
            let owner = usize::try_from(e["owner"].as_u64().expect("owner")).expect("owner index");
            let handle = snap["objects"][owner]["handle_hex"].as_str().expect("handle");
            (handle.to_string(), [numbers(&e["a"]), numbers(&e["b"])])
        })
        .collect()
}

fn page_lines(plan: &Plan, file: &Path) -> Vec<(String, [[f64; 2]; 2])> {
    snap_lines(&plan.backend.snap_json(file, "Model").expect("snap"))
}

/// LINE end points of a saved DXF, read without any code of this repository.
fn saved_lines(file: &Path) -> Vec<[[f64; 2]; 2]> {
    let doc = DxfReader::from_file(file).expect("open").read().expect("read");
    doc.entities()
        .filter_map(|e| match e {
            EntityType::Line(l) => Some([[l.start.x, l.start.y], [l.end.x, l.end.y]]),
            _ => None,
        })
        .collect()
}

fn check_snap(plan: &Plan) {
    let lines = page_lines(plan, &plan.file);
    assert_eq!(lines.len(), 4, "{lines:?}");
    for (i, (_, ends)) in lines.iter().enumerate() {
        assert_near(ends.as_flattened(), edge(i).as_flattened(), TOL, &format!("snap edge {i}"));
    }
}

/// The page places pixels with `picture_box`, so a drawn point must land on its WCS position.
fn check_picture(picture: &WebDrawingSvg, drawn_labels: &[[f64; 2]], what: &str) {
    assert_near(&picture.bbox, &sheet_bounds(), ROUNDED_TOL, &format!("{what} bbox"));
    let frame = picture_box(picture.bbox, picture.width, picture.height);
    let per_pixel = (frame[2] - frame[0]) / f64::from(picture.width);
    assert_eq!(drawn_labels.len(), 4, "{what}: {drawn_labels:?}");
    for (i, [px, py]) in drawn_labels.iter().enumerate() {
        let world = [frame[0] + px * per_pixel, frame[3] - py * per_pixel];
        let tol = PIXEL_TOL * per_pixel + ROUNDED_TOL;
        assert_near(&world, &label_at(i), tol, &format!("{what} label {i}"));
    }
}

fn svg_attribute(tag: &str, name: &str) -> f64 {
    let (_, rest) = tag.split_once(&format!(" {name}=\"")).unwrap_or_else(|| panic!("no {name}: {tag}"));
    rest.split('"').next().expect("value").parse().expect("number")
}

fn check_svg(plan: &Plan) {
    let picture = plan.backend.render_svg(&plan.file, "Model", "dark").expect("svg");
    let svg = std::str::from_utf8(&picture.svg_bytes).expect("utf-8 svg");
    let labels: Vec<_> = svg
        .split("<text")
        .skip(1)
        .map(|tag| [svg_attribute(tag, "x"), svg_attribute(tag, "y")])
        .collect();
    check_picture(&picture, &labels, "SVG");
}

/// Text records end the `CDRW` payload: 60 bytes each, x / y at byte 16, relative to the f64
/// origin at byte 24 of the header, which holds the text count at byte 56.
fn check_draw_binary(plan: &Plan) {
    let picture = plan.backend.render_binary(&plan.file, "Model", "dark").expect("binary").expect("payload");
    let bytes: &[u8] = &picture.svg_bytes;
    let f64_at = |at: usize| f64::from_le_bytes(bytes[at..at + 8].try_into().expect("f64"));
    let f32_at = |at: usize| f64::from(f32::from_le_bytes(bytes[at..at + 4].try_into().expect("f32")));
    let count = u32::from_le_bytes(bytes[56..60].try_into().expect("u32")) as usize;
    let labels: Vec<_> = (0..count)
        .map(|i| bytes.len() - (count - i) * 60 + 16)
        .map(|at| [f64_at(24) + f32_at(at), f64_at(32) + f32_at(at + 4)])
        .collect();
    check_picture(&picture, &labels, "binary picture");
}

fn check_inspect_sheet(sheet: &Value, what: &str) {
    let bbox = ["xmin", "ymin", "xmax", "ymax"].map(|k| sheet["bbox"][k].as_f64().expect("bound"));
    assert_near(&bbox, &sheet_bounds(), ROUNDED_TOL, &format!("{what} bbox"));
    let texts = sheet["texts"].as_array().expect("texts");
    assert_eq!(texts.len(), 4, "{what}: {texts:?}");
    for text in texts {
        let i = label_index(text);
        assert_near(&xy(text), &label_at(i), TOL, &format!("{what} label {i}"));
    }
}

fn label_index(item: &Value) -> usize {
    let text = item["text"].as_str().unwrap_or_else(|| panic!("no text in {item}"));
    text.strip_prefix("Room ").and_then(|n| n.parse().ok()).unwrap_or_else(|| panic!("{item}"))
}

fn check_inspect(plan: &Plan) {
    let info = |layout| plan.backend.inspect_with_detail(&plan.file, layout, true).expect("inspect");
    check_inspect_sheet(&info("Model")["inspect"], "inspect");
    let all = info("all");
    let sheet = &all["inspect"]["layouts_inspected"][0];
    check_inspect_sheet(sheet, "inspect all");
    assert_eq!(sheet["ucs_deg"], 0.0, "inspect all");
}

/// A label turned 30 degrees starts at its insertion point and rises to its upper left, so the
/// left and bottom sides of its box follow from the height alone.
fn check_search(plan: &Plan) {
    let (sin, _) = TURN_DEG.to_radians().sin_cos();
    for layout in ["Model", "all"] {
        let found = plan.backend.search(&plan.file, layout, "Room").expect("search");
        let hits = found["hits"].as_array().expect("hits");
        assert_eq!(hits.len(), 4, "{found}");
        for hit in hits {
            let i = label_index(hit);
            let [x, y] = label_at(i);
            let [xmin, ymin, ..] = numbers::<4>(&hit["bbox"]);
            let expected = [x - TEXT_HEIGHT * sin, y];
            assert_near(&[xmin, ymin], &expected, TOL, &format!("search {layout} label {i}"));
        }
    }
}

fn check_picking(plan: &Plan) {
    let [a, b] = edge(TOP);
    let [mx, my] = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
    let around = [mx - 10.0, my - 10.0, mx + 10.0, my + 10.0];
    let at = plan.backend.pick_at(&plan.file, "Model", around, 10).expect("pick");
    let picked = at["entities"].as_array().expect("entities");
    assert_eq!(picked.len(), 1, "a click on the top edge in WCS must pick it: {at}");
    let handle = picked[0]["handle_hex"].as_str().expect("handle").to_string();
    let by_handle = plan.backend.pick_handles(&plan.file, "Model", &[handle]).expect("handles");
    for (entity, what) in [(&picked[0], "pick_at"), (&by_handle["entities"][0], "pick_handles")] {
        assert_near(&numbers::<4>(&entity["bbox"]), &bounds(&[a, b]), PICK_TOL, what);
        let points = entity["parts"][0]["points"].as_array().expect("points");
        let ends: Vec<_> = points.iter().map(numbers::<2>).collect();
        assert_near(ends.as_flattened(), [a, b].as_flattened(), PICK_TOL, what);
    }
}

fn check_measure(plan: &Plan) {
    let one = plan.backend.measure(&plan.file, "Model").expect("measure");
    assert_eq!(one["ucs_deg"], 0.0, "measure");
    let all = plan.backend.measure(&plan.file, "all").expect("measure all");
    assert_eq!(all["layouts_data"][0]["ucs_deg"], 0.0, "measure all");

    let rooms = plan.backend.rooms(&plan.file, "Model").expect("rooms");
    let room = &rooms["rooms"][0];
    assert_near(&numbers::<4>(&room["bbox"]), &sheet_bounds(), ROUNDED_TOL, "room bbox");
    let vertices: Vec<_> = room["vertices"].as_array().expect("vertices").iter().map(numbers::<2>).collect();
    assert_eq!(vertices.len(), 4, "{room}");
    for corner in CORNERS.map(wcs) {
        let nearest = vertices.iter().map(|v| (v[0] - corner[0]).hypot(v[1] - corner[1])).fold(f64::INFINITY, f64::min);
        assert!(nearest <= TOL, "room corner {corner:?} missing from {vertices:?}");
    }

    let placed = plan.backend.instances(&plan.file, "Model", "CHAIR").expect("instances");
    let chair = &placed["instances"][0];
    let [x, y] = wcs([8000.0, 2000.0]);
    assert_near(&xy(chair), &[x, y], TOL, "block position");
    assert_near(&numbers::<4>(&chair["bbox"]), &[x, y, x + 500.0, y], TOL, "block bbox");
}

fn check_audit(plan: &Plan) {
    let one = plan.backend.audit(&plan.file, "Model").expect("audit");
    let all = plan.backend.audit(&plan.file, "all").expect("audit all");
    for (sheet, what) in [(&one, "audit"), (&all["layouts_data"][0], "audit all")] {
        assert_eq!(sheet["dim_anomalies"].as_array().map(Vec::len), Some(1), "{what}: {sheet}");
        let expected = wcs([5000.0, -500.0]);
        assert_near(&xy(&sheet["dim_anomalies"][0]), &expected, ROUNDED_TOL, &format!("{what} dimension"));
        let outline = numbers::<4>(&sheet["top_loops"][0]["bbox"]);
        assert_near(&outline, &sheet_bounds(), ROUNDED_TOL, &format!("{what} loop"));
        assert_eq!(sheet["ucs_deg"], 0.0, "{what}");
    }
}

/// A project context can switch the audit to the building domain, which adds grid lines.
fn check_audit_grid(ucs_deg: f64) {
    let mut doc = plan_doc(ucs_deg);
    add_grid(&mut doc);
    let plan = Plan::save(&doc);
    let context = plan.dir.path().join(".maiyulao-context.toml");
    std::fs::write(context, "[context]\ndomain = \"aec\"\n").expect("write context");
    let audit = plan.backend.audit(&plan.file, "Model").expect("audit");
    let axes = audit["aec"]["axes"]["oblique_axes"].as_array().unwrap_or_else(|| panic!("no turned axes: {audit}"));
    let axis = axes.iter().find(|a| a["label"] == "2").expect("axis 2");
    let mut ends = [numbers::<2>(&axis["p0"]), numbers::<2>(&axis["p1"])];
    ends.sort_by(|a, b| a[1].total_cmp(&b[1]));
    let expected = [wcs([5000.0, -1000.0]), wcs([5000.0, 11_000.0])];
    assert_near(ends.as_flattened(), expected.as_flattened(), ROUNDED_TOL, "audit grid line 2");
}

fn check_diff(plan: &Plan) {
    let after = plan.edit(json!({ "op": "add", "type": "line", "layer": "0", "from": [100, 200], "to": [600, 900] }));
    let diff = plan.backend.diff(&plan.file, &after, "Model").expect("diff");
    assert_eq!(diff["changes"].as_array().map(Vec::len), Some(1), "{diff}");
    let changed = numbers::<4>(&diff["changes"][0]["bbox"]);
    assert_near(&changed, &[100.0, 200.0, 600.0, 900.0], ROUNDED_TOL, "diff bbox");
}

/// Draw between the snapped ends of the top edge; the saved line must lie on that edge.
fn check_line_on_snapped_ends(plan: &Plan) {
    let (_, [from, to]) = page_lines(plan, &plan.file)[TOP].clone();
    let after = plan.edit(json!({ "op": "add", "type": "line", "layer": "0", "from": from, "to": to }));
    let saved = saved_lines(&after);
    assert_eq!(saved.len(), 5, "{saved:?}");
    assert_near(saved[TOP].as_flattened(), edge(TOP).as_flattened(), TOL, "original line");
    assert_near(saved[4].as_flattened(), saved[TOP].as_flattened(), TOL, "line drawn on it");
}

fn check_move(plan: &Plan) {
    let (handle, before) = page_lines(plan, &plan.file)[TOP].clone();
    let after = plan.edit(json!({ "op": "move", "delta": [1000, 0], "handle_hex": handle, "etype": "LINE" }));
    let lines = page_lines(plan, &after);
    let (_, moved) = lines.iter().find(|(h, _)| *h == handle).expect("moved line");
    for (was, is) in before.iter().zip(moved) {
        assert_near(&[is[0] - was[0], is[1] - was[1]], &[1000.0, 0.0], TOL, "shown displacement");
    }
}

/// Pin a note on a corner the page shows; the exported review cloud must centre on that corner.
fn check_notes(plan: &Plan) {
    let (_, [_, [x, y]]) = page_lines(plan, &plan.file)[TOP].clone();
    for (kind, name) in [(WebExportKind::NotesDxf, "notes.dxf"), (WebExportKind::NotesDwg, "notes.dwg")] {
        let file = plan.dir.path().join(name);
        std::fs::write(&file, plan.export(kind, vec![WebNoteText { x, y, message: "check".to_string() }]))
            .expect("write notes");
        let doc = if kind == WebExportKind::NotesDwg {
            DwgReader::from_file(&file).expect("open").read().expect("read")
        } else {
            DxfReader::from_file(&file).expect("open").read().expect("read")
        };
        let clouds: Vec<_> = doc
            .entities()
            .filter_map(|e| match e {
                EntityType::LwPolyline(p) if p.common.layer == "AI_REVIEW_NOTES" => Some(&p.vertices),
                _ => None,
            })
            .collect();
        assert_eq!(clouds.len(), 1, "{name}");
        let n = clouds[0].len() as f64;
        let centre = clouds[0].iter().fold([0.0, 0.0], |c, v| [c[0] + v.location.x / n, c[1] + v.location.y / n]);
        assert_near(&centre, &edge(TOP)[1], TOL, name);
    }
}

fn svg_opts(path: &str, auto_rotate: bool) -> SvgExportMemOpts<'_> {
    SvgExportMemOpts {
        path,
        layout: "Model",
        auto_rotate,
        theme: "color",
        bbox_override: None,
        max_px: _rust_core::command_dispatch::DEFAULT_SVG_MAX_PX,
        ctb_path: None,
        layers: None,
        font_path: None,
        shx_dir: None,
    }
}

fn direct_png(path: &str, auto_rotate: bool) -> Vec<u8> {
    let opts = RenderMemOpts {
        path,
        layout: "Model",
        auto_rotate,
        theme: "color",
        bbox_override: None,
        max_px: 4096,
        font_path: None,
        ctb_path: None,
        coord_grid: false,
        revcloud_boxes: &[],
        shx_dir: None,
        layers: None,
        renderer: RenderBackend::default(),
    };
    render_scene_to_png_bytes(&opts).expect("png").1
}

fn direct_pdf(path: &str, auto_rotate: bool) -> Vec<u8> {
    let opts = PdfExportMemOpts {
        path,
        layout: "Model",
        auto_rotate,
        theme: "color",
        bbox_opt: None,
        font_path: None,
        ctb_path: None,
        coord_grid: false,
        layers: None,
        physical: false,
        stb_layers: None,
        shx_dir: None,
    };
    export_pdf_to_vec(&opts).expect("pdf").1
}

/// Drawing operators of the only page. Marked-content tags carry an identity that differs
/// between exports of one file, so they are left out.
fn pdf_drawing(bytes: &[u8]) -> Vec<String> {
    let doc = lopdf::Document::load_mem(bytes).expect("read pdf");
    let pages = doc.get_pages();
    assert_eq!(pages.len(), 1);
    let content = doc.get_page_content(pages[&1]);
    let operations = lopdf::content::Content::decode(&content).expect("operators").operations;
    operations.iter().filter(|op| op.operator != "BDC").map(|op| format!("{op:?}")).collect()
}

/// Without this the other tests prove nothing: `auto_rotate` must turn this plan, and only
/// when its UCS is turned.
#[test]
fn auto_rotate_turns_the_plan_only_when_its_ucs_is_turned() {
    let upright = [0.0, 0.0, WIDTH, DEPTH];
    for (ucs_deg, auto_rotate, deg, bbox) in [
        (TURN_DEG, true, TURN_DEG, upright),
        (TURN_DEG, false, 0.0, sheet_bounds()),
        (0.0, true, 0.0, sheet_bounds()),
    ] {
        let plan = Plan::new(ucs_deg);
        let scene = load_or_build_scene_with_rotate(plan.path(), "Model", auto_rotate).expect("scene");
        let what = format!("UCS {ucs_deg}, auto_rotate {auto_rotate}");
        assert_near(&[scene.ucs_deg], &[deg], TOL, &what);
        let (outcome, _) = export_svg_to_vec(&svg_opts(plan.path(), auto_rotate)).expect("svg");
        assert_near(&outcome.bbox, &bbox, ROUNDED_TOL, &what);
    }
}

#[test]
fn snap_reports_wcs_end_points() {
    check_snap(&Plan::new(TURN_DEG));
}

#[test]
fn svg_picture_is_drawn_in_wcs() {
    check_svg(&Plan::new(TURN_DEG));
}

#[test]
fn binary_picture_is_drawn_in_wcs() {
    check_draw_binary(&Plan::new(TURN_DEG));
}

#[test]
fn inspect_reports_wcs() {
    check_inspect(&Plan::new(TURN_DEG));
}

#[test]
fn search_reports_wcs() {
    check_search(&Plan::new(TURN_DEG));
}

#[test]
fn picking_takes_and_returns_wcs() {
    check_picking(&Plan::new(TURN_DEG));
}

#[test]
fn measure_rooms_and_instances_report_wcs() {
    check_measure(&Plan::with_block_and_dimension(TURN_DEG));
}

#[test]
fn audit_points_at_wcs() {
    check_audit(&Plan::with_block_and_dimension(TURN_DEG));
}

#[test]
fn audit_grid_lines_are_wcs() {
    check_audit_grid(TURN_DEG);
}

#[test]
fn diff_boxes_are_wcs() {
    check_diff(&Plan::new(TURN_DEG));
}

#[test]
fn a_line_drawn_on_snapped_ends_lies_on_the_original() {
    check_line_on_snapped_ends(&Plan::new(TURN_DEG));
}

#[test]
fn a_move_shows_the_displacement_that_was_asked_for() {
    check_move(&Plan::new(TURN_DEG));
}

#[test]
fn exported_notes_land_where_the_page_showed_them() {
    check_notes(&Plan::new(TURN_DEG));
}

/// Control: with a world UCS the page never turned anything, so this must hold with or without
/// the WCS rule, and the page and the exported SVG frame the same box.
#[test]
fn a_world_ucs_plan_reads_the_same_everywhere() {
    for check in [
        check_snap,
        check_svg,
        check_draw_binary,
        check_inspect,
        check_search,
        check_picking,
        check_diff,
        check_line_on_snapped_ends,
        check_move,
        check_notes,
    ] {
        check(&Plan::new(0.0));
    }
    let detailed = Plan::with_block_and_dimension(0.0);
    check_measure(&detailed);
    check_audit(&detailed);
    check_audit_grid(0.0);

    let plan = Plan::new(0.0);
    let page = plan.backend.render_svg(&plan.file, "Model", "color").expect("page svg");
    let (outcome, exported) = export_svg_to_vec(&svg_opts(plan.path(), true)).expect("direct svg");
    assert_eq!(page.bbox, outcome.bbox);
    assert_eq!(plan.export(WebExportKind::Svg, Vec::new()), exported);
    assert_eq!(&page.svg_bytes[..], &exported[..]);
}

/// Control: finished sheets are read, not edited, so they stay upright.
#[test]
fn finished_exports_still_turn_the_sheet_upright() {
    let plan = Plan::new(TURN_DEG);
    let direct_svg = |auto_rotate| export_svg_to_vec(&svg_opts(plan.path(), auto_rotate)).expect("svg").1;
    let cases = [
        (WebExportKind::Svg, direct_svg(true), direct_svg(false)),
        (WebExportKind::Png, direct_png(plan.path(), true), direct_png(plan.path(), false)),
    ];
    for (kind, upright, as_stored) in cases {
        let exported = plan.export(kind, Vec::new());
        assert!(exported == upright, "{kind:?} must equal the auto-rotated export");
        assert!(exported != as_stored, "{kind:?} must differ from the WCS export");
    }
    let exported = pdf_drawing(&plan.export(WebExportKind::Pdf, Vec::new()));
    assert!(!exported.is_empty());
    assert_eq!(exported, pdf_drawing(&direct_pdf(plan.path(), true)));
    assert_ne!(exported, pdf_drawing(&direct_pdf(plan.path(), false)));
}
