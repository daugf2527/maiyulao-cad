//! Cross-crate parity & contract tests for Wave 2 PR-3C-1 (`cad-kernel` pure geometry,
//! `KernelMat2D`, `SortOrderIndex`, `LayerTable`, and `entity_geom` extraction).

use acadrust::entities::{
    Arc, BoundaryEdge, BoundaryPath, Circle, Ellipse, Face3D, Hatch, Insert, InvisibleEdgeFlags,
    Leader, Line, LwPolyline, LwVertex, Polyline3D, Polyline3DFlags, Solid, Vertex3DPolyline,
    Wipeout,
};
use acadrust::objects::{Dictionary, ObjectType, SortEntitiesTable};
use acadrust::tables::Layer;
use acadrust::types::{Vector2, Vector3};
use acadrust::{CadDocument, EntityType, Handle};
use cad_kernel::entity_geom::{conic, hatch, polyline, solid_mask};
use cad_kernel::geom2d::{
    bbox_from_points, boxes_intersect, contour_signed_area, coord_is_valid, normalize_bbox,
    orient2d, point_in_or_on_polygon, point_in_polygon, polyline_perimeter, union_box,
    MAX_SAFE_COORD,
};
use cad_kernel::layer_table::{
    build_normalized_layer_table, normalize_vp_frozen_names, resolve_effective_layer, LayerTable,
    PlottableEntity,
};
use cad_kernel::mat2d::{
    effective_bulge, effective_text_rotation_wcs_rad, ocs_xy, KernelMat2D,
};
use cad_kernel::sort_order::SortOrderIndex;
use cad_kernel::transform::Mat4;
use _rust_core::rich_ir::SortOrderIndex as RichSortOrderIndex;
use _rust_core::scene_ir::{
    LayerTable as SceneLayerTable, SceneMat2D, point_in_polygon as scene_point_in_polygon,
};
use std::f64::consts::{FRAC_PI_2, TAU};

#[test]
fn geom2d_exports_match_scene_ir_and_text_decode() {
    assert_eq!(MAX_SAFE_COORD, _rust_core::MAX_SAFE_COORD);
    assert!(coord_is_valid(MAX_SAFE_COORD));
    assert!(!coord_is_valid(f64::NAN));
    assert!(!coord_is_valid(MAX_SAFE_COORD * 2.0));

    let rect = [[0.0, 0.0], [10.0, 0.0], [10.0, 5.0], [0.0, 5.0]];
    let bb = bbox_from_points(&rect).expect("valid bbox");
    assert_eq!(bb, [0.0, 0.0, 10.0, 5.0]);
    assert_eq!(normalize_bbox([10.0, 5.0, 0.0, 0.0]), bb);
    assert!(boxes_intersect(bb, [5.0, 2.0, 12.0, 8.0]));
    assert_eq!(union_box(bb, [5.0, 2.0, 12.0, 8.0]), [0.0, 0.0, 12.0, 8.0]);
    assert!((polyline_perimeter(&rect, true) - 30.0).abs() < 1e-12);
    assert!((contour_signed_area(&rect) - 50.0).abs() < 1e-12);

    // Exact orient2d & extreme-scale boundary-inclusive point_in_polygon parity
    assert!(orient2d([0.0, 0.0], [1.0, 1.0 + f64::EPSILON], [4.0, 4.0]) < 0.0);
    let far = 2_f64.powi(40);
    let tri = [[far, far], [0.0, 0.0], [far, 0.0]];
    for (y, expected) in [(1.00001, false), (1.000001, true), (1.0, true)] {
        assert_eq!(point_in_polygon(1.0, y, &tri), expected);
        assert_eq!(scene_point_in_polygon(1.0, y, &tri), expected);
    }
    let tiny = [[0.0, 0.0], [5e-13, 0.0], [5e-13, 5e-13], [0.0, 5e-13]];
    assert!(point_in_or_on_polygon([2e-13, 5e-13], &tiny, 1e-16));
    assert!(!point_in_or_on_polygon([2e-13, 5.01e-13], &tiny, 1e-16));
}

