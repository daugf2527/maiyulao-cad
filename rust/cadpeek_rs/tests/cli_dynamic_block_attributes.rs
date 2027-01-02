use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use acadrust::{DwgReader, EntityType};
use serde_json::{json, Value};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_maiyulao-cad")
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(name)
}

fn run_cli(args: &[&str], stdin_json: Option<&Value>) -> (bool, Value, String) {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, _) in std::env::vars() {
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(k);
        }
    }
    if stdin_json.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.spawn().expect("spawn maiyulao-cad");
    if let Some(payload) = stdin_json {
        let s = serde_json::to_string(payload).expect("serialize edit json");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(s.as_bytes())
            .expect("write stdin");
    }
    let out = child.wait_with_output().expect("wait maiyulao-cad");
    let stdout_s = String::from_utf8_lossy(&out.stdout);
    let stderr_s = String::from_utf8_lossy(&out.stderr).to_string();
    let parsed = serde_json::from_str::<Value>(&stdout_s).unwrap_or(Value::Null);
    (out.status.success(), parsed, stderr_s)
}

#[test]
fn dynamic_block_plain_attributes_edit_losslessly_while_field_attributes_refuse() {
    let src = fixture("blocks_and_tables_-_metric.dwg");
    assert!(src.is_file(), "missing fixture {src:?}");
    let orig_doc = DwgReader::from_file(&src)
        .expect("open original AC1021 dwg")
        .read()
        .expect("read original AC1021 dwg");

    let (ok_q, q, err_q) = run_cli(
        &[
            "query",
            src.to_str().unwrap(),
            "--type",
            "INSERT",
            "--layout",
            "Model",
            "--no-rotate",
            "--limit",
            "2000",
            "--json",
        ],
        None,
    );
    assert!(ok_q, "query failed: {err_q}");
    let snap = q["snapshot_version"].as_str().expect("snapshot_version");
    let rows = q["instances"]
        .as_array()
        .or_else(|| q["entities"].as_array())
        .expect("rows");

    // Collect top-level attributed dynamic INSERTs:
    //   1) one WITHOUT INSERT xdictionary (anonymous/dynamic static-rule failure previously, e.g. 135B7)
    //   2) one WITH AcDbBlockRepresentation INSERT xdictionary + a sibling ACAD_FIELD `WIDTH` tag!
    let mut no_xdict_cand: Option<(String, String)> = None;
    let mut xdict_with_field_cand: Option<(String, String)> = None;

    for row in rows {
        if row["is_dynamic_block"] != json!(true) {
            continue;
        }
        let path_len = row["insert_handle_path"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0);
        if path_len != 1 {
            continue;
        }
        let Some(attribs) = row["attribs"].as_object() else {
            continue;
        };
        if attribs.is_empty() {
            continue;
        }
        let hex = row["handle_hex"].as_str().unwrap().to_string();
        let h_val = u64::from_str_radix(&hex, 16).unwrap();
        let ent = orig_doc
            .get_entity(acadrust::Handle::new(h_val))
            .expect("entity in doc");
        let has_ins_xdict = ent.common().xdictionary_handle.is_some();
        let mut first_plain_tag: Option<String> = None;
        let mut has_width_field = false;
        if let EntityType::Insert(ins) = ent {
            for a in &ins.attributes {
                if a.common.xdictionary_handle.is_some() && a.tag.eq_ignore_ascii_case("WIDTH") {
                    has_width_field = true;
                } else if a.common.xdictionary_handle.is_none() && first_plain_tag.is_none() {
                    first_plain_tag = Some(a.tag.clone());
                }
            }
        }
        if !has_ins_xdict && no_xdict_cand.is_none() {
            if let Some(tag) = first_plain_tag {
                no_xdict_cand = Some((hex, tag));
            }
        } else if has_ins_xdict && has_width_field && xdict_with_field_cand.is_none() {
            if let Some(tag) = first_plain_tag {
                xdict_with_field_cand = Some((hex, tag));
            }
        }
    }

    let (h1, t1) = no_xdict_cand.expect("dynamic INSERT without xdict");
    let (h2, t2) = xdict_with_field_cand.expect("dynamic INSERT with AcDbBlockRepresentation + WIDTH field");

    let tmp = tempfile::tempdir().expect("tempdir");
    let new_val = "DYN-ÄΩ-测试-99";

    // Positive 1 & 2: Both dynamic block categories edit cleanly in AC1021 and preserve xdict + AcDbBlockRepETag!
    for (idx, (h, tag)) in [(&h1, &t1), (&h2, &t2)].into_iter().enumerate() {
        let out_dwg = tmp.path().join(format!("edited_{idx}.dwg"));
        let spec = json!({
            "snapshot_version": snap,
            "operations": [{
                "op": "set",
                "handle_hex": h,
                "attributes": { tag: new_val }
            }],
            "assertions": [{
                "type": "changed_handles",
                "handles": [h]
            }]
        });
        let (ok, res, err) = run_cli(
            &[
                "annotate",
                src.to_str().unwrap(),
                "--edit",
                "-",
                "-o",
                out_dwg.to_str().unwrap(),
                "--json",
            ],
            Some(&spec),
        );
        assert!(ok && res["ok"] == json!(true), "edit {h}.{tag} failed: {err} / {res}");
        assert_eq!(&std::fs::read(&out_dwg).unwrap()[..6], b"AC1021");

        let saved_doc = DwgReader::from_file(&out_dwg)
            .expect("open edited AC1021")
            .read()
            .expect("reopen edited AC1021");
        let hv = acadrust::Handle::new(u64::from_str_radix(h, 16).unwrap());
        let orig_ent = orig_doc.get_entity(hv).unwrap();
        let saved_ent = saved_doc.get_entity(hv).unwrap();
        assert_eq!(
            orig_ent.common().xdictionary_handle,
            saved_ent.common().xdictionary_handle,
            "INSERT xdictionary handle must remain untouched"
        );
        if let (EntityType::Insert(oi), EntityType::Insert(si)) = (orig_ent, saved_ent) {
            for (oa, sa) in oi.attributes.iter().zip(&si.attributes) {
                assert_eq!(
                    oa.common.extended_data, sa.common.extended_data,
                    "AcDbBlockRepETag XDATA must be preserved verbatim"
                );
                if oa.tag.eq_ignore_ascii_case(tag) {
                    assert_eq!(sa.value, new_val);
                } else {
                    assert_eq!(sa.value, oa.value);
                }
            }
        }
    }

    // Negative 1: Attempting to overwrite the ACAD_FIELD-backed `WIDTH` attribute MUST be refused!
    let bad_field_out = tmp.path().join("should_not_exist_field.dwg");
    let bad_field_spec = json!({
        "snapshot_version": snap,
        "operations": [{
            "op": "set",
            "handle_hex": h2,
            "attributes": { "WIDTH": "999" }
        }]
    });
    let (ok_bad, _, err_bad) = run_cli(
        &[
            "annotate",
            src.to_str().unwrap(),
            "--edit",
            "-",
            "-o",
            bad_field_out.to_str().unwrap(),
            "--json",
        ],
        Some(&bad_field_spec),
    );
    assert!(!ok_bad, "ACAD_FIELD attribute overwrite must be refused");
    assert!(
        err_bad.contains("protected extension dictionary") || err_bad.contains("field"),
        "unexpected error: {err_bad}"
    );
    assert!(!bad_field_out.exists(), "refused edit must not leave output file");

    // Negative 2: Attempting to inject raw `%<...>%` field syntax into a plain attribute MUST be refused!
    let bad_expr_out = tmp.path().join("should_not_exist_expr.dwg");
    let bad_expr_spec = json!({
        "snapshot_version": snap,
        "operations": [{
            "op": "set",
            "handle_hex": h1,
            "attributes": { t1: "%<\\AcVar CustomDP>%" }
        }]
    });
    let (ok_expr, _, _) = run_cli(
        &[
            "annotate",
            src.to_str().unwrap(),
            "--edit",
            "-",
            "-o",
            bad_expr_out.to_str().unwrap(),
            "--json",
        ],
        Some(&bad_expr_spec),
    );
    assert!(!ok_expr && !bad_expr_out.exists());
}

