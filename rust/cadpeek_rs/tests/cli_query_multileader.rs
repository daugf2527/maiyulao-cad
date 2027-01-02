#![cfg(feature = "cli")]

use acadrust::{
    entities::{
        LeaderContentType, LeaderLine, LeaderRoot, MultiLeader, TextAttachmentPointType,
    },
    types::Vector3,
    CadDocument, DxfWriter, EntityType,
};
use serde_json::Value;
use std::process::Command;

fn run_cli(args: &[&str]) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    let out = cmd.args(args).output().expect("run maiyulao-cad");
    assert!(
        out.status.success(),
        "cli failed ({args:?}): {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("valid JSON stdout")
}

#[test]
fn multileader_without_content_avoids_origin_and_exports_full_leader_structure() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let path = dir.path().join("mleader-no-content.dxf");
    let mut doc = CadDocument::new();

    // Case 1: LeaderContentType::None with bend + connection_point + landing, default (0,0) text_location.
    let mut ml1 = MultiLeader::new();
    ml1.content_type = LeaderContentType::None;
    ml1.context.has_text_contents = false;
    ml1.context.text_location = Vector3::ZERO;
    ml1.context.content_base_point = Vector3::ZERO;
    ml1.context.arrowhead_size = 3.0;
    let mut root1 = LeaderRoot::new(0);
    root1.connection_point = Vector3::new(520.0, 320.0, 0.0);
    root1.direction = Vector3::new(1.0, 0.0, 0.0);
    root1.landing_distance = 15.0;
    root1.add_line(LeaderLine::from_points(
        0,
        vec![
            Vector3::new(500.0, 300.0, 0.0),
            Vector3::new(515.0, 315.0, 0.0),
        ],
    ));
    ml1.context.leader_roots.push(root1);
    let h1 = doc
        .add_entity(EntityType::MultiLeader(Box::new(ml1)))
        .expect("add ml1");

    // Case 2: Single-point leader line whose tail is only stored in root.connection_point.
    let mut ml2 = MultiLeader::new();
    ml2.content_type = LeaderContentType::None;
    ml2.context.has_text_contents = false;
    ml2.context.text_location = Vector3::ZERO;
    ml2.context.content_base_point = Vector3::ZERO;
    ml2.context.arrowhead_size = 2.5;
    let mut root2 = LeaderRoot::new(0);
    root2.connection_point = Vector3::new(620.0, 420.0, 0.0);
    root2.direction = Vector3::new(1.0, 0.0, 0.0);
    root2.landing_distance = 0.0;
    root2.add_line(LeaderLine::from_points(
        0,
        vec![Vector3::new(600.0, 400.0, 0.0)],
    ));
    ml2.context.leader_roots.push(root2);
    let h2 = doc
        .add_entity(EntityType::MultiLeader(Box::new(ml2)))
        .expect("add ml2");

    DxfWriter::new(&doc)
        .write_to_file(&path)
        .expect("write dxf");
    let path_str = path.to_str().expect("utf8 path");

    let q = run_cli(&[
        "query",
        path_str,
        "--layout",
        "Model",
        "--type",
        "MULTILEADER",
        "--include-points",
        "--no-rotate",
        "--json",
    ]);
    let rows = q["entities"].as_array().expect("entities array");
    assert_eq!(rows.len(), 2);

    let r1 = rows
        .iter()
        .find(|r| r["handle"].as_u64() == Some(h1.value()))
        .expect("ml1 row");
    let b1 = r1["bbox"].as_array().expect("bbox");
    assert!(b1[0].as_f64().unwrap() >= 499.9, "origin leaked into bbox: {b1:?}");
    assert!(b1[1].as_f64().unwrap() >= 299.9, "origin leaked into bbox: {b1:?}");
    assert!((b1[2].as_f64().unwrap() - 535.0).abs() < 1e-3, "missing landing in bbox: {b1:?}");
    let pts1 = r1["points"].as_array().expect("points");
    assert!(
        pts1.iter().all(|p| p[0].as_f64().unwrap() >= 499.9),
        "origin [0,0] leaked into points: {pts1:?}"
    );

    let m1 = r1["multileader"].as_object().expect("multileader object");
    assert_eq!(m1["content_type"], "none");
    assert!(m1.get("content_at").is_none());
    let leaders1 = m1["leaders"].as_array().expect("leaders");
    assert_eq!(leaders1.len(), 1);
    let l0 = leaders1[0].as_array().expect("leader 0");
    assert_eq!(l0.len(), 4, "expected tip, bend, connection_point, landing_end: {l0:?}");
    assert!((l0[0][0].as_f64().unwrap() - 500.0).abs() < 1e-3);
    assert!((l0[2][0].as_f64().unwrap() - 520.0).abs() < 1e-3);
    assert!((l0[3][0].as_f64().unwrap() - 535.0).abs() < 1e-3);
    let arrows1 = m1["arrowheads"].as_array().expect("arrowheads");
    assert_eq!(arrows1.len(), 1);
    assert!((arrows1[0]["tip"][0].as_f64().unwrap() - 500.0).abs() < 1e-3);
    assert!((arrows1[0]["size"].as_f64().unwrap() - 3.0).abs() < 1e-3);

    let r2 = rows
        .iter()
        .find(|r| r["handle"].as_u64() == Some(h2.value()))
        .expect("ml2 row");
    let b2 = r2["bbox"].as_array().expect("bbox2");
    assert!(b2[0].as_f64().unwrap() >= 599.9, "origin leaked into bbox2: {b2:?}");
    let leaders2 = r2["multileader"]["leaders"].as_array().expect("leaders2");
    assert_eq!(leaders2.len(), 1);
    assert_eq!(leaders2[0].as_array().unwrap().len(), 2);
    assert!((leaders2[0][0][0].as_f64().unwrap() - 600.0).abs() < 1e-3);
    assert!((leaders2[0][1][0].as_f64().unwrap() - 620.0).abs() < 1e-3);

    // Cross-pipeline conservation: inspect.bbox must also be free of [0,0] origin pollution.
    let insp = run_cli(&["inspect", path_str, "--layout", "Model", "--no-rotate", "--json"]);
    let ib = insp["inspect"]["bbox"].as_object().expect("inspect.bbox");
    assert!(
        ib["xmin"].as_f64().unwrap() >= 499.9,
        "origin leaked into inspect bbox: {ib:?}"
    );
    assert!(
        ib["ymin"].as_f64().unwrap() >= 299.9,
        "origin leaked into inspect bbox: {ib:?}"
    );
}

