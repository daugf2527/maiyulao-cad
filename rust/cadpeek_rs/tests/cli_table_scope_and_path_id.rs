#![cfg(feature = "cli")]
//! Regression tests for table scope, viewport clipping, and reversible Unix paths
//! (#1594, #1605, #1606).

use acadrust::{
    entities::{Text, Viewport},
    objects::ObjectType,
    types::Vector3,
    CadDocument, DxfReader, DxfWriter, EntityType,
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

fn hermetic_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    dir
}

fn run_json(args: &[String], cwd: &Path) -> Value {
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    let out = cmd.current_dir(cwd).args(args).output().expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "args={args:?} exit={:?} stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("valid JSON stdout")
}

fn split_hint_argv(hint: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for c in hint.chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        args.push(cur);
    }
    if args.first().map(String::as_str) == Some("maiyulao-cad") {
        args.remove(0);
    }
    args
}

fn eval_script(ws: &Path, code: &str) {
    let args = vec![
        "eval".to_owned(),
        "--workspace".to_owned(),
        ws.to_str().unwrap().to_owned(),
        "--code".to_owned(),
        code.to_owned(),
    ];
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    let out = cmd.args(&args).output().expect("spawn maiyulao-cad eval");
    assert!(
        out.status.success(),
        "eval failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn move_second_table_to_layout(doc: &mut CadDocument, layout_name: &str) {
    let layout_h = doc.add_layout(layout_name).unwrap();
    let target_br = match doc.objects.get(&layout_h) {
        Some(ObjectType::Layout(l)) => l.block_record,
        _ => panic!("missing layout {layout_name}"),
    };
    let table_h = doc
        .entities()
        .filter(|e| matches!(e, EntityType::Table(_)))
        .nth(1)
        .expect("second ACAD_TABLE")
        .common()
        .handle;
    if let Some(model_br) = doc.block_records.get_mut("*Model_Space") {
        model_br.entity_handles.retain(|h| *h != table_h);
    }
    let target_name = doc
        .block_records
        .iter()
        .find(|br| br.handle == target_br)
        .expect("paper block record")
        .name
        .clone();
    if let Some(br) = doc.block_records.get_mut(&target_name) {
        br.entity_handles.push(table_h);
    }
    if let Some(ent) = doc.get_entity_mut(table_h) {
        ent.common_mut().owner_handle = target_br;
    }
}

#[test]
fn auto_hybrid_native_tables_recovery_hint_queries_all_layouts() {
    let tmp = hermetic_tempdir();
    eval_script(
        tmp.path(),
        r#"
const d = new cad.Drawing({units:"mm"});
d.table([20,200], [["M00","M01"],["M10","M11"]], {row_height:10,column_width:55});
d.table([420,200], [["P00","P01"],["P10","P11"]], {row_height:10,column_width:55});
return d.save("seed.dxf").ok;
"#,
    );
    let seed = tmp.path().join("seed.dxf");
    let mut doc = DxfReader::from_file(&seed).unwrap().read().unwrap();
    move_second_table_to_layout(&mut doc, "PaperA");
    doc.header.show_model_space = true;
    let dxf = tmp.path().join("hybrid_tables.dxf");
    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();
    let file = dxf.to_str().unwrap().to_owned();

    let args = vec![
        "inspect".to_owned(), file,
        "--fields".to_owned(), "native_tables".to_owned(),
        "--budget-tokens".to_owned(), "300".to_owned(),
        "--json".to_owned(),
    ];
    let resp = run_json(&args, tmp.path());
    let hint = resp["inspect"]["retrieval_hints"]["native_tables"]
        .as_str()
        .unwrap_or_else(|| panic!("missing native_tables hint in {resp}"));
    assert!(hint.contains("--layout all"), "{hint}");

    let recovered = run_json(&split_hint_argv(hint), tmp.path());
    assert_eq!(recovered["total"], 8, "{recovered}");
    let cells: BTreeSet<&str> = recovered["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["text"].as_str())
        .collect();
    let expected: BTreeSet<&str> = ["M00", "M01", "M10", "M11", "P00", "P01", "P10", "P11"]
        .into_iter()
        .collect();
    assert_eq!(cells, expected);
}

#[test]
fn hybrid_recovery_counts_direct_cells_before_paging_across_viewports() {
    let tmp = hermetic_tempdir();
    eval_script(
        tmp.path(),
        r#"
const d = new cad.Drawing({units:"mm"});
d.table([50,140], [["M0","M1"],["M2","M3"]], {row_height:10,column_width:30});
d.table([50,350], [["P0","P1"],["P2","P3"]], {row_height:10,column_width:30});
return d.save("seed.dxf").ok;
"#,
    );
    let mut doc = DxfReader::from_file(tmp.path().join("seed.dxf"))
        .unwrap()
        .read()
        .unwrap();
    move_second_table_to_layout(&mut doc, "PaperA");
    doc.header.show_model_space = true;
    for id in [2, 3] {
        let mut vp = Viewport::new();
        vp.id = id;
        vp.dxf_status = Some(id);
        vp.center = Vector3::new(if id == 2 { 100.0 } else { 300.0 }, 200.0, 0.0);
        vp.width = 160.0;
        vp.height = 160.0;
        vp.view_center = Vector3::new(100.0, 100.0, 0.0);
        vp.view_height = 160.0;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "PaperA")
            .unwrap();
    }
    let file = tmp.path().join("hybrid with viewports.dxf");
    DxfWriter::new(&doc).write_to_file(&file).unwrap();
    let run = |args: &[&str]| {
        let mut argv = vec![args[0].to_owned(), file.to_str().unwrap().to_owned()];
        argv.extend(args[1..].iter().map(|v| v.to_string()));
        argv.push("--json".into());
        run_json(&argv, tmp.path())
    };
    let full = run(&["inspect", "--full"]);
    assert_eq!(full["inspect"]["active_layout"], "Model");
    let tables = full["inspect"]["native_tables"].as_array().unwrap();
    assert_eq!(tables.len(), 2);
    let mut expected: Vec<_> = tables
        .iter()
        .flat_map(|t| t["cells"].as_array().unwrap())
        .map(|cell| cell["text"].as_str().unwrap())
        .collect();
    expected.sort_unstable();
    assert_eq!(expected, ["M0", "M1", "M2", "M3", "P0", "P1", "P2", "P3"]);
    let part = run(&[
        "inspect",
        "--fields",
        "native_tables",
        "--budget-tokens",
        "256",
    ]);
    let hint = part["inspect"]["retrieval_hints"]["native_tables"]
        .as_str()
        .unwrap_or_else(|| panic!("missing recovery hint: {part}"));
    let mut argv = split_hint_argv(hint);
    let replay = run_json(&argv, tmp.path());
    assert_eq!(replay["total"], 8, "{hint}");
    let rows = replay["entities"].as_array().unwrap();
    let mut actual: Vec<_> = rows.iter().map(|r| r["text"].as_str().unwrap()).collect();
    actual.sort_unstable();
    assert_eq!(actual, expected);

    // The same cursor must cross the Model/PaperA boundary without projected rows.
    let offset = argv.iter().position(|v| v == "--offset").unwrap() + 1;
    let limit = argv.iter().position(|v| v == "--limit").unwrap() + 1;
    argv[offset] = "3".into();
    argv[limit] = "2".into();
    let page = run_json(&argv, tmp.path());
    assert_eq!(page["total"], 8);
    assert_eq!(page["entities"].as_array().unwrap(), &rows[3..5]);

    // Explicit queries still see both viewport copies of the four Model cells.
    let all = run(&["query", "--type", "ACAD_TABLE_CELL", "--layout", "all"]);
    assert_eq!(all["total"], 16);
    let mixed = run(&[
        "query",
        "--type",
        "ACAD_TABLE_CELL_DIRECT,ACAD_TABLE_CELL",
        "--layout",
        "all",
    ]);
    assert_eq!(mixed["total"], 16);
    let paper = run(&[
        "query",
        "--type",
        "ACAD_TABLE_CELL_DIRECT",
        "--layout",
        "PaperA",
    ]);
    assert_eq!(paper["total"], 4);
    // Padded type names select direct cells too (the type filter trims).
    let padded = run(&["query", "--type", " acad_table_cell_direct ", "--layout", "PaperA"]);
    assert_eq!(padded["total"], 4);
}

#[test]
fn auto_paperspace_recovery_replays_active_sheet_tables_only() {
    // TILEMODE=0: the auto-selected sheet lists its own table plus the Model table seen
    // through each of its viewports. Replaying the budget hint must reproduce exactly
    // that inventory, without the Model originals or another sheet's viewport copy.
    let tmp = hermetic_tempdir();
    eval_script(
        tmp.path(),
        r#"
const d = new cad.Drawing({units:"mm"});
d.table([50,140], [["M0","M1"],["M2","M3"]], {row_height:10,column_width:30});
d.table([50,350], [["P0","P1"],["P2","P3"]], {row_height:10,column_width:30});
return d.save("seed.dxf").ok;
"#,
    );
    let mut doc = DxfReader::from_file(tmp.path().join("seed.dxf"))
        .unwrap()
        .read()
        .unwrap();
    move_second_table_to_layout(&mut doc, "PaperA");
    doc.add_layout("PaperB").unwrap();
    doc.header.show_model_space = false;
    let add_vp = |doc: &mut CadDocument, id, cx: f64, layout: &str| {
        let mut vp = Viewport::new();
        vp.id = id;
        vp.dxf_status = Some(id);
        vp.center = Vector3::new(cx, 200.0, 0.0);
        vp.width = 160.0;
        vp.height = 160.0;
        vp.view_center = Vector3::new(100.0, 100.0, 0.0);
        vp.view_height = 160.0;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), layout)
            .unwrap();
    };
    add_vp(&mut doc, 2, 100.0, "PaperA");
    add_vp(&mut doc, 3, 300.0, "PaperA");
    add_vp(&mut doc, 4, 100.0, "PaperB");
    let file = tmp.path().join("paper auto tables.dxf");
    DxfWriter::new(&doc).write_to_file(&file).unwrap();
    let run = |args: &[&str]| {
        let mut argv = vec![args[0].to_owned(), file.to_str().unwrap().to_owned()];
        argv.extend(args[1..].iter().map(|v| v.to_string()));
        argv.push("--json".into());
        run_json(&argv, tmp.path())
    };
    let full = run(&["inspect", "--full"]);
    assert_eq!(
        full["inspect"]["active_layout"], "PaperA",
        "{}", full["inspect"]["layout_selection_reason"]
    );
    let reason = full["inspect"]["layout_selection_reason"].as_str().unwrap();
    assert!(reason.starts_with("tilemode_0_"), "{reason}");
    let tables = full["inspect"]["native_tables"].as_array().unwrap();
    let spaces: BTreeSet<String> = tables
        .iter()
        .map(|t| t["space"].as_str().unwrap_or("").to_owned())
        .collect();
    assert_eq!(
        spaces,
        ["", "PaperA:VP2", "PaperA:VP3"]
            .map(str::to_owned)
            .into_iter()
            .collect::<BTreeSet<_>>(),
        "paper-local table plus one copy per PaperA viewport"
    );
    let mut expected: Vec<_> = tables
        .iter()
        .flat_map(|t| t["cells"].as_array().unwrap())
        .map(|cell| cell["text"].as_str().unwrap())
        .collect();
    expected.sort_unstable();
    assert_eq!(
        expected,
        ["M0", "M0", "M1", "M1", "M2", "M2", "M3", "M3", "P0", "P1", "P2", "P3"]
    );

    let part = run(&[
        "inspect",
        "--fields",
        "native_tables",
        "--budget-tokens",
        "256",
    ]);
    let hint = part["inspect"]["retrieval_hints"]["native_tables"]
        .as_str()
        .unwrap_or_else(|| panic!("missing recovery hint: {part}"));
    assert!(!hint.contains("--layout all"), "{hint}");
    assert!(!hint.contains("ACAD_TABLE_CELL_DIRECT"), "{hint}");
    let replay = run_json(&split_hint_argv(hint), tmp.path());
    assert_eq!(replay["total"], expected.len(), "{hint}");
    let mut actual: Vec<_> = replay["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["text"].as_str().unwrap())
        .collect();
    actual.sort_unstable();
    assert_eq!(actual, expected);

    // The widened scope really is larger: Model originals + PaperB's copy join in.
    let all = run(&["query", "--type", "ACAD_TABLE_CELL", "--layout", "all"]);
    assert_eq!(all["total"], expected.len() + 8);
}

