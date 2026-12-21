//! Thin adapter over `acadrust::plot_style::PlotStyleTable` for `.ctb` & `.stb` plot styles.
//!
//! Replaces the legacy 363-line hand-rolled CTB parser (and its `k - 1` lineweight table
//! off-by-one bug) while preserving the 16 MB zlib-bomb pre-guard.

use acadrust::plot_style::PlotStyleTable;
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
pub type StbMap = HashMap<String, CtbStyle>;

const MAX_CTB_UNCOMPRESSED: usize = 16 * 1024 * 1024;

/// Reject zlib bombs expanding beyond 16 MB before delegating to `acadrust::plot_style::PlotStyleTable`.
fn verify_ctb_decompression_budget(raw: &[u8]) -> Result<(), String> {
    if raw.is_empty() {
        return Err("Empty CTB input".to_string());
    }
    if raw.len() > MAX_CTB_UNCOMPRESSED {
        return Err("CTB decompressed stream exceeds 16 MB safety limit".to_string());
    }
    let mut offsets: Vec<usize> = Vec::new();
    if raw.len() > 60 {
        offsets.push(60);
    }
    for marker in [
        b"\x78\x9c".as_slice(),
        b"\x78\x01".as_slice(),
        b"\x78\xda".as_slice(),
    ] {
        if let Some(pos) = memchr::memmem::find(raw, marker) {
            if !offsets.contains(&pos) {
                offsets.push(pos);
            }
        }
    }
    for off in offsets {
        let limit = MAX_CTB_UNCOMPRESSED as u64;
        let mut dec = ZlibDecoder::new(&raw[off..]).take(limit + 1);
        if let Ok(bytes) = std::io::copy(&mut dec, &mut std::io::sink()) {
            if bytes > limit {
                return Err("CTB decompressed stream exceeds 16 MB safety limit".to_string());
            }
            return Ok(());
        }
    }
    Ok(())
}

fn resolve_entry_style(table: &PlotStyleTable, entry: &acadrust::plot_style::PlotStyleEntry) -> Option<CtbStyle> {
    let rgb = entry.color.map(|[r, g, b]| (r, g, b));
    let scale = if table.apply_factor {
        table.scale_factor.max(0.0)
    } else {
        1.0
    };
    let lineweight_mm = if entry.lineweight == 0 || entry.lineweight == 255 {
        None
    } else {
        table
            .lineweights
            .get((entry.lineweight as usize).saturating_sub(1))
            .copied()
            .map(|v| v * scale)
            .filter(|&v| v.is_finite() && v > 0.0)
    };
    let grayscale = (entry.color_policy & 2) != 0;
    let screen = entry.screening.min(100);
    if rgb.is_some() || lineweight_mm.is_some() || grayscale || screen != 100 {
        Some(CtbStyle {
            rgb,
            lineweight_mm,
            grayscale,
            screen,
        })
    } else {
        None
    }
}

/// Convert an `acadrust::plot_style::PlotStyleTable` into the `aci (1..=255) -> CtbStyle` map.
///
/// Honors AutoCAD's `name="Color_N"` canonical ACI binding (real AutoCAD CTB files may list
/// slots in reverse order, e.g. slot 254 -> `Color_1`), AutoCAD's 1-based lineweight table
/// indexing (`lineweight = N` -> `table.lineweights[N - 1]`, with `0` / `255` meaning Use Object),
/// and `table.apply_factor` / `table.scale_factor` lineweight scaling.
pub fn ctb_map_from_table(table: &PlotStyleTable) -> CtbMap {
    let mut out = CtbMap::new();
    for (slot_aci, entry) in table.aci_entries.iter().enumerate().skip(1) {
        let aci: u16 = entry
            .name
            .trim()
            .strip_prefix("Color_")
            .or_else(|| entry.name.trim().strip_prefix("color_"))
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&n| (1..=255).contains(&n))
            .unwrap_or(slot_aci as u16);
        if let Some(style) = resolve_entry_style(table, entry) {
            out.insert(aci, style);
        }
    }
    out
}