#[test]
fn multileader_with_mtext_and_multiple_branches_exports_structured_fields() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let path = dir.path().join("mleader-mtext.dxf");
    let mut doc = CadDocument::new();

    let mut ml = MultiLeader::new();
    ml.content_type = LeaderContentType::MText;
    ml.context
        .set_text_content("DN100-P01", Vector3::new(240.0, 120.0, 0.0));
    ml.context.text_height = 5.0;
    ml.context.text_attachment_point = TextAttachmentPointType::TopLeft;
    ml.context.arrowhead_size = 2.0;

    let mut root = LeaderRoot::new(0);
    root.connection_point = Vector3::new(220.0, 120.0, 0.0);
    root.direction = Vector3::new(1.0, 0.0, 0.0);
    root.landing_distance = 15.0;
    root.add_line(LeaderLine::from_points(
        0,
        vec![Vector3::new(180.0, 100.0, 0.0)],
    ));
    root.add_line(LeaderLine::from_points(
        1,
        vec![Vector3::new(185.0, 140.0, 0.0)],
    ));
    ml.context.leader_roots.push(root);
    doc.add_entity(EntityType::MultiLeader(Box::new(ml)))
        .expect("add ml");

    DxfWriter::new(&doc)
        .write_to_file(&path)
        .expect("write dxf");
    let path_str = path.to_str().expect("utf8 path");

    let q = run_cli(&[
        "query",
        path_str,
        "--layout",
        "Model",
        "--type",
        "MULTILEADER",
        "--include-points",
        "--no-rotate",
        "--json",
    ]);
    let row = &q["entities"].as_array().expect("entities")[0];
    assert_eq!(row["text"], "DN100-P01");
    let m = row["multileader"].as_object().expect("multileader");
    assert_eq!(m["content_type"], "mtext");
    assert_eq!(m["attachment_point"], "top_left");
    assert!((m["content_at"][0].as_f64().unwrap() - 240.0).abs() < 1e-3);
    assert!((m["content_at"][1].as_f64().unwrap() - 120.0).abs() < 1e-3);
    assert_eq!(m["leaders"].as_array().unwrap().len(), 2);
    assert_eq!(m["arrowheads"].as_array().unwrap().len(), 2);

    // Without --include-points, points is empty and multileader detail is omitted.
    let q_no_pts = run_cli(&[
        "query",
        path_str,
        "--layout",
        "Model",
        "--type",
        "MULTILEADER",
        "--no-rotate",
        "--json",
    ]);
    let row_no_pts = &q_no_pts["entities"].as_array().expect("entities")[0];
    assert!(row_no_pts["points"].as_array().unwrap().is_empty());
    assert!(row_no_pts.get("multileader").is_none());
}

