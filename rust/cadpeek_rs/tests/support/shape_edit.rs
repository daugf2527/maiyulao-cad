//! What the polyline and the spline edit tests share: running the CLI on a saved drawing.

use acadrust::{
    CadDocument, DwgReader, DwgWriter, DxfReader, DxfVersion, DxfWriter, EntityType, Handle,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub const FORMATS: [(&str, DxfVersion); 4] = [
    ("dwg", DxfVersion::AC1032),
    ("dxf", DxfVersion::AC1032),
    ("dwg", DxfVersion::AC1015),
    ("dxf", DxfVersion::AC1015),
];

pub const DXF: (&str, DxfVersion) = ("dxf", DxfVersion::AC1032);

pub fn cli(args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(args).output().expect("run CLI")
}

#[track_caller]
pub fn ok(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("JSON output")
}

pub fn read(path: &Path) -> CadDocument {
    if path.extension().unwrap() == "dwg" {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

pub fn hex(h: Handle) -> String {
    format!("{:X}", h.value())
}

/// Write `doc` in the format and version, and return the path.
pub fn save(dir: &Path, mut doc: CadDocument, (ext, version): (&str, DxfVersion)) -> PathBuf {
    doc.version = version;
    let path = dir.join(format!("src-{version:?}.{ext}"));
    if ext == "dwg" {
        DwgWriter::write_to_file(&path, &doc).unwrap();
    } else {
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
    }
    path
}

pub fn run_with(src: &Path, name: &str, operations: Value, strict: bool) -> (PathBuf, Output) {
    let src_str = src.to_str().unwrap();
    let query = ok(cli(&["query", src_str, "--limit", "1", "--json"]));
    let mut request =
        json!({"snapshot_version": query["snapshot_version"], "operations": operations});
    if strict {
        request["strict"] = json!(true);
    }
    let spec = src.with_file_name("edit.json");
    std::fs::write(&spec, request.to_string()).unwrap();
    let out = src
        .with_file_name(name)
        .with_extension(src.extension().unwrap());
    let args = ["annotate", src_str, "--edit", spec.to_str().unwrap(), "-o"];
    let result = cli(&[&args[..], &[out.to_str().unwrap(), "--json"]].concat());
    (out, result)
}

#[track_caller]
pub fn edit(src: &Path, name: &str, operations: Value) -> (PathBuf, Value) {
    let (out, result) = run_with(src, name, operations, false);
    let report = ok(result);
    (out, report)
}

#[track_caller]
pub fn refused_with(src: &Path, operations: Value, why: &str, strict: bool) {
    let original = std::fs::read(src).unwrap();
    let (out, result) = run_with(src, "refused", operations.clone(), strict);
    let said = String::from_utf8_lossy(&result.stdout).into_owned()
        + &String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success() && said.contains(why),
        "{operations}: expected '{why}', got {said}"
    );
    assert!(!out.exists(), "a refused edit must not publish");
    assert_eq!(std::fs::read(src).unwrap(), original);
}

#[track_caller]
pub fn refused(src: &Path, operations: Value, why: &str) {
    refused_with(src, operations, why, false);
}

pub fn set(h: Handle, fields: Value) -> Value {
    let mut op = json!({"op": "set", "handle_hex": hex(h)});
    op.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    op
}

pub fn one(e: EntityType) -> (CadDocument, Handle) {
    let mut doc = CadDocument::new();
    let h = doc.add_entity(e).unwrap();
    (doc, h)
}

/// Scales and offsets at the ends of what drawings hold: a curve at the size of units, the same
/// curve 1e8 units from the origin (map coordinates) and a curve a million times smaller.
pub const EXTREMES: [(f64, f64); 3] = [(1., 0.), (1., 1e8), (1e-6, 0.)];

pub fn at([x, y]: [f64; 2], (scale, offset): (f64, f64)) -> [f64; 2] {
    [x * scale + offset, y * scale + offset]
}

/// `x`, not negative, `n` units in the last place further from 0: what writing it again in
/// another program can change.
pub fn ulps(x: f64, n: u64) -> f64 {
    assert!(x >= 0.);
    f64::from_bits(x.to_bits() + n)
}

/// Small curves a long way from the origin: map coordinates hold details of this size. The
/// gap between two coordinates there (the unit in the last place) is 1.2e-10 at 1e6, 1.9e-9 at
/// 1e7 and 1.5e-8 at 1e8, and two places within 64 * `f64::EPSILON` of the coordinate, which is
/// 64 to 128 of those gaps, count as one.
pub const FAR: [(f64, f64); 3] = [(0.01, 1e6), (0.01, 1e8), (1e-3, 1e7)];

/// The gap between `x` and the next coordinate away from 0.
pub fn ulp(x: f64) -> f64 {
    ulps(x.abs(), 1) - x.abs()
}
