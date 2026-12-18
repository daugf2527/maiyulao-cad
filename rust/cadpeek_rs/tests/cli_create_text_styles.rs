#![cfg(feature = "cli")]

use acadrust::DxfReader;
use serde_json::json;
use std::process::Command;

fn run_cli(args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(args).output().expect("run maiyulao-cad")
}

#[test]
fn create_drawing_supports_configurable_font_file_and_text_styles() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let out_dxf = dir.path().join("custom-fonts.dxf");
    let spec_path = dir.path().join("spec.json");

    let spec = json!({
        "units": "mm",
        "font_file": "NotoSansCJK-Regular.ttc",
        "bigfont_file": "gbcbig.shx",
        "text_styles": [
            {
                "name": "ISO_NOTES",
                "font_file": "txt.shx",
                "bigfont_file": "hztxt.shx",
                "width_factor": 0.75
            }
        ],
        "entities": [
            {
                "type": "text",
                "at": [10.0, 20.0],
                "value": "中文标注测试",
                "height": 5.0
            }
        ]
    });
    std::fs::write(&spec_path, serde_json::to_string_pretty(&spec).unwrap())
        .expect("write spec");

    let out = run_cli(&[
        "annotate",
        "--create",
        spec_path.to_str().unwrap(),
        "-o",
        out_dxf.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        out.status.success(),
        "annotate --create failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let doc = DxfReader::from_file(&out_dxf)
        .expect("open created dxf")
        .read()
        .expect("decode created dxf");
    let std_style = doc
        .text_styles
        .get("Standard")
        .expect("Standard text style");
    assert_eq!(std_style.font_file, "NotoSansCJK-Regular.ttc");
    assert_eq!(std_style.big_font_file, "gbcbig.shx");

    let iso_style = doc
        .text_styles
        .get("ISO_NOTES")
        .expect("ISO_NOTES text style");
    assert_eq!(iso_style.font_file, "txt.shx");
    assert_eq!(iso_style.big_font_file, "hztxt.shx");
    assert!((iso_style.width_factor - 0.75).abs() < 1e-6);
}

#[test]
fn user_font_dir_discovery_prefers_cjk_fonts_in_nested_dirs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let user_fonts = dir.path().join(".local/share/fonts");
    let noto_dir = user_fonts.join("noto");
    std::fs::create_dir_all(&noto_dir).expect("mkdir");
    std::fs::write(user_fonts.join("DejaVuSans.ttf"), b"fake").expect("write latin");
    let cjk = noto_dir.join("NotoSansCJK-Regular.ttc");
    std::fs::write(&cjk, b"fake").expect("write cjk");

    let found = _rust_core::render::discover_user_cjk_font_in_dirs(&[user_fonts])
        .expect("should discover CJK font");
    assert_eq!(found, cjk.to_string_lossy());
}
