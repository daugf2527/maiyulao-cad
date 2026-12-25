#![cfg(feature = "cli")]
//! Unified writeback transaction gate regression & adversarial tests (Wave 1 PR-3A: B5/B6/B11/B12).

use _rust_core::batch_frames::export_frames_unified_with_cad_rs;
use _rust_core::drawing;
use _rust_core::health_annotate::{
    annotate_review_dxf_rs, annotate_review_dxf_with_strict_opts, sanitize_doc_for_dwg_write,
    ReviewAnnotation,
};
use _rust_core::load_cad_doc;
use _rust_core::pdf_export::export_pdf_impl;
use acadrust::entities::{
    AttributeEntity, BoundaryPath, Hatch, Insert, Leader, UnknownEntity,
};
use acadrust::objects::{Group, ObjectType, SortEntitiesTable, XRecord, XRecordEntry};
use acadrust::tables::{AppId, BlockRecord};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{
    CadDocument, DwgWriter, DxfVersion, DxfWriter, EntityType, Handle, Line, LwPolyline, Text,
    Vector2, Vector3,
};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

pub mod support;
use support::hermetic_cmd;

#[cfg(unix)]
fn expected_umask_mode() -> u32 {
    #[cfg(target_os = "linux")]
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Umask:") {
                if let Ok(mask) = u32::from_str_radix(rest.trim(), 8) {
                    return 0o666 & !(mask & 0o777);
                }
            }
        }
    }
    0o666 & !0o022
}

#[cfg(unix)]
#[test]
fn create_and_edit_follow_process_umask_not_0600() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let expected_mode = expected_umask_mode();

    for ext in ["dxf", "dwg"] {
        let created = dir.path().join(format!("created.{ext}"));
        let edited = dir.path().join(format!("edited.{ext}"));

        let create_spec = json!({
            "units": "mm",
            "entities": [
                {"type": "line", "from": [0.0, 0.0], "to": [100.0, 0.0]}
            ]
        });
        let c_res = drawing::create(&create_spec, created.to_str().expect("utf8"))
            .unwrap_or_else(|e| panic!("create {ext} failed: {e}"));
        let created_mode = fs::symlink_metadata(&created)
            .expect("created metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            created_mode, expected_mode,
            "drawing::create ({ext}) must honor process umask ({expected_mode:#o}), got {created_mode:#o}"
        );

        let snap = c_res["snapshot_version"]
            .as_str()
            .expect("snapshot_version");
        let edit_spec = json!({
            "snapshot_version": snap,
            "operations": [
                {"op": "add", "type": "line", "from": [0.0, 50.0], "to": [100.0, 50.0]}
            ]
        });
        drawing::edit(
            created.to_str().expect("utf8"),
            &edit_spec,
            edited.to_str().expect("utf8"),
        )
        .unwrap_or_else(|e| panic!("edit {ext} failed: {e}"));
        let edited_mode = fs::symlink_metadata(&edited)
            .expect("edited metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            edited_mode, expected_mode,
            "drawing::edit ({ext}) must honor process umask ({expected_mode:#o}), got {edited_mode:#o}"
        );
    }
}

#[cfg(unix)]
#[test]
fn annotate_replace_does_not_follow_symlink_target_permissions_or_contents() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src.dxf");
    let sentinel = dir.path().join("sentinel.txt");
    let out_link = dir.path().join("out_symlink.dxf");

    let mut doc = CadDocument::with_version(DxfVersion::AC1027);
    doc.add_entity(EntityType::Line(Line::from_coords(
        0.0, 0.0, 0.0, 100.0, 0.0, 0.0,
    )))
    .expect("add line");
    DxfWriter::new(&doc).write_to_file(&src).expect("write src");

    // Sentinel has restrictive 0o600 mode (distinct from normal umask mode) and secret content.
    fs::write(&sentinel, b"SENTINEL_UNMODIFIED").expect("write sentinel");
    fs::set_permissions(&sentinel, fs::Permissions::from_mode(0o600)).expect("chmod sentinel");
    std::os::unix::fs::symlink(&sentinel, &out_link).expect("create symlink");

    let notes = [ReviewAnnotation {
        x: 50.0,
        y: 10.0,
        message: "SYMLINK_SAFE".to_string(),
        radius: Some(5.0),
        severity: Some("info".to_string()),
    }];
    annotate_review_dxf_rs(
        src.to_str().expect("utf8"),
        out_link.to_str().expect("utf8"),
        &notes,
        false,
        None,
    )
    .expect("annotate replacing symlink must succeed");

    // 1. Sentinel file contents and permissions must remain completely untouched.
    assert_eq!(fs::read(&sentinel).expect("read sentinel"), b"SENTINEL_UNMODIFIED");
    let sentinel_mode = fs::symlink_metadata(&sentinel)
        .expect("sentinel meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sentinel_mode, 0o600);

    // 2. Output path is now a regular file (not a symlink) with umask-derived mode (not 0o777
    //    from symlink lstat and not 0o600 copied by following the symlink to sentinel).
    let out_meta = fs::symlink_metadata(&out_link).expect("out meta");
    assert!(out_meta.file_type().is_file(), "output must be a regular file");
    assert!(!out_meta.file_type().is_symlink(), "symlink must be atomically replaced");
    let expected_mode = expected_umask_mode();
    let out_mode = out_meta.permissions().mode() & 0o777;
    assert_eq!(
        out_mode, expected_mode,
        "output mode {out_mode:#o} must use process umask ({expected_mode:#o}), not symlink/target mode"
    );
}

