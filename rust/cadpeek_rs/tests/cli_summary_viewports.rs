#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! Paper-space summaries use viewport frames, not the coordinates of viewed geometry.
use acadrust::{
    entities::{Line, Viewport},
    CadDocument, DxfWriter, EntityType, Vector3,
};
use serde_json::json;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

#[test]
fn summary_includes_only_visible_paper_viewport_frames() {
    let dir = hermetic_tempdir();
    let mut doc = CadDocument::new();
    let line = |x, y| EntityType::Line(Line::from_coords(x, y, 0., x + 10., y + 20., 0.));
    doc.add_entity(line(700., 800.)).unwrap();
    for sheet in ["Only", "Mixed", "Hidden", "Off"] {
        doc.add_layout(sheet).unwrap();
        let mut vp = Viewport::new();
        vp.id = 2;
        vp.dxf_status = Some(if sheet == "Off" { 0 } else { 2 });
        vp.status.is_off = sheet == "Off";
        vp.center = Vector3::new(90., 80., 0.);
        vp.width = 100.;
        vp.height = 60.;
        vp.view_direction = Vector3::UNIT_Z;
        vp.view_target = Vector3::new(705., 810., 0.);
        vp.view_center = Vector3::ZERO;
        vp.view_height = 50.;
        // Hiding the border must not suppress the Model projection.
        vp.common.invisible = sheet == "Hidden";
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), sheet)
            .unwrap();
    }
    doc.add_entity_to_layout(line(10., 5.), "Mixed").unwrap();
    let path = dir.path().join("frames.dxf");
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let code = r#"
        const box = layout => {
            const s = cad.open("frames.dxf", {layout}).summary();
            return [s.bbox, s.bbox_unavailable_reason];
        };
        return [box("Only"), box("Mixed"), box("Hidden"), box("Off"), box("Model")];
    "#;
    let args = [
        "eval",
        "--workspace",
        path_str(dir.path()),
        "--code",
        code,
        "--json",
    ];
    let out = run_json(&args, dir.path(), "summary");
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(
        out["result"],
        json!([
            [[40, 50, 140, 110], null],
            [[10, 5, 140, 110], null],
            [[40, 50, 140, 110], null],
            [null, "missing visible layout extents"],
            [[700, 800, 710, 820], null]
        ])
    );
}
