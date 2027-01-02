//! Wave 3 PR-3B-3 integration & performance conservation suite:
//! - Unified `cad_kernel::expander::SceneWalker` parity across `scene_ir` and `rich_ir`
//! - Multi-viewport PaperSpace acceleration (Layer 1 conservative ModelSpace spatial pruning +
//!   Layer 2 same-signature snapshot reuse across translation & uniform-scale planar viewports)
//! - Strict conservation of `VPFROZEN`, non-rectangular `VPCLIP`, cross-viewport `MINSERT` +
//!   `ATTRIB`, rotated twist viewports, area/text counts, and `CanonicalScene` projection.

use _rust_core::{rich_ir, scene_ir};
use acadrust::entities::{
    AttributeEntity, EntityType, Hatch, Insert, Line, LwPolyline, LwVertex, Text, Viewport,
};
use acadrust::objects::{Dictionary, Layout, ObjectType, SpatialFilter};
use acadrust::tables::{BlockRecord, Layer};
use acadrust::types::{Vector2, Vector3};
use acadrust::{CadDocument, Handle};
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Instant;

fn make_rect_lwpoly(x0: f64, y0: f64, x1: f64, y1: f64, layer: &str) -> EntityType {
    let mut lp = LwPolyline::new();
    lp.common.layer = layer.to_string();
    lp.is_closed = true;
    lp.vertices = vec![
        LwVertex::from_coords(x0, y0),
        LwVertex::from_coords(x1, y0),
        LwVertex::from_coords(x1, y1),
        LwVertex::from_coords(x0, y1),
    ];
    EntityType::LwPolyline(lp)
}

fn make_text(x: f64, y: f64, val: &str, layer: &str) -> EntityType {
    let mut t = Text::new();
    t.common.layer = layer.to_string();
    t.insertion_point = Vector3::new(x, y, 0.0);
    t.height = 4.0;
    t.value = val.to_string();
    EntityType::Text(Box::new(t))
}

fn add_to_block(doc: &mut CadDocument, block_name: &str, ent: EntityType) -> Handle {
    let h = doc.add_entity(ent).expect("add entity");
    if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
        ms.entity_handles.retain(|&eh| eh != h);
    }
    if let Some(br) = doc.block_records.get_mut(block_name) {
        br.entity_handles.push(h);
    }
    h
}

fn ensure_paperspace_layout(doc: &mut CadDocument, layout_name: &str) -> String {
    let ps_block = "*Paper_Space".to_string();
    if doc.block_records.get(&ps_block).is_none() {
        let mut br = BlockRecord::new(&ps_block);
        br.handle = doc.allocate_handle();
        let _ = doc.block_records.add(br);
    }
    let ps_br_handle = doc
        .block_records
        .get(&ps_block)
        .expect("ps block exists")
        .handle;
    let layout_h = doc.allocate_handle();
    let mut layout = Layout::new(layout_name);
    layout.handle = layout_h;
    layout.block_record = ps_br_handle;
    doc.objects.insert(layout_h, ObjectType::Layout(Box::new(layout)));
    ps_block
}

#[allow(clippy::too_many_arguments)]
fn make_viewport(
    id: i16,
    paper_cx: f64,
    paper_cy: f64,
    paper_w: f64,
    paper_h: f64,
    model_cx: f64,
    model_cy: f64,
    view_height: f64,
    twist_angle: f64,
    frozen_layers: Vec<Handle>,
) -> Viewport {
    let mut vp = Viewport::new();
    vp.common.layer = "0".to_string();
    vp.id = id;
    vp.center = Vector3::new(paper_cx, paper_cy, 0.0);
    vp.width = paper_w;
    vp.height = paper_h;
    vp.view_center = Vector3::ZERO;
    vp.view_target = Vector3::new(model_cx, model_cy, 0.0);
    vp.view_direction = Vector3::UNIT_Z;
    vp.view_height = view_height;
    vp.twist_angle = twist_angle;
    vp.status.is_off = false;
    vp.off_screen = false;
    vp.dxf_status = Some(1);
    vp.frozen_layers = frozen_layers;
    vp
}