#[test]
fn sanitize_doc_for_dwg_write_purges_all_dangling_handle_holders() {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let mut app = AppId::new("TEST_LINK");
    app.handle = doc.allocate_handle();
    doc.app_ids.add(app).expect("add appid");

    let mut blk = BlockRecord::new("SYM_BLK");
    blk.handle = doc.allocate_handle();
    doc.block_records.add(blk).expect("add block");

    let live_line_h = doc
        .add_entity(EntityType::Line(Line::from_coords(
            0.0, 0.0, 0.0, 100.0, 0.0, 0.0,
        )))
        .expect("add live line");
    let bad_ent_h = doc
        .add_entity(EntityType::Unknown(UnknownEntity::new("UNENCODABLE_CUSTOM")))
        .expect("add bad entity");

    let root_dict_h = doc.header.named_objects_dict_handle;
    let bad_obj_h = doc.allocate_handle();
    doc.objects.insert(
        bad_obj_h,
        ObjectType::Unknown {
            type_name: "UNENCODABLE_OBJ".to_string(),
            handle: bad_obj_h,
            owner: root_dict_h,
            raw_dxf_codes: None,
            raw_dwg_data: None,
            raw_dwg_handle_bits: 0,
            raw_dwg_version: None,
        },
    );
    if let Some(ObjectType::Dictionary(dict)) = doc.objects.get_mut(&root_dict_h) {
        dict.add_entry("BAD_OBJ_KEY", bad_obj_h);
        dict.add_entry("BAD_ENT_KEY", bad_ent_h);
    }

    // 1. SortEntitiesTable referencing both live_line_h and bad_ent_h
    let ms_h = doc
        .block_records
        .get("*Model_Space")
        .expect("model space")
        .handle;
    let sort_h = doc.allocate_handle();
    let mut sort_tbl = SortEntitiesTable::for_block(ms_h);
    sort_tbl.handle = sort_h;
    sort_tbl.owner_handle = root_dict_h;
    sort_tbl.add_entry(live_line_h, Handle::new(0x10));
    sort_tbl.add_entry(bad_ent_h, Handle::new(0x20));
    doc.objects
        .insert(sort_h, ObjectType::SortEntitiesTable(sort_tbl));

    // 2. Group referencing both live_line_h and bad_ent_h
    let grp_h = doc.allocate_handle();
    let mut grp = Group::new("GRP_CLEAN");
    grp.handle = grp_h;
    grp.owner = root_dict_h;
    grp.add_entity(live_line_h);
    grp.add_entity(bad_ent_h);
    doc.objects.insert(grp_h, ObjectType::Group(grp));

    // 3. XRecord referencing bad_ent_h, bad_obj_h, plus live entries and reactors
    let xrec_h = doc.allocate_handle();
    let mut xrec = XRecord::new();
    xrec.handle = xrec_h;
    xrec.owner = root_dict_h;
    xrec.add_string(300, "KEEP_ME");
    xrec.add_handle(330, bad_ent_h);
    xrec.add_handle(340, bad_obj_h);
    xrec.add_handle(330, live_line_h);
    xrec.reactors.push(bad_obj_h);
    xrec.xdictionary_handle = Some(bad_obj_h);
    doc.objects.insert(xrec_h, ObjectType::XRecord(xrec));

    // 4. Hatch with associative boundary_handles: one with [bad_ent_h] only, one with [live, bad]
    let mut hatch_only_bad = Hatch::new();
    hatch_only_bad.is_associative = true;
    let mut path_bad = BoundaryPath::new();
    path_bad.boundary_handles.push(bad_ent_h);
    hatch_only_bad.paths.push(path_bad);
    let hatch_only_bad_h = doc
        .add_entity(EntityType::Hatch(Box::new(hatch_only_bad)))
        .expect("add hatch_only_bad");

    let mut hatch_mixed = Hatch::new();
    hatch_mixed.is_associative = true;
    let mut path_mix = BoundaryPath::new();
    path_mix.boundary_handles.push(live_line_h);
    path_mix.boundary_handles.push(bad_ent_h);
    hatch_mixed.paths.push(path_mix);
    let hatch_mixed_h = doc
        .add_entity(EntityType::Hatch(Box::new(hatch_mixed)))
        .expect("add hatch_mixed");

    // 5. Leader whose annotation_handle points to bad_ent_h
    let mut leader = Leader::from_vertices(vec![
        Vector3::new(0.0, 0.0, 0.0),
        Vector3::new(10.0, 10.0, 0.0),
    ]);
    leader.annotation_handle = bad_ent_h;
    let leader_h = doc
        .add_entity(EntityType::Leader(leader))
        .expect("add leader");

    // 6. Live entity with reactors, xdictionary_handle, and XDATA 1005 handles
    let mut carrier = Line::from_coords(0.0, 20.0, 0.0, 50.0, 20.0, 0.0);
    carrier.common.reactors.push(bad_obj_h);
    carrier.common.reactors.push(xrec_h);
    carrier.common.xdictionary_handle = Some(bad_obj_h);
    let mut xd = ExtendedDataRecord::new("TEST_LINK");
    xd.add_value(XDataValue::Integer16(7));
    xd.add_value(XDataValue::Handle(bad_ent_h));
    xd.add_value(XDataValue::Handle(live_line_h));
    xd.add_value(XDataValue::Handle(bad_obj_h));
    carrier.common.extended_data.add_record(xd);
    let carrier_h = doc
        .add_entity(EntityType::Line(carrier))
        .expect("add carrier");

    // 7. Insert with inline ATTRIB carrying reactors + XDATA 1005 pointing to doomed handles
    let mut ins = Insert::new("SYM_BLK", Vector3::new(10.0, 30.0, 0.0));
    let mut attr = AttributeEntity::new("TAG".to_string(), "V1".to_string());
    attr.common.handle = doc.allocate_handle();
    attr.common.reactors.push(bad_obj_h);
    let mut attr_xd = ExtendedDataRecord::new("TEST_LINK");
    attr_xd.add_value(XDataValue::Handle(bad_ent_h));
    attr_xd.add_value(XDataValue::Handle(live_line_h));
    attr.common.extended_data.add_record(attr_xd);
    ins.attributes.push(attr);
    let ins_h = doc.add_entity(EntityType::Insert(ins)).expect("add insert");

    // 8. doc.object_xdata on both a live object and the doomed object
    let mut obj_xd = ExtendedDataRecord::new("TEST_LINK");
    obj_xd.add_value(XDataValue::Handle(bad_obj_h));
    obj_xd.add_value(XDataValue::Handle(live_line_h));
    doc.set_object_xdata_record(xrec_h, obj_xd.clone());
    doc.set_object_xdata_record(bad_obj_h, obj_xd);

    let (omitted, warnings) = sanitize_doc_for_dwg_write(&mut doc);
    assert_eq!(omitted, 2, "expected 2 omitted records, warnings={warnings:?}");
    assert!(doc.get_entity(bad_ent_h).is_none());
    assert!(!doc.objects.contains_key(&bad_obj_h));

    // Verify zero dangling references across every structure:
    assert!(doc
        .block_records
        .iter()
        .all(|br| !br.entity_handles.contains(&bad_ent_h)));

    if let Some(ObjectType::Dictionary(dict)) = doc.objects.get(&root_dict_h) {
        assert!(!dict.contains_key("BAD_OBJ_KEY"));
        assert!(!dict.contains_key("BAD_ENT_KEY"));
    } else {
        panic!("root dictionary missing");
    }

    if let Some(ObjectType::SortEntitiesTable(tbl)) = doc.objects.get(&sort_h) {
        assert!(!tbl.contains(bad_ent_h), "SortEntitiesTable still has bad_ent_h");
        assert!(tbl.contains(live_line_h), "SortEntitiesTable must keep live_line_h");
    } else {
        panic!("SortEntitiesTable missing");
    }

    if let Some(ObjectType::Group(g)) = doc.objects.get(&grp_h) {
        assert_eq!(g.entities, vec![live_line_h]);
    } else {
        panic!("Group missing");
    }

    if let Some(ObjectType::XRecord(r)) = doc.objects.get(&xrec_h) {
        assert!(
            r.entries.iter().all(|e| {
                e.value.as_handle() != Some(bad_ent_h) && e.value.as_handle() != Some(bad_obj_h)
            }),
            "XRecord entries still contain doomed handle: {:?}",
            r.entries
        );
        assert!(r.entries.iter().any(|e| e == &XRecordEntry::string(300, "KEEP_ME")));
        assert!(r.entries.iter().any(|e| e.value.as_handle() == Some(live_line_h)));
        assert!(r
            .object_references
            .iter()
            .all(|rf| rf.handle != bad_ent_h && rf.handle != bad_obj_h));
        assert!(!r.reactors.contains(&bad_obj_h));
        assert!(r.xdictionary_handle.is_none());
    } else {
        panic!("XRecord missing");
    }

    match doc.get_entity(hatch_only_bad_h).expect("hatch_only_bad") {
        EntityType::Hatch(h) => {
            assert!(h.paths[0].boundary_handles.is_empty());
            assert!(!h.is_associative);
        }
        _ => panic!("expected Hatch"),
    }
    match doc.get_entity(hatch_mixed_h).expect("hatch_mixed") {
        EntityType::Hatch(h) => {
            assert_eq!(h.paths[0].boundary_handles, vec![live_line_h]);
            assert!(h.is_associative);
        }
        _ => panic!("expected Hatch"),
    }
    match doc.get_entity(leader_h).expect("leader") {
        EntityType::Leader(l) => assert_eq!(l.annotation_handle, Handle::NULL),
        _ => panic!("expected Leader"),
    }

    let carrier_after = doc.get_entity(carrier_h).expect("carrier");
    assert_eq!(carrier_after.common().reactors, vec![xrec_h]);
    assert!(carrier_after.common().xdictionary_handle.is_none());
    let xd_after = carrier_after
        .common()
        .extended_data
        .get_record("TEST_LINK")
        .expect("carrier xdata");
    assert_eq!(
        xd_after.values,
        vec![
            XDataValue::Integer16(7),
            XDataValue::Handle(Handle::NULL),
            XDataValue::Handle(live_line_h),
            XDataValue::Handle(Handle::NULL),
        ]
    );

    if let EntityType::Insert(ins_after) = doc.get_entity(ins_h).expect("insert") {
        let attr_after = &ins_after.attributes[0];
        assert!(attr_after.common.reactors.is_empty());
        let axd = attr_after
            .common
            .extended_data
            .get_record("TEST_LINK")
            .expect("attrib xdata");
        assert_eq!(
            axd.values,
            vec![
                XDataValue::Handle(Handle::NULL),
                XDataValue::Handle(live_line_h),
            ]
        );
    } else {
        panic!("expected Insert");
    }

    assert!(!doc.object_xdata.contains_key(&bad_obj_h));
    let obj_xd_after = doc
        .object_xdata
        .get(&xrec_h)
        .and_then(|d| d.get_record("TEST_LINK"))
        .expect("xrec object_xdata");
    assert_eq!(
        obj_xd_after.values,
        vec![
            XDataValue::Handle(Handle::NULL),
            XDataValue::Handle(live_line_h),
        ]
    );

    // Must write cleanly to DWG and reload with zero probe errors.
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("sanitized_all.dwg");
    DwgWriter::write_to_file(&out, &doc).expect("write sanitized dwg");
    let (_reloaded, probe) = load_cad_doc(&out).expect("reload sanitized dwg");
    assert_eq!(probe.recovered_errors, 0);
    assert_eq!(probe.skipped_records, 0);
    assert_eq!(probe.invalid_entities, 0);
}