/// #1182: an XREF-attached MULTILEADER must project its text at the transformed content anchor
/// (not the leader tip), so inspect.texts keeps the child drawing's order and agrees with the
/// `query --type ANY_TEXT` paging order on the host.
#[test]
fn xref_multileader_text_uses_content_anchor_and_matches_query_order() {
    use acadrust::entities::{Insert, Text};
    use acadrust::tables::BlockRecord;

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let child = dir.path().join("child.dxf");
    let host = dir.path().join("host.dxf");

    let mut cdoc = CadDocument::new();
    let mut ml = MultiLeader::new();
    ml.content_type = LeaderContentType::MText;
    ml.context
        .set_text_content("NOTE-1", Vector3::new(80.0, 80.0, 0.0));
    ml.context.text_height = 4.0;
    ml.context.arrowhead_size = 2.0;
    let mut root = LeaderRoot::new(0);
    root.connection_point = Vector3::new(70.0, 80.0, 0.0);
    root.direction = Vector3::new(1.0, 0.0, 0.0);
    root.add_line(LeaderLine::from_points(
        0,
        vec![Vector3::new(15.0, 15.0, 0.0), Vector3::new(60.0, 60.0, 0.0)],
    ));
    ml.context.leader_roots.push(root);
    cdoc.add_entity(EntityType::MultiLeader(Box::new(ml)))
        .expect("add mleader");
    let mut mid = Text::default();
    mid.value = "MID".to_string();
    mid.insertion_point = Vector3::new(50.0, 50.0, 0.0);
    mid.height = 2.5;
    cdoc.add_entity(EntityType::Text(Box::new(mid))).expect("add text");
    DxfWriter::new(&cdoc).write_to_file(&child).expect("write child");

    // Offset the attachment so a raw (untransformed) anchor would also be caught.
    let (ox, oy) = (100.0, 200.0);
    let mut hdoc = CadDocument::new();
    let mut br = BlockRecord::new("CHILD");
    br.flags.is_xref = true;
    br.xref_path = "child.dxf".to_string();
    hdoc.block_records.add(br).expect("xref block record");
    hdoc.add_entity(EntityType::Insert(Box::new(Insert::new(
        "CHILD",
        Vector3::new(ox, oy, 0.0),
    ))))
    .expect("add insert");
    DxfWriter::new(&hdoc).write_to_file(&host).expect("write host");

    let texts_of = |path: &std::path::Path| -> Vec<(String, f64, f64)> {
        let v = run_cli(&[
            "inspect",
            path.to_str().unwrap(),
            "--layout",
            "Model",
            "--no-rotate",
            "--json",
        ]);
        v["inspect"]["texts"]
            .as_array()
            .expect("inspect.texts")
            .iter()
            .map(|t| {
                (
                    t["text"].as_str().unwrap().to_string(),
                    t["x"].as_f64().unwrap(),
                    t["y"].as_f64().unwrap(),
                )
            })
            .collect()
    };
    let near = |a: f64, b: f64| (a - b).abs() < 1e-3;

    let child_texts = texts_of(&child);
    let host_texts = texts_of(&host);
    let child_order: Vec<&str> = child_texts.iter().map(|t| t.0.as_str()).collect();
    let host_order: Vec<&str> = host_texts.iter().map(|t| t.0.as_str()).collect();
    assert_eq!(child_order, ["NOTE-1", "MID"], "child: {child_texts:?}");
    assert_eq!(host_order, child_order, "host order drifted: {host_texts:?}");

    // Positive: the XREF MULTILEADER sits at its transformed content anchor.
    let note = host_texts.iter().find(|t| t.0 == "NOTE-1").expect("NOTE-1");
    assert!(near(note.1, 80.0 + ox) && near(note.2, 80.0 + oy), "{note:?}");
    // Negative: never the leader tip, raw or transformed.
    assert!(!(near(note.1, 15.0 + ox) && near(note.2, 15.0 + oy)), "{note:?}");
    assert!(!(near(note.1, 15.0) && near(note.2, 15.0)), "{note:?}");
    // Plain TEXT keeps its insertion point anchor.
    let mid = host_texts.iter().find(|t| t.0 == "MID").expect("MID");
    assert!(near(mid.1, 50.0 + ox) && near(mid.2, 50.0 + oy), "{mid:?}");

    // Same order and anchors as the query ANY_TEXT pages, page by page.
    for (offset, (want_text, wx, wy)) in host_texts.iter().enumerate() {
        let off = offset.to_string();
        let q = run_cli(&[
            "query",
            host.to_str().unwrap(),
            "--layout",
            "Model",
            "--type",
            "ANY_TEXT",
            "--include-points",
            "--no-rotate",
            "--limit",
            "1",
            "--offset",
            &off,
            "--json",
        ]);
        let row = &q["entities"].as_array().expect("entities")[0];
        assert_eq!(row["text"].as_str(), Some(want_text.as_str()), "page {offset}");
        if let Some(c) = row["multileader"]["content_at"].as_array() {
            assert!(near(c[0].as_f64().unwrap(), *wx) && near(c[1].as_f64().unwrap(), *wy));
        }
    }
}