#[test]
fn kernel_mat2d_and_scene_mat2d_are_numerically_identical() {
    let mut ins = Insert::new("CELL_BLK", Vector3::new(120.0, -45.0, 0.0));
    ins.set_x_scale(-1.5);
    ins.set_y_scale(2.25);
    ins.rotation = 33.0_f64.to_radians();
    ins.row_count = 3;
    ins.column_count = 2;
    ins.row_spacing = 12.0;
    ins.column_spacing = 18.0;

    let km = KernelMat2D::from_insert(&ins, (3.0, -4.0), 2, 1);
    let sm: SceneMat2D = SceneMat2D::from_insert(&ins, (3.0, -4.0), 2, 1);

    // Type-level identity between `cad_kernel::KernelMat2D` and `scene_ir::SceneMat2D`.
    let sm_as_kernel: KernelMat2D = sm;
    assert_eq!(km, sm_as_kernel);
    assert_eq!(km, sm.as_kernel());
    assert!(sm.is_finite());
    let (v0x, v0y) = sm.apply(0.0, 0.0);
    let (v1x, v1y) = sm.apply(4.0, -3.0);
    let (dvx, dvy) = sm.apply_vec(4.0, -3.0);
    assert!((dvx - (v1x - v0x)).abs() < 1e-12);
    assert!((dvy - (v1y - v0y)).abs() < 1e-12);
    assert_eq!(km.is_mirrored(), sm.is_mirrored());
    assert_eq!(km.is_conformal(), sm.is_conformal());
    assert!((km.det() - sm.det()).abs() < 1e-12);
    assert!((km.scale_est() - sm.scale_est()).abs() < 1e-12);
    assert_eq!(km.apply(7.5, -2.25), sm.apply(7.5, -2.25));
    assert_eq!(ocs_xy(-1.0, 4.0, 9.0), _rust_core::scene_ir::ocs_xy(-1.0, 4.0, 9.0));
    assert_eq!(
        effective_bulge(0.35, km.is_mirrored()),
        _rust_core::scene_ir::effective_bulge(0.35, sm.is_mirrored())
    );
    let n = Vector3::new(0.0, 0.0, -1.0);
    assert!(
        (effective_text_rotation_wcs_rad(&km, n, 0.4)
            - _rust_core::scene_ir::effective_text_rotation_wcs_rad(&sm, n, 0.4))
        .abs()
            < 1e-12
    );
}