#[test]
fn drawing_edit_rechecks_encoding_when_adding_non_ascii_to_legacy_dxf() {
    let dir = tempfile::tempdir().expect("tempdir");
    let legacy_dxf = dir.path().join("legacy_ac1018.dxf");
    let out_dxf = dir.path().join("edited_ac1018.dxf");

    let mut doc = CadDocument::with_version(DxfVersion::AC1018);
    doc.add_entity(EntityType::Line(Line::from_coords(
        0.0, 0.0, 0.0, 100.0, 0.0, 0.0,
    )))
    .expect("add line");
    DxfWriter::new(&doc)
        .write_to_file(&legacy_dxf)
        .expect("write legacy dxf");

    let q_out = hermetic_cmd()
        .args([
            "query",
            legacy_dxf.to_str().expect("utf8"),
            "--instances",
            "--json",
        ])
        .output()
        .expect("run query");
    assert!(
        q_out.status.success(),
        "query failed: {}",
        String::from_utf8_lossy(&q_out.stderr)
    );
    let q_json: Value = serde_json::from_slice(&q_out.stdout).expect("parse query json");
    let snap = q_json["doc_id"]
        .as_str()
        .or_else(|| q_json["snapshot_version"].as_str())
        .expect("doc_id / snapshot_version");

    let edit_spec = json!({
        "snapshot_version": snap,
        "operations": [
            {
                "op": "add",
                "type": "text",
                "value": "消防通道复核",
                "at": [10.0, 10.0],
                "height": 5.0
            }
        ]
    });
    let err = drawing::edit(
        legacy_dxf.to_str().expect("utf8"),
        &edit_spec,
        out_dxf.to_str().expect("utf8"),
    )
    .expect_err("adding non-ASCII text to AC1018 DXF must be refused by post-edit check_encoding");
    assert!(
        err.contains("LOSSY_WRITE_REFUSED"),
        "expected LOSSY_WRITE_REFUSED, got: {err}"
    );
    assert!(
        !out_dxf.exists(),
        "refused edit must not publish output file"
    );
}

