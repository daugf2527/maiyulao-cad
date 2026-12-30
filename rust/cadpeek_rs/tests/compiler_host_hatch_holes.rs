#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! A hatch must preserve its interior loops when callers mix a path and point rings.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{entities::hatch::BoundaryEdge, DwgReader, DxfReader, EntityType};
use serde_json::{json, Value};

fn run(code: &str) -> (tempfile::TempDir, Value) {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir(ws.path().join(".git")).unwrap();
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        ..CompilerEvalOpts::default()
    };
    let result = eval_cad_script(code, &opts).unwrap();
    (ws, result["result"].clone())
}

#[test]
fn point_edge_and_boolean_boundaries_subtract_the_requested_holes() {
    let (ws, measured) = run(r#"
const outer = [[0,0],[100,0],[100,100],[0,100]];
const inner = [[20,20],[40,20],[40,40],[20,40]];
const path = ring => new cad.Path(ring[0]).lineTo(ring[1]).lineTo(ring[2]).lineTo(ring[3]).close();
const punched = cad.booleanPolygons("difference", outer, [[60,60],[80,60],[80,80],[60,80]]);
const cases = [
    [path(outer), { holes: [inner.concat([inner[0]])] }],
    [outer, { holeEdges: [path(inner).toEdges().edges] }],
    [punched, { holes: [inner] }],
    [{ points: outer, holes: [] }, { holes: [inner] }]
];
return cases.map(([boundary, opts], i) => {
  const file = "fill" + i + ".dxf";
  const d = new cad.Drawing({units:"mm"});
  const saved = d.hatch(boundary, opts).save(file);
  return [saved.readback_verified, cad.measure(file).hatch_area];
});
"#);
    for (i, expected) in [9600.0, 9600.0, 9200.0, 9600.0].into_iter().enumerate() {
        assert_eq!(measured[i][0], true, "case {i}");
        assert_eq!(measured[i][1].as_f64(), Some(expected), "case {i}");
        let doc = DxfReader::from_file(ws.path().join(format!("fill{i}.dxf")))
            .unwrap()
            .read()
            .unwrap();
        let Some(EntityType::Hatch(fill)) = doc.model_space_entities().next() else {
            panic!("missing hatch in case {i}");
        };
        assert_eq!(fill.paths.len(), if i == 2 { 3 } else { 2 }, "case {i}");
    }
}

#[test]
fn editing_a_dwg_keeps_the_two_arcs_of_a_bulged_hole() {
    let (ws, saved) = run(r#"
const d = new cad.Drawing({units:"mm"});
d.line(0,0,1,0).save("base.dwg");
const tx = cad.open("base.dwg").beginEdit();
const outer = new cad.Path([0,0]).lineTo([100,0]).lineTo([100,100]).lineTo([0,100]).close();
tx.hatch(outer, { holes: [[[25,50],[75,50]]], holeBulges: [[1,1]] });
const saved = tx.commit("edited.dwg", { strict: true });
return [saved.readback_verified, saved.published];
"#);
    assert_eq!(saved, json!([true, true]));
    let doc = DwgReader::from_file(ws.path().join("edited.dwg"))
        .unwrap()
        .read()
        .unwrap();
    let fill = doc
        .model_space_entities()
        .find_map(|e| match e {
            EntityType::Hatch(h) => Some(h),
            _ => None,
        })
        .expect("edited hatch");
    assert_eq!(fill.paths.len(), 2);
    let hole = &fill.paths[1];
    assert_eq!(hole.edges.len(), 2);
    let radius = 25.0;
    let tolerance = radius * f64::EPSILON.sqrt();
    for edge in &hole.edges {
        let BoundaryEdge::CircularArc(arc) = edge else {
            panic!("flattened hole");
        };
        assert!((arc.radius - radius).abs() <= tolerance);
        assert!((arc.center.x - 50.0).hypot(arc.center.y - 50.0) <= tolerance);
    }
}

#[test]
fn ambiguous_or_invalid_holes_fail_before_adding_a_hatch() {
    let (ws, got) = run(r#"
const outer = [[0,0],[100,0],[100,100],[0,100]];
const inner = [[20,20],[40,20],[40,40],[20,40]];
const split = cad.booleanPolygons("difference", outer, [[45,-10],[55,-10],[55,110],[45,110]]);
const d = new cad.Drawing({units:"mm"});
const box = d.addRect(0,0,100,100);
const circle = d.addCircle(30,30,5);
const bad = [
    () => d.hatch(split, {holes:[inner]}),
    () => d.hatch({polygons:[{exterior:outer}], holes:[inner]}),
    () => d.hatch({polygons:[{exterior:outer}, {exterior:outer, holeEdges:"invalid"}]}),
    () => d.hatch(box, {holes:[inner]}),
    () => d.hatch(outer, {holeRefs:[circle]}),
    () => d.hatch(outer, {holes:[inner],holeBulges:[[1],[1]]}),
    () => d.hatch(outer, {holeEdges:"invalid"})
];
const rejected = bad.map(f => {
    try { f(); return "accepted"; }
    catch (e) { return e.code; }
});
d.hatch(box, {holeRefs:[circle]}).save("ok.dxf");
return rejected;
"#);
    assert_eq!(got, json!(vec!["COACH_INVALID_HATCH"; 7]));
    let doc = DxfReader::from_file(ws.path().join("ok.dxf"))
        .unwrap()
        .read()
        .unwrap();
    let mut fills = doc.model_space_entities().filter_map(|e| match e {
        EntityType::Hatch(h) => Some(h),
        _ => None,
    });
    let fill = fills.next().expect("associative control");
    assert!(fill.is_associative);
    assert_eq!(fill.paths.len(), 2);
    assert!(fills.next().is_none());
}

#[test]
fn boolean_result_with_a_tangent_hole_hatches_like_the_same_region_issue_1230() {
    let (ws, got) = run(r#"
const sq = [[0,0],[100,0],[100,100],[0,100]];
const diamond = [[50,0],[60,10],[50,20],[40,10]];
const res = cad.booleanPolygons("difference", [sq], [diamond]);
const fill = (file, boundary) => {
  const saved = new cad.Drawing({units:"mm"}).hatch(boundary).save(file);
  return [saved.readback_verified, cad.measure(file).hatch_area];
};
return {
  area: res.area,
  holes: res.polygons.map(p => p.holes.length),
  boolean: fill("boolean.dxf", res),
  explicit: fill("explicit.dxf", { points: sq, holes: [diamond] }),
  // A caller's own ring that revisits a vertex is still refused, as before.
  pinched: (() => {
    const ring = [[0,100],[0,0],[50,0],[40,10],[50,20],[60,10],[50,0],[100,0],[100,100]];
    try { new cad.Drawing({units:"mm"}).hatch({ points: ring }).save("pinched.dxf"); return "accepted"; }
    catch (e) { return String(e); }
  })(),
};
"#);
    assert_eq!(got["area"].as_f64(), Some(9800.0));
    assert_eq!(got["holes"], json!([1]));
    assert!(
        got["pinched"].as_str().is_some_and(|e| e.contains("invalid hatch polygon or hole")),
        "{}",
        got["pinched"]
    );
    assert!(!ws.path().join("pinched.dxf").exists());
    for case in ["boolean", "explicit"] {
        assert_eq!(got[case][0], true, "{case}");
        assert_eq!(got[case][1].as_f64(), Some(9800.0), "{case}");
    }
    let doc = DxfReader::from_file(ws.path().join("boolean.dxf"))
        .unwrap()
        .read()
        .unwrap();
    let Some(EntityType::Hatch(fill)) = doc.model_space_entities().next() else {
        panic!("missing hatch");
    };
    assert_eq!(fill.paths.len(), 2);
}