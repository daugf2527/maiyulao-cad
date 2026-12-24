#![cfg(feature = "cli")]

use acadrust::{DwgReader, Handle};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

const BASE: &str = "new-office-layout-with-xref.dwg";
const REF: &str = "Landscaping_REV1.dwg";

fn fixture(with_ref: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    let public =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs/xref_office");
    fs::copy(public.join(BASE), dir.path().join(BASE)).unwrap();
    if with_ref {
        fs::copy(public.join(REF), dir.path().join(REF)).unwrap();
    }
    dir
}

fn run(dir: &Path, action: &str, out: &str) -> Value {
    let js = format!(
        r#"const d=cad.open("{BASE}").beginEdit(); {action} return d.commit("{out}",{{allow_lossy:false}});"#
    );
    fs::write(dir.join("test.js"), js).unwrap();
    let p = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .current_dir(dir)
        .args(["eval", "--workspace", ".", "--file", "test.js", "--json"])
        .output()
        .unwrap();
    let data: Value = serde_json::from_slice(&p.stdout).expect("CLI JSON");
    assert_eq!(p.status.success(), data["ok"] == true, "{data}");
    assert_eq!(dir.join(out).exists(), p.status.success(), "{data}");
    data
}

#[test]
fn host_move_preserves_attached_and_missing_siblings() {
    for attached in [true, false] {
        let dir = fixture(attached);
        let root = dir.path();
        let before = fs::read(root.join(REF)).ok();
        let result = run(root, r#"d.move("54F",12,-7);"#, "edited.dwg");
        let r = &result["result"];
        assert_eq!(
            r["host_xrefs"],
            json!({"preserved":1,"missing":usize::from(!attached)}),
            "{result}"
        );
        assert_eq!(
            r["snapshot_version"],
            _rust_core::scene_ir::drawing_snapshot_version(&root.join("edited.dwg")).unwrap()
        );
        assert_eq!(
            r["input_snapshot_version"],
            _rust_core::scene_ir::drawing_snapshot_version(&root.join(BASE)).unwrap()
        );
        assert_eq!(r["degraded"], false);
        assert_eq!(r["readback_verified"], true);
        let read = |name: &str| {
            DwgReader::from_file(root.join(name))
                .unwrap()
                .read()
                .unwrap()
        };
        let a = read(BASE);
        let b = read("edited.dwg");
        let br = a.block_records.get("Landscaping_REV1").unwrap();
        assert_eq!(Some(br), b.block_records.get(&br.name));
        let placement = Handle::new(0x61BD);
        assert!(a.get_entity(placement).is_some());
        assert_eq!(a.get_entity(placement), b.get_entity(placement));
        assert_ne!(
            a.get_entity(Handle::new(0x54F)),
            b.get_entity(Handle::new(0x54F))
        );
        assert_eq!(before, fs::read(root.join(REF)).ok());
    }
}

#[test]
fn rejects_rebinding_and_placement_edits_without_publishing() {
    let dir = fixture(false);
    let root = dir.path();
    fs::create_dir(root.join("other")).unwrap();
    for out in [REF, "landscaping_rev1.dwg", "other/out.dwg"] {
        let result = run(root, r#"d.move("54F",12,-7);"#, out);
        assert!(
            result["message"]
                .as_str()
                .unwrap()
                .contains("external references"),
            "{result}"
        );
    }
    for op in [r#"d.move("61BD",12,-7);"#, r#"d.delete("61BD");"#] {
        let result = run(root, op, "bad.dwg");
        assert_eq!(result["ok"], false, "{result}");
    }
}

#[test]
fn direct_edit_checks_the_dependency_snapshot() {
    let dir = fixture(true);
    let root = dir.path();
    let path = root.join(BASE);
    let snapshot = _rust_core::scene_ir::drawing_snapshot_version(&path).unwrap();
    let spec = json!({"snapshot_version":snapshot,"operations":[
        {"op":"move_insert","block":"PLANT","handle_hex":"54B","delta":[12,-7]}]});
    let edit = |out: &str| {
        _rust_core::drawing::edit(
            path.to_str().unwrap(),
            &spec,
            root.join(out).to_str().unwrap(),
        )
    };
    let response = edit("edited.dwg").unwrap();
    assert_eq!(response["host_xrefs"]["missing"], 0);
    assert_eq!(
        response["snapshot_version"],
        _rust_core::scene_ir::drawing_snapshot_version(&root.join("edited.dwg")).unwrap()
    );
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/public_dwgs/xref_office/title-block.dwg"),
        root.join(REF),
    )
    .unwrap();
    assert!(edit("replaced.dwg").is_err());
    assert!(!root.join("replaced.dwg").exists());
    fs::remove_file(root.join(REF)).unwrap();
    assert!(edit("stale.dwg").is_err());
    assert!(!root.join("stale.dwg").exists());
}

#[test]
fn unresolved_fallback_or_unreadable_sibling_cannot_pass_as_missing() {
    let dir = fixture(true);
    let root = dir.path();
    fs::create_dir(root.join("xref")).unwrap();
    fs::rename(root.join(REF), root.join("xref").join(REF)).unwrap();
    let result = run(root, r#"d.move("54F",12,-7);"#, "fallback.dwg");
    assert!(
        result["message"]
            .as_str()
            .unwrap()
            .contains("external references"),
        "{result}"
    );
    fs::write(root.join(REF), b"invalid drawing").unwrap();
    let result = run(root, r#"d.move("54F",12,-7);"#, "broken.dwg");
    assert_eq!(result["ok"], false, "{result}");
}

#[test]
fn rejects_new_content_on_a_dependent_layer() {
    let dir = fixture(true);
    let result = run(
        dir.path(),
        r#"d.line(0,0,1,1,{layer:"Landscaping_REV1|Landscaping"});"#,
        "dependent.dwg",
    );
    assert_eq!(result["ok"], false, "{result}");
}

#[cfg(unix)]
#[test]
fn refuses_reference_aliases() {
    let dir = fixture(false);
    let root = dir.path();
    fs::hard_link(root.join(BASE), root.join(REF)).unwrap();
    let result = run(root, r#"d.move("54F",12,-7);"#, "self.dwg");
    assert_eq!(result["ok"], false, "{result}");
    fs::remove_file(root.join(REF)).unwrap();
    std::os::unix::fs::symlink(root.join(BASE), root.join(REF)).unwrap();
    let result = run(root, r#"d.move("54F",12,-7);"#, "alias.dwg");
    assert_eq!(result["ok"], false, "{result}");
}