#[test]
fn drawing_edit_native_ac1018_dwg_reaches_reactor_and_readback_gates() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/sample_AC1018.dwg");
    assert!(
        sample.is_file(),
        "public fixture missing: {}",
        sample.display()
    );

    let q_out = hermetic_cmd()
        .args([
            "query",
            sample.to_str().expect("utf8"),
            "--layout",
            "Model",
            "--instances",
            "--limit",
            "10000",
            "--json",
        ])
        .output()
        .expect("run query instances");
    assert!(
        q_out.status.success(),
        "query failed: {}",
        String::from_utf8_lossy(&q_out.stderr)
    );
    let q_json: Value = serde_json::from_slice(&q_out.stdout).expect("parse query json");
    let snap = q_json["snapshot_version"]
        .as_str()
        .or_else(|| q_json["doc_id"].as_str())
        .expect("snapshot_version");

    // 1. Moving handle 372 must reach the associative reactor blocker, not a false non-ASCII refusal.
    let out_reactor = dir.path().join("reactor.dwg");
    let reactor_spec = json!({
        "snapshot_version": snap,
        "operations": [
            {"op": "move", "handle_hex": "372", "etype": "LWPOLYLINE", "delta": [1.0, 0.0]}
        ]
    });
    let err_reactor = drawing::edit(
        sample.to_str().expect("utf8"),
        &reactor_spec,
        out_reactor.to_str().expect("utf8"),
    )
    .expect_err("moving 372 must be refused by protected reactor gate");
    assert!(
        err_reactor.contains("protected reactor") && err_reactor.contains("HATCH") && err_reactor.contains("372"),
        "expected protected reactor (HATCH) on 372, got: {err_reactor}"
    );
    assert!(!out_reactor.exists());

    // 2. Moving my_block_v2 on sample_AC1018.dwg now passes lossless readback conservation
    //    (upstream acadrust #1590/#1591 fixed pre-R2018 attribute writeback).
    let collect_insert_attribs = |doc: &CadDocument| -> Vec<(u64, u64, String, String)> {
        let mut rows = Vec::new();
        for entity in doc.entities() {
            if let EntityType::Insert(ins) = entity {
                for attr in &ins.attributes {
                    rows.push((
                        ins.common.handle.value(),
                        attr.common.handle.value(),
                        attr.tag.clone(),
                        attr.value.clone(),
                    ));
                }
            }
        }
        rows.sort();
        rows
    };
    let (src_doc, _) = load_cad_doc(&sample).expect("load sample_AC1018");
    let before_attribs = collect_insert_attribs(&src_doc);
    assert!(
        !before_attribs.is_empty(),
        "sample_AC1018.dwg must contain real ATTRIB entities before edit"
    );

    let instances = q_json["instances"].as_array().expect("instances array");
    let selected = instances
        .iter()
        .find(|i| {
            i["raw_block_name"].as_str() == Some("my_block_v2")
                && i["insert_handle_path"]
                    .as_array()
                    .is_some_and(|p| p.len() == 1)
                && i["is_dynamic_block"].as_bool() == Some(false)
                && i["attribs"].as_object().is_none_or(|a| a.is_empty())
                && i["source_document_id"].as_u64() == Some(0)
        })
        .expect("my_block_v2 instance");
    let handle_hex = selected["handle_hex"].as_str().expect("handle_hex");
    let before_x = selected["x"].as_f64().expect("selected x");
    let before_y = selected["y"].as_f64().expect("selected y");
    let out_attr = dir.path().join("attr_lossless.dwg");
    let attr_spec = json!({
        "snapshot_version": snap,
        "operations": [
            {"op": "move_insert", "handle_hex": handle_hex, "block": "my_block_v2", "delta": [1.0, 0.0]}
        ]
    });
    let edit_ok = drawing::edit(
        sample.to_str().expect("utf8"),
        &attr_spec,
        out_attr.to_str().expect("utf8"),
    )
    .expect("moving my_block_v2 on sample_AC1018.dwg should now succeed losslessly");
    assert_eq!(
        edit_ok["readback_verified"].as_bool(),
        Some(true),
        "expected readback_verified=true, got: {edit_ok}"
    );
    assert!(out_attr.is_file());

    let (after_doc, _) = load_cad_doc(&out_attr).expect("reload edited AC1018");
    let after_attribs = collect_insert_attribs(&after_doc);
    assert_eq!(
        after_attribs, before_attribs,
        "all ATTRIB entities in sample_AC1018.dwg must be preserved losslessly across DWG writeback"
    );
    let moved_handle = u64::from_str_radix(handle_hex, 16).expect("hex handle");
    let moved_ins = after_doc
        .entities()
        .find_map(|e| match e {
            EntityType::Insert(ins) if ins.common.handle.value() == moved_handle => Some(ins),
            _ => None,
        })
        .expect("moved my_block_v2 insert in saved DWG");
    assert!((moved_ins.insert_point.x - (before_x + 1.0)).abs() < 1e-8);
    assert!((moved_ins.insert_point.y - before_y).abs() < 1e-8);
}

#[test]
fn annotate_native_ac1015_preserves_legacy_style_targets() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Formerly dropped eight objects, including the target of the native leaders.
    let sample_ac1015 = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/sample_AC1015.dwg");
    let out_ac1015 = dir.path().join("ac1015_checked.dwg");
    let notes = vec![ReviewAnnotation {
        x: 0.0,
        y: 0.0,
        message: "GATE".to_string(),
        radius: Some(4.0),
        severity: None,
    }];
    let outcome = annotate_review_dxf_with_strict_opts(
        sample_ac1015.to_str().expect("utf8"),
        out_ac1015.to_str().expect("utf8"),
        &notes,
        false,
        None,
        "Model",
        false,
        false,
        false,
    )
    .expect("preserve native AC1015 styles");
    assert!(!outcome.degraded);
    assert_eq!(outcome.annotations_added, 1);
    let (before, _) = load_cad_doc(&sample_ac1015).unwrap();
    let (after, _) = load_cad_doc(&out_ac1015).unwrap();
    assert_eq!(before.version, after.version);
    assert!(before.objects.keys().all(|h| after.objects.contains_key(h)));
    let mut leaders = 0;
    for e in before.entities() {
        if let EntityType::MultiLeader(m) = e {
            let h = m.style_handle.expect("source style");
            assert!(matches!(after.get_entity(m.common.handle),
                Some(EntityType::MultiLeader(n)) if n.style_handle == Some(h)));
            assert!(matches!(after.objects.get(&h), Some(ObjectType::MultiLeaderStyle(_))));
            assert_eq!(before.objects.get(&h), after.objects.get(&h));
            leaders += 1;
        }
    }
    assert_eq!(leaders, 15);
}

