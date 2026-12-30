#![cfg(feature = "cli")]
//! A HATCH and a polygon with the same overlapping holes must agree on the filled area (#1082).
use acadrust::{
    entities::{
        hatch::{
            BoundaryEdge, BoundaryPath, BoundaryPathFlags, HatchPattern, HatchStyleType,
            PolylineEdge,
        },
        Hatch,
    },
    types::Vector2,
    CadDocument, DxfWriter, EntityType,
};

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

fn rect(x: f64, y: f64, w: f64, h: f64) -> BoundaryPath {
    let points = vec![
        Vector2::new(x, y),
        Vector2::new(x + w, y),
        Vector2::new(x + w, y + h),
        Vector2::new(x, y + h),
    ];
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(points, true)));
    path
}

#[test]
fn overlapping_holes_remove_their_intersection_once() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    let file = dir.join("holes.dxf");
    let mut hatch = Hatch::new();
    hatch.is_solid = false;
    hatch.pattern = HatchPattern::new("ANSI31");
    hatch.style = HatchStyleType::Outer;
    hatch.add_path(rect(0., 0., 10., 10.));
    hatch.add_path(rect(2., 2., 3., 2.));
    hatch.add_path(rect(4., 2., 3., 2.));
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    DxfWriter::new(&doc).write_to_file(&file).unwrap();

    let code = r#"
        const [row] = cad.open("holes.dxf").entities({ type: "HATCH" });
        const loops = row.hatch.boundary_loops;
        const exterior = loops.find(loop => loop.role === "outer").points;
        const holes = loops.filter(loop => loop.role === "hole").map(loop => loop.points);
        return {
            count: holes.length,
            entity: row.area,
            hatch: cad.booleanPolygons("union", row, []).area,
            polygon: cad.booleanPolygons("union", {exterior, holes}, []).area
        };
    "#;
    let args = [
        "eval",
        "--workspace",
        path_str(dir),
        "--code",
        code,
        "--json",
    ];
    let out = run_json(&args, dir, "eval");
    let result = &out["result"];
    assert_eq!(result["count"], 2, "{out}");

    // The two 3 x 2 holes share a 1 x 2 rectangle: 100 - (6 + 6 - 2) = 90.
    let measure = run_json(&["measure", path_str(&file), "--json"], dir, "measure");
    assert_eq!(measure["hatch_area"].as_f64(), Some(90.0), "{result}");
    for key in ["entity", "hatch", "polygon"] {
        assert_eq!(result[key].as_f64(), Some(90.0), "{key}: {result}");
    }
}