fn attach_xclip(doc: &mut CadDocument, ins_h: Handle, pts: Vec<Vector2>, inverted: bool) {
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
    root_dic.owner = ins_h;
    root_dic.add_entry("ACAD_FILTER", filter_h);

    sf.owner = filter_h;
    filter_dic.owner = root_h;

    if inverted {
        let inv_h = doc.allocate_handle();
        let mut inv_dic = Dictionary::new();
        inv_dic.handle = inv_h;
        inv_dic.owner = sf_h;
        let mut xr = acadrust::objects::XRecord::new();
        xr.handle = doc.allocate_handle();
        xr.owner = inv_h;
        xr.add_int16(70, 1);
        inv_dic.add_entry("ACAD_XREC_ROUNDTRIP", xr.handle);
        doc.objects.insert(xr.handle, ObjectType::XRecord(xr));
        doc.objects.insert(inv_h, ObjectType::Dictionary(inv_dic));
    }

    doc.objects
        .insert(sf_h, ObjectType::SpatialFilter(Box::new(sf)));
    doc.objects
        .insert(filter_h, ObjectType::Dictionary(filter_dic));
    doc.objects
        .insert(root_h, ObjectType::Dictionary(root_dic));
    if let Some(ent) = doc.get_entity_mut(ins_h) {
        ent.common_mut().xdictionary_handle = Some(root_h);
    }
}