/// Convert a named plot style table (`.stb`) into a lowercase-name -> `CtbStyle` map.
pub fn stb_map_from_table(table: &PlotStyleTable) -> StbMap {
    let mut out = StbMap::new();
    for (name, entry) in &table.named_entries {
        if let Some(style) = resolve_entry_style(table, entry) {
            out.insert(name.trim().to_ascii_lowercase(), style);
        }
    }
    out
}

/// Parse an AutoCAD `.stb` named plot style file using `acadrust::plot_style::PlotStyleTable`.
pub fn parse_stb_file(path: &Path) -> StbMap {
    let Ok(raw) = fs::read(path) else {
        return HashMap::new();
    };
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("style.stb");
    let Ok(table) = parse_ctb_bytes(name, &raw) else {
        return HashMap::new();
    };
    stb_map_from_table(&table)
}

/// Parse an AutoCAD `.ctb` / `.stb` byte stream using `acadrust::plot_style::PlotStyleTable`.
/// Accepts both standard PIA-compressed binary `.ctb`/`.stb` files and uncompressed PIA text payloads.
pub fn parse_ctb_bytes(name: &str, raw: &[u8]) -> Result<PlotStyleTable, String> {
    verify_ctb_decompression_budget(raw)?;
    if let Ok(t) = PlotStyleTable::from_bytes(name, raw) {
        return Ok(t);
    }
    // Plaintext PIA payload (e.g. uncompressed debug CTB): wrap in canonical 60-byte PIA header + zlib
    // and delegate to `acadrust::plot_style::PlotStyleTable::from_bytes`.
    if raw.windows(11).any(|w| w == b"plot_style{") {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;
        let mut enc = ZlibEncoder::new(vec![0; 60], Compression::default());
        enc.write_all(raw).map_err(|e| e.to_string())?;
        let mut wrapped = enc.finish().map_err(|e| e.to_string())?;
        let checksum = adler2::adler32_slice(&wrapped[60..]);
        let compressed_len = (wrapped.len() - 60) as u32;
        let prefix = if name.to_ascii_lowercase().ends_with(".stb") {
            b"PIAFILEVERSION_2.0,STBVER1,compress\r\npmzlibcodec"
        } else {
            b"PIAFILEVERSION_2.0,CTBVER1,compress\r\npmzlibcodec"
        };
        wrapped[..48].copy_from_slice(prefix);
        wrapped[48..52].copy_from_slice(&checksum.to_le_bytes());
        wrapped[52..56].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        wrapped[56..60].copy_from_slice(&compressed_len.to_le_bytes());
        return PlotStyleTable::from_bytes(name, &wrapped).map_err(|e| e.to_string());
    }
    Err("Failed to parse CTB/STB plot style table".to_string())
}

/// Parse an AutoCAD `.ctb` / `.stb` file using `acadrust::plot_style::PlotStyleTable`,
/// returning an explicit error when the file cannot be read or decoded (#7.8).
pub fn parse_ctb_file_checked(path: &Path) -> Result<CtbMap, String> {
    let raw = fs::read(path)
        .map_err(|e| format!("Failed to read CTB/STB '{}': {e}", path.display()))?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("style.ctb");
    let table = parse_ctb_bytes(name, &raw)?;
    let map = ctb_map_from_table(&table);
    if map.is_empty() {
        return Err(format!("CTB/STB '{}' contained no valid plot styles", path.display()));
    }
    Ok(map)
}

