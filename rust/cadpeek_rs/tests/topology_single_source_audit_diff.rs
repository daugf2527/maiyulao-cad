#![cfg(feature = "cli")]
//! Adversarial & single-source conservation tests for Wave 3 PR-3B-1 (`topology.rs`):
//!
//! 1. **B8 eliminated (`audit` consumes `NormalizedScene` dimensions directly)**:
//!    - MINSERT grid with `> 256` cells (e.g. `17 x 17 = 289`) containing `DIMENSION` entities
//!      is NOT truncated at 256 cells and conserves `audit.total_dims == query(DIMENSION).total`.
//!    - `XCLIP` (`SpatialFilter`) clipped-out `DIMENSION` entities (including tampered overrides
//!      outside the clip window) are excluded from `audit.total_dims` and `audit.dim_anomalies`,
//!      matching `query(DIMENSION).total` 1:1.
//!    - `audit.total_dims == query(DIMENSION).total` holds under `--layer`, `--bbox`,
//!      `WIPEOUT` occlusion, and non-uniformly scaled block insertions (`sx=2, sy=1`).
//!
//! 2. **`diff` geometry extraction unified onto `cad_kernel::entity_geom` & `entity_geom::leader`**:
//!    - Detects modifications to `ARC`, `ELLIPSE`, bulge `LWPOLYLINE`, `POLYLINE2D`, `HATCH`
//!      (curved circular-arc & polyline boundaries), `SOLID` (interior corner edit inside the
//!      same bbox), `WIPEOUT` (polygonal mask vertex edit inside the same bbox), and
//!      `MULTILEADER` (leader bend edit with unchanged text & bbox).
//!    - Zero false positives for identical drawings, including cyclic-shifted / reversed-winding
//!      `SOLID`, `WIPEOUT`, bulge `LWPOLYLINE`, and `HATCH` boundaries.

use acadrust::entities::hatch::{CircularArcEdge, PolylineEdge};
use acadrust::entities::multileader::{LeaderContentType, LeaderLine, LeaderRoot};
use acadrust::entities::{
    Arc, BoundaryEdge, BoundaryPath, BoundaryPathFlags, Dimension, DimensionLinear, Ellipse,
    Hatch, Insert, Line, LwPolyline, LwVertex, MultiLeader, Polyline2D, PolylineFlags, Solid,
    Vertex2D, Wipeout,
};
use acadrust::io::dxf::DxfWriter;
use acadrust::objects::{Dictionary, ObjectType, SpatialFilter};
use acadrust::tables::BlockRecord;
use acadrust::types::{Handle, Vector2, Vector3};
use acadrust::{CadDocument, EntityType};
use serde_json::Value;
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

fn hermetic_cmd() -> Command {
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    cmd
}

fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

fn run_json(args: &[&str]) -> Value {
    let out = hermetic_cmd()
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON: {e}"))
}

