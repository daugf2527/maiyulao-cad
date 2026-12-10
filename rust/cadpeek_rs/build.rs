use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=MAIYULAO_EMBED_CJK_FONT");
    if env::var_os("CARGO_FEATURE_EMBEDDED_CJK_FONT").is_none() {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(explicit) = env::var("MAIYULAO_EMBED_CJK_FONT") {
        if !explicit.trim().is_empty() {
            candidates.push(explicit.trim().to_string());
        }
    }
    for p in [
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        "/usr/share/fonts/truetype/arphic/uming.ttc",
        "/System/Library/Fonts/PingFang.ttc",
        "C:\\Windows\\Fonts\\msyh.ttc",
    ] {
        candidates.push(p.to_string());
    }

    let chosen = candidates
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .unwrap_or_else(|| {
            panic!(
                "Feature `embedded-cjk-font` is enabled, but no CJK font file was found. \
                 Set MAIYULAO_EMBED_CJK_FONT=/path/to/NotoSansSC-Regular.ttf (OFL) or install fonts-noto-cjk."
            )
        });

    println!("cargo:rerun-if-changed={chosen}");
    let bytes = fs::read(&chosen)
        .unwrap_or_else(|e| panic!("Failed reading MAIYULAO_EMBED_CJK_FONT '{chosen}': {e}"));
    let idx: u32 = if chosen.contains("NotoSansCJK") { 2 } else { 0 };
    fs::write(out_dir.join("embedded_cjk_font.bin"), &bytes)
        .expect("Failed writing embedded_cjk_font.bin");
    fs::write(out_dir.join("embedded_cjk_font_idx.txt"), idx.to_string())
        .expect("Failed writing embedded_cjk_font_idx.txt");
}