/// Build a synthetic 6-viewport PaperSpace document featuring:
/// - VP2 (id=2): Region A `[0..100, 0..100]`, scale 0.5, unfrozen
/// - VP3 (id=3): Region B `[200..300, 0..100]`, scale 0.5, unfrozen (same linear sig as VP2!)
/// - VP4 (id=4): Overview covering A+B `[0..300, 0..100]`, scale 0.25, unfrozen (uniform scale!)
/// - VP5 (id=5): Region A `[0..100, 0..100]`, scale 0.5, with `FREEZE_ME` layer in `VPFROZEN`
/// - VP6 (id=6): Region C `[400..500, 0..100]`, scale 0.5, triangular non-rectangular `VPCLIP`
/// - VP7 (id=7): Region D `[600..720, 0..120]`, scale 0.5, rotated `twist_angle = 30°`,
///   containing a 3x4 `MINSERT` grid + attached `ATTRIB`
/// - Plus `noise_count` off-viewport noise entities & blocks placed at `x >= 20000`.
fn build_six_viewport_doc(noise_count: usize, include_vps: &[i16]) -> CadDocument {
    let mut doc = CadDocument::new();

    let mut wall_ly = Layer::new("WALL");
    wall_ly.handle = doc.allocate_handle();
    let _ = doc.layers.add(wall_ly);

    let mut freeze_ly = Layer::new("FREEZE_ME");
    freeze_ly.handle = doc.allocate_handle();
    let freeze_h = freeze_ly.handle;
    let _ = doc.layers.add(freeze_ly);

    // Block definition for MINSERT in Region D
    let mut blk_d = BlockRecord::new("UNIT_CELL");
    blk_d.handle = doc.allocate_handle();
    let _ = doc.block_records.add(blk_d);
    add_to_block(&mut doc, "UNIT_CELL", make_rect_lwpoly(0.0, 0.0, 8.0, 8.0, "0"));
    add_to_block(&mut doc, "UNIT_CELL", make_text(2.0, 2.0, "CELL_TXT", "0"));

    // Noise block definition placed far outside all viewports
    let mut blk_noise = BlockRecord::new("NOISE_BLK");
    blk_noise.handle = doc.allocate_handle();
    let _ = doc.block_records.add(blk_noise);
    for k in 0..4 {
        let o = (k as f64) * 5.0;
        add_to_block(
            &mut doc,
            "NOISE_BLK",
            make_rect_lwpoly(o, o, o + 4.0, o + 4.0, "WALL"),
        );
    }
    add_to_block(&mut doc, "NOISE_BLK", make_text(1.0, 1.0, "NOISE_SHOULD_SKIP", "WALL"));

    // Region A [0..100, 0..100]: 40x30 rect (area=1200) on WALL + 20x20 rect (area=400) on FREEZE_ME
    doc.add_entity(make_rect_lwpoly(10.0, 10.0, 50.0, 40.0, "WALL")).expect("A wall");
    doc.add_entity(make_text(20.0, 20.0, "REG_A_WALL", "WALL")).expect("A wall txt");
    doc.add_entity(make_rect_lwpoly(60.0, 60.0, 80.0, 80.0, "FREEZE_ME")).expect("A freeze");
    doc.add_entity(make_text(65.0, 65.0, "REG_A_FROZEN", "FREEZE_ME")).expect("A freeze txt");

    // Region B [200..300, 0..100]: 50x40 rect (area=2000) on WALL
    doc.add_entity(make_rect_lwpoly(210.0, 20.0, 260.0, 60.0, "WALL")).expect("B wall");
    doc.add_entity(make_text(220.0, 30.0, "REG_B_WALL", "WALL")).expect("B wall txt");

    // Region C [400..500, 0..100]: full 100x100 square (area=10000), clipped by diagonal triangle in VP6 -> area=5000
    doc.add_entity(make_rect_lwpoly(400.0, 0.0, 500.0, 100.0, "WALL")).expect("C wall");
    doc.add_entity(make_text(415.0, 15.0, "REG_C_IN_TRI", "WALL")).expect("C in tri");
    doc.add_entity(make_text(415.0, 85.0, "REG_C_OUT_TRI", "WALL")).expect("C out tri");

    // Region D [600..720, 0..120]: 3x4 MINSERT of UNIT_CELL (12 cells * 64 area = 768) + attached ATTRIB
    let mut mins = Insert::new("UNIT_CELL", Vector3::new(620.0, 20.0, 0.0));
    mins.common.layer = "WALL".to_string();
    mins.row_count = 3;
    mins.column_count = 4;
    mins.row_spacing = 20.0;
    mins.column_spacing = 20.0;
    let mut att = AttributeEntity::new("TAG_D".to_string(), "MINSERT_ATTRIB_D".to_string());
    att.common.layer = "WALL".to_string();
    att.insertion_point = Vector3::new(625.0, 25.0, 0.0);
    att.height = 3.0;
    mins.attributes.push(att);
    doc.add_entity(EntityType::Insert(Box::new(mins))).expect("D minsert");

    // Massive off-viewport noise at x >= 20000
    for i in 0..noise_count {
        let bx = 20_000.0 + ((i % 100) as f64) * 30.0;
        let by = ((i / 100) as f64) * 30.0;
        if i % 3 == 0 {
            let mut ins = Insert::new("NOISE_BLK", Vector3::new(bx, by, 0.0));
            ins.common.layer = "WALL".to_string();
            doc.add_entity(EntityType::Insert(Box::new(ins))).expect("noise ins");
        } else if i % 3 == 1 {
            doc.add_entity(make_rect_lwpoly(bx, by, bx + 10.0, by + 10.0, "WALL"))
                .expect("noise poly");
        } else {
            doc.add_entity(make_text(bx, by, "NOISE_TXT", "WALL"))
                .expect("noise txt");
        }
    }

    // Create PaperSpace Layout1 with the requested subset of the 6 viewports
    let ps_block = ensure_paperspace_layout(&mut doc, "Layout1");
    // PaperSpace title text (native paper entity)
    add_to_block(&mut doc, &ps_block, make_text(10.0, 5.0, "SHEET_TITLE_L1", "WALL"));

    // VP2: Region A [0..100, 0..100] -> paper [0..50, 100..150] (scale 0.5)
    if include_vps.contains(&2) {
        let vp2 = make_viewport(2, 25.0, 125.0, 50.0, 50.0, 50.0, 50.0, 100.0, 0.0, vec![]);
        add_to_block(&mut doc, &ps_block, EntityType::Viewport(Box::new(vp2)));
    }
    // VP3: Region B [200..300, 0..100] -> paper [100..150, 100..150] (scale 0.5, pure translation from VP2)
    if include_vps.contains(&3) {
        let vp3 = make_viewport(3, 125.0, 125.0, 50.0, 50.0, 250.0, 50.0, 100.0, 0.0, vec![]);
        add_to_block(&mut doc, &ps_block, EntityType::Viewport(Box::new(vp3)));
    }
    // VP4: Overview A+B [0..300, 0..100] -> paper [200..275, 100..125] (scale 0.25, uniform scale from VP2!)
    if include_vps.contains(&4) {
        let vp4 = make_viewport(4, 237.5, 112.5, 75.0, 25.0, 150.0, 50.0, 100.0, 0.0, vec![]);
        add_to_block(&mut doc, &ps_block, EntityType::Viewport(Box::new(vp4)));
    }
    // VP5: Region A [0..100, 0..100] -> paper [300..350, 100..150] (scale 0.5, FREEZE_ME frozen!)
    if include_vps.contains(&5) {
        let vp5 = make_viewport(5, 325.0, 125.0, 50.0, 50.0, 50.0, 50.0, 100.0, 0.0, vec![freeze_h]);
        add_to_block(&mut doc, &ps_block, EntityType::Viewport(Box::new(vp5)));
    }
    // VP6: Region C [400..500, 0..100] -> paper [400..450, 100..150] with triangular non-rect VPCLIP
    if include_vps.contains(&6) {
        let mut tri = LwPolyline::new();
        tri.common.layer = "0".to_string();
        tri.is_closed = true;
        // Lower-right triangle of paper rect [400..450, 100..150]: (400,100)-(450,100)-(450,150)
        // Maps to model (400,0)-(500,0)-(500,100), so (415,15) is INSIDE and (415,85) is OUTSIDE!
        tri.vertices = vec![
            LwVertex::from_coords(400.0, 100.0),
            LwVertex::from_coords(450.0, 100.0),
            LwVertex::from_coords(450.0, 150.0),
        ];
        let clip_h = add_to_block(&mut doc, &ps_block, EntityType::LwPolyline(tri));
        let mut vp6 = make_viewport(6, 425.0, 125.0, 50.0, 50.0, 450.0, 50.0, 100.0, 0.0, vec![]);
        vp6.clip_boundary_handle = clip_h;
        vp6.status.non_rectangular_clipping = true;
        add_to_block(&mut doc, &ps_block, EntityType::Viewport(Box::new(vp6)));
    }
    // VP7: Region D [600..720, 0..120] -> paper [500..600, 100..200] rotated twist_angle=30 deg
    if include_vps.contains(&7) {
        let vp7 = make_viewport(
            7,
            550.0,
            150.0,
            100.0,
            100.0,
            660.0,
            60.0,
            200.0,
            30.0_f64.to_radians(),
            vec![],
        );
        add_to_block(&mut doc, &ps_block, EntityType::Viewport(Box::new(vp7)));
    }

    doc
}