#[test]
fn batch_frames_prunes_ghost_unknown_entities_and_uses_checked_writeback() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src_dxf = dir.path().join("two_sheets_with_ghosts.dxf");
    let out_dwg_dir = dir.path().join("split_dwg");
    let out_dxf_dir = dir.path().join("split_dxf");

    let mut doc = CadDocument::with_version(DxfVersion::AC1027);

    // Sheet 1: [0..841] x [0..594]
    let mut f1 = LwPolyline::new();
    f1.close();
    for (x, y) in [(0.0, 0.0), (841.0, 0.0), (841.0, 594.0), (0.0, 594.0)] {
        f1.add_point(Vector2::new(x, y));
    }
    doc.add_entity(EntityType::LwPolyline(f1)).expect("f1");
    for (txt, x, y) in [
        ("SHEET-A1-01", 400.0, 300.0),
        ("PLAN LEVEL 1", 400.0, 260.0),
        ("SCALE 1:100", 650.0, 60.0),
    ] {
        doc.add_entity(EntityType::Text(
            Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(15.0),
        ))
        .expect("t1");
    }

    // Sheet 2: [1200..2041] x [0..594]
    let mut f2 = LwPolyline::new();
    f2.close();
    for (x, y) in [(1200.0, 0.0), (2041.0, 0.0), (2041.0, 594.0), (1200.0, 594.0)] {
        f2.add_point(Vector2::new(x, y));
    }
    doc.add_entity(EntityType::LwPolyline(f2)).expect("f2");
    for (txt, x, y) in [
        ("SHEET-B2-02", 1600.0, 300.0),
        ("PLAN LEVEL 2", 1600.0, 260.0),
        ("SCALE 1:100", 1850.0, 60.0),
    ] {
        doc.add_entity(EntityType::Text(
            Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(15.0),
        ))
        .expect("t2");
    }

    // Inject 110 ghost UnknownEntity records in ModelSpace & Layout1 (with raw_dxf_codes so the
    // source DXF genuinely round-trips them as UnknownEntity, just like real vertical-app files).
    for i in 0..80 {
        let mut unk = UnknownEntity::new(format!("GHOST_PROXY_{i}"));
        unk.common.layer = "0".to_string();
        unk.raw_dxf_codes = Some(vec![
            (100, "AcDbEntity".to_string()),
            (8, "0".to_string()),
            (100, "AcDbGhostProxy".to_string()),
            (300, format!("ghost-ms-{i}")),
        ]);
        doc.add_entity(EntityType::Unknown(unk)).expect("ghost ms");
    }
    for i in 0..30 {
        let mut unk = UnknownEntity::new(format!("GHOST_PS_{i}"));
        unk.common.layer = "0".to_string();
        unk.raw_dxf_codes = Some(vec![
            (100, "AcDbEntity".to_string()),
            (8, "0".to_string()),
            (100, "AcDbGhostProxy".to_string()),
            (300, format!("ghost-ps-{i}")),
        ]);
        doc.add_entity_to_layout(EntityType::Unknown(unk), "Layout1")
            .expect("ghost ps");
    }
    // Also inject a stray PaperSpace line that must not leak into Model split frames
    doc.add_entity_to_layout(
        EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 9999.0, 9999.0, 0.0)),
        "Layout1",
    )
    .expect("ps line");

    DxfWriter::new(&doc)
        .write_to_file(&src_dxf)
        .expect("write source dxf");
    let src_bytes = fs::read(&src_dxf).expect("read source");
    // Confirm the source fixture genuinely contains all 110 UnknownEntity ghosts before splitting.
    let (_src_loaded, src_probe) = load_cad_doc(&src_dxf).expect("load source dxf");
    assert_eq!(
        src_probe.unknown_entities, 110,
        "source fixture must contain 110 ghost unknown_entities before splitting"
    );

    for (fmt, out_dir) in [("dwg", &out_dwg_dir), ("dxf", &out_dxf_dir)] {
        let res = export_frames_unified_with_cad_rs(
            src_dxf.to_str().expect("utf8"),
            "Model",
            false,
            None,
            None,
            Some(out_dir.to_str().expect("utf8")),
            fmt,
            "color",
            800,
            100,
            None,
            None,
            false,
        )
        .unwrap_or_else(|e| panic!("split frames {fmt} failed: {e}"));

        assert_eq!(res.frame_count, 2);
        assert_eq!(res.items.len(), 2);

        for item in &res.items {
            let cad_path = item
                .cad_path
                .as_ref()
                .unwrap_or_else(|| panic!("missing cad_path for frame {}", item.index));
            let (sub_doc, probe) = load_cad_doc(Path::new(cad_path))
                .unwrap_or_else(|e| panic!("reload {cad_path} failed: {e}"));
            assert_eq!(probe.recovered_errors, 0, "{cad_path} recovered_errors");
            assert_eq!(probe.skipped_records, 0, "{cad_path} skipped_records");
            assert_eq!(probe.invalid_entities, 0, "{cad_path} invalid_entities");
            assert_eq!(
                probe.unknown_entities, 0,
                "{cad_path} must have 0 ghost unknown_entities"
            );
            let unk_cnt = sub_doc
                .entities()
                .filter(|e| matches!(e, EntityType::Unknown(_)))
                .count();
            assert_eq!(unk_cnt, 0, "{cad_path} must contain 0 UnknownEntity records");

            // Stray PaperSpace 9999 line must have been pruned too.
            let has_stray_ps = sub_doc.entities().any(|e| {
                matches!(e, EntityType::Line(ln) if (ln.end.x - 9999.0).abs() < 1e-3)
            });
            assert!(!has_stray_ps, "{cad_path} leaked top-level PaperSpace line");
        }
    }

    assert_eq!(fs::read(&src_dxf).expect("re-read source"), src_bytes);
}

#[test]
fn annotate_exposes_lossy_entities_count_and_enforces_strict_gate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src_dwg = dir.path().join("dangling_src.dwg");
    let out_dxf_default = dir.path().join("out_default.dxf");
    let out_dxf_strict = dir.path().join("out_strict.dxf");

    let mut doc = CadDocument::with_version(DxfVersion::AC1027);
    let mut app = AppId::new("TEST_APP");
    app.handle = doc.allocate_handle();
    doc.app_ids.add(app).expect("appid");

    // Live entity with a dangling 1005 handle (DXF zeroes it -> readback diff).
    let mut line = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
    let mut xd = ExtendedDataRecord::new("TEST_APP");
    xd.add_value(XDataValue::Handle(Handle::new(0x777)));
    line.common.extended_data.add_record(xd);
    doc.add_entity(EntityType::Line(line)).expect("add line");
    DwgWriter::write_to_file(&src_dwg, &doc).expect("write src dwg");

    let notes = [ReviewAnnotation {
        x: 20.0,
        y: 10.0,
        message: "CHECK".into(),
        radius: Some(4.0),
        severity: None,
    }];

    // Default DXF succeeds with degraded=true and explicit structured fields
    let res = annotate_review_dxf_with_strict_opts(
        src_dwg.to_str().expect("utf8"),
        out_dxf_default.to_str().expect("utf8"),
        &notes,
        false,
        None,
        "Model",
        false,
        false,
        false,
    )
    .expect("default dxf annotate should succeed with warnings");
    assert!(res.degraded);
    assert!(res
        .degraded_reasons
        .iter()
        .any(|r| r == "writeback_metadata_changed"));
    let serialized = serde_json::to_value(&res).expect("serialize outcome");
    assert!(
        serialized.get("lossy_entities_count").is_some(),
        "AnnotateReviewOutcome JSON must expose lossy_entities_count: {serialized}"
    );

    // Strict lossless refuses and preserves pre-existing target
    fs::write(&out_dxf_strict, b"KEEP_TARGET").expect("seed target");
    let err = annotate_review_dxf_with_strict_opts(
        src_dwg.to_str().expect("utf8"),
        out_dxf_strict.to_str().expect("utf8"),
        &notes,
        false,
        None,
        "Model",
        false,
        false,
        true,
    )
    .expect_err("strict_lossless must refuse lossy DXF write");
    assert!(err.starts_with("LOSSY_WRITE_REFUSED:"), "got: {err}");
    assert_eq!(fs::read(&out_dxf_strict).expect("read"), b"KEEP_TARGET");
}

