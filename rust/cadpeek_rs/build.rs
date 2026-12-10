use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Hard cap (5 MiB) for an opt-in embedded subset OFL CJK font so builds cannot
/// accidentally bundle full multi-region TTCs (~19 MiB) or proprietary host fonts.
const MAX_EMBEDDED_FONT_BYTES: usize = 5 * 1024 * 1024;

fn main() {
    println!("cargo:rerun-if-env-changed=MAIYULAO_EMBED_CJK_FONT");
    if env::var_os("CARGO_FEATURE_EMBEDDED_CJK_FONT").is_none() {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    // Never auto-scan system/host fonts (macOS PingFang, Windows msyh, GPL wqy, or
    // 19 MiB full Noto TTCs) to prevent proprietary/copyleft license contamination
    // and accidental binary bloat.
    let explicit = env::var("MAIYULAO_EMBED_CJK_FONT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            panic!(
                "Feature `embedded-cjk-font` requires MAIYULAO_EMBED_CJK_FONT=/path/to/subset.ttf \
                 pointing to an OFL-licensed subset CJK font (<= 5 MiB). \
                 Automatic scanning of host system fonts is intentionally forbidden."
            )
        });

    let font_path = Path::new(&explicit);
    if !font_path.is_file() {
        panic!("MAIYULAO_EMBED_CJK_FONT does not exist or is not a file: '{explicit}'");
    }
    println!("cargo:rerun-if-changed={explicit}");
    let bytes = fs::read(font_path)
        .unwrap_or_else(|e| panic!("Failed reading MAIYULAO_EMBED_CJK_FONT '{explicit}': {e}"));
    if bytes.is_empty() {
        panic!("MAIYULAO_EMBED_CJK_FONT is empty: '{explicit}'");
    }
    if bytes.len() > MAX_EMBEDDED_FONT_BYTES {
        panic!(
            "MAIYULAO_EMBED_CJK_FONT '{}' is {} bytes, exceeding the {} byte (5 MiB) subset cap. \
             Subset an OFL font (e.g. Noto Sans SC subset) before embedding.",
            explicit,
            bytes.len(),
            MAX_EMBEDDED_FONT_BYTES
        );
    }
    fs::write(out_dir.join("embedded_cjk_font.bin"), &bytes)
        .expect("Failed writing embedded_cjk_font.bin");
    fs::write(out_dir.join("embedded_cjk_font_idx.txt"), "0")
        .expect("Failed writing embedded_cjk_font_idx.txt");
}
