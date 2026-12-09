//! Pure-Rust AutoCAD `.ctb` (Color-Dependent Plot Style Table) parser.
//!
//! Supports both zlib-compressed binary `.ctb` (AutoCAD 60-byte / 64-bit 72-byte headers)
//! and plain-text `.ctb` files using `flate2` (zero Python / `ezdxf` dependency).

use flate2::read::ZlibDecoder;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct CtbStyle {
    pub rgb: Option<(u8, u8, u8)>,
    pub lineweight_mm: Option<f32>,
    pub grayscale: bool,
    pub screen: u8,
}

pub type CtbMap = HashMap<u16, CtbStyle>;

const MAX_CTB_UNCOMPRESSED: usize = 16 * 1024 * 1024;

fn decompress_ctb_text(raw: &[u8]) -> Result<String, String> {
    if raw.is_empty() {
        return Err("Empty CTB input".to_string());
    }
    let mut offsets: Vec<usize> = Vec::new();
    if raw.len() > 60 {
        offsets.push(60);
    }
    for marker in [b"\x78\x9c".as_slice(), b"\x78\x01".as_slice(), b"\x78\xda".as_slice()] {
        if let Some(pos) = raw.windows(2).position(|w| w == marker) {
            if !offsets.contains(&pos) {
                offsets.push(pos);
            }
        }
    }
    for off in offsets {
        let mut dec = ZlibDecoder::new(&raw[off..]).take(MAX_CTB_UNCOMPRESSED as u64 + 1);
        let mut buf = Vec::new();
        if dec.read_to_end(&mut buf).is_ok() {
            if buf.len() > MAX_CTB_UNCOMPRESSED {
                return Err("CTB decompressed stream exceeds 16 MB safety limit".to_string());
            }
            while buf.last() == Some(&0) {
                buf.pop();
            }
            let txt = String::from_utf8_lossy(&buf).into_owned();
            if txt.contains("plot_style") || txt.contains("aci_table") {
                return Ok(txt);
            }
        }
    }
    if raw.len() > MAX_CTB_UNCOMPRESSED {
        return Err("CTB decompressed stream exceeds 16 MB safety limit".to_string());
    }
    let plain = String::from_utf8_lossy(raw).into_owned();
    if plain.contains("plot_style") || plain.contains("aci_table") {
        Ok(plain)
    } else {
        Err("Unrecognized CTB format".to_string())
    }
}

/// AutoCAD CTB packed integer color (group `color` / `mode_color`) -> optional RGB.
fn decode_ctb_color(val: i64) -> Option<(u8, u8, u8)> {
    // AutoCAD stores negative/packed 32-bit values; high byte 0xC2 = TrueColor/RGB, 0xC3 = object color
    let u = val as u32;
    let flag = (u >> 24) & 0xFF;
    if flag == 0xC3 || flag == 0x00 && val == -1 {
        return None; // Use object color
    }
    if flag == 0xC2 || flag == 0xC0 || flag == 0xC1 {
        let r = ((u >> 16) & 0xFF) as u8;
        let g = ((u >> 8) & 0xFF) as u8;
        let b = (u & 0xFF) as u8;
        return Some((r, g, b));
    }
    None
}

/// Parse an AutoCAD `.ctb` file into an `aci (1..=255) -> CtbStyle` map.
pub fn parse_ctb_file(path: &Path) -> CtbMap {
    let Ok(raw) = fs::read(path) else {
        return HashMap::new();
    };
    let Ok(text) = decompress_ctb_text(&raw) else {
        return HashMap::new();
    };

    // Standard AutoCAD CTB lineweight table indices (mm)
    let mut lw_table: Vec<f32> = Vec::new();
    let mut in_lw_table = false;
    let mut in_plot_style = false;
    let mut cur_idx: Option<u16> = None;
    let mut cur_color: Option<(u8, u8, u8)> = None;
    let mut cur_lw_idx: Option<usize> = None;
    let mut cur_gray = false;
    let mut cur_screen: u8 = 100;
    let mut depth: i32 = 0;
    let mut out: CtbMap = HashMap::new();

    let flush_cur = |out: &mut CtbMap,
                     idx: Option<u16>,
                     rgb: Option<(u8, u8, u8)>,
                     lw_idx: Option<usize>,
                     gray: bool,
                     screen: u8,
                     lw_table: &[f32]| {
        if let Some(i) = idx {
            let aci = i + 1;
            if (1..=255).contains(&aci) {
                let lw_mm = lw_idx.and_then(|k| lw_table.get(k).copied()).filter(|&v| v > 0.0);
                if rgb.is_some() || lw_mm.is_some() || gray || screen != 100 {
                    out.insert(
                        aci,
                        CtbStyle {
                            rgb,
                            lineweight_mm: lw_mm,
                            grayscale: gray,
                            screen,
                        },
                    );
                }
            }
        }
    };

    for raw_ln in text.lines() {
        let ln = raw_ln.trim();
        if ln.is_empty() {
            continue;
        }
        if ln.starts_with("custom_lineweight_table") {
            in_lw_table = true;
            continue;
        }
        if in_lw_table {
            if ln == "}" {
                in_lw_table = false;
                continue;
            }
            if let Some((_, rhs)) = ln.split_once('=') {
                if let Ok(v) = rhs.trim().parse::<f32>() {
                    lw_table.push(v);
                }
            }
            continue;
        }
        if ln.starts_with("plot_style{") || ln == "plot_style" {
            in_plot_style = true;
            depth = if ln.contains('{') { 1 } else { 0 };
            continue;
        }
        if !in_plot_style {
            continue;
        }
        if ln.ends_with('{') {
            depth += 1;
            if depth == 2 {
                let head = ln.trim_end_matches('{').trim();
                cur_idx = head.parse::<u16>().ok();
                cur_color = None;
                cur_lw_idx = None;
                cur_gray = false;
                cur_screen = 100;
            }
            continue;
        }
        if ln == "}" {
            if depth == 2 {
                flush_cur(&mut out, cur_idx, cur_color, cur_lw_idx, cur_gray, cur_screen, &lw_table);
                cur_idx = None;
            }
            depth -= 1;
            if depth <= 0 {
                in_plot_style = false;
            }
            continue;
        }
        if depth == 2 {
            if let Some((k, v)) = ln.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                match k {
                    "color" => {
                        if let Ok(n) = v.parse::<i64>() {
                            cur_color = decode_ctb_color(n);
                        }
                    }
                    "color_policy" => {
                        if let Ok(p) = v.parse::<u32>() {
                            cur_gray = (p & 2) != 0;
                        }
                    }
                    "screening" => {
                        if let Ok(s) = v.parse::<u8>() {
                            cur_screen = s.min(100);
                        }
                    }
                    "lineweight" => {
                        if let Ok(li) = v.parse::<usize>() {
                            if li > 0 {
                                cur_lw_idx = Some(li - 1);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn test_ctb_zlib_bomb_rejected_above_16mb() {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        let chunk = vec![b'a'; 1024 * 1024];
        for _ in 0..17 {
            let _ = enc.write_all(&chunk);
        }
        if let Ok(compressed) = enc.finish() {
            let mut raw = vec![0u8; 60];
            raw.extend_from_slice(&compressed);
            assert_eq!(
                decompress_ctb_text(&raw).err().as_deref(),
                Some("CTB decompressed stream exceeds 16 MB safety limit")
            );
        }
    }
}