#[test]
fn pdf_render_json_exposes_top_level_bbox_matching_png_and_page_bbox() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("rect.dxf");
    let out_png = dir.path().join("rect.png");
    let out_pdf = dir.path().join("rect.pdf");
    let out_api_pdf = dir.path().join("rect_api.pdf");

    let mut doc = CadDocument::with_version(DxfVersion::AC1027);
    doc.add_entity(EntityType::Line(Line::from_coords(
        10.0, 20.0, 0.0, 210.0, 20.0, 0.0,
    )))
    .expect("l1");
    doc.add_entity(EntityType::Line(Line::from_coords(
        210.0, 20.0, 0.0, 210.0, 120.0, 0.0,
    )))
    .expect("l2");
    doc.add_entity(EntityType::Line(Line::from_coords(
        210.0, 120.0, 0.0, 10.0, 120.0, 0.0,
    )))
    .expect("l3");
    doc.add_entity(EntityType::Line(Line::from_coords(
        10.0, 120.0, 0.0, 10.0, 20.0, 0.0,
    )))
    .expect("l4");
    DxfWriter::new(&doc).write_to_file(&src).expect("write dxf");

    // 1. Direct Rust API check
    let api_res = export_pdf_impl(
        src.to_str().expect("utf8"),
        out_api_pdf.to_str().expect("utf8"),
        "Model",
        false,
        "light",
        None,
        None,
        None,
        false,
    )
    .expect("export_pdf_impl");
    let api_bbox = api_res.bbox.expect("PdfExportOutcome.bbox must be Some for single-page PDF");
    assert_eq!(api_bbox, api_res.pages[0].bbox);

    // 2. CLI `render -o *.png --json` vs `render -o *.pdf --json` parity
    let png_out = hermetic_cmd()
        .args([
            "render",
            src.to_str().expect("utf8"),
            "-o",
            out_png.to_str().expect("utf8"),
            "--json",
        ])
        .output()
        .expect("render png");
    assert!(
        png_out.status.success(),
        "render png failed: {}",
        String::from_utf8_lossy(&png_out.stderr)
    );
    let png_json: Value = serde_json::from_slice(&png_out.stdout).expect("parse png json");

    let pdf_out = hermetic_cmd()
        .args([
            "render",
            src.to_str().expect("utf8"),
            "-o",
            out_pdf.to_str().expect("utf8"),
            "--json",
        ])
        .output()
        .expect("render pdf");
    assert!(
        pdf_out.status.success(),
        "render pdf failed: {}",
        String::from_utf8_lossy(&pdf_out.stderr)
    );
    let pdf_json: Value = serde_json::from_slice(&pdf_out.stdout).expect("parse pdf json");

    let png_bbox = png_json["bbox"].as_array().expect("png bbox array");
    let pdf_bbox = pdf_json["bbox"].as_array().expect("pdf top-level bbox array");
    let page_bbox = pdf_json["pages"][0]["bbox"]
        .as_array()
        .expect("pdf pages[0].bbox array");
    assert_eq!(pdf_bbox.len(), 4);
    assert_eq!(pdf_bbox, page_bbox);
    assert_eq!(
        pdf_bbox, png_bbox,
        "PDF top-level bbox {pdf_bbox:?} must match PNG render bbox {png_bbox:?}"
    );
}

#[test]
fn concurrent_create_same_target_allows_exactly_one_winner() {
    use std::sync::{Arc, Barrier};

    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("race_create.dxf");
    let workers = 6usize;
    let barrier = Arc::new(Barrier::new(workers));

    let mut handles = Vec::new();
    for i in 0..workers {
        let b = Arc::clone(&barrier);
        let t = target.clone();
        handles.push(std::thread::spawn(move || {
            let spec = json!({
                "units": "mm",
                "entities": [
                    {"type": "line", "from": [0.0, 0.0], "to": [10.0 + i as f64, 0.0]}
                ]
            });
            b.wait();
            drawing::create(&spec, t.to_str().expect("utf8"))
        }));
    }

    let mut ok_count = 0usize;
    let mut err_count = 0usize;
    for h in handles {
        match h.join().expect("thread join") {
            Ok(_) => ok_count += 1,
            Err(_) => err_count += 1,
        }
    }
    assert_eq!(ok_count, 1, "exactly one concurrent create must win");
    assert_eq!(err_count, workers - 1);

    let (_doc, probe) = load_cad_doc(&target).expect("reload winner");
    assert_eq!(probe.recovered_errors, 0);
    assert_eq!(probe.skipped_records, 0);
    let stray: Vec<_> = fs::read_dir(dir.path())
        .expect("read_dir")
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".cad-review-"))
        .collect();
    assert!(stray.is_empty(), "leftover temp files: {stray:?}");
}

