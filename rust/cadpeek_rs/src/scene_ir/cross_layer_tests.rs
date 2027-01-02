//! Cross-layer parity tests spanning `cad_scene_ir`, `rich_ir`, and `inspect_engine`
//! (kept in `maiyulao-cad` so `cad-scene-ir` carries zero dependency on `rich_ir` or `inspect_engine`).

use crate::cache_version::FileVersion;
use crate::fidelity_ext::{
    current_xref_sandbox_policy, resolve_xrefs_tracked, XrefDependencies, XrefSandboxPolicy,
    DEFAULT_XREF_MAX_DEPTH,
};
use crate::load_cad_doc;
use crate::scene_ir::build_normalized_scene_with_opts;
use acadrust::entities::{
    ExtendedEntity, ExtendedEntityData, Insert, Line, RemoteTextData, Text,
};
use acadrust::objects::{Dictionary, ObjectType, SpatialFilter};
use acadrust::tables::BlockRecord;
use acadrust::types::{Handle, Vector2, Vector3};
use acadrust::{CadDocument, DxfWriter, EntityType};
use cad_kernel::request_ctx::{enter_identity_stats, IdentityCounter, IdentityStats};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn add_xclip_to_insert(
    doc: &mut CadDocument,
    ins_handle: Handle,
    pts: Vec<Vector2>,
    inverted: bool,
) {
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
}