fn query_rows(src: &Path, extra: &[&str]) -> Value {
    query_rows_in(src, "Model", extra)
}

fn query_rows_in(src: &Path, layout: &str, extra: &[&str]) -> Value {
    let mut args = vec!["query", src.to_str().unwrap(), "--layout", layout, "--no-rotate"];
    args.extend_from_slice(extra);
    args.extend_from_slice(&["--limit", "0", "--json"]);
    let (ok, v, err) = run_cli(&args, None);
    assert!(ok, "query {layout} {extra:?} failed: {err}");
    v
}

fn handle_path(row: &Value) -> Vec<String> {
    row.get("insert_handle_path")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|s| s.as_str().unwrap().to_string()).collect())
        .unwrap_or_default()
}

fn owned_by(placements: &HashSet<Vec<String>>, row: &Value) -> bool {
    let path = handle_path(row);
    (1..=path.len()).any(|depth| placements.contains(&path[..depth].to_vec()))
}

/// Entity-mode `--block pattern` on `layout` returns exactly the entity rows owned (by
/// `insert_handle_path` prefix) by the `--instances` rows of the same layout that `pred` accepts
/// on (`block_name`, `raw_block_name`). Returns that count.
fn assert_block_case(
    src: &Path,
    layout: &str,
    all: &[Value],
    all_inst: &[Value],
    pattern: &str,
    pred: &dyn Fn(&str, &str) -> bool,
    expect_nonempty: bool,
) -> usize {
    let placements: HashSet<Vec<String>> = all_inst
        .iter()
        .filter(|i| {
            let bn = i["block_name"].as_str().unwrap_or_default();
            let raw = i["raw_block_name"].as_str().unwrap_or_default();
            pred(bn, raw)
        })
        .map(handle_path)
        .collect();
    let expected = all.iter().filter(|row| owned_by(&placements, row)).count();
    let got = query_rows_in(src, layout, &["--block", pattern]);
    assert_eq!(got["total"].as_u64(), Some(expected as u64), "{layout} {pattern}");
    assert_eq!(got["degraded"], json!(false), "{layout} {pattern}");
    assert!(
        got["entities"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| owned_by(&placements, row)),
        "{layout} {pattern}"
    );
    if expect_nonempty {
        assert!(expected > 0, "{layout} {pattern}: fixture has no matching rows");
    } else {
        assert_eq!(expected, 0, "{layout} {pattern}: expected zero rows");
    }
    expected
}

