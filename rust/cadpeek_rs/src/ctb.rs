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

const OBJECT_COLOR: i64 = -1;
const OBJECT_COLOR2: i64 = -1_006_632_961; // 0xC3FFFFFF signed ("Use object color")

/// Default AutoCAD CTB lineweight table (`custom_lineweight_table` indices 0..=26, in mm).
const DEFAULT_CTB_LINEWEIGHTS: [f32; 27] = [
    0.00, 0.05, 0.09, 0.10, 0.13, 0.15, 0.18, 0.20, 0.25, 0.30, 0.35, 0.40, 0.45, 0.50, 0.53,
    0.60, 0.65, 0.70, 0.80, 0.90, 1.00, 1.06, 1.20, 1.40, 1.58, 2.00, 2.11,
];

/// AutoCAD CTB packed integer color (`color` + optional `mode_color`) -> optional RGB.
/// Per official AutoCAD CTB spec (matching `ezdxf.addons.acadctb`):
/// - `color == -1` (`OBJECT_COLOR`) or `-1006632961` (`0xC3FFFFFF`, `OBJECT_COLOR2`) => use object color (`None`).
/// - Otherwise `mode_color` (preferred when present) or `color` carries `(flag<<24)|(r<<16)|(g<<8)|b`
///   where `flag` is `0xC2` (TrueColor RGB) or `0xC3` (ACI/named color, e.g. `0xC3000000` = `-1023410176` = black).
fn decode_ctb_color(color_val: Option<i64>, mode_color_val: Option<i64>) -> Option<(u8, u8, u8)> {
    let raw_color = color_val.or(mode_color_val)?;
    if raw_color == OBJECT_COLOR || raw_color == OBJECT_COLOR2 {
        return None; // Use object color
    }
    let eff = match mode_color_val {
        Some(mc) if mc != OBJECT_COLOR && mc != OBJECT_COLOR2 => mc,
        _ => raw_color,
    };
    let u = eff as u32;
    let flag = (u >> 24) & 0xFF;
    if matches!(flag, 0xC0 | 0xC1 | 0xC2 | 0xC3) {
        let r = ((u >> 16) & 0xFF) as u8;
        let g = ((u >> 8) & 0xFF) as u8;
        let b = (u & 0xFF) as u8;
        return Some((r, g, b));
    }
    None
}

/// Extract 1-based ACI (1..=255) from a CTB style `name="Color_<N>` entry.
fn parse_aci_from_style_name(name: &str) -> Option<u16> {
    let clean = name.trim().trim_matches('"').trim();
    let rest = clean
        .strip_prefix("Color_")
        .or_else(|| clean.strip_prefix("color_"))
        .or_else(|| clean.strip_prefix("COLOR_"))?;
    let n: u16 = rest.trim().parse().ok()?;
    (1..=255).contains(&n).then_some(n)
}

/// Parse an AutoCAD `.ctb` file into an `aci (1..=255) -> CtbStyle` map.
pub fn parse_ctb_file(path: &Path) -> CtbMap {
    let Ok(raw) = fs::read(path) else {
        return HashMap::new();
    };
    let Ok(text) = decompress_ctb_text(&raw) else {
        return HashMap::new();
    };
    parse_ctb_text(&text)
}