#[test]
fn test_unified_ir_cross_pipeline_parity_minsert_ocs_xclip_canonical() {
    let mut doc = CadDocument::new();

    let br_h = doc.allocate_handle();
    let mut blk = BlockRecord::new("PARITY_BLK");
    blk.handle = br_h;
    blk.base_point = Vector3::new(10.0, 20.0, 0.0);
    doc.block_records.add(blk).unwrap();
    let mut t1 = Text::default();
    t1.common.owner_handle = br_h;
    t1.common.layer = "0".to_string();
    t1.value = "KEEP_IN".to_string();
    t1.insertion_point = Vector3::new(15.0, 25.0, 0.0);
    t1.height = 3.0;
    let mut t_out = Text::default();
    t_out.common.owner_handle = br_h;
    t_out.common.layer = "0".to_string();
    t_out.value = "CLIP_OUT".to_string();
    t_out.insertion_point = Vector3::new(60.0, 60.0, 0.0);
    t_out.height = 3.0;
    let l_in = Line::from_coords(10.0, 20.0, 0.0, 30.0, 20.0, 0.0);
    let _ = doc.add_entity(EntityType::Text(Box::new(t1))).unwrap();
    let _ = doc.add_entity(EntityType::Text(Box::new(t_out))).unwrap();
    let _ = doc.add_entity(EntityType::Line(l_in)).unwrap();

    let mut ins = Insert::new("PARITY_BLK", Vector3::new(100.0, 200.0, 0.0));
    ins.common.layer = "ANNO".to_string();
    ins.normal = Vector3::new(0.0, 0.0, -1.0);
    ins.row_count = 2;
    ins.column_count = 2;
    ins.row_spacing = 50.0;
    ins.column_spacing = 40.0;
    let ins_h = doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

    add_xclip_to_insert(
        &mut doc,
        ins_h,
        vec![Vector2::new(0.0, 0.0), Vector2::new(40.0, 40.0)],
        true,
    );

    // 1. NormalizedScene (`scene_ir`) + CanonicalScene (`cad-kernel`)
    let norm = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let norm_canon = norm.canonical_scene();
    assert!(std::sync::Arc::ptr_eq(&norm.entity_rtree, &norm_canon.entity_rtree));
    let norm_texts: Vec<&str> = norm
        .entities
        .iter()
        .filter_map(|e| e.text.as_deref())
        .collect();
    assert!(
        norm_texts.contains(&"CLIP_OUT"),
        "scene_ir must keep inverted-XCLIP outer text; got {:?}",
        norm_texts
    );
    assert!(
        norm_canon.entities.len() == norm.entities.len() && norm_canon.extents_bbox.is_some(),
        "CanonicalScene projection must preserve entity count and finite extents_bbox"
    );
    assert!(
        norm.entities
            .iter()
            .filter(|e| e.text.as_deref() == Some("CLIP_OUT"))
            .all(|e| e.layer == "ANNO"),
        "Layer 0 entity must inherit parent INSERT layer ANNO"
    );

    // 2. RichSceneIR (`rich_ir`) + CanonicalScene (`cad-kernel`)
    let rich = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
        .expect("rich_ir build");
    let rich_canon = rich.to_canonical_scene();
    let cells = |view: &cad_kernel::CanonicalScene| {
        let mut keys: Vec<_> = view
            .entities
            .iter()
            .filter(|e| e.text.as_deref() == Some("CLIP_OUT"))
            .map(|e| (e.source_document_id, e.handle, e.insert_handle_path.clone()))
            .collect();
        keys.sort();
        keys
    };
    assert_eq!(cells(norm_canon), cells(&rich_canon));
    assert_eq!(cells(norm_canon).len(), 4);
    let norm_line = norm_canon
        .entities
        .iter()
        .find(|entity| entity.etype == "LINE" && (entity.length - 20.).abs() < 1e-9)
        .expect("normalized line canonical row");
    let rich_line = rich_canon
        .entities
        .iter()
        .find(|entity| (entity.length - norm_line.length).abs() < 1e-9)
        .expect("rich line canonical row");
    assert!((rich_line.length - norm_line.length).abs() < 1e-9);
    assert!(rich_line.geometry.is_some(), "RichSceneIR must publish line geometry");
    let (recomputed_length, recomputed_area) = rich_line.recompute_metrics().unwrap();
    assert!((recomputed_length - rich_line.length).abs() < 1e-9);
    assert!((recomputed_area - rich_line.area).abs() < 1e-9);
    assert!(
        rich.clips.iter().any(|c| c.inverted),
        "rich_ir MUST preserve inverted XCLIP flag in ClipRegion (parity with scene_ir)"
    );
    assert!(
        rich_canon.clip_regions.iter().any(|c| c.inverted),
        "RichSceneIR::to_canonical_scene must carry inverted clip region"
    );
    let rich_clip_out_cnt = rich
        .primitives
        .iter()
        .filter(|p| matches!(p, crate::rich_ir::RichPrimitive::PositionedText(d) if d.text == "CLIP_OUT"))
        .count();
    assert_eq!(rich_clip_out_cnt, 4, "rich_ir must expand all 2x2 MINSERT cells");

    // 3. InspectOutput (`inspect_engine`)
    let insp = crate::inspect_doc_rs("", &doc, crate::ProbeInfo::default(), "Model", false)
        .expect("inspect_doc_rs");
    let insp_texts: Vec<&str> = insp.texts.iter().map(|t| t.text.as_str()).collect();
    assert!(
        insp_texts.contains(&"CLIP_OUT"),
        "inspect_engine must keep inverted-XCLIP outer text; got {:?}",
        insp_texts
    );
    let mut norm_pts: Vec<(i64, i64)> = norm
        .entities
        .iter()
        .filter(|e| e.text.as_deref() == Some("CLIP_OUT"))
        .map(|e| ((e.points[0][0] * 100.0).round() as i64, (e.points[0][1] * 100.0).round() as i64))
        .collect();
    let mut rich_pts: Vec<(i64, i64)> = rich
        .primitives
        .iter()
        .filter_map(|p| match p {
            crate::rich_ir::RichPrimitive::PositionedText(d) if d.text == "CLIP_OUT" => {
                let anchor_world = &d.anchor_world;
                Some((
                    (anchor_world[0] * 100.0).round() as i64,
                    (anchor_world[1] * 100.0).round() as i64,
                ))
            }
            _ => None,
        })
        .collect();
    let mut insp_pts: Vec<(i64, i64)> = insp
        .texts
        .iter()
        .filter(|t| t.text == "CLIP_OUT")
        .map(|t| ((t.x * 100.0).round() as i64, (t.y * 100.0).round() as i64))
        .collect();
    norm_pts.sort_unstable();
    rich_pts.sort_unstable();
    insp_pts.sort_unstable();
    assert_eq!(norm_pts.len(), 4, "scene_ir must emit all 4 flipped-OCS MINSERT cells");
    assert_eq!(
        norm_pts, rich_pts,
        "scene_ir and rich_ir must produce identical flipped-OCS MINSERT anchors"
    );
    assert_eq!(
        norm_pts, insp_pts,
        "scene_ir and inspect_engine must produce identical flipped-OCS MINSERT anchors"
    );
}

#[test]
fn structured_proxy_rich_ir_positions_rtext_anchor() {
    let e = EntityType::Extended(
        ExtendedEntity {
            common: Default::default(),
            data: ExtendedEntityData::RemoteText(RemoteTextData {
                position: Vector3::new(21., 34., 55.),
                normal: Vector3::new(0., 1., 0.),
                rotation: 0.375,
                height: 0.25,
                text: "label".into(),
                style_name: "sample".into(),
                style_handle: Default::default(),
                flags: 0,
            }),
        }
        .into(),
    );
    let mut doc = CadDocument::new();
    doc.add_entity(e).unwrap();
    let rich = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None).unwrap();
    assert!(rich.primitives.iter().any(|p| matches!(
        p,
        crate::rich_ir::RichPrimitive::PositionedText(t)
            if t.anchor_world == [21., 34.] && t.rotation_rad == 0. && t.text == "label"
    )));
}