#[test]
fn annotate_xref_overlay_preserves_base_for_dwg_dxf_and_mcp() {
    use _rust_core::fidelity_ext::{collect_xref_status_rs, resolve_xrefs_rs};
    use _rust_core::mcp_stdio::{handle_mcp_message_with_config, McpServerConfig};
    use acadrust::{DwgReader, DxfReader};
    use sha2::{Digest, Sha256};

    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir(dir.path().join(".git")).expect("create .git boundary");
    let fixture_src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/sample_AC1015.dwg");
    let base_dwg = dir.path().join("sample_AC1015.dwg");
    fs::copy(&fixture_src, &base_dwg).expect("stage sample_AC1015.dwg");

    let orig_bytes = fs::read(&base_dwg).expect("read original base dwg");
    let orig_sha256 = Sha256::digest(&orig_bytes);
    let orig_size = orig_bytes.len();
    assert!(orig_size > 100_000, "fixture should be a substantial DWG");

    // 1. Direct annotation preserves the legacy objects too.
    let direct_out = dir.path().join("direct_checked.dwg");
    let direct = annotate_review_dxf_with_strict_opts(
        base_dwg.to_str().expect("utf8"),
        direct_out.to_str().expect("utf8"),
        &[ReviewAnnotation {
            x: 100.0,
            y: 200.0,
            message: "Direct write check".to_string(),
            radius: None,
            severity: Some("error".to_string()),
        }],
        false,
        None,
        "auto",
        true,
        false,
        false,
    )
    .expect("direct annotation of AC1015");
    assert!(!direct.degraded);
    assert!(direct_out.is_file());
    assert_eq!(Sha256::digest(fs::read(&base_dwg).unwrap()), orig_sha256);

    // 2. CLI --overlay -> .dwg (same directory)
    let out_dwg = dir.path().join("review_overlay.dwg");
    let cli_dwg = hermetic_cmd()
        .args([
            "annotate",
            base_dwg.to_str().expect("utf8"),
            "-o",
            out_dwg.to_str().expect("utf8"),
            "--overlay",
            "--note",
            "100,200,复核防火门净宽",
            "--include-audit",
            "--json",
        ])
        .output()
        .expect("run cli annotate --overlay dwg");
    assert!(
        cli_dwg.status.success(),
        "CLI annotate --overlay dwg failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&cli_dwg.stdout),
        String::from_utf8_lossy(&cli_dwg.stderr)
    );
    let dwg_json: Value = serde_json::from_slice(&cli_dwg.stdout).expect("parse dwg json");
    assert_eq!(dwg_json["ok"], true);
    assert_eq!(dwg_json["degraded"], false, "overlay must not degrade: {dwg_json}");
    assert_eq!(dwg_json["overlay_mode"], true);
    assert_eq!(dwg_json["xref_type"], "overlay");
    assert_eq!(dwg_json["xref_base_path"], "sample_AC1015.dwg");
    assert_eq!(dwg_json["xref_block_name"], "sample_AC1015");
    assert!(dwg_json["annotations_added"].as_u64().unwrap_or(0) >= 1);

    // Source DWG SHA-256 must be 100% unchanged.
    assert_eq!(
        Sha256::digest(fs::read(&base_dwg).expect("reread base")),
        orig_sha256
    );
    let overlay_dwg_size = fs::metadata(&out_dwg).expect("overlay dwg meta").len() as usize;
    assert!(
        overlay_dwg_size < orig_size / 10,
        "overlay DWG ({overlay_dwg_size} B) should be far smaller than source ({orig_size} B)"
    );

    // Read back generated overlay DWG with native acadrust::DwgReader.
    let reread_dwg = DwgReader::from_file(&out_dwg)
        .expect("open overlay dwg")
        .read()
        .expect("parse overlay dwg");
    let br = reread_dwg
        .block_records
        .get("sample_AC1015")
        .expect("XREF BlockRecord must exist in overlay DWG");
    assert!(br.flags.is_xref, "is_xref must be true");
    assert!(br.flags.is_xref_overlay, "is_xref_overlay must be true");
    assert_eq!(br.xref_path, "sample_AC1015.dwg");

    let ms_record = reread_dwg
        .block_records
        .get("*Model_Space")
        .expect("*Model_Space record");
    let ms_insert = ms_record
        .entity_handles
        .iter()
        .find_map(|h| match reread_dwg.get_entity(*h) {
            Some(EntityType::Insert(ins)) if ins.block_name == "sample_AC1015" => Some(ins),
            _ => None,
        })
        .expect("ModelSpace must hold Insert referencing sample_AC1015");
    assert_eq!(ms_insert.insert_point, Vector3::ZERO);
    assert!((ms_insert.x_scale() - 1.0).abs() < 1e-9);
    assert!((ms_insert.y_scale() - 1.0).abs() < 1e-9);
    assert!((ms_insert.z_scale() - 1.0).abs() < 1e-9);
    assert!(ms_insert.rotation.abs() < 1e-9);

    let has_cloud = reread_dwg.entities().any(|e| {
        matches!(e, EntityType::LwPolyline(lp) if lp.is_closed && e.common().layer == "AI_REVIEW_NOTES")
    });
    let has_note_text = reread_dwg.entities().any(|e| {
        matches!(e, EntityType::Text(t) if e.common().layer == "AI_REVIEW_NOTES" && t.value.contains("复核防火门净宽"))
    });
    assert!(has_cloud, "overlay DWG must contain revision cloud on AI_REVIEW_NOTES");
    assert!(has_note_text, "overlay DWG must contain review text on AI_REVIEW_NOTES");

    // Closed-loop check via our own XREF resolver.
    let xref_status = collect_xref_status_rs(&reread_dwg, &out_dwg);
    assert_eq!(xref_status.len(), 1);
    assert!(xref_status[0].found && xref_status[0].is_overlay);
    let resolved_xrefs = resolve_xrefs_rs(&reread_dwg, &out_dwg, 2);
    assert_eq!(resolved_xrefs.len(), 1);
    assert!(resolved_xrefs[0].is_overlay);
    assert!(resolved_xrefs[0].doc.entities().count() > 0);

    // 3. CLI --xref-overlay alias -> .dxf in subdirectory (relative path ../sample_AC1015.dwg)
    let sub_dir = dir.path().join("reviews");
    fs::create_dir_all(&sub_dir).expect("mkdir reviews");
    let out_dxf = sub_dir.join("review_overlay.dxf");
    let cli_dxf = hermetic_cmd()
        .args([
            "annotate",
            base_dwg.to_str().expect("utf8"),
            "-o",
            out_dxf.to_str().expect("utf8"),
            "--xref-overlay",
            "--note",
            "250,350,核对柱截面尺寸",
            "--json",
        ])
        .output()
        .expect("run cli annotate --xref-overlay dxf");
    assert!(
        cli_dxf.status.success(),
        "CLI annotate --xref-overlay dxf failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&cli_dxf.stdout),
        String::from_utf8_lossy(&cli_dxf.stderr)
    );
    let dxf_json: Value = serde_json::from_slice(&cli_dxf.stdout).expect("parse dxf json");
    assert_eq!(dxf_json["ok"], true);
    assert_eq!(dxf_json["degraded"], false);
    assert_eq!(dxf_json["overlay_mode"], true);
    assert_eq!(dxf_json["xref_type"], "overlay");
    assert_eq!(dxf_json["xref_base_path"], "../sample_AC1015.dwg");
    assert_eq!(dxf_json["xref_block_name"], "sample_AC1015");

    let reread_dxf = DxfReader::from_file(&out_dxf)
        .expect("open overlay dxf")
        .read()
        .expect("parse overlay dxf");
    let br_dxf = reread_dxf
        .block_records
        .get("sample_AC1015")
        .expect("XREF BlockRecord must exist in overlay DXF");
    assert!(br_dxf.flags.is_xref && br_dxf.flags.is_xref_overlay);
    assert_eq!(br_dxf.xref_path, "../sample_AC1015.dwg");
    assert!(reread_dxf.entities().any(|e| matches!(
        e,
        EntityType::Insert(ins) if ins.block_name == "sample_AC1015" && ins.insert_point == Vector3::ZERO
    )));
    assert!(reread_dxf.entities().any(|e| matches!(
        e,
        EntityType::Text(t) if e.common().layer == "AI_REVIEW_NOTES" && t.value.contains("核对柱截面尺寸")
    )));

    // 4. MCP `cad_annotate` with `overlay: true`
    let mcp_out_dwg = dir.path().join("mcp_overlay.dwg");
    let cfg = McpServerConfig {
        profile: "full".to_string(),
        workspace: Some(dir.path().to_path_buf()),
        allow_external_output: false,
        allow_external_xrefs: false,
        ..Default::default()
    };
    let mcp_req = json!({
        "jsonrpc": "2.0",
        "id": 42,
        "method": "tools/call",
        "params": {
            "name": "cad_annotate",
            "arguments": {
                "file": base_dwg.to_str().expect("utf8"),
                "out": mcp_out_dwg.to_str().expect("utf8"),
                "overlay": true,
                "notes": [{"x": 120.0, "y": 240.0, "message": "MCP overlay check"}]
            }
        }
    });
    let mcp_raw = handle_mcp_message_with_config(&mcp_req.to_string(), &cfg)
        .expect("mcp cad_annotate reply");
    let mcp_resp: Value = serde_json::from_str(&mcp_raw).expect("parse mcp resp");
    assert!(
        !mcp_resp["result"]["isError"].as_bool().unwrap_or(false),
        "MCP cad_annotate overlay returned error: {mcp_resp}"
    );
    let overlay_dxf_size = fs::metadata(&out_dxf).expect("overlay dxf meta").len() as usize;
    eprintln!(
        "[XREF_OVERLAY_BENCH] source_ac1015={} B, overlay_dwg={} B ({:.2}%), overlay_dxf={} B ({:.2}%)",
        orig_size,
        overlay_dwg_size,
        (overlay_dwg_size as f64) * 100.0 / (orig_size as f64),
        overlay_dxf_size,
        (overlay_dxf_size as f64) * 100.0 / (orig_size as f64),
    );
    let mcp_body: Value = serde_json::from_str(
        mcp_resp["result"]["content"][0]["text"]
            .as_str()
            .expect("mcp text"),
    )
    .expect("parse mcp body");
    assert_eq!(mcp_body["ok"], true);
    assert_eq!(mcp_body["degraded"], false);
    assert_eq!(mcp_body["overlay_mode"], true);
    assert_eq!(mcp_body["xref_type"], "overlay");
    assert_eq!(mcp_body["xref_base_path"], "sample_AC1015.dwg");

    // Final SHA-256 guarantee: source file was never modified across all 3 runs.
    assert_eq!(
        Sha256::digest(fs::read(&base_dwg).expect("reread base final")),
        orig_sha256
    );
}