fn parse_ctb_text(text: &str) -> CtbMap {
    // Keyed by explicit left-hand index (e.g. `26=2.11`, `0=0.0`), initialized with AutoCAD defaults.
    let mut lw_table: HashMap<usize, f32> = DEFAULT_CTB_LINEWEIGHTS
        .iter()
        .enumerate()
        .map(|(i, &v)| (i, v))
        .collect();
    let mut in_lw_table = false;
    let mut in_plot_style = false;
    let mut cur_idx: Option<u16> = None;
    let mut cur_name_aci: Option<u16> = None;
    let mut cur_color_raw: Option<i64> = None;
    let mut cur_mode_color_raw: Option<i64> = None;
    let mut cur_lw_idx: Option<usize> = None;
    let mut cur_gray = false;
    let mut cur_screen: u8 = 100;
    let mut depth: i32 = 0;
    let mut out: CtbMap = HashMap::new();

    #[allow(clippy::too_many_arguments)]
    let flush_cur = |out: &mut CtbMap,
                     idx: Option<u16>,
                     name_aci: Option<u16>,
                     color_raw: Option<i64>,
                     mode_color_raw: Option<i64>,
                     lw_idx: Option<usize>,
                     gray: bool,
                     screen: u8,
                     lw_table: &HashMap<usize, f32>| {
        // Prefer `name="Color_<N>` because real AutoCAD CTBs store `plot_style` slots out-of-order
        // (e.g., slot `254` can be `name="Color_1"`). Fall back to `slot + 1` only if name lacks it.
        let aci_opt = name_aci.or_else(|| idx.map(|i| i.saturating_add(1)));
        if let Some(aci) = aci_opt {
            if (1..=255).contains(&aci) {
                let rgb = decode_ctb_color(color_raw, mode_color_raw);
                // `lineweight=0` means "Use object lineweight"; indices 1..N index `custom_lineweight_table` directly.
                let lw_mm = lw_idx
                    .filter(|&k| k > 0)
                    .and_then(|k| lw_table.get(&k).copied())
                    .filter(|&v| v > 0.0);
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
            if let Some((lhs, rhs)) = ln.split_once('=') {
                if let (Ok(k), Ok(v)) = (lhs.trim().parse::<usize>(), rhs.trim().parse::<f32>()) {
                    lw_table.insert(k, v);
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
                cur_name_aci = None;
                cur_color_raw = None;
                cur_mode_color_raw = None;
                cur_lw_idx = None;
                cur_gray = false;
                cur_screen = 100;
            }
            continue;
        }
        if ln == "}" {
            if depth == 2 {
                flush_cur(
                    &mut out,
                    cur_idx,
                    cur_name_aci,
                    cur_color_raw,
                    cur_mode_color_raw,
                    cur_lw_idx,
                    cur_gray,
                    cur_screen,
                    &lw_table,
                );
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
                    "name" => {
                        if let Some(a) = parse_aci_from_style_name(v) {
                            cur_name_aci = Some(a);
                        }
                    }
                    "color" => {
                        if let Ok(n) = v.parse::<i64>() {
                            cur_color_raw = Some(n);
                        }
                    }
                    "mode_color" => {
                        if let Ok(n) = v.parse::<i64>() {
                            cur_mode_color_raw = Some(n);
                        }
                    }
                    "color_policy" => {
                        if let Ok(p) = v.parse::<u32>() {
                            cur_gray = (p & 2) != 0;
                        }
                    }
                    "screen" | "screening" => {
                        if let Ok(s) = v.parse::<u8>() {
                            cur_screen = s.min(100);
                        }
                    }
                    "lineweight" => {
                        if let Ok(li) = v.parse::<usize>() {
                            cur_lw_idx = Some(li);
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

    #[test]
    fn test_ctb_real_autocad_encoding_black_slots_and_lineweights() {
        let sample = r#"
filetype="ctb
custom_lineweight_table{
 26=2.11
 18=0.80
 0=0.0
 4=0.13
}
plot_style{
 254{
  name="Color_1
  color=-1023410176
  mode_color=-1023410176
  color_policy=5
  lineweight=4
  screen=80
 }
 253{
  name="Color_2
  color=-1006632961
  mode_color=-1006632961
  color_policy=1
  lineweight=0
  screen=100
 }
 0{
  name="Color_3
  color=-1006665984
  mode_color=-1024751852
  color_policy=3
  lineweight=18
  screen=95
 }
}
"#;
        let map = parse_ctb_text(sample);
        // Slot 254 with name="Color_1" -> ACI 1 (NOT 255!), 0xC3000000 -> pure black (0,0,0), lw[4] = 0.13mm
        let c1 = map.get(&1).expect("ACI 1 missing");
        assert_eq!(c1.rgb, Some((0, 0, 0)));
        assert_eq!(c1.lineweight_mm, Some(0.13));
        assert_eq!(c1.screen, 80);
        assert!(map.get(&255).is_none(), "slot 254 must not map to ACI 255");

        // Color_2 uses OBJECT_COLOR2 (-1006632961) & lineweight=0 -> no override needed
        assert!(map.get(&2).is_none());

        // Color_3 uses mode_color -1024751852 (0xC2EB8714 -> RGB 235,135,20), grayscale=true, lw[18]=0.80mm
        let c3 = map.get(&3).expect("ACI 3 missing");
        assert_eq!(c3.rgb, Some((235, 135, 20)));
        assert!(c3.grayscale);
        assert_eq!(c3.lineweight_mm, Some(0.80));
        assert_eq!(c3.screen, 95);
    }
}