fn pstr(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

fn add_block(doc: &mut CadDocument, name: &str) -> Handle {
    let mut blk = BlockRecord::new(name);
    let bh = doc.allocate_handle();
    blk.handle = bh;
    blk.block_entity_handle = doc.allocate_handle();
    blk.block_end_handle = doc.allocate_handle();
    doc.block_records.add(blk).unwrap();
    bh
}

fn attach_xclip(doc: &mut CadDocument, ins_handle: Handle, pts: Vec<Vector2>) {
    let sf_h = doc.allocate_handle();
    let mut sf = SpatialFilter::new();
    sf.handle = sf_h;
    sf.boundary_points = pts;
    sf.display_enabled = true;

    let filter_h = doc.allocate_handle();
    let mut filter_dic = Dictionary::new();
    filter_dic.handle = filter_h;
    filter_dic.add_entry("SPATIAL", sf_h);

    let root_h = doc.allocate_handle();
    let mut root_dic = Dictionary::new();
    root_dic.handle = root_h;
    root_dic.owner = ins_handle;
    root_dic.add_entry("ACAD_FILTER", filter_h);

    sf.owner = filter_h;
    filter_dic.owner = root_h;

    if let Some(ent) = doc.get_entity_mut(ins_handle) {
        ent.common_mut().xdictionary_handle = Some(root_h);
    }

    doc.objects
        .insert(sf_h, ObjectType::SpatialFilter(Box::new(sf)));
    doc.objects
        .insert(filter_h, ObjectType::Dictionary(filter_dic));
    doc.objects
        .insert(root_h, ObjectType::Dictionary(root_dic));
}

#[test]
fn audit_minsert_gt_256_cells_not_truncated_and_conserves_with_query() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("minsert_289_dims.dxf");

    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4; // mm
    let bh = add_block(&mut doc, "DIM_UNIT");

    // 100mm line + linear dimension inside the block
    let mut ln = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
    ln.common.owner_handle = bh;
    doc.add_entity(EntityType::Line(ln)).unwrap();

    let mut dim = DimensionLinear::new(Vector3::new(0.0, 0.0, 0.0), Vector3::new(100.0, 0.0, 0.0));
    dim.definition_point = Vector3::new(100.0, 20.0, 0.0);
    dim.base.text_middle_point = Vector3::new(50.0, 20.0, 0.0);
    dim.base.common.owner_handle = bh;
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
        .unwrap();

    // 17 x 17 = 289 cells (> legacy hardcoded max_minsert_cells = 256!)
    let mut ins = Insert::new("DIM_UNIT", Vector3::new(0.0, 0.0, 0.0));
    ins.row_count = 17;
    ins.column_count = 17;
    ins.row_spacing = 200.0;
    ins.column_spacing = 200.0;
    doc.add_entity(EntityType::Insert(ins)).unwrap();

    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

    let audit = run_json(&["audit", pstr(&dxf), "--layout", "Model", "--json"]);
    let query = run_json(&[
        "query",
        pstr(&dxf),
        "--layout",
        "Model",
        "--type",
        "DIMENSION",
        "--limit",
        "0",
        "--json",
    ]);

    let audit_total_dims = audit["total_dims"].as_u64().expect("audit.total_dims");
    let query_total_dims = query["total"].as_u64().expect("query.total");

    assert_eq!(
        audit_total_dims, 289,
        "17x17 MINSERT dimension audit must NOT be truncated at 256 cells; got {audit_total_dims}"
    );
    assert_eq!(
        audit_total_dims, query_total_dims,
        "audit.total_dims ({audit_total_dims}) must strictly conserve with query(DIMENSION).total ({query_total_dims})"
    );
}

