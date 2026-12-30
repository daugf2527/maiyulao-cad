#![cfg(feature = "cli")]
//! #1204: a DXF entity without group code 5 takes an automatic handle while the file is read,
//! and a later entity may name that same handle explicitly. A drawing whose entities share one
//! handle is never saved: neither as DXF (two records under one code 5) nor as DWG.
#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};
use serde_json::{json, Value};
use std::path::Path;

/// An R2000 DXF with two LINEs, each with or without group code 5, and an optional $HANDSEED.
fn write_dxf(path: &Path, handseed: Option<&str>, handles: [Option<&str>; 2]) {
    let mut pairs = vec!["0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1015"];
    if let Some(seed) = handseed {
        pairs.extend(["9", "$HANDSEED", "5", seed]);
    }
    pairs.extend(["0", "ENDSEC", "0", "SECTION", "2", "ENTITIES"]);
    for (handle, x) in handles.iter().zip(["0", "10"]) {
        pairs.extend(["0", "LINE"]);
        if let Some(h) = *handle {
            pairs.extend(["5", h]);
        }
        pairs.extend(["100", "AcDbEntity", "8", "0", "100", "AcDbLine"]);
        pairs.extend(["10", x, "20", "0", "30", "0", "11", x, "21", "1", "31", "0"]);
    }
    pairs.extend(["0", "ENDSEC", "0", "EOF"]);
    std::fs::write(path, pairs.join("\n") + "\n").expect("write source DXF");
}

/// Open `src.dxf`, list its entity handles and save it once as DXF and once as DWG.
fn open_and_save(handseed: Option<&str>, handles: [Option<&str>; 2]) -> (Value, tempfile::TempDir) {
    let dir = hermetic_tempdir();
    write_dxf(&dir.path().join("src.dxf"), handseed, handles);
    let code = r#"
        const doc = cad.open("src.dxf");
        const handles = doc.rawEntities().map((e) => e.handle);
        const save = (name, opts) => {
            try { return { ok: doc.saveAs(name, opts).ok }; }
            catch (e) { return { error: String(e.message) }; }
        };
        return { handles, dxf: save("out.dxf", { reencode: true }), dwg: save("out.dwg") };"#;
    let args = ["eval", "--workspace", path_str(dir.path()), "--code", code, "--json"];
    let result = run_json(&args, dir.path(), "save")["result"].clone();
    (result, dir)
}

#[test]
fn entities_sharing_a_handle_are_refused_for_dxf_and_dwg() {
    let (result, dir) = open_and_save(None, [None, Some("32")]);
    for format in ["dxf", "dwg"] {
        let error = result[format]["error"].as_str().unwrap_or_else(|| panic!("{result}"));
        assert!(error.starts_with("LOSSY_WRITE_REFUSED:"), "{format}: {result}");
        assert!(
            error.contains("Duplicate entity handle 0x32: an earlier entity already carries it"),
            "{format}: {result}"
        );
        assert!(!dir.path().join(format!("out.{format}")).exists(), "{format}: {result}");
    }
}

#[test]
fn distinct_handles_still_save_as_dxf_and_dwg() {
    let cases = [
        // $HANDSEED above every explicit handle: the automatic handle cannot collide.
        (Some("100"), [None, Some("32")]),
        // Every entity names its own handle.
        (None, [Some("31"), Some("32")]),
        // The explicit handle comes first, so the automatic one is issued after it.
        (None, [Some("32"), None]),
    ];
    for (handseed, handles) in cases {
        let (result, dir) = open_and_save(handseed, handles);
        let listed = result["handles"].as_array().expect("handles");
        assert_eq!(listed.len(), 2, "{result}");
        assert_ne!(listed[0], listed[1], "{result}");
        assert_eq!(result["dxf"], json!({ "ok": true }), "{result}");
        assert_eq!(result["dwg"], json!({ "ok": true }), "{result}");
        assert!(dir.path().join("out.dxf").exists() && dir.path().join("out.dwg").exists());
    }
}