#[test]
fn sort_order_index_and_layer_table_share_identity_across_crates() {
    let mut doc = CadDocument::new();
    let ms_handle = doc.block_records.get("*Model_Space").expect("ms").handle;

    let mut l1 = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
    l1.common.layer = "WALL".to_string();
    let h1 = doc.add_entity(EntityType::Line(l1)).expect("add l1");

    let mut l2 = Line::from_coords(0.0, 5.0, 0.0, 10.0, 5.0, 0.0);
    l2.common.layer = "DEFPOINTS".to_string();
    let h2 = doc.add_entity(EntityType::Line(l2)).expect("add l2");

    let st_h = doc.allocate_handle();
    let mut st = SortEntitiesTable::for_block(ms_handle);
    st.handle = st_h;
    st.add_entry(h2, Handle::new(1));
    st.add_entry(h1, Handle::new(99));
    doc.objects.insert(st_h, ObjectType::SortEntitiesTable(st));

    let dic_h = doc.allocate_handle();
    let mut dic = Dictionary::new();
    dic.handle = dic_h;
    dic.owner = ms_handle;
    dic.add_entry("ACAD_SORTENTS", st_h);
    doc.objects.insert(dic_h, ObjectType::Dictionary(dic));

    // Type-level identity between cad_kernel::SortOrderIndex and rich_ir::SortOrderIndex
    let k_idx: SortOrderIndex<'_> = RichSortOrderIndex::build(&doc);
    assert_eq!(k_idx.ordered_handles(ms_handle, &[h1, h2]), vec![h2, h1]);

    // Type-level identity between cad_kernel::LayerTable and scene_ir::LayerTable
    let mut wall = Layer::new("WALL");
    wall.is_plottable = true;
    doc.layers.add(wall).expect("add WALL");
    let lt: LayerTable = SceneLayerTable::from_doc(&doc);
    let lt2 = build_normalized_layer_table(&doc);
    assert_eq!(lt.canonical_name("wall"), lt2.canonical_name("wall"));
    assert!(lt.is_plottable("WALL"));
    assert!(!lt.is_plottable("Defpoints"));
    let frozen = normalize_vp_frozen_names(["WALL"]);
    assert_eq!(lt.hidden_reason("wall", Some(&frozen)), Some("viewport_frozen"));
    assert_eq!(resolve_effective_layer("0", Some("WALL")), "WALL");

    struct Probe(&'static str, bool);
    impl PlottableEntity for Probe {
        fn entity_layer(&self) -> &str {
            self.0
        }
        fn is_nonplot_in_source(&self) -> bool {
            self.1
        }
    }
    assert!(lt.measure_entity(&Probe("WALL", false), false, false));
    assert!(!lt.measure_entity(&Probe("Defpoints", false), false, false));
}

#[test]
fn entity_geom_kernel_extractors_cover_conic_solid_polyline_and_hatch() {
    // 1. Conic: Circle, Arc, Ellipse
    let mut ci = Circle::new();
    ci.center = Vector3::new(10.0, 20.0, 0.0);
    ci.radius = 5.0;
    let ex_ci = conic::extract_conic(&EntityType::Circle(ci), &Mat4::IDENTITY).expect("circle");
    assert!(ex_ci.is_uniform_circle);
    assert_eq!(ex_ci.bbox, [5.0, 15.0, 15.0, 25.0]);

    let mut ar = Arc::new();
    ar.center = Vector3::new(0.0, 0.0, 0.0);
    ar.radius = 4.0;
    ar.start_angle = 0.0;
    ar.end_angle = FRAC_PI_2;
    let ex_ar = conic::extract_arc(&ar, &Mat4::IDENTITY).expect("arc");
    assert!(!ex_ar.is_closed);

    let mut el = Ellipse::new();
    el.major_axis = Vector3::new(0.0, 8.0, 0.0);
    el.minor_axis_ratio = 0.5;
    el.start_parameter = 0.0;
    el.end_parameter = TAU;
    let ex_el = conic::extract_ellipse(&el, &Mat4::IDENTITY).expect("ellipse");
    assert!((ex_el.rotation_deg - 90.0).abs() < 1e-9);

    // 2. Solid / Wipeout / Face3D
    let so = Solid::new(
        Vector3::new(0.0, 0.0, 0.0),
        Vector3::new(6.0, 0.0, 0.0),
        Vector3::new(0.0, 4.0, 0.0),
        Vector3::new(6.0, 4.0, 0.0),
    );
    let ex_so = solid_mask::extract_solid(&so, &Mat4::IDENTITY).expect("solid");
    assert!((ex_so.area - 24.0).abs() < 1e-9);

    let mut w = Wipeout::new();
    w.insertion_point = Vector3::new(0.0, 0.0, 0.0);
    w.u_vector = Vector3::new(10.0, 0.0, 0.0);
    w.v_vector = Vector3::new(0.0, 10.0, 0.0);
    w.size = Vector2::new(1.0, 1.0);
    w.clip_boundary_vertices = vec![
        Vector2::new(-0.5, -0.5),
        Vector2::new(0.5, -0.5),
        Vector2::new(0.5, 0.5),
        Vector2::new(-0.5, 0.5),
    ];
    let ex_w = solid_mask::extract_wipeout(&w, &Mat4::IDENTITY).expect("wipeout");
    assert!(ex_w.area > 0.0);

    let mut f3 = Face3D::new(
        Vector3::new(0.0, 0.0, 0.0),
        Vector3::new(3.0, 0.0, 0.0),
        Vector3::new(3.0, 4.0, 0.0),
        Vector3::new(0.0, 4.0, 0.0),
    );
    f3.invisible_edges = InvisibleEdgeFlags::FIRST;
    assert_eq!(solid_mask::extract_face3d_edges(&f3, &Mat4::IDENTITY).len(), 3);

    // 3. Polyline: Line, LwPolyline, Polyline3D, Leader
    let ln = Line::from_coords(0.0, 0.0, 0.0, 3.0, 4.0, 0.0);
    let ex_ln = polyline::extract_line(&ln, &Mat4::translation(1e7, -1e7, 0.0)).expect("line");
    assert!((ex_ln.length - 5.0).abs() < 1e-9);

    let mut lp = LwPolyline::new();
    lp.is_closed = true;
    lp.vertices = vec![
        LwVertex {
            location: Vector2::new(0.0, 0.0),
            bulge: 1.0,
            start_width: 0.0,
            end_width: 0.0,
            vertex_id: 0,
        },
        LwVertex {
            location: Vector2::new(10.0, 0.0),
            bulge: 1.0,
            start_width: 0.0,
            end_width: 0.0,
            vertex_id: 0,
        },
    ];
    let spec = polyline::extract_lwpolyline_plane(&lp, &Mat4::IDENTITY).expect("lwpoly");
    assert!(polyline::sample_planar_bulge_world(&spec, 2.0).len() >= 8);

    let mut p3 = Polyline3D::new();
    p3.flags = Polyline3DFlags {
        closed: true,
        ..Default::default()
    };
    p3.vertices = vec![
        Vertex3DPolyline::new(Vector3::new(0.0, 0.0, 0.0)),
        Vertex3DPolyline::new(Vector3::new(5.0, 0.0, 0.0)),
        Vertex3DPolyline::new(Vector3::new(5.0, 4.0, 0.0)),
        Vertex3DPolyline::new(Vector3::new(0.0, 4.0, 0.0)),
    ];
    let ex_p3 = polyline::extract_polyline3d(&p3, &Mat4::IDENTITY).expect("poly3d");
    assert!((ex_p3.area - 20.0).abs() < 1e-9);

    let mut ld = Leader::new();
    ld.vertices = vec![Vector3::new(0.0, 0.0, 0.0), Vector3::new(6.0, 8.0, 0.0)];
    let ex_ld = polyline::extract_leader_polyline(&ld, &Mat4::IDENTITY).expect("leader");
    assert!((ex_ld.length - 10.0).abs() < 1e-9);

    // 4. Hatch: outer + hole + mirrored bulge sign flip
    let mut h = Hatch::new();
    h.is_solid = true;
    let mut bp = BoundaryPath::new();
    bp.edges.push(BoundaryEdge::Polyline(
        acadrust::entities::hatch::PolylineEdge::new(
            vec![
                Vector2::new(0.0, 0.0),
                Vector2::new(20.0, 0.0),
                Vector2::new(20.0, 20.0),
                Vector2::new(0.0, 20.0),
            ],
            true,
        ),
    ));
    h.paths.push(bp);
    let rings = vec![
        vec![[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 20.0]],
        vec![[5.0, 5.0], [15.0, 5.0], [15.0, 15.0], [5.0, 15.0]],
    ];
    let hg = hatch::extract_hatch_geometry(&h, &Mat4::IDENTITY, &rings, &[0, 1]);
    assert_eq!(hg.boundary_loops.len(), 2);
    assert_eq!(hg.boundary_loops[0].role, "outer");
    assert_eq!(hg.boundary_loops[1].role, "hole");
    assert_eq!(hg.boundary_loops[1].parent_index, Some(0));
}