#[test]
fn audit_xclip_excludes_clipped_out_dimensions_and_matches_query() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("xclip_dim_audit.dxf");

    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    let bh = add_block(&mut doc, "CLIPPED_DIMS");

    // Inside clip window [0..100, 0..100]: valid associative dim (80mm)
    let mut ln_in = Line::from_coords(10.0, 10.0, 0.0, 90.0, 10.0, 0.0);
    ln_in.common.owner_handle = bh;
    doc.add_entity(EntityType::Line(ln_in)).unwrap();

    let mut dim_in =
        DimensionLinear::new(Vector3::new(10.0, 10.0, 0.0), Vector3::new(90.0, 10.0, 0.0));
    dim_in.definition_point = Vector3::new(90.0, 30.0, 0.0);
    dim_in.base.text_middle_point = Vector3::new(50.0, 30.0, 0.0);
    dim_in.base.common.owner_handle = bh;
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim_in))))
        .unwrap();

    // Outside clip window [200..300, 0..100]: severely tampered dim ("9999" on 80mm span)
    let mut ln_out = Line::from_coords(210.0, 10.0, 0.0, 290.0, 10.0, 0.0);
    ln_out.common.owner_handle = bh;
    doc.add_entity(EntityType::Line(ln_out)).unwrap();

    let mut dim_out =
        DimensionLinear::new(Vector3::new(210.0, 10.0, 0.0), Vector3::new(290.0, 10.0, 0.0));
    dim_out.definition_point = Vector3::new(290.0, 30.0, 0.0);
    dim_out.base.text_middle_point = Vector3::new(250.0, 30.0, 0.0);
    dim_out.base.text = "9999".to_string();
    dim_out.base.common.owner_handle = bh;
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim_out))))
        .unwrap();

    let ins = Insert::new("CLIPPED_DIMS", Vector3::new(0.0, 0.0, 0.0));
    let ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();
    attach_xclip(
        &mut doc,
        ins_h,
        vec![Vector2::new(0.0, 0.0), Vector2::new(100.0, 100.0)],
    );

    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

    let audit = run_json(&["audit", pstr(&dxf), "--layout", "Model", "--json"]);
    let query = run_json(&[
        "query",
        pstr(&dxf),
        "--layout",
        "Model",
        "--type",
        "DIMENSION",
        "--limit",
        "0",
        "--json",
    ]);

    let audit_total_dims = audit["total_dims"].as_u64().expect("audit.total_dims");
    let query_total_dims = query["total"].as_u64().expect("query.total");
    let anomalies = audit["dim_anomalies"]
        .as_array()
        .expect("audit.dim_anomalies");

    assert_eq!(
        query_total_dims, 1,
        "XCLIP must leave exactly 1 visible dimension in query; got {query_total_dims}"
    );
    assert_eq!(
        audit_total_dims, query_total_dims,
        "XCLIP clipped-out dimension must NOT be counted by audit ({audit_total_dims} vs query {query_total_dims})"
    );
    assert!(
        anomalies.is_empty(),
        "tampered dimension outside XCLIP must NOT trigger dim_anomalies; got {anomalies:?}"
    );
}

