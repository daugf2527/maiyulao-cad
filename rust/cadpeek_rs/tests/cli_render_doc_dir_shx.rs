#![cfg(feature = "cli")]
//! render 应与 inspect/query 一样发现图纸旁边（含 fonts/、shx/ 子目录）的 SHX 字体，
//! 且与当前工作目录无关。
use serde_json::Value;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

fn hermetic_cmd() -> Command {
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    cmd
}

fn write_shx_text_dxf(path: &Path, shx_font: &str) {
    let dxf = format!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1021\n0\nENDSEC\n\
         0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n\
         0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n\
         0\nTABLE\n2\nSTYLE\n70\n1\n\
         0\nSTYLE\n2\nST\n70\n0\n40\n0.0\n41\n1.0\n50\n0.0\n71\n0\n42\n0.2\n3\n{shx_font}\n4\n\n0\nENDTAB\n\
         0\nENDSEC\n0\nSECTION\n2\nENTITIES\n\
         0\nTEXT\n8\n0\n7\nST\n10\n100.0\n20\n100.0\n30\n0.0\n40\n10.0\n1\nABCD\n\
         0\nLINE\n8\n0\n10\n0.0\n20\n0.0\n30\n0.0\n11\n300.0\n21\n150.0\n31\n0.0\n\
         0\nENDSEC\n0\nEOF\n"
    );
    std::fs::write(path, dxf).expect("write dxf");
}

fn run_json(cwd: &Path, args: &[&str]) -> Value {
    let out = hermetic_cmd()
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON: {e}"))
}

fn missing_shx_reasons(v: &Value) -> Vec<String> {
    v["degraded_reasons"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| r.as_str())
                .filter(|r| r.starts_with("missing_shx_fonts"))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn render_finds_shx_beside_drawing_from_other_working_directory() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect(".git boundary");
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).expect("elsewhere");

    for (case, sub) in [("beside", None), ("fonts_sub", Some("fonts")), ("shx_sub", Some("SHX"))] {
        let dir = tmp.path().join(case);
        std::fs::create_dir(&dir).unwrap();
        let font_name = format!("{case}_doc_only.shx");
        let font_dir = match sub {
            Some(s) => {
                let d = dir.join(s);
                std::fs::create_dir(&d).unwrap();
                d
            }
            None => dir.clone(),
        };
        std::fs::write(font_dir.join(&font_name), acadrust::render::acadrust_shx()).unwrap();
        let dxf = dir.join("drawing.dxf");
        write_shx_text_dxf(&dxf, &font_name);
        let dxf_s = dxf.to_str().unwrap();

        let inspect = run_json(&elsewhere, &["inspect", dxf_s, "--json"]);
        let inspect_missing = inspect["inspect"]["missing_shx_fonts"].clone();
        assert!(
            inspect_missing.as_array().map(|a| a.is_empty()).unwrap_or(true),
            "{case}: inspect should find the SHX beside the drawing: {inspect_missing}"
        );

        let out = elsewhere.join(format!("{case}.png"));
        let render = run_json(
            &elsewhere,
            &["render", dxf_s, "-o", out.to_str().unwrap(), "--json"],
        );
        assert!(
            missing_shx_reasons(&render).is_empty(),
            "{case}: render from another working directory must find SHX beside the drawing: {render}"
        );
    }

    // Control: a drawing whose SHX is genuinely absent is still reported missing.
    let bare = tmp.path().join("bare");
    std::fs::create_dir(&bare).unwrap();
    let dxf = bare.join("drawing.dxf");
    write_shx_text_dxf(&dxf, "definitely_absent_doc_font.shx");
    let out = elsewhere.join("bare.png");
    let render = run_json(
        &elsewhere,
        &["render", dxf.to_str().unwrap(), "-o", out.to_str().unwrap(), "--json"],
    );
    assert!(
        !missing_shx_reasons(&render).is_empty(),
        "absent SHX must still be reported: {render}"
    );
}
