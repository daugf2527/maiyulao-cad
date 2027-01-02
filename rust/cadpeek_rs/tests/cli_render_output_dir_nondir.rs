#![cfg(feature = "cli")]
//! #997: an output directory (`-o`) of `render --split-frames`, `render --tiles` and the
//! directory catalog that exists as a regular file, or sits under one, is a usage error:
//! exit 2 with `INVALID_ARGS` naming the argument and path, decided before any frame detection,
//! scene build or tile rendering, exactly like `--export-cad-dir` (#918).

use acadrust::{
    entities::{LwPolyline, LwVertex, Text},
    types::{Vector2, Vector3},
    CadDocument, DxfWriter, EntityType,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run_raw(args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(args).output().expect("run maiyulao-cad")
}

fn json_body(out: &Output) -> Value {
    let text = String::from_utf8_lossy(&out.stdout);
    let end = text.rfind('}').map_or(0, |i| i + 1);
    serde_json::from_str(&text[..end]).unwrap_or_else(|e| {
        panic!(
            "stdout must carry a JSON envelope ({e}): {text}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn build_two_sheet_fixture(path: &Path) {
    let mut doc = CadDocument::new();
    for (idx, x0) in [(1, 0.0_f64), (2, 1200.0_f64)] {
        let mut frame = LwPolyline::new();
        frame.is_closed = true;
        frame.add_vertex(LwVertex::new(Vector2::new(x0, 0.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0 + 841.0, 0.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0 + 841.0, 594.0)));
        frame.add_vertex(LwVertex::new(Vector2::new(x0, 594.0)));
        doc.add_entity(EntityType::LwPolyline(frame)).expect("add frame");
        let mut label = Text::new();
        label.value = format!("SHEET-{idx:02}");
        label.insertion_point = Vector3::new(x0 + 200.0, 300.0, 0.0);
        label.height = 15.0;
        label.common.layer = "0".to_string();
        doc.add_entity(EntityType::Text(Box::new(label))).expect("add label");
    }
    DxfWriter::new(&doc).write_to_file(path).expect("write dxf");
}

struct Case {
    root: tempfile::TempDir,
    dxf: PathBuf,
    occupied: PathBuf,
}

fn case() -> Case {
    let root = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(root.path().join(".git")).expect("context discovery boundary");
    let dxf = root.path().join("two-sheets.dxf");
    build_two_sheet_fixture(&dxf);
    let occupied = root.path().join("occupied");
    std::fs::write(&occupied, b"regular file").expect("write regular file");
    Case { root, dxf, occupied }
}

/// The bad `-o` targets: the file itself, a child of it, and a deeply nested descendant.
fn bad_targets(occupied: &Path) -> Vec<(PathBuf, &'static str)> {
    let mut deep = occupied.to_path_buf();
    for level in 0..48 {
        deep.push(format!("lvl{level}"));
    }
    vec![
        (occupied.to_path_buf(), "must be a directory, but is not a directory"),
        (occupied.join("sub"), "exists and is not a directory"),
        (deep, "exists and is not a directory"),
    ]
}

fn assert_usage_error(out: &Output, label: &str, path_fragment: &str, needle: &str) {
    let body = json_body(out);
    assert_eq!(out.status.code(), Some(2), "{label}: must exit 2: {body}");
    assert_eq!(body["ok"], false, "{label}: {body}");
    assert_eq!(body["error_code"], "INVALID_ARGS", "{label}: {body}");
    let text = body["message"].as_str().unwrap_or_default();
    assert!(text.contains(label), "{label}: error must name the argument: {text}");
    assert!(
        text.contains(path_fragment),
        "{label}: error must name the offending path '{path_fragment}': {text}"
    );
    assert!(text.contains(needle), "{label}: expected '{needle}' in {text}");
}

#[test]
fn split_frames_out_that_is_or_sits_under_a_file_is_invalid_args_before_detection() {
    let c = case();
    let dxf = c.dxf.to_str().unwrap();
    let occupied_s = c.occupied.to_str().unwrap();
    for format in ["png", "pdf"] {
        for (target, needle) in bad_targets(&c.occupied) {
            let cad_dir = c.root.path().join(format!("cad-{format}"));
            let out = run_raw(&[
                "render",
                dxf,
                "-o",
                target.to_str().unwrap(),
                "--split-frames",
                "--format",
                format,
                "--export-cad-dir",
                cad_dir.to_str().unwrap(),
                "--json",
            ]);
            assert_usage_error(&out, "--split-frames out (-o)", occupied_s, needle);
            assert!(!cad_dir.exists(), "no CAD artifact may be written for a refused -o");
        }
    }
    assert_eq!(std::fs::read(&c.occupied).unwrap(), b"regular file", "file left untouched");
}

#[test]
fn split_frames_out_with_directory_at_frames_json_is_refused_up_front() {
    let c = case();
    let out_dir = c.root.path().join("manifest-slot");
    std::fs::create_dir_all(out_dir.join("frames.json")).expect("dir at frames.json");
    let out = run_raw(&[
        "render",
        c.dxf.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--split-frames",
        "--format",
        "png",
        "--json",
    ]);
    let body = json_body(&out);
    assert_eq!(out.status.code(), Some(2), "{body}");
    assert_eq!(body["error_code"], "INVALID_ARGS", "{body}");
    let pngs = std::fs::read_dir(&out_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "png"))
        .count();
    assert_eq!(pngs, 0, "no frame may be rendered before the manifest slot is refused");
}

#[test]
fn split_frames_out_creates_deep_nested_and_unicode_directories() {
    let c = case();
    let mut deep = c.root.path().join("出图 目录");
    for level in 0..16 {
        deep.push(format!("n{level}"));
    }
    let out = run_raw(&[
        "render",
        c.dxf.to_str().unwrap(),
        "-o",
        deep.to_str().unwrap(),
        "--split-frames",
        "--format",
        "png",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "a creatable nested -o must still work: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(deep.join("frames.json").is_file(), "manifest written");
}

#[test]
fn tiles_out_that_is_or_sits_under_a_file_is_invalid_args_before_rendering() {
    let c = case();
    let dxf = c.dxf.to_str().unwrap();
    let occupied_s = c.occupied.to_str().unwrap();
    for format in ["png", "geojson"] {
        for (target, needle) in bad_targets(&c.occupied) {
            let out = run_raw(&[
                "render",
                dxf,
                "-o",
                target.to_str().unwrap(),
                "--tiles",
                "--format",
                format,
                "--min-zoom",
                "0",
                "--max-zoom",
                "0",
                "--json",
            ]);
            assert_usage_error(&out, "--tiles out (-o)", occupied_s, needle);
        }
    }

    let good = c.root.path().join("tiles").join("nested");
    let ok = run_raw(&[
        "render",
        dxf,
        "-o",
        good.to_str().unwrap(),
        "--tiles",
        "--format",
        "geojson",
        "--json",
    ]);
    assert!(
        ok.status.success(),
        "a creatable nested tiles -o must still work: {}",
        String::from_utf8_lossy(&ok.stdout)
    );
    assert!(good.join("features.geojson").is_file());
}

/// The route-time check judges the literal `-o` / `--export-cad-dir` the writers create, blanks
/// included: a file named `"padded "` is refused with exit 2 for every output argument, and
/// `"occupied "` next to a file `occupied` is a distinct, creatable directory (unix names;
/// Win32 strips trailing blanks itself).
#[cfg(unix)]
#[test]
fn output_dirs_are_judged_by_their_literal_name_including_surrounding_blanks() {
    let c = case();
    let dxf = c.dxf.to_str().unwrap();
    let padded = c.root.path().join("padded ");
    std::fs::write(&padded, b"padded file").expect("write padded file");
    let padded_s = padded.to_str().unwrap();

    for (flag, format, label) in [
        ("--split-frames", "png", "--split-frames out (-o)"),
        ("--split-frames", "pdf", "--split-frames out (-o)"),
        ("--tiles", "geojson", "--tiles out (-o)"),
        ("--tiles", "png", "--tiles out (-o)"),
    ] {
        for target in [padded.clone(), padded.join("sub")] {
            let out = run_raw(&[
                "render",
                dxf,
                "-o",
                target.to_str().unwrap(),
                flag,
                "--format",
                format,
                "--json",
            ]);
            assert_usage_error(&out, label, padded_s, "not a directory");
        }
    }
    let frames_out = c.root.path().join("frames-out");
    let out = run_raw(&[
        "render",
        dxf,
        "-o",
        frames_out.to_str().unwrap(),
        "--split-frames",
        "--format",
        "png",
        "--export-cad-dir",
        padded_s,
        "--json",
    ]);
    assert_usage_error(&out, "export-cad-dir", padded_s, "not a directory");
    assert_eq!(std::fs::read(&padded).unwrap(), b"padded file", "file left untouched");

    // `occupied` is a regular file, yet `occupied ` (and a leading-blank twin) is creatable.
    let split_dir = c.root.path().join("occupied ");
    let ok = run_raw(&[
        "render",
        dxf,
        "-o",
        split_dir.to_str().unwrap(),
        "--split-frames",
        "--format",
        "png",
        "--json",
    ]);
    assert!(
        ok.status.success(),
        "a padded sibling of a file is a valid split -o: {}",
        String::from_utf8_lossy(&ok.stdout)
    );
    assert!(split_dir.join("frames.json").is_file(), "manifest written under the literal name");
    let tiles_dir = c.root.path().join(" occupied");
    let ok = run_raw(&[
        "render",
        dxf,
        "-o",
        tiles_dir.to_str().unwrap(),
        "--tiles",
        "--format",
        "geojson",
        "--json",
    ]);
    assert!(
        ok.status.success(),
        "a leading-blank sibling of a file is a valid tiles -o: {}",
        String::from_utf8_lossy(&ok.stdout)
    );
    assert!(tiles_dir.join("features.geojson").is_file());
    assert_eq!(std::fs::read(&c.occupied).unwrap(), b"regular file", "file left untouched");
}

#[test]
fn catalog_out_that_is_or_sits_under_a_file_is_invalid_args() {
    let c = case();
    let input = c.root.path().join("drawings");
    std::fs::create_dir(&input).unwrap();
    std::fs::copy(&c.dxf, input.join("a.dxf")).unwrap();
    let occupied_s = c.occupied.to_str().unwrap();
    for (target, needle) in bad_targets(&c.occupied) {
        let out = run_raw(&[
            "inspect",
            input.to_str().unwrap(),
            "-o",
            target.to_str().unwrap(),
            "--json",
        ]);
        assert_usage_error(&out, "catalog out (-o)", occupied_s, needle);
    }
}