#[test]
fn audit_total_dims_conserves_with_query_across_filters_wipeout_and_nonuniform_block() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("conservation_filters.dxf");

    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;

    // 1. Layer DIM_A: associative dim at x=[0..100], y=[0..20]
    let mut d_a =
        DimensionLinear::new(Vector3::new(0.0, 0.0, 0.0), Vector3::new(100.0, 0.0, 0.0));
    d_a.definition_point = Vector3::new(100.0, 20.0, 0.0);
    d_a.base.text_middle_point = Vector3::new(50.0, 20.0, 0.0);
    d_a.base.common.layer = "DIM_A".to_string();
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(d_a))))
        .unwrap();

    // 2. Layer DIM_B: associative dim at x=[500..600], y=[0..20]
    let mut d_b =
        DimensionLinear::new(Vector3::new(500.0, 0.0, 0.0), Vector3::new(600.0, 0.0, 0.0));
    d_b.definition_point = Vector3::new(600.0, 20.0, 0.0);
    d_b.base.text_middle_point = Vector3::new(550.0, 20.0, 0.0);
    d_b.base.common.layer = "DIM_B".to_string();
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(d_b))))
        .unwrap();

    // 3. Non-uniformly scaled block (sx=2.0, sy=1.0) on layer DIM_A:
    //    local 100mm horizontal dim scales to 200mm in scene space; override "200" matches 200mm (not 141.42mm!).
    let bh = add_block(&mut doc, "NONUNIF_BLK");
    let mut d_blk =
        DimensionLinear::new(Vector3::new(0.0, 0.0, 0.0), Vector3::new(100.0, 0.0, 0.0));
    d_blk.definition_point = Vector3::new(100.0, 15.0, 0.0);
    d_blk.base.text_middle_point = Vector3::new(50.0, 15.0, 0.0);
    d_blk.base.text = "200".to_string();
    d_blk.base.common.owner_handle = bh;
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(d_blk))))
        .unwrap();

    let mut ins = Insert::new("NONUNIF_BLK", Vector3::new(0.0, 100.0, 0.0))
        .with_scale(2.0, 1.0, 1.0);
    ins.common.layer = "DIM_A".to_string();
    doc.add_entity(EntityType::Insert(ins)).unwrap();

    // 4. Occluded dimension behind a higher-draw-order WIPEOUT at x=[1000..1100], y=[0..20]
    let mut d_occ =
        DimensionLinear::new(Vector3::new(1010.0, 10.0, 0.0), Vector3::new(1090.0, 10.0, 0.0));
    d_occ.definition_point = Vector3::new(1090.0, 20.0, 0.0);
    d_occ.base.text_middle_point = Vector3::new(1050.0, 20.0, 0.0);
    d_occ.base.text = "7777".to_string();
    d_occ.base.common.layer = "DIM_A".to_string();
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(d_occ))))
        .unwrap();

    let mask = Wipeout::polygonal(
        &[
            Vector2::new(980.0, -20.0),
            Vector2::new(1120.0, -20.0),
            Vector2::new(1120.0, 60.0),
            Vector2::new(980.0, 60.0),
        ],
        0.0,
    );
    doc.add_entity(EntityType::Wipeout(mask)).unwrap();

    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

    // Global conservation (occluded dim excluded from both audit and query!)
    let audit_all = run_json(&["audit", pstr(&dxf), "--layout", "Model", "--json"]);
    let query_all = run_json(&[
        "query",
        pstr(&dxf),
        "--layout",
        "Model",
        "--type",
        "DIMENSION",
        "--limit",
        "0",
        "--json",
    ]);
    assert_eq!(audit_all["total_dims"].as_u64(), query_all["total"].as_u64());
    assert_eq!(audit_all["total_dims"].as_u64(), Some(3));
    assert!(
        audit_all["dim_anomalies"].as_array().unwrap().is_empty(),
        "non-uniformly scaled block dim '200' and wipeout-occluded dim '7777' must produce 0 anomalies; got {:?}",
        audit_all["dim_anomalies"]
    );

    // Layer-filtered conservation
    let audit_la = run_json(&[
        "audit",
        pstr(&dxf),
        "--layout",
        "Model",
        "--layer",
        "DIM_A",
        "--json",
    ]);
    let query_la = run_json(&[
        "query",
        pstr(&dxf),
        "--layout",
        "Model",
        "--layer",
        "DIM_A",
        "--type",
        "DIMENSION",
        "--limit",
        "0",
        "--json",
    ]);
    assert_eq!(audit_la["total_dims"].as_u64(), query_la["total"].as_u64());
    assert_eq!(audit_la["total_dims"].as_u64(), Some(2));

    // Bbox-filtered conservation
    let audit_bb = run_json(&[
        "audit",
        pstr(&dxf),
        "--layout",
        "Model",
        "--bbox",
        "480,-10,620,40",
        "--json",
    ]);
    let query_bb = run_json(&[
        "query",
        pstr(&dxf),
        "--layout",
        "Model",
        "--bbox",
        "480,-10,620,40",
        "--type",
        "DIMENSION",
        "--limit",
        "0",
        "--json",
    ]);
    assert_eq!(audit_bb["total_dims"].as_u64(), query_bb["total"].as_u64());
    assert_eq!(audit_bb["total_dims"].as_u64(), Some(1));
}

#[derive(Clone, Copy)]
struct DiffVariant {
    arc_end_angle: f64,
    ellipse_ratio: f64,
    lw_bulge: f64,
    p2_bulge: f64,
    hatch_arc_radius: f64,
    solid_top_right_x: f64,
    wipeout_mid_x: f64,
    mleader_bend_y: f64,
    reverse_winding: bool,
}

