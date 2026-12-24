#![cfg(feature = "cli")]
//! Derived outputs must never replace a drawing the command reads.

use _rust_core::mcp_stdio::{handle_mcp_message_with_config, McpServerConfig};
use acadrust::{
    entities::{Face3D, Line},
    types::Vector3,
    CadDocument, DwgWriter, DxfWriter, EntityType, Preview, PreviewFormat,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

const REFUSED: &str = "refusing to overwrite source drawing";
const PREVIEW_PNG: &[u8] = b"\x89PNG\r\n\x1a\nembedded preview";

fn sample_doc(width: f64) -> CadDocument {
    let mut doc = CadDocument::new();
    let line = Line::from_coords(0.0, 0.0, 0.0, width, 50.0, 0.0);
    doc.add_entity(EntityType::Line(line)).unwrap();
    // Gives the GLB export something to write.
    let face = Face3D::new(
        Vector3::new(0.0, 0.0, 0.0),
        Vector3::new(width, 0.0, 0.0),
        Vector3::new(width, 50.0, 10.0),
        Vector3::new(0.0, 50.0, 10.0),
    );
    doc.add_entity(EntityType::Face3D(face)).unwrap();
    doc
}

fn write_dxf(dir: &Path, name: &str, width: f64) -> PathBuf {
    let path = dir.join(name);
    DxfWriter::new(&sample_doc(width)).write_to_file(&path).unwrap();
    path
}

fn write_dwg_with_preview(dir: &Path) -> PathBuf {
    let path = dir.join("plan.dwg");
    let mut doc = sample_doc(100.0);
    doc.preview = Some(Preview {
        format: PreviewFormat::Png,
        data: PREVIEW_PNG.to_vec(),
    });
    DwgWriter::write_to_file(&path, &doc).unwrap();
    path
}

fn run(args: &[&str]) -> (bool, String) {
    let out = hermetic_cmd().args(args).output().expect("run CLI");
    let text = [out.stdout, out.stderr].concat();
    (out.status.success(), String::from_utf8_lossy(&text).into_owned())
}

/// The command must fail with the refusal, and every drawing must keep its bytes.
fn assert_refused(args: &[&str], drawings: &[&Path]) {
    let before: Vec<Vec<u8>> = drawings.iter().map(|p| std::fs::read(p).unwrap()).collect();
    let (ok, text) = run(args);
    for (path, bytes) in drawings.iter().zip(&before) {
        assert!(
            std::fs::read(path).unwrap() == *bytes,
            "{args:?} changed {}: {text}",
            path.display()
        );
    }
    assert!(!ok && text.contains(REFUSED), "{args:?}: {text}");
}

fn assert_written(args: &[&str], out: &Path) {
    let (ok, text) = run(args);
    assert!(ok && out.is_file(), "{args:?}: {text}");
}

#[test]
fn preview_keeps_the_source_drawing() {
    let tmp = hermetic_tempdir();
    let plan = write_dwg_with_preview(tmp.path());
    let file = path_str(&plan);

    let png = tmp.path().join("preview.png");
    assert_written(&["render", file, "--preview", "-o", path_str(&png)], &png);
    assert_eq!(std::fs::read(&png).unwrap(), PREVIEW_PNG);

    assert_refused(&["render", file, "--preview", "-o", file], &[&plan]);
    let respelled = tmp.path().join(".git").join("..").join("plan.dwg");
    assert_refused(
        &["render", file, "--preview", "-o", path_str(&respelled)],
        &[&plan],
    );
}

#[test]
fn svg_keeps_the_source_drawing() {
    let tmp = hermetic_tempdir();
    let plan = write_dxf(tmp.path(), "plan.dxf", 100.0);
    let file = path_str(&plan);

    assert_refused(&["svg", file, "-o", file], &[&plan]);
    let svg = tmp.path().join("plan.svg");
    assert_written(&["svg", file, "-o", path_str(&svg)], &svg);

    // The refusal must not hide that the drawing is missing.
    let gone = tmp.path().join("gone.dxf");
    let (ok, text) = run(&["svg", path_str(&gone), "-o", path_str(&gone)]);
    assert!(!ok && text.contains("FileNotFound"), "{text}");
}

#[test]
fn diff_redline_keeps_both_drawings() {
    let tmp = hermetic_tempdir();
    let old = write_dxf(tmp.path(), "old.dxf", 100.0);
    let new = write_dxf(tmp.path(), "new.dxf", 120.0);
    let (a, b) = (path_str(&old), path_str(&new));

    for flag in ["--pdf", "--jpg", "-o"] {
        assert_refused(&["diff", a, b, flag, a], &[&old, &new]);
        assert_refused(&["diff", a, b, flag, b], &[&old, &new]);
    }
    let pdf = tmp.path().join("redline.pdf");
    assert_written(&["diff", a, b, "--pdf", path_str(&pdf)], &pdf);
}

#[cfg(unix)]
#[test]
fn render_does_not_write_through_a_link_to_the_source() {
    let tmp = hermetic_tempdir();
    let plan = write_dxf(tmp.path(), "plan.dxf", 100.0);
    let file = path_str(&plan);

    for ext in ["png", "jpg", "glb", "svg"] {
        let soft = tmp.path().join(format!("soft.{ext}"));
        std::os::unix::fs::symlink(&plan, &soft).unwrap();
        assert_refused(&["render", file, "-o", path_str(&soft)], &[&plan]);

        let hard = tmp.path().join(format!("hard.{ext}"));
        std::fs::hard_link(&plan, &hard).unwrap();
        assert_refused(&["render", file, "-o", path_str(&hard)], &[&plan]);

        let plain = tmp.path().join(format!("plain.{ext}"));
        assert_written(&["render", file, "-o", path_str(&plain)], &plain);
    }
}

#[test]
fn mcp_render_keeps_the_source_drawing() {
    let tmp = hermetic_tempdir();
    let plan = write_dwg_with_preview(tmp.path());
    let before = std::fs::read(&plan).unwrap();
    let file = path_str(&plan);
    let png = tmp.path().join("plan.png");
    let cfg = McpServerConfig {
        profile: "full".to_string(),
        workspace: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };

    for arguments in [
        json!({"file": file, "out": file, "preview": true}),
        // `overwrite` allows replacing another file, not the drawing being rendered.
        json!({"file": file, "out": path_str(&png), "labels_json": file, "overwrite": true}),
    ] {
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "cad_render", "arguments": arguments}
        });
        let reply = handle_mcp_message_with_config(&request.to_string(), &cfg).unwrap();
        assert!(std::fs::read(&plan).unwrap() == before, "drawing changed: {reply}");
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        assert!(reply.to_string().contains(REFUSED), "{reply}");
    }
}
