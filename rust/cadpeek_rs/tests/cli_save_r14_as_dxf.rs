#![cfg(feature = "cli")]
//! Saving an R14 drawing as DXF. Its layout blocks have other names there than in a DXF file.
use acadrust::{DwgReader, DwgWriter, Handle};
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

#[test]
fn an_r14_drawing_is_saved_as_dxf() {
    let dir = hermetic_tempdir();
    let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/sample_AC1014.dwg");
    let mut doc = DwgReader::from_file(&sample).expect("open sample").read().expect("read sample");
    // The DXF writer does not keep multi-line attributes in R14: leave the two objects with one out.
    for handle in [0x79C, 0x796] {
        doc.remove_entity(Handle::new(handle)).expect("object with a multi-line attribute");
    }
    let source = dir.path().join("r14.dwg");
    DwgWriter::write_to_file(&source, &doc).expect("write r14.dwg");
    let written = DwgReader::from_file(&source).expect("open r14.dwg").read().expect("read r14.dwg");
    assert!(written.block_records.iter().any(|b| b.name == "*MODEL_SPACE"));

    let code = r#"
        const saved = cad.open("r14.dwg").saveAs("r14.dxf").ok;
        const handles = (file) =>
            [...new Set(cad.query(file, { limit: 0 }).entities.map((e) => e.handle_hex))].sort();
        return { saved, before: handles("r14.dwg"), after: handles("r14.dxf") };"#;
    let args = ["eval", "--workspace", path_str(dir.path()), "--code", code, "--json"];
    let result = &run_json(&args, dir.path(), "save")["result"];
    assert_eq!(result["saved"], true, "{result}");
    let before = result["before"].as_array().expect("handles");
    assert!(!before.is_empty() && before.iter().all(|h| h.is_string()), "{result}");
    assert_eq!(result["before"], result["after"], "{result}");
}