fn build_diff_geom_doc(v: DiffVariant) -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;

    // 1. ARC
    doc.add_entity(EntityType::Arc(Arc::from_coords(
        0.0,
        0.0,
        0.0,
        40.0,
        0.0,
        v.arc_end_angle,
    )))
    .unwrap();

    // 2. ELLIPSE
    let mut el = Ellipse::new();
    el.center = Vector3::new(200.0, 0.0, 0.0);
    el.major_axis = Vector3::new(50.0, 0.0, 0.0);
    el.minor_axis_ratio = v.ellipse_ratio;
    el.start_parameter = 0.0;
    el.end_parameter = TAU;
    doc.add_entity(EntityType::Ellipse(el)).unwrap();

    // 3. Bulge LWPOLYLINE (closed 100x60 box with bulged right edge)
    let mut lw = LwPolyline::new();
    lw.is_closed = true;
    lw.vertices = if v.reverse_winding {
        vec![
            LwVertex::with_bulge(Vector2::new(400.0, 60.0), -v.lw_bulge),
            LwVertex::with_bulge(Vector2::new(400.0, 0.0), 0.0),
            LwVertex::with_bulge(Vector2::new(300.0, 0.0), 0.0),
            LwVertex::with_bulge(Vector2::new(300.0, 60.0), 0.0),
        ]
    } else {
        vec![
            LwVertex::with_bulge(Vector2::new(300.0, 0.0), 0.0),
            LwVertex::with_bulge(Vector2::new(400.0, 0.0), v.lw_bulge),
            LwVertex::with_bulge(Vector2::new(400.0, 60.0), 0.0),
            LwVertex::with_bulge(Vector2::new(300.0, 60.0), 0.0),
        ]
    };
    doc.add_entity(EntityType::LwPolyline(lw)).unwrap();

    // 4. Bulge POLYLINE2D
    let mut p2 = Polyline2D::new();
    p2.flags = PolylineFlags::CLOSED;
    p2.vertices = vec![
        Vertex2D::from_point(Vector2::new(500.0, 0.0)),
        {
            let mut vt = Vertex2D::from_point(Vector2::new(580.0, 0.0));
            vt.bulge = v.p2_bulge;
            vt
        },
        Vertex2D::from_point(Vector2::new(580.0, 50.0)),
        Vertex2D::from_point(Vector2::new(500.0, 50.0)),
    ];
    doc.add_entity(EntityType::Polyline2D(p2)).unwrap();

    // 5. HATCH with outer polyline + circular arc hole
    let mut hat = Hatch::new();
    hat.common.layer = "HATCH_L".to_string();
    hat.is_solid = true;
    hat.pattern.name = "SOLID".to_string();
    let mut outer = BoundaryPath::new();
    outer.flags = BoundaryPathFlags::POLYLINE;
    let outer_pts = if v.reverse_winding {
        vec![
            Vector2::new(700.0, 100.0),
            Vector2::new(800.0, 100.0),
            Vector2::new(800.0, 0.0),
            Vector2::new(700.0, 0.0),
        ]
    } else {
        vec![
            Vector2::new(700.0, 0.0),
            Vector2::new(800.0, 0.0),
            Vector2::new(800.0, 100.0),
            Vector2::new(700.0, 100.0),
        ]
    };
    outer
        .edges
        .push(BoundaryEdge::Polyline(PolylineEdge::new(outer_pts, true)));
    hat.paths.push(outer);

    let mut hole = BoundaryPath::new();
    hole.edges.push(BoundaryEdge::CircularArc(CircularArcEdge {
        center: Vector2::new(750.0, 50.0),
        radius: v.hatch_arc_radius,
        start_angle: 0.0,
        end_angle: TAU,
        counter_clockwise: true,
    }));
    hat.paths.push(hole);
    doc.add_entity(EntityType::Hatch(Box::new(hat))).unwrap();

    // 6. SOLID: outer bbox is ALWAYS [900..1000, 0..100], only top-right corner moves horizontally
    let solid = if v.reverse_winding {
        // Cyclic/reversed order for identical quad when solid_top_right_x == 1000
        Solid::new(
            Vector3::new(1000.0, 0.0, 0.0),
            Vector3::new(v.solid_top_right_x, 100.0, 0.0),
            Vector3::new(900.0, 0.0, 0.0),
            Vector3::new(900.0, 100.0, 0.0),
        )
    } else {
        Solid::new(
            Vector3::new(900.0, 0.0, 0.0),
            Vector3::new(1000.0, 0.0, 0.0),
            Vector3::new(900.0, 100.0, 0.0),
            Vector3::new(v.solid_top_right_x, 100.0, 0.0),
        )
    };
    doc.add_entity(EntityType::Solid(solid)).unwrap();

    // 7. WIPEOUT: concave 5-vertex mask whose outer bbox is ALWAYS [1100..1200, 0..100],
    //    while the interior notch vertex moves from (1140, 50) to (1175, 50)!
    let mut w_pts = vec![
        Vector2::new(1100.0, 0.0),
        Vector2::new(1200.0, 0.0),
        Vector2::new(1200.0, 100.0),
        Vector2::new(1100.0, 100.0),
        Vector2::new(v.wipeout_mid_x, 50.0),
    ];
    if v.reverse_winding {
        w_pts.reverse();
    }
    doc.add_entity(EntityType::Wipeout(Wipeout::polygonal(&w_pts, 0.0)))
        .unwrap();

    // 8. MULTILEADER: same text & same outer bbox [1300..1400, 0..100], middle bend shifts in Y
    let mut ml = MultiLeader::default();
    ml.content_type = LeaderContentType::MText;
    ml.context.has_text_contents = true;
    ml.context.text_string = "CALLOUT-1".to_string();
    ml.context.text_height = 5.0;
    ml.context.text_location = Vector3::new(1400.0, 100.0, 0.0);
    ml.context.leader_roots = vec![LeaderRoot {
        connection_point: Vector3::new(1390.0, 100.0, 0.0),
        lines: vec![LeaderLine {
            points: vec![
                Vector3::new(1300.0, 0.0, 0.0),
                Vector3::new(1350.0, v.mleader_bend_y, 0.0),
                Vector3::new(1390.0, 100.0, 0.0),
            ],
            ..Default::default()
        }],
        ..Default::default()
    }];
    doc.add_entity(EntityType::MultiLeader(Box::new(ml)))
        .unwrap();

    doc
}