#[test]
fn paperspace_viewport_clips_model_acad_table_cells_in_inspect() {
    let tmp = hermetic_tempdir();
    eval_script(
        tmp.path(),
        r#"
const d = new cad.Drawing({units:"mm"});
d.table([50,140], [["A","B"],["C","D"]], {row_height:10,column_width:30});
return d.save("seed.dxf").ok;
"#,
    );
    let seed = tmp.path().join("seed.dxf");
    for (view_x, expected) in [
        (900.0, vec!["PAPER"]),
        (150.0, vec!["B", "D", "PAPER"]),
        (100.0, vec!["A", "B", "C", "D", "MODEL", "PAPER"]),
    ] {
        let mut doc = DxfReader::from_file(&seed).unwrap().read().unwrap();
        let mut mtext = Text::with_value("MODEL", Vector3::new(65.0, 85.0, 0.0));
        mtext.height = 3.0;
        doc.add_entity(EntityType::Text(mtext)).unwrap();
        doc.add_layout("PaperA").unwrap();
        let mut ptext = Text::with_value("PAPER", Vector3::new(35.0, 35.0, 0.0));
        ptext.height = 3.0;
        doc.add_entity_to_layout(EntityType::Text(ptext), "PaperA")
            .unwrap();
        let mut vp = Viewport::new();
        vp.id = 2;
        vp.dxf_status = Some(2);
        vp.center = Vector3::new(100.0, 200.0, 0.0);
        vp.width = 160.0;
        vp.height = 160.0;
        vp.view_center = Vector3::new(view_x, 100.0, 0.0);
        vp.view_height = 160.0;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "PaperA")
            .unwrap();

        let dxf = tmp.path().join(format!("vp_{view_x}.dxf"));
        DxfWriter::new(&doc).write_to_file(&dxf).unwrap();
        let file = dxf.to_str().unwrap().to_owned();

        let expected_set: BTreeSet<&str> = expected.into_iter().collect();
        for extra in [vec![], vec!["--fields".to_owned(), "texts".to_owned()]] {
            let mut args = vec![
                "inspect".to_owned(), file.clone(),
                "--layout".to_owned(), "PaperA".to_owned(),
                "--full".to_owned(), "--json".to_owned(),
            ];
            args.extend(extra);
            let ins = run_json(&args, tmp.path())["inspect"].clone();
            let got: BTreeSet<&str> = ins["texts"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|t| t["text"].as_str())
                .collect();
            assert_eq!(got, expected_set, "view_x={view_x}: {ins}");
            assert_eq!(ins["texts_total"].as_u64(), Some(expected_set.len() as u64));
        }
        let qry = run_json(
            &[
                "query".to_owned(), file,
                "--layout".to_owned(), "PaperA".to_owned(),
                "--type".to_owned(), "ANY_TEXT".to_owned(),
                "--json".to_owned(),
            ],
            tmp.path(),
        );
        let qgot: BTreeSet<&str> = qry["entities"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["text"].as_str())
            .collect();
        assert_eq!(qgot, expected_set, "query view_x={view_x}");
    }
}