fn annotate_identity_fixture(dir: &Path, doc: &CadDocument) -> CadDocument {
    let source = dir.join("original.dwg");
    let output = dir.join("review.dwg");
    DwgWriter::write_to_file(&source, doc).unwrap();
    let notes = [ReviewAnnotation {
        x: 12.0,
        y: 6.0,
        radius: Some(2.0),
        message: "CHECK".into(),
        severity: None,
    }];
    let result = annotate_review_dxf_with_strict_opts(
        source.to_str().unwrap(),
        output.to_str().unwrap(),
        &notes,
        false,
        None,
        "Model",
        false,
        false,
        true,
    )
    .unwrap();
    assert!(!result.degraded);
    let saved = acadrust::DwgReader::from_file(output).unwrap().read().unwrap();
    assert_eq!(saved.version, doc.version);
    saved
}

#[test]
fn revision_cloud_preserves_distinct_chinese_code_pages_and_text() {
    for version in [DxfVersion::AC1015, DxfVersion::AC1018, DxfVersion::AC1021] {
        for (page, id) in [("GB2312", 31_u16), ("ANSI_936", 39)] {
            let dir = tempfile::tempdir().unwrap();
            let mut doc = CadDocument::with_version(version);
            doc.header.code_page = page.into();
            let value = "钢筋 2%%13112@150";
            let text = Text::with_value(value, Vector3::new(0.0, 0.0, 0.0)).with_height(2.0);
            let handle = doc.add_entity(EntityType::Text(text)).unwrap();
            let saved = annotate_identity_fixture(dir.path(), &doc);
            let bytes = fs::read(dir.path().join("review.dwg")).unwrap();
            assert_eq!(bytes[0x13..0x15], id.to_le_bytes());
            assert_eq!(saved.header.code_page, page);
            assert!(matches!(saved.get_entity(handle), Some(EntityType::Text(t)) if t.value == value));
        }
    }
}

#[test]
fn r12_cloud_retains_existing_entity_handles_and_arc_bulges() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::with_version(DxfVersion::AC1009);
    let mut line = Line::from_coords(0.0, 2.0, 0.0, 15.0, 5.0, 0.0);
    line.common.handle = Handle::new(0x4321);
    doc.add_entity(EntityType::Line(line)).unwrap();
    let saved = annotate_identity_fixture(dir.path(), &doc);
    let original = acadrust::DwgReader::from_file(dir.path().join("original.dwg"))
        .unwrap().read().unwrap();
    assert!(original.get_entity(Handle::new(0x4321)).is_some());
    for entity in original.entities() {
        let after = saved.get_entity(entity.common().handle).unwrap();
        assert_eq!(std::mem::discriminant(after), std::mem::discriminant(entity));
    }
    let cloud = saved.entities().find_map(|e| match e {
        EntityType::Polyline2D(p) if p.common.layer == "AI_REVIEW_NOTES" => Some(p),
        _ => None,
    }).unwrap();
    assert!(cloud.is_closed());
    assert_eq!(cloud.vertices.len(), 8);
    assert!(cloud.vertices.iter().all(|v| v.bulge == 0.45));
}