/// Issue #1325: on a real drawing whose `Window` dynamic block is placed through 14 anonymous
/// `*U` representations, entity-mode `--block` resolves dynamic block names via instance
/// placements with exact matching by default (so `Door` excludes `Door - Bifold`/`Door - French`
/// and `*U4` does not match `*U40`..`*U49`), explicit `*`/`?` wildcards, and empty-matches-nothing.
#[test]
fn entity_block_filter_follows_dynamic_block_names_like_instance_mode() {
    let src = fixture("blocks_and_tables_-_metric.dwg");
    assert!(src.is_file(), "missing fixture {src:?}");
    let all = query_rows(&src, &[]);
    let all = all["entities"].as_array().expect("entities");
    let all_inst = query_rows(&src, &["--instances"]);
    let all_inst = all_inst["instances"].as_array().expect("instances");

    let check_case = |pattern: &str, pred: &dyn Fn(&str, &str) -> bool, expect_nonempty: bool| {
        assert_block_case(&src, "Model", all, all_inst, pattern, pred, expect_nonempty)
    };

    for pattern in ["Window", "window", "Sink", "*U40"] {
        let pat_low = pattern.to_lowercase();
        check_case(
            pattern,
            &|bn, raw| bn.to_lowercase() == pat_low || raw.to_lowercase() == pat_low,
            true,
        );
    }
    let door_exact = check_case(
        "Door",
        &|bn, raw| bn.eq_ignore_ascii_case("Door") || raw.eq_ignore_ascii_case("Door"),
        true,
    );
    let door_glob = check_case(
        "Door*",
        &|bn, raw| {
            bn.to_lowercase().starts_with("door") || raw.to_lowercase().starts_with("door")
        },
        true,
    );
    assert!(door_glob > door_exact, "Door* must include Door - Bifold/French");
    check_case(
        "*U4*",
        &|bn, raw| bn.to_lowercase().contains("*u4") || raw.to_lowercase().contains("*u4"),
        true,
    );
    for pattern in ["NoSuchBlock_1325", "*U4", ""] {
        let pat_low = pattern.to_lowercase();
        check_case(
            pattern,
            &|bn, raw| {
                !pat_low.is_empty()
                    && (bn.to_lowercase() == pat_low || raw.to_lowercase() == pat_low)
            },
            false,
        );
    }

    // The dynamic block's rows carry only anonymous names in `block_path`, yet match `Window`.
    let windows = query_rows(&src, &["--block", "Window"]);
    let rows = windows["entities"].as_array().unwrap();
    assert!(rows.iter().all(|row| row["block_path"]
        .as_array()
        .unwrap()
        .iter()
        .all(|name| name.as_str().unwrap().starts_with("*U"))));
    let listed = query_rows(&src, &["--instances", "--block", "Window"]);
    let attribs = query_rows(&src, &["--block", "Window", "--type", "ATTRIB"]);
    assert_eq!(attribs["total"], listed["total"], "one visible attribute per window");
    assert!(attribs["entities"].as_array().unwrap().iter().all(|r| r["etype"] == "ATTRIB"));
}