#[test]
fn diff_detects_conic_bulge_hatch_solid_wipeout_and_multileader_edits_with_dn_invariance() {
    let tmp = hermetic_tempdir();
    let base = DiffVariant {
        arc_end_angle: FRAC_PI_2,
        ellipse_ratio: 0.5,
        lw_bulge: 0.4,
        p2_bulge: 0.3,
        hatch_arc_radius: 15.0,
        solid_top_right_x: 960.0,
        wipeout_mid_x: 1135.0,
        mleader_bend_y: 25.0,
        reverse_winding: false,
    };

    // 1. Reversed winding / cyclic shift with identical geometry -> 0 changes!
    let mut rev_same = base;
    rev_same.reverse_winding = true;
    let p_base = tmp.path().join("base.dxf");
    let p_rev = tmp.path().join("rev_same.dxf");
    DxfWriter::new(&build_diff_geom_doc(base))
        .write_to_file(&p_base)
        .unwrap();
    DxfWriter::new(&build_diff_geom_doc(rev_same))
        .write_to_file(&p_rev)
        .unwrap();

    let diff_same = run_json(&[
        "diff",
        pstr(&p_base),
        pstr(&p_rev),
        "--layout",
        "Model",
        "--tol",
        "0.5",
        "--json",
    ]);
    assert_eq!(
        diff_same["total_changes"].as_u64(),
        Some(0),
        "equivalent reversed-winding polygons/hatch must diff with 0 changes; got {diff_same}"
    );

    // 2. Modify every single migrated geometry type simultaneously -> all 8 detected!
    let edited = DiffVariant {
        arc_end_angle: PI,          // ARC sweep changed
        ellipse_ratio: 0.8,         // ELLIPSE minor axis ratio changed
        lw_bulge: -0.4,             // LWPOLYLINE bulge flipped (same vertices)
        p2_bulge: 0.85,             // POLYLINE2D bulge increased
        hatch_arc_radius: 28.0,     // HATCH circular arc hole enlarged (same outer bbox!)
        solid_top_right_x: 920.0,   // SOLID interior corner shifted (same outer bbox [900..1000]!)
        wipeout_mid_x: 1180.0,      // WIPEOUT notch vertex shifted (same outer bbox [1100..1200]!)
        mleader_bend_y: 75.0,       // MULTILEADER bend shifted (same text & same bbox!)
        reverse_winding: false,
    };
    let p_edit = tmp.path().join("edited.dxf");
    DxfWriter::new(&build_diff_geom_doc(edited))
        .write_to_file(&p_edit)
        .unwrap();

    let diff_edit = run_json(&[
        "diff",
        pstr(&p_base),
        pstr(&p_edit),
        "--layout",
        "Model",
        "--tol",
        "0.5",
        "--json",
    ]);
    assert_eq!(
        diff_edit["unchanged"].as_u64(),
        Some(0),
        "all 8 edited entities must be flagged (0 unchanged); got {diff_edit}"
    );
    let changes = diff_edit["changes"].as_array().expect("diff.changes");
    assert_eq!(
        changes.len(),
        8,
        "expected all 8 edited entities in diff changes; got {changes:?}"
    );
    let mut changed_types: Vec<&str> = changes
        .iter()
        .filter_map(|c| c["entity_type"].as_str())
        .collect();
    changed_types.sort_unstable();
    changed_types.dedup();
    // Note: acadrust's DxfWriter serializes Polyline2D as LWPOLYLINE in R2000+ DXF,
    // so both bulge polylines appear as LWPOLYLINE here; heavyweight POLYLINE2D is
    // tested directly via ASCII DXF POLYLINE+VERTEX+SEQEND below.
    for expected in [
        "ARC",
        "ELLIPSE",
        "HATCH",
        "LWPOLYLINE",
        "MULTILEADER",
        "SOLID",
        "WIPEOUT",
    ] {
        assert!(
            changed_types.contains(&expected),
            "expected diff change for {expected}; got types={changed_types:?}, changes={changes:?}"
        );
    }

    // 3. Genuine heavyweight POLYLINE2D (DXF POLYLINE + VERTEX + SEQEND) with bulge edit
    let make_heavy_p2_dxf = |bulge: f64| -> String {
        format!(
            "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
             0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n\
             0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
             0\nSECTION\n2\nENTITIES\n\
             0\nPOLYLINE\n8\n0\n66\n1\n70\n1\n\
             0\nVERTEX\n8\n0\n10\n0.0\n20\n0.0\n30\n0.0\n42\n{bulge}\n\
             0\nVERTEX\n8\n0\n10\n100.0\n20\n0.0\n30\n0.0\n\
             0\nVERTEX\n8\n0\n10\n100.0\n20\n60.0\n30\n0.0\n\
             0\nVERTEX\n8\n0\n10\n0.0\n20\n60.0\n30\n0.0\n\
             0\nSEQEND\n8\n0\n\
             0\nENDSEC\n0\nEOF\n"
        )
    };
    let p_h1 = tmp.path().join("heavy_p2_a.dxf");
    let p_h2 = tmp.path().join("heavy_p2_b.dxf");
    std::fs::write(&p_h1, make_heavy_p2_dxf(0.25)).unwrap();
    std::fs::write(&p_h2, make_heavy_p2_dxf(-0.45)).unwrap();
    let diff_p2 = run_json(&[
        "diff",
        pstr(&p_h1),
        pstr(&p_h2),
        "--layout",
        "Model",
        "--tol",
        "0.5",
        "--json",
    ]);
    assert_eq!(diff_p2["modified"].as_u64(), Some(1), "heavy POLYLINE2D bulge edit: {diff_p2}");
    assert_eq!(
        diff_p2["changes"][0]["entity_type"].as_str(),
        Some("POLYLINE"),
        "heavyweight POLYLINE2D must report POLYLINE diff change: {diff_p2}"
    );
}