#[cfg(unix)]
#[test]
fn unix_backslash_directory_does_not_collide_with_nested_path() {
    let tmp = hermetic_tempdir();
    let draw = tmp.path().join("draw");
    let cat = tmp.path().join("cat");
    for (folder, label) in [(r"A\plan", "LITERAL"), ("A/plan", "NESTED")] {
        let dir = draw.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let mut doc = CadDocument::new();
        let mut t = Text::with_value(label, Vector3::new(10.0, 10.0, 0.0));
        t.height = 2.0;
        doc.add_entity(EntityType::Text(t)).unwrap();
        DxfWriter::new(&doc).write_to_file(dir.join("unit.dxf")).unwrap();
    }

    let ins = run_json(
        &[
            "inspect".to_owned(), draw.to_str().unwrap().to_owned(),
            "--out".to_owned(), cat.to_str().unwrap().to_owned(),
            "--json".to_owned(),
        ],
        tmp.path(),
    );
    let catalog: Value =
        serde_json::from_slice(&std::fs::read(cat.join("catalog.json")).unwrap()).unwrap();
    let entries = catalog["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{catalog}");
    let rels: BTreeSet<&str> = entries.iter().filter_map(|e| e["rel_path"].as_str()).collect();
    let ids: BTreeSet<&str> = entries.iter().filter_map(|e| e["doc_id"].as_str()).collect();
    assert_eq!(rels.len(), 2, "{entries:?}");
    assert_eq!(ids.len(), 2, "{entries:?}");

    let aud = run_json(
        &["audit".to_owned(), draw.to_str().unwrap().to_owned(), "--json".to_owned()],
        tmp.path(),
    );
    for (name, root) in [("inspect", &ins), ("audit", &aud)] {
        let sheets = root["project_graph"]["sheets"].as_array().unwrap();
        assert_eq!(sheets.len(), 2, "{name}: {sheets:?}");
        let paths: BTreeSet<&str> = sheets.iter().filter_map(|s| s["file_path"].as_str()).collect();
        let doc_ids: BTreeSet<&str> = sheets.iter().filter_map(|s| s["doc_id"].as_str()).collect();
        assert_eq!(paths.len(), 2, "{name}: {sheets:?}");
        assert_eq!(doc_ids.len(), 2, "{name}: {sheets:?}");
        assert_eq!(doc_ids, ids, "{name}: project_graph doc_ids != catalog doc_ids");
    }
}