#[test]
fn test_six_viewport_paperspace_conservation_vpfrozen_vpclip_minsert_and_noise() {
    let all_vps = [2, 3, 4, 5, 6, 7];
    let doc_multi = build_six_viewport_doc(1_200, &all_vps);
    let scene_multi =
        scene_ir::build_normalized_scene(&doc_multi, "Layout1", &[]).expect("build 6-VP scene");

    // 1. Verify ZERO off-viewport noise leaked into any viewport or paper space.
    for ent in &scene_multi.entities {
        if let Some(ref txt) = ent.text {
            assert!(
                !txt.contains("NOISE"),
                "off-viewport noise text leaked into space {}: {txt}",
                ent.space
            );
        }
    }

    // 2. Verify exact text visibility per viewport (VPFROZEN, VPCLIP triangle, MINSERT + ATTRIB).
    let texts_in = |space: &str| -> Vec<String> {
        let mut v: Vec<String> = scene_multi
            .entities
            .iter()
            .filter(|e| e.space == space)
            .filter_map(|e| e.text.clone())
            .collect();
        v.sort();
        v
    };
    assert_eq!(texts_in("Layout1"), vec!["SHEET_TITLE_L1"]);
    assert_eq!(texts_in("Layout1:VP2"), vec!["REG_A_FROZEN", "REG_A_WALL"]);
    assert_eq!(texts_in("Layout1:VP3"), vec!["REG_B_WALL"]);
    assert_eq!(
        texts_in("Layout1:VP4"),
        vec!["REG_A_FROZEN", "REG_A_WALL", "REG_B_WALL"]
    );
    // VP5 freezes FREEZE_ME -> must NOT inherit REG_A_FROZEN from VP2's cached snapshot!
    assert_eq!(texts_in("Layout1:VP5"), vec!["REG_A_WALL"]);
    // VP6 triangular VPCLIP -> REG_C_IN_TRI survives, REG_C_OUT_TRI is clipped out!
    assert_eq!(texts_in("Layout1:VP6"), vec!["REG_C_IN_TRI"]);
    // VP7 rotated twist -> all 12 MINSERT CELL_TXT + 12 per-cell MINSERT_ATTRIB_D survive!
    let vp7_texts = texts_in("Layout1:VP7");
    assert_eq!(
        vp7_texts.iter().filter(|t| t.as_str() == "CELL_TXT").count(),
        12,
        "VP7 must preserve all 12 MINSERT cell texts"
    );
    assert_eq!(
        vp7_texts.iter().filter(|t| t.as_str() == "MINSERT_ATTRIB_D").count(),
        12,
        "VP7 must show the attached MINSERT ATTRIB in every cell (#1371)"
    );

    // 3. Exact 100% conservation vs independent single-viewport builds (zero cache drift!).
    for &vp_id in &all_vps {
        let doc_single = build_six_viewport_doc(50, &[vp_id]);
        let scene_single = scene_ir::build_normalized_scene(&doc_single, "Layout1", &[])
            .expect("build single-VP scene");
        let space = format!("Layout1:VP{vp_id}");

        let multi_rows: Vec<_> = scene_multi
            .entities
            .iter()
            .filter(|e| e.space == space)
            .collect();
        let single_rows: Vec<_> = scene_single
            .entities
            .iter()
            .filter(|e| e.space == space)
            .collect();
        assert_eq!(
            multi_rows.len(),
            single_rows.len(),
            "entity count mismatch in {space}"
        );

        let multi_area: f64 = multi_rows.iter().map(|e| e.area).sum();
        let single_area: f64 = single_rows.iter().map(|e| e.area).sum();
        assert!(
            (multi_area - single_area).abs() <= 1e-6 * single_area.max(1.0),
            "area mismatch in {space}: multi={multi_area} vs single={single_area}"
        );

        let multi_len: f64 = multi_rows.iter().map(|e| e.length).sum();
        let single_len: f64 = single_rows.iter().map(|e| e.length).sum();
        assert!(
            (multi_len - single_len).abs() <= 1e-6 * single_len.max(1.0),
            "length mismatch in {space}: multi={multi_len} vs single={single_len}"
        );
    }

    // 4. Verify analytic ground-truth areas per viewport (including VP6 triangular clip = 5000.0!).
    let area_in = |space: &str| -> f64 {
        scene_multi
            .entities
            .iter()
            .filter(|e| e.space == space)
            .map(|e| e.area)
            .sum()
    };
    assert!((area_in("Layout1:VP2") - 1600.0).abs() < 1e-3);
    assert!((area_in("Layout1:VP3") - 2000.0).abs() < 1e-3);
    assert!((area_in("Layout1:VP4") - 3600.0).abs() < 1e-3);
    assert!((area_in("Layout1:VP5") - 1200.0).abs() < 1e-3);
    assert!((area_in("Layout1:VP6") - 5000.0).abs() < 1.0);
    assert!((area_in("Layout1:VP7") - 768.0).abs() < 1e-2);

    // 5. Verify RichSceneIR on the exact same 6-VP document honors VPCLIP + VPFROZEN + pruning.
    let rich_multi = rich_ir::build_rich_scene_ir(&doc_multi, Path::new(""), "Layout1", false, None)
        .expect("build 6-VP RichSceneIR");
    assert!(rich_multi.viewport_rendered);
    assert_eq!(rich_multi.nonrect_vpclips, 1);
    let rich_texts: Vec<String> = rich_multi
        .primitives
        .iter()
        .filter_map(|p| match p {
            rich_ir::RichPrimitive::PositionedText(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        !rich_texts.iter().any(|t| t.contains("NOISE")),
        "RichSceneIR must prune off-viewport noise texts"
    );
    assert!(rich_texts.iter().any(|t| t == "SHEET_TITLE_L1"));
    // #1371: RichSceneIR prunes viewports conservatively and leaves the exact VPCLIP to its clip
    // regions, so VP6 (whose window grazes the MINSERT's ATTRIB text margin) may carry a few
    // clipped-out copies. Exactly one visible copy per cell must survive, all inside VP7, and
    // the per-cell ATTRIB cull must keep VP6 from emitting every cell's copy.
    let inside = |poly: &[[f64; 2]], [x, y]: [f64; 2]| {
        let mut odd = false;
        for (i, a) in poly.iter().enumerate() {
            let b = poly[(i + poly.len() - 1) % poly.len()];
            if (a[1] > y) != (b[1] > y) && x < (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) + a[0] {
                odd = !odd;
            }
        }
        odd
    };
    let shown = |mut clip: Option<u32>, at: [f64; 2]| {
        while let Some(id) = clip {
            let region = &rich_multi.clips[id as usize];
            if inside(&region.polygon_world, at) == region.inverted {
                return false;
            }
            clip = region.parent_clip;
        }
        true
    };
    let attr_prims: Vec<([f64; 2], Option<u32>)> = rich_multi
        .primitives
        .iter()
        .filter_map(|p| match p {
            rich_ir::RichPrimitive::PositionedText(t) if t.text == "MINSERT_ATTRIB_D" => {
                Some((t.anchor_world, t.clip_id))
            }
            _ => None,
        })
        .collect();
    let visible: Vec<_> = attr_prims.iter().filter(|(at, clip)| shown(*clip, *at)).collect();
    assert_eq!(visible.len(), 12, "one visible MINSERT ATTRIB per cell: {attr_prims:?}");
    assert!(
        visible.iter().all(|(at, clip)| *clip == visible[0].1
            && (500.0..=600.0).contains(&at[0])
            && (100.0..=200.0).contains(&at[1])),
        "every visible copy is VP7's: {visible:?}"
    );
    let mut cells: Vec<(i64, i64)> = visible
        .iter()
        .map(|(at, _)| ((at[0] * 1e6).round() as i64, (at[1] * 1e6).round() as i64))
        .collect();
    cells.sort_unstable();
    cells.dedup();
    assert_eq!(cells.len(), 12, "each cell shows its copy at its own offset: {visible:?}");
    assert!(
        attr_prims.len() - visible.len() < 12,
        "a viewport grazing the MINSERT must not emit every cell's ATTRIB: {attr_prims:?}"
    );
    // Verify lazy cached canonical_scene() works on both NormalizedScene and RichSceneIR.
    assert!(!scene_multi.canonical_scene().entities.is_empty());
    assert!(!rich_multi.canonical_scene().entities.is_empty());
}

#[test]
fn test_multi_viewport_sublinear_scaling_vs_single_viewport() {
    let all_vps = [2, 3, 4, 5, 6, 7];
    let doc_1vp = build_six_viewport_doc(3_000, &[2]);
    let doc_6vp = build_six_viewport_doc(3_000, &all_vps);

    // The best of several alternating runs: one run of a few milliseconds is easily doubled by
    // whatever else the machine does at that moment.
    let build = |doc: &CadDocument| {
        let start = Instant::now();
        let scene = scene_ir::build_normalized_scene(doc, "Layout1", &[]).expect("build scene");
        (start.elapsed().as_secs_f64(), scene.entities.len())
    };
    let (_, n1) = build(&doc_1vp);
    let (_, n6) = build(&doc_6vp);
    assert!(n6 > n1);
    let (mut dt1, mut dt6) = (f64::INFINITY, f64::INFINITY);
    for _ in 0..7 {
        dt1 = dt1.min(build(&doc_1vp).0.max(1e-6));
        dt6 = dt6.min(build(&doc_6vp).0);
    }

    // Without multi-VP spatial pruning + signature caching, 6 VPs would scale ~6.0x linearly.
    // With Layer 1 + Layer 2, 6 VPs must stay dramatically sublinear (< 4.0x, typically ~1.1-1.6x).
    let ratio = dt6 / dt1;
    assert!(
        ratio < 4.0,
        "6-VP scene build regressed toward linear explosion: dt1={dt1:.4}s, dt6={dt6:.4}s, ratio={ratio:.2}x"
    );
}

#[test]
fn test_scene_ir_and_rich_ir_shared_scene_walker_xclip_and_canonical_parity() {
    let mut doc = CadDocument::new();

    let mut blk = BlockRecord::new("CLIP_PART");
    blk.handle = doc.allocate_handle();
    let _ = doc.block_records.add(blk);
    // Inside clip [0..50, 0..50]
    add_to_block(&mut doc, "CLIP_PART", make_text(15.0, 15.0, "INSIDE_CLIP", "0"));
    add_to_block(&mut doc, "CLIP_PART", EntityType::Line(Line::from_coords(5.0, 5.0, 0.0, 45.0, 5.0, 0.0)));
    // Outside clip [0..50, 0..50]
    add_to_block(&mut doc, "CLIP_PART", make_text(80.0, 80.0, "OUTSIDE_CLIP", "0"));
    add_to_block(&mut doc, "CLIP_PART", EntityType::Line(Line::from_coords(70.0, 70.0, 0.0, 95.0, 70.0, 0.0)));

    // 1. Normal XCLIP INSERT + attached ATTRIB outside the XCLIP region (AutoCAD: ATTRIB is NOT clipped!)
    let mut ins_norm = Insert::new("CLIP_PART", Vector3::new(0.0, 0.0, 0.0));
    ins_norm.common.layer = "0".to_string();
    let mut att = AttributeEntity::new("TAG_ATT".to_string(), "ATTRIB_OUTSIDE_XCLIP".to_string());
    att.common.layer = "0".to_string();
    att.insertion_point = Vector3::new(120.0, 120.0, 0.0);
    att.height = 4.0;
    ins_norm.attributes.push(att);
    let h_norm = doc
        .add_entity(EntityType::Insert(Box::new(ins_norm)))
        .expect("normal xclip insert");
    attach_xclip(
        &mut doc,
        h_norm,
        vec![Vector2::new(0.0, 0.0), Vector2::new(50.0, 50.0)],
        false,
    );

    // 2. Inverted XCLIP INSERT translated to (300, 0): keeps OUTSIDE_CLIP, rejects INSIDE_CLIP
    let mut ins_inv = Insert::new("CLIP_PART", Vector3::new(300.0, 0.0, 0.0));
    ins_inv.common.layer = "0".to_string();
    let h_inv = doc
        .add_entity(EntityType::Insert(Box::new(ins_inv)))
        .expect("inverted xclip insert");
    attach_xclip(
        &mut doc,
        h_inv,
        vec![Vector2::new(0.0, 0.0), Vector2::new(50.0, 50.0)],
        true,
    );

    // Also include a Hatch in ModelSpace to confirm clean parity
    let mut hatch = Hatch::new();
    hatch.common.layer = "0".to_string();
    let _ = doc.add_entity(EntityType::Hatch(Box::new(hatch)));

    let scene = scene_ir::build_normalized_scene(&doc, "Model", &[]).expect("scene_ir");
    let rich = rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
        .expect("rich_ir");

    let scene_texts: BTreeSet<String> = scene
        .entities
        .iter()
        .filter_map(|e| e.text.clone())
        .collect();
    assert!(scene_texts.contains("INSIDE_CLIP"));
    assert!(scene_texts.contains("OUTSIDE_CLIP"));
    assert!(scene_texts.contains("ATTRIB_OUTSIDE_XCLIP"));
    // Verify normal XCLIP kept exactly 1 INSIDE_CLIP (and rejected OUTSIDE_CLIP at x<200),
    // while inverted XCLIP kept OUTSIDE_CLIP (x>300) and rejected INSIDE_CLIP (x>300).
    let norm_clip_texts: Vec<&str> = scene
        .entities
        .iter()
        .filter(|e| e.bbox[0] < 200.0)
        .filter_map(|e| e.text.as_deref())
        .collect();
    assert!(norm_clip_texts.contains(&"INSIDE_CLIP"));
    assert!(norm_clip_texts.contains(&"ATTRIB_OUTSIDE_XCLIP"));
    assert!(!norm_clip_texts.contains(&"OUTSIDE_CLIP"));

    let inv_clip_texts: Vec<&str> = scene
        .entities
        .iter()
        .filter(|e| e.bbox[0] >= 250.0)
        .filter_map(|e| e.text.as_deref())
        .collect();
    assert!(inv_clip_texts.contains(&"OUTSIDE_CLIP"));
    assert!(!inv_clip_texts.contains(&"INSIDE_CLIP"));

    // Verify RichSceneIR attaches exact clip regions (1 normal + 1 inverted) and emits the
    // unclipped ATTRIB without clip_id.
    assert_eq!(rich.clips.len(), 2, "RichSceneIR must record normal + inverted XCLIP regions");
    assert_eq!(rich.clips.iter().filter(|c| c.inverted).count(), 1);
    let attrib_prims: Vec<_> = rich
        .primitives
        .iter()
        .filter_map(|p| match p {
            rich_ir::RichPrimitive::PositionedText(t) if t.text == "ATTRIB_OUTSIDE_XCLIP" => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(attrib_prims.len(), 1);
    assert_eq!(
        attrib_prims[0].clip_id, None,
        "attached ATTRIB must NOT be clipped by owning INSERT's XCLIP"
    );

    // CanonicalScene parity between NormalizedScene and RichSceneIR
    let sc_canon = scene.canonical_scene();
    let rich_canon = rich.canonical_scene();
    assert_eq!(sc_canon.active_layout, rich_canon.active_layout);
    assert_eq!(rich_canon.clip_regions.len(), 2);
    assert!(rich_canon.entities.iter().any(|e| e.text.as_deref() == Some("ATTRIB_OUTSIDE_XCLIP")));
    assert!(sc_canon.entities.iter().any(|e| e.text.as_deref() == Some("ATTRIB_OUTSIDE_XCLIP")));
}