/// Render, inspect and scene IR admit proxy annotations by one rule: zero-height and stub
/// texts never surface in any of them, and a real one carries the same placement everywhere.
#[test]
fn proxy_annotations_agree_across_render_inspect_and_scene_ir() {
    use crate::scene_ir::spatial::Representation;
    use std::f64::consts::FRAC_PI_2;

    let mut doc = CadDocument::new();
    let mut blk = BlockRecord::new("PROXY_BLK");
    for (class, codes) in [
        // A single anchor with no height and a flat extent: nothing usable to draw.
        ("ZERO_NOTE", vec![(10, "5"), (20, "5"), (1, "Z1")]),
        // An application stub label next to real proxy strokes.
        (
            "STUB_NOTE",
            vec![(10, "0"), (20, "0"), (10, "40"), (20, "0"), (40, "2.5"), (1, "AcDbStubLabel")],
        ),
        // 20 units tall inside an 8 unit tall proxy: drawn capped to a quarter of the
        // extent, while inspect and scene IR keep the stream height.
        (
            "REAL_NOTE",
            vec![(10, "0"), (20, "100"), (10, "40"), (20, "108"), (40, "20"), (1, r"{\C1;W1}")],
        ),
    ] {
        let mut obj = acadrust::entities::UnknownEntity::new(class);
        obj.raw_dxf_codes = Some(codes.into_iter().map(|(c, v)| (c, v.to_string())).collect());
        let h = doc.add_entity(EntityType::Unknown(Box::new(obj))).unwrap();
        if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
            ms.entity_handles.retain(|&eh| eh != h);
        }
        blk.entity_handles.push(h);
    }
    doc.block_records.add(blk).unwrap();
    let mut ins = Insert::new("PROXY_BLK", Vector3::new(1000.0, 0.0, 0.0));
    ins.rotation = FRAC_PI_2;
    doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
    let near = |a: f64, b: f64| (a - b).abs() < 1e-6;

    let rich = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
        .expect("rich_ir build");
    let labels: Vec<_> = rich
        .primitives
        .iter()
        .filter_map(|p| match p {
            crate::rich_ir::RichPrimitive::PositionedText(t) if t.is_label => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(labels.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["W1"]);
    let label = labels[0];
    assert!(near(label.anchor_world[0], 900.0) && near(label.anchor_world[1], 0.0), "{label:?}");
    assert!(near(label.height_world, 2.0), "{label:?}");
    assert!(near(label.rotation_rad, FRAC_PI_2), "{label:?}");

    let insp = crate::inspect_doc_rs("", &doc, crate::ProbeInfo::default(), "Model", false)
        .expect("inspect_doc_rs");
    let texts: Vec<_> = insp
        .texts
        .iter()
        .filter(|t| ["Z1", "AcDbStubLabel", "W1"].contains(&t.text.as_str()))
        .collect();
    assert_eq!(texts.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["W1"]);
    let (x, y, h) = (texts[0].x, texts[0].y, texts[0].height);
    assert!(near(x, 900.0) && near(y, 0.0) && near(h, 20.0), "inspect W1 at ({x}, {y}) h={h}");
    assert_eq!(texts[0].etype, label.etype);

    let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let proxy_texts: Vec<_> = scene
        .entities
        .iter()
        .filter(|e| e.representation == Representation::ProxyText)
        .collect();
    assert_eq!(
        proxy_texts.iter().filter_map(|e| e.text.as_deref()).collect::<Vec<_>>(),
        ["W1"]
    );
    let row = proxy_texts[0];
    assert!(near(row.points[0][0], 900.0) && near(row.points[0][1], 0.0), "{row:?}");
    assert!(near(row.height, 20.0), "{row:?}");
    assert!(near(row.rotation_deg, 90.0), "{row:?}");
    assert_eq!(row.etype, label.etype);
    // The bbox follows the rotated baseline: the text runs up from the anchor.
    assert!(near(row.bbox[2], 900.0) && row.bbox[3] - row.bbox[1] >= 1.0, "{row:?}");
}

fn make_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("cadpeek_cross_{tag}_{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_dxf_with_xref(path: &Path, block_name: &str, xref_path: &str) {
    let mut doc = CadDocument::new();
    let mut br = BlockRecord::new(block_name);
    br.flags.is_xref = true;
    br.xref_path = xref_path.to_string();
    doc.block_records.add(br).unwrap();
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

fn write_closure(dir: &Path) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    DxfWriter::new(&CadDocument::new())
        .write_to_file(dir.join("child.dxf"))
        .unwrap();
    let host = dir.join("host.dxf");
    write_dxf_with_xref(&host, "Child", "child.dxf");
    host
}

fn tracked_deps(host_path: &Path, policy: &XrefSandboxPolicy) -> XrefDependencies {
    let (doc, _) = load_cad_doc(host_path).unwrap();
    let mut deps = XrefDependencies::default();
    resolve_xrefs_tracked(&doc, host_path, DEFAULT_XREF_MAX_DEPTH, policy, Some(&mut deps), None);
    deps
}

fn closure_identity(host: &Path) -> (String, String) {
    let host_path = crate::scene_ir::scene_host_path(host);
    let policy = current_xref_sandbox_policy(&host_path);
    let deps = tracked_deps(&host_path, &policy);
    let version = FileVersion::read(&host_path, None).unwrap();
    (
        deps.doc_id(version, &policy, &host_path),
        deps.legacy_v1_token(version, &policy),
    )
}

#[test]
fn prepared_layout_tracks_only_in_request_scope() {
    use crate::rich_ir::PreparedLayout;
    let dir = fs::canonicalize(make_temp_dir("prepared_layout")).unwrap();
    let host = write_closure(&dir);
    let host_str = host.to_string_lossy().into_owned();
    let (expected, _) = closure_identity(&host);
    assert!(expected.starts_with("v2:"), "{expected}");

    let stats = Arc::new(IdentityStats::default());
    let scope = enter_identity_stats(Some(stats.clone()));
    let (doc, _) = load_cad_doc(&host).unwrap();
    let prepared = PreparedLayout::prepare(&doc, &host, "Model", false, false).unwrap();
    drop(scope);
    assert_eq!(prepared.resolved_xrefs.len(), 1);
    assert_eq!(stats.get(IdentityCounter::ChildParses), 1);
    assert_eq!(stats.get(IdentityCounter::ChildHashes), 0);
    assert_eq!(stats.get(IdentityCounter::IdentityComputes), 0);

    let stats = Arc::new(IdentityStats::default());
    let scope = enter_identity_stats(Some(stats.clone()));
    let (resolved, recorded) = crate::doc_loader::with_request_snapshot(&host_str, || {
        let cached = crate::doc_loader::load_cad_doc_cached(&host_str).unwrap();
        let first =
            PreparedLayout::prepare(&cached.doc, Path::new(&host_str), "Model", false, false)
                .unwrap();
        assert_eq!(stats.get(IdentityCounter::IdentityComputes), 1);
        PreparedLayout::prepare(&cached.doc, Path::new(&host_str), "Model", false, false).unwrap();
        (first.resolved_xrefs.len(), crate::doc_loader::request_doc_id(&host_str))
    });
    drop(scope);
    assert_eq!(resolved, 1);
    assert_eq!(stats.get(IdentityCounter::IdentityComputes), 1);
    assert_eq!(recorded, Some(expected));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_decode_cad_text_for_font_rebar_vs_latin() {
    use crate::scene_ir::decode_cad_text_for_font;
    let rebar_raw = "\u{0082}12@200 \u{0084}25";
    assert_eq!(
        decode_cad_text_for_font(rebar_raw, "tssdeng.shx"),
        "Φ(Ⅰ)12@200 Φ(Ⅲ)25"
    );
    assert_eq!(
        decode_cad_text_for_font(rebar_raw, "C:\\Fonts\\SJQY.SHX"),
        "Φ(Ⅰ)12@200 Φ(Ⅲ)25"
    );
    // Raw C1 control chars on non-rebar fonts are stripped globally (zero C1 control chars)
    assert_eq!(decode_cad_text_for_font(rebar_raw, "arial.ttf"), "12@200 25");
    assert_eq!(decode_cad_text_for_font(rebar_raw, "romans.shx"), "12@200 25");
    // Windows-1252 %%nnn decoding on standard fonts
    assert_eq!(decode_cad_text_for_font("E%%13216 %%131 %%233", "arial.ttf"), "E„16 ƒ é");
    assert_eq!(decode_cad_text_for_font("%%c25%%p0.1", "arial.ttf"), "Ø25±0.1");
}

#[test]
fn test_cross_pipeline_paperspace_wipeout_over_viewport_isolation() {
    use acadrust::entities::{Viewport, Wipeout};

    let mut doc = CadDocument::new();
    doc.add_layout("Layout1").ok();
    for (text, y) in [("COVERED_IN_VP1", 70.0), ("VISIBLE_BELOW_WO", 20.0)] {
        let mut t = Text::default();
        t.value = text.to_string();
        t.insertion_point = Vector3::new(15.0, y, 0.0);
        t.height = 6.0;
        doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
    }
    // Lower-rank PaperSpace WIPEOUT drawn before the viewports must NOT hide later viewport text.
    let low_ring = vec![
        Vector2::new(10.0, 12.0),
        Vector2::new(95.0, 12.0),
        Vector2::new(95.0, 35.0),
        Vector2::new(10.0, 35.0),
    ];
    doc.add_entity_to_layout(
        EntityType::Wipeout(Box::new(Wipeout::polygonal(&low_ring, 0.0))),
        "Layout1",
    )
    .unwrap();

    // Two side-by-side PaperSpace viewports viewing the same model text.
    for (cx, vp_id) in [(50.0, 2), (250.0, 3)] {
        let mut vp = Viewport::new();
        vp.id = vp_id;
        vp.center = Vector3::new(cx, 50.0, 0.0);
        vp.width = 100.0;
        vp.height = 100.0;
        vp.view_center = Vector3::new(50.0, 50.0, 0.0);
        vp.view_height = 100.0;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1")
            .unwrap();
        if vp_id == 2 {
            // Draw a paper mask between the two projections, under the second one.
            let middle: Vec<_> = low_ring.iter().map(|p| Vector2::new(p.x + 200.0, p.y)).collect();
            doc.add_entity_to_layout(
                EntityType::Wipeout(Box::new(Wipeout::polygonal(&middle, 0.0))),
                "Layout1",
            )
            .unwrap();
        }
    }
    // Higher-rank PaperSpace WIPEOUT placed strictly over VP1's COVERED_IN_VP1 row.
    let hi_ring = vec![
        Vector2::new(10.0, 58.0),
        Vector2::new(95.0, 58.0),
        Vector2::new(95.0, 88.0),
        Vector2::new(10.0, 88.0),
    ];
    doc.add_entity_to_layout(
        EntityType::Wipeout(Box::new(Wipeout::polygonal(&hi_ring, 0.0))),
        "Layout1",
    )
    .unwrap();

    let scene = build_normalized_scene_with_opts(&doc, None, "Layout1", false, &[]).unwrap();
    assert_eq!(scene.occluded_entities_count, 1);
    let visible_in_space = |space_prefix: &str| {
        scene
            .entities
            .iter()
            .filter(|e| !e.occluded_by_wipeout && e.space == space_prefix)
            .filter_map(|e| e.text.as_deref())
            .collect::<Vec<_>>()
    };
    assert_eq!(visible_in_space("Layout1:VP2"), vec!["VISIBLE_BELOW_WO"]);
    let mut vp3 = visible_in_space("Layout1:VP3");
    vp3.sort();
    assert_eq!(vp3, vec!["COVERED_IN_VP1", "VISIBLE_BELOW_WO"]);

    // Labels and raster output must consume the same interleaved paint order.
    use crate::rich_ir::RichPrimitive;
    let rich = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Layout1", false, None)
        .expect("paper-space rich scene");
    let order: Vec<_> = rich
        .primitives
        .iter()
        .filter_map(|p| match p {
            RichPrimitive::WipeoutMask { .. } => Some("mask"),
            RichPrimitive::PositionedText(t) if t.text == "VISIBLE_BELOW_WO" => Some("text"),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["mask", "text", "mask", "text", "mask"]);
}

#[test]
fn test_cross_pipeline_modelspace_wipeout_over_xclip_labels_parity() {
    use acadrust::entities::Wipeout;

    let mut doc = CadDocument::new();
    let br_h = doc.allocate_handle();
    let mut blk = BlockRecord::new("XBLK");
    blk.handle = br_h;
    doc.block_records.add(blk).unwrap();
    for (txt, y) in [("IN_XCLIP_MASKED", 70.0), ("IN_XCLIP_VISIBLE", 20.0)] {
        let mut t = Text::default();
        t.common.owner_handle = br_h;
        t.value = txt.to_string();
        t.insertion_point = Vector3::new(15.0, y, 0.0);
        t.height = 6.0;
        doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
    }
    let ins = Insert::new("XBLK", Vector3::new(0.0, 0.0, 0.0));
    let ins_h = doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
    add_xclip_to_insert(
        &mut doc,
        ins_h,
        vec![Vector2::new(0.0, 0.0), Vector2::new(100.0, 100.0)],
        false,
    );
    let mask = vec![
        Vector2::new(10.0, 58.0),
        Vector2::new(95.0, 58.0),
        Vector2::new(95.0, 88.0),
        Vector2::new(10.0, 88.0),
    ];
    doc.add_entity(EntityType::Wipeout(Box::new(Wipeout::polygonal(&mask, 0.0))))
        .unwrap();

    let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let scene_texts: Vec<&str> = scene
        .entities
        .iter()
        .filter(|e| !e.occluded_by_wipeout)
        .filter_map(|e| e.text.as_deref())
        .collect();
    assert_eq!(scene_texts, vec!["IN_XCLIP_VISIBLE"]);

    let dir = make_temp_dir("wipeout_xclip_labels");
    let dxf = dir.join("case.dxf");
    let out_json = dir.join("labels.json");
    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();
    let outcome = crate::svg_labels::export_labels_json(&crate::svg_labels::SvgLabelOpts {
        path: &dxf.to_string_lossy(),
        out_json_path: &out_json.to_string_lossy(),
        layout: "Model",
        auto_rotate: false,
        bbox_override: Some((0.0, 0.0, 100.0, 100.0)),
        rendered_width: 800,
        rendered_height: 800,
        rendered_bbox: [0.0, 0.0, 100.0, 100.0],
        layers: None,
        font_path: None,
        shx_dir: None,
    })
    .expect("export_labels_json");
    assert_eq!(outcome.label_count, 1);
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&out_json).unwrap()).unwrap();
    let labels: Vec<&str> = parsed["labels"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["text"].as_str())
        .collect();
    assert_eq!(labels, vec!["IN_XCLIP_VISIBLE"]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_cross_pipeline_off_vs_frozen_insert_layer0_parity() {
    use acadrust::tables::Layer;

    let mut doc = CadDocument::new();
    let mut off_l = Layer::new("OFF_INS");
    off_l.flags.off = true;
    let mut frz_l = Layer::new("FRZ_INS");
    frz_l.flags.frozen = true;
    let vis_l = Layer::new("VIS_CHILD");
    doc.layers.add(off_l).unwrap();
    doc.layers.add(frz_l).unwrap();
    doc.layers.add(vis_l).unwrap();

    let br_h = doc.allocate_handle();
    let mut blk = BlockRecord::new("MIX_BLK");
    blk.handle = br_h;
    doc.block_records.add(blk).unwrap();
    for (layer, txt, y) in [("0", "INH_ZERO", 10.0), ("VIS_CHILD", "EXPLICIT_VIS", 30.0)] {
        let mut t = Text::default();
        t.common.owner_handle = br_h;
        t.common.layer = layer.to_string();
        t.value = txt.to_string();
        t.insertion_point = Vector3::new(0.0, y, 0.0);
        t.height = 5.0;
        doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
    }
    let mut ins_off = Insert::new("MIX_BLK", Vector3::new(0.0, 0.0, 0.0));
    ins_off.common.layer = "OFF_INS".to_string();
    doc.add_entity(EntityType::Insert(Box::new(ins_off))).unwrap();
    let mut ins_frz = Insert::new("MIX_BLK", Vector3::new(100.0, 0.0, 0.0));
    ins_frz.common.layer = "FRZ_INS".to_string();
    doc.add_entity(EntityType::Insert(Box::new(ins_frz))).unwrap();

    let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let scene_texts: Vec<&str> = scene
        .entities
        .iter()
        .filter_map(|e| e.text.as_deref())
        .collect();
    assert_eq!(scene_texts, vec!["EXPLICIT_VIS"]);

    let rich = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
        .expect("rich_ir build");
    let rich_canon = rich.to_canonical_scene();
    let rich_texts: Vec<&str> = rich_canon
        .entities
        .iter()
        .filter_map(|e| e.text.as_deref())
        .collect();
    assert_eq!(rich_texts, vec!["EXPLICIT_VIS"]);
}

#[test]
fn test_cross_pipeline_rotated_text_and_attmode_parity() {
    use acadrust::entities::{AttributeEntity, MText};

    let dir = make_temp_dir("rotated_attmode_parity");
    for (attmode, want_atts) in [
        (0i16, vec![]),
        (1i16, vec!["ATT_NORM"]),
        (2i16, vec!["ATT_INV", "ATT_NORM"]),
    ] {
        let mut doc = CadDocument::new();
        doc.header.attribute_visibility = attmode;

        let mut t = Text::default();
        t.value = "ROT_TEXT_45".to_string();
        t.insertion_point = Vector3::new(10.0, 20.0, 0.0);
        t.height = 5.0;
        t.rotation = std::f64::consts::FRAC_PI_4;
        doc.add_entity(EntityType::Text(Box::new(t))).unwrap();

        let mut m = MText::default();
        m.value = "ROT_MTEXT_30".to_string();
        m.insertion_point = Vector3::new(80.0, 30.0, 0.0);
        m.height = 5.0;
        m.rotation = std::f64::consts::FRAC_PI_6;
        doc.add_entity(EntityType::MText(Box::new(m))).unwrap();

        let br_h = doc.allocate_handle();
        let mut blk = BlockRecord::new("ATT_BLK");
        blk.handle = br_h;
        doc.block_records.add(blk).unwrap();
        let mut ins = Insert::new("ATT_BLK", Vector3::new(10.0, 100.0, 0.0));
        ins.common.layer = "TITLE_INS".to_string();
        for (tag, val, y, invisible) in [
            ("NORM", "ATT_NORM", 100.0, false),
            ("INV", "ATT_INV", 115.0, true),
        ] {
            let mut att = AttributeEntity::default();
            att.common.handle = doc.allocate_handle();
            att.common.layer = "0".to_string();
            att.tag = tag.to_string();
            att.value = val.to_string();
            att.height = 5.0;
            att.insertion_point = Vector3::new(10.0, y, 0.0);
            att.flags.invisible = invisible;
            ins.attributes.push(att);
        }
        doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

        let mut expected = vec!["ROT_MTEXT_30", "ROT_TEXT_45"];
        expected.extend(want_atts);
        expected.sort();

        let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let mut scene_texts: Vec<&str> = scene
            .entities
            .iter()
            .filter_map(|e| e.text.as_deref())
            .collect();
        scene_texts.sort();
        assert_eq!(scene_texts, expected, "scene_ir attmode={attmode}");
        if attmode > 0 {
            assert!(
                scene
                    .entities
                    .iter()
                    .filter(|e| e.text.as_deref().is_some_and(|t| t.starts_with("ATT_")))
                    .all(|e| e.layer == "TITLE_INS"),
                "Layer-0 ATTRIB must inherit non-0 parent INSERT layer TITLE_INS"
            );
        }

        let rich = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
            .expect("rich_ir build");
        let rich_canon = rich.to_canonical_scene();
        let mut rich_texts: Vec<&str> = rich_canon
            .entities
            .iter()
            .filter_map(|e| e.text.as_deref())
            .collect();
        rich_texts.sort();
        assert_eq!(rich_texts, expected, "rich_ir attmode={attmode}");

        for text in ["ROT_TEXT_45", "ROT_MTEXT_30"] {
            let norm_bb = scene
                .canonical_scene()
                .entities
                .iter()
                .find(|e| e.text.as_deref() == Some(text))
                .unwrap()
                .bbox;
            let prim = rich
                .primitives
                .iter()
                .find_map(|p| match p {
                    crate::rich_ir::RichPrimitive::PositionedText(d) if d.text == text => Some(d),
                    _ => None,
                })
                .unwrap();
            if text == "ROT_TEXT_45" {
                assert!((norm_bb[1] - 20.0).abs() < 1e-5, "ROT_TEXT_45 min_y: {norm_bb:?}");
                assert!((norm_bb[2] - norm_bb[0]) > 20.0, "ROT_TEXT_45 width: {norm_bb:?}");
                assert!((norm_bb[3] - norm_bb[1]) > 20.0, "ROT_TEXT_45 height: {norm_bb:?}");
                assert!((prim.anchor_world[0] - 10.0).abs() < 1e-5, "ROT_TEXT_45 anchor: {:?}", prim.anchor_world);
                assert!((prim.anchor_world[1] - 20.0).abs() < 1e-5, "ROT_TEXT_45 anchor: {:?}", prim.anchor_world);
                assert!((prim.rotation_rad.to_degrees() - 45.0).abs() < 1e-4, "ROT_TEXT_45 angle: {}", prim.rotation_rad);
            } else {
                let want_ax = 80.0 + 5.0 * 30.0_f64.to_radians().sin();
                let want_ay = 30.0 - 5.0 * 30.0_f64.to_radians().cos();
                assert!((norm_bb[0] - 80.0).abs() < 1e-5, "ROT_MTEXT_30 min_x: {norm_bb:?}");
                assert!((norm_bb[1] - want_ay).abs() < 1e-5, "ROT_MTEXT_30 min_y: {norm_bb:?}");
                assert!((norm_bb[3] - norm_bb[1]) > 20.0, "ROT_MTEXT_30 height: {norm_bb:?}");
                assert!((prim.anchor_world[0] - want_ax).abs() < 1e-5, "ROT_MTEXT_30 anchor: {:?}", prim.anchor_world);
                assert!((prim.anchor_world[1] - want_ay).abs() < 1e-5, "ROT_MTEXT_30 anchor: {:?}", prim.anchor_world);
                assert!((prim.rotation_rad.to_degrees() - 30.0).abs() < 1e-4, "ROT_MTEXT_30 angle: {}", prim.rotation_rad);
            }
        }

        let dxf = dir.join(format!("attmode_{attmode}.dxf"));
        let out_json = dir.join(format!("labels_{attmode}.json"));
        DxfWriter::new(&doc).write_to_file(&dxf).unwrap();
        let dxf_str = dxf.to_string_lossy();
        let cached = crate::doc_loader::load_cad_doc_for_layout_cached(&dxf_str, "Model").unwrap();
        let (insp, _) = crate::inspect_for_output(
            &dxf_str, &cached, "Model", false, false, None, false,
        )
        .unwrap();
        let mut insp_texts: Vec<&str> = insp.texts.iter().map(|it| it.text.as_str()).collect();
        insp_texts.sort();
        assert_eq!(insp_texts, expected, "inspect attmode={attmode}");

        crate::svg_labels::export_labels_json(&crate::svg_labels::SvgLabelOpts {
            path: &dxf_str,
            out_json_path: &out_json.to_string_lossy(),
            layout: "Model",
            auto_rotate: false,
            bbox_override: Some((0.0, 0.0, 200.0, 200.0)),
            rendered_width: 800,
            rendered_height: 800,
            rendered_bbox: [0.0, 0.0, 200.0, 200.0],
            layers: None,
            font_path: None,
            shx_dir: None,
        })
        .expect("export_labels_json");
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&out_json).unwrap()).unwrap();
        let mut labels: Vec<&str> = parsed["labels"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["text"].as_str())
            .collect();
        labels.sort();
        assert_eq!(labels, expected, "svg_labels attmode={attmode}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_cross_pipeline_nonuniform_scaled_xclip_parity() {
    let mut doc = CadDocument::new();
    let br_h = doc.allocate_handle();
    let mut blk = BlockRecord::new("NONUNIF_BLK");
    blk.handle = br_h;
    doc.block_records.add(blk).unwrap();

    // Local x=10 maps to world x=20 (inside [0, 50]); local x=40 maps to world x=80 (outside).
    // Local y=20 maps to world y=10 (inside [0, 20]); local y=60 maps to world y=30 (outside).
    for (txt, lx, ly) in [
        ("NU_KEEP", 10.0, 20.0),
        ("NU_CLIP_X", 40.0, 20.0),
        ("NU_CLIP_Y", 10.0, 60.0),
    ] {
        let mut t = Text::default();
        t.common.owner_handle = br_h;
        t.common.layer = "0".to_string();
        t.value = txt.to_string();
        t.insertion_point = Vector3::new(lx, ly, 0.0);
        t.height = 4.0;
        doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
    }
    let mut l_in = Line::from_coords(5.0, 10.0, 0.0, 15.0, 10.0, 0.0);
    l_in.common.owner_handle = br_h;
    l_in.common.layer = "0".to_string();
    let mut l_out = Line::from_coords(35.0, 10.0, 0.0, 45.0, 10.0, 0.0);
    l_out.common.owner_handle = br_h;
    l_out.common.layer = "0".to_string();
    doc.add_entity(EntityType::Line(l_in)).unwrap();
    doc.add_entity(EntityType::Line(l_out)).unwrap();

    let mut ins = Insert::new("NONUNIF_BLK", Vector3::new(0.0, 0.0, 0.0));
    ins.common.layer = "SCALED".to_string();
    ins.set_x_scale(2.0);
    ins.set_y_scale(0.5);
    let ins_h = doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
    // Local clip [0, 25] x [0, 40] -> world [0, 50] x [0, 20].
    add_xclip_to_insert(
        &mut doc,
        ins_h,
        vec![Vector2::new(0.0, 0.0), Vector2::new(25.0, 40.0)],
        false,
    );

    let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let scene_texts: Vec<&str> = scene
        .entities
        .iter()
        .filter_map(|e| e.text.as_deref())
        .collect();
    assert_eq!(scene_texts, vec!["NU_KEEP"]);
    assert_eq!(
        scene.entities.iter().filter(|e| e.etype == "LINE").count(),
        1
    );

    let rich = crate::rich_ir::build_rich_scene_ir(&doc, Path::new(""), "Model", false, None)
        .expect("rich_ir build");
    assert_eq!(rich.clips.len(), 1, "rich_ir must emit the non-uniformly scaled XCLIP");
    assert!(!rich.clips[0].inverted);
    let mut cmin = [f64::INFINITY; 2];
    let mut cmax = [f64::NEG_INFINITY; 2];
    for p in &rich.clips[0].polygon_world {
        cmin[0] = cmin[0].min(p[0]);
        cmin[1] = cmin[1].min(p[1]);
        cmax[0] = cmax[0].max(p[0]);
        cmax[1] = cmax[1].max(p[1]);
    }
    for (got, want) in [cmin[0], cmin[1], cmax[0], cmax[1]]
        .into_iter()
        .zip([0.0, 0.0, 50.0, 20.0])
    {
        assert!((got - want).abs() < 1e-6, "scaled clip bounds mismatch: {cmin:?}..{cmax:?}");
    }
    let rich_canon = rich.to_canonical_scene();
    // RichSceneIR carries unclipped primitives tagged with `clip_id` (1-based into `clip_regions`);
    // downstream consumers (`svg_labels`, `render`) clip against the exact world-space region above.
    assert_eq!(rich_canon.entities.len(), 5, "all 3 texts + 2 lines must be emitted");
    assert!(
        rich_canon.entities.iter().all(|e| e.clip_id == 1),
        "all children must reference clip_regions[0] (clip_id=1)"
    );

    let dir = make_temp_dir("nonuniform_xclip_labels");
    let dxf = dir.join("case.dxf");
    let out_json = dir.join("labels.json");
    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();
    crate::svg_labels::export_labels_json(&crate::svg_labels::SvgLabelOpts {
        path: &dxf.to_string_lossy(),
        out_json_path: &out_json.to_string_lossy(),
        layout: "Model",
        auto_rotate: false,
        bbox_override: Some((0.0, 0.0, 120.0, 60.0)),
        rendered_width: 800,
        rendered_height: 400,
        rendered_bbox: [0.0, 0.0, 120.0, 60.0],
        layers: None,
        font_path: None,
        shx_dir: None,
    })
    .expect("export_labels_json");
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&out_json).unwrap()).unwrap();
    let labels: Vec<&str> = parsed["labels"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["text"].as_str())
        .collect();
    assert_eq!(labels, vec!["NU_KEEP"]);
    let _ = fs::remove_dir_all(&dir);
}