/// #1328 review: the paper layout `ISO A1` shows the same dynamic blocks through its viewport, so
/// entity rows are projected into paper space (`space` is `ISO A1:VP..`). Entity-mode `--block`
/// must still resolve dynamic names via the `--instances` placements of that layout: every
/// entity row's `insert_handle_path` is prefixed by its owning instance's complete placement
/// path there too, so exact names, globs, raw `*U` names, absent anonymous names and the empty
/// pattern behave as in `Model`.
#[test]
fn entity_block_filter_follows_dynamic_block_names_through_paper_viewports() {
    let src = fixture("blocks_and_tables_-_metric.dwg");
    assert!(src.is_file(), "missing fixture {src:?}");
    let layout = "ISO A1";
    let all = query_rows_in(&src, layout, &[]);
    let all = all["entities"].as_array().expect("entities");
    let all_inst = query_rows_in(&src, layout, &["--instances"]);
    let all_inst = all_inst["instances"].as_array().expect("instances");
    assert!(!all_inst.is_empty(), "paper layout shows no block instances");

    let eq = |pat: &'static str| {
        move |bn: &str, raw: &str| bn.eq_ignore_ascii_case(pat) || raw.eq_ignore_ascii_case(pat)
    };
    let window = assert_block_case(&src, layout, all, all_inst, "Window", &eq("Window"), true);
    assert_block_case(&src, layout, all, all_inst, "*U40", &eq("*U40"), true);
    let door = assert_block_case(&src, layout, all, all_inst, "Door", &eq("Door"), true);
    let door_glob = assert_block_case(
        &src,
        layout,
        all,
        all_inst,
        "Door*",
        &|bn, raw| {
            bn.to_ascii_lowercase().starts_with("door")
                || raw.to_ascii_lowercase().starts_with("door")
        },
        true,
    );
    assert!(door_glob > door, "Door* must include Door - Bifold/French");
    assert_block_case(&src, layout, all, all_inst, "*U4", &eq("*U4"), false);
    assert_block_case(&src, layout, all, all_inst, "", &|_, _| false, false);

    // The rows really come through the paper viewport, and the viewport shows every `Window`
    // child that model space has.
    let rows = query_rows_in(&src, layout, &["--block", "Window"]);
    let rows = rows["entities"].as_array().unwrap();
    assert!(
        rows.iter().all(|row| row["space"]
            .as_str()
            .is_some_and(|s| s.starts_with("ISO A1:"))),
        "Window rows must be paper-viewport projections"
    );
    let model = query_rows(&src, &["--block", "Window"]);
    assert_eq!(model["total"].as_u64(), Some(window as u64));
}