/// Parse an AutoCAD `.ctb` / `.stb` file using `acadrust::plot_style::PlotStyleTable`.
pub fn parse_ctb_file(path: &Path) -> CtbMap {
    parse_ctb_file_checked(path).unwrap_or_default()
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
                verify_ctb_decompression_budget(&raw).err().as_deref(),
                Some("CTB decompressed stream exceeds 16 MB safety limit")
            );
        }
    }

    #[test]
    fn test_ctb_real_autocad_encoding_black_slots_and_lineweights() {
        let sample = r#"
description="test
aci_table_available=TRUE
scale_factor=1.0
apply_factor=FALSE
custom_lineweight_display_units=0
custom_lineweight_table{
 0=0.0
 1=0.05
 2=0.09
 3=0.10
 4=0.13
 17=0.70
 18=0.80
 26=2.11
}
plot_style{
 254{
  name="Color_1
  color=-1023410176
  mode_color=-1023410176
  color_policy=5
  lineweight=5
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
  lineweight=19
  screen=95
 }
}
"#;
        let table = parse_ctb_bytes("test.ctb", sample.as_bytes())
            .expect("acadrust PlotStyleTable parse");
        let map = ctb_map_from_table(&table);
        // Slot 254 with name="Color_1" -> ACI 1; AutoCAD 1-based lineweight=5 -> custom_lineweight_table[4] = 0.13mm
        let c1 = map.get(&1).expect("ACI 1 missing");
        assert_eq!(c1.rgb, Some((0, 0, 0)));
        assert_eq!(c1.lineweight_mm, Some(0.13));
        assert_eq!(c1.screen, 80);
        assert!(map.get(&255).is_none(), "slot 254 must not map to ACI 255");

        // Color_2 uses OBJECT_COLOR2 (-1006632961) & lineweight=0 -> no override needed
        assert!(map.get(&2).is_none());

        // Color_3 uses mode_color -1024751852 (RGB 235,135,20), grayscale=true, lineweight=19 -> table[18]=0.80mm
        let c3 = map.get(&3).expect("ACI 3 missing");
        assert_eq!(c3.rgb, Some((235, 135, 20)));
        assert!(c3.grayscale);
        assert_eq!(c3.lineweight_mm, Some(0.80));
        assert_eq!(c3.screen, 95);
    }

    #[test]
    fn test_ctb_apply_factor_scales_lineweights_and_stb_named_entries() {
        let ctb_scaled = r#"
description="scaled
aci_table_available=TRUE
scale_factor=0.5
apply_factor=TRUE
custom_lineweight_display_units=0
custom_lineweight_table{
 0=0.40
}
plot_style{
 0{
  name="Color_1
  color=-1023410176
  mode_color=-1023410176
  color_policy=5
  lineweight=1
  screen=100
 }
}
"#;
        let table = parse_ctb_bytes("scaled.ctb", ctb_scaled.as_bytes()).expect("scaled ctb");
        let map = ctb_map_from_table(&table);
        let c1 = map.get(&1).expect("ACI 1");
        assert!(
            (c1.lineweight_mm.unwrap() - 0.20).abs() < 1e-4,
            "apply_factor=TRUE with scale_factor=0.5 must scale 0.40 -> 0.20, got {:?}",
            c1.lineweight_mm
        );

        let stb_sample = r#"
description="named stb
aci_table_available=FALSE
scale_factor=1.0
apply_factor=FALSE
custom_lineweight_display_units=0
custom_lineweight_table{
 0=0.50
}
plot_style{
 0{
  name="Heavy_Wall
  color=-1023410176
  mode_color=-1023410176
  color_policy=5
  lineweight=1
  screen=100
 }
}
"#;
        let stb_table = parse_ctb_bytes("arch.stb", stb_sample.as_bytes()).expect("stb parse");
        assert!(stb_table.is_stb);
        let stb_map = stb_map_from_table(&stb_table);
        let heavy = stb_map.get("heavy_wall").expect("named STB entry missing");
        assert_eq!(heavy.rgb, Some((0, 0, 0)));
        assert!((heavy.lineweight_mm.unwrap() - 0.50).abs() < 1e-4);
    }
}
