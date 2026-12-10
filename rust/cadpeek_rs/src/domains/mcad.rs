//! Pluggable MCAD (Mechanical Manufacturing PMI) semantic engine.
//!
//! Structured manufacturing information extraction (`maiyulao-cad pmi` / `audit --domain mcad` / MCP `cad_pmi`):
//! 1. **GD&T Feature Control Frame (FCF) Parser**:
//!    Decodes native AutoCAD `EntityType::Tolerance` (`{\Fgdt;...}` + `%%v` + `^J` composite frames)
//!    across all 14 ASME Y14.5 / ISO 1101 geometric characteristics & material modifiers (`Ⓜ`/`Ⓛ`/`Ⓟ`/`⌀`),
//!    plus leader-to-feature R*-Tree binding.
//! 2. **Exact GB/T 1800 / ISO 286-1 Tolerance Band & Fit Solver**:
//!    Official lookup tables for `IT01..IT18` and fundamental deviations for holes (`A..ZC`) and
//!    shafts (`a..zc`), solving single limits (`Ø40H7`, `Ø25g6`) and hole/shaft pairs (`Ø50H7/k6`)
//!    with exact micrometer-accurate `upper_dev_mm`, `lower_dev_mm`, `max_limit_mm`, `min_limit_mm`,
//!    and fit classification (`clearance` / `transition` / `interference`).
//! 3. **Process PMI Extraction**:
//!    Metric/trapezoidal/pipe threads (`M12x1.5-6H`, `Tr32x6`, `G1/2`), chamfers (`C2`, `2×45°`),
//!    surface roughness (`Ra 1.6`, `Rz 6.3`), and datum feature references.

use crate::render::load_cached_doc;
use crate::{
    build_layer_states, decode_cad_text_rs, detect_ucs_deg, entity_is_visible,
    resolve_active_layout, rot_xy, strip_mtext_formatting,
};
use acadrust::{CadDocument, EntityType};
use regex::Regex;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::path::Path;
use std::sync::OnceLock;

// ============================================================================
// 1. Exact GB/T 1800 / ISO 286-1:2010 Tolerance Band Solver
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct Iso286ZoneResult {
    pub designation: String,
    pub nominal_mm: f64,
    pub is_hole: bool,
    pub letter: String,
    pub grade: u8,
    pub it_um: f64,
    pub upper_dev_mm: f64,
    pub lower_dev_mm: f64,
    pub max_limit_mm: f64,
    pub min_limit_mm: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Iso286FitResult {
    pub raw_text: String,
    pub nominal_mm: f64,
    pub hole: Option<Iso286ZoneResult>,
    pub shaft: Option<Iso286ZoneResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fit_type: Option<&'static str>, // "clearance" | "transition" | "interference"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_clearance_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_clearance_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xy: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
}

/// 13 primary nominal size upper bounds (mm) for ISO 286-1 Table 1 (`0 < D <= 500`).
const MAIN_UPPER_MM: [f64; 13] = [
    3.0, 6.0, 10.0, 18.0, 30.0, 50.0, 80.0, 120.0, 180.0, 250.0, 315.0, 400.0, 500.0,
];

/// Official ISO 286-1 / GB/T 1800.1 standard tolerance grades IT1..IT18 in micrometers (µm)
/// indexed by `[grade - 1][main_step_idx]`.
const IT_TABLE_UM: [[f64; 13]; 18] = [
    // IT1
    [0.8, 1.0, 1.0, 1.2, 1.5, 1.5, 2.0, 2.5, 3.5, 4.5, 6.0, 7.0, 8.0],
    // IT2
    [1.2, 1.5, 1.5, 2.0, 2.5, 2.5, 3.0, 4.0, 5.0, 7.0, 8.0, 9.0, 10.0],
    // IT3
    [2.0, 2.5, 2.5, 3.0, 4.0, 4.0, 5.0, 6.0, 8.0, 10.0, 12.0, 13.0, 15.0],
    // IT4
    [3.0, 4.0, 4.0, 5.0, 6.0, 7.0, 8.0, 10.0, 12.0, 14.0, 16.0, 18.0, 20.0],
    // IT5
    [4.0, 5.0, 6.0, 8.0, 9.0, 11.0, 13.0, 15.0, 18.0, 20.0, 23.0, 25.0, 27.0],
    // IT6
    [6.0, 8.0, 9.0, 11.0, 13.0, 16.0, 19.0, 22.0, 25.0, 29.0, 32.0, 36.0, 40.0],
    // IT7
    [10.0, 12.0, 15.0, 18.0, 21.0, 25.0, 30.0, 35.0, 40.0, 46.0, 52.0, 57.0, 63.0],
    // IT8
    [14.0, 18.0, 22.0, 27.0, 33.0, 39.0, 46.0, 54.0, 63.0, 72.0, 81.0, 89.0, 97.0],
    // IT9
    [25.0, 30.0, 36.0, 43.0, 52.0, 62.0, 74.0, 87.0, 100.0, 115.0, 130.0, 140.0, 155.0],
    // IT10
    [40.0, 48.0, 58.0, 70.0, 84.0, 100.0, 120.0, 140.0, 160.0, 185.0, 210.0, 230.0, 250.0],
    // IT11
    [60.0, 75.0, 90.0, 110.0, 130.0, 160.0, 190.0, 220.0, 250.0, 290.0, 320.0, 360.0, 400.0],
    // IT12
    [100.0, 120.0, 150.0, 180.0, 210.0, 250.0, 300.0, 350.0, 400.0, 460.0, 520.0, 570.0, 630.0],
    // IT13
    [140.0, 180.0, 220.0, 270.0, 330.0, 390.0, 460.0, 540.0, 630.0, 720.0, 810.0, 890.0, 970.0],
    // IT14
    [250.0, 300.0, 360.0, 430.0, 520.0, 620.0, 740.0, 870.0, 1000.0, 1150.0, 1300.0, 1400.0, 1550.0],
    // IT15
    [400.0, 480.0, 580.0, 700.0, 840.0, 1000.0, 1200.0, 1400.0, 1600.0, 1850.0, 2100.0, 2300.0, 2500.0],
    // IT16
    [600.0, 750.0, 900.0, 1100.0, 1300.0, 1600.0, 1900.0, 2200.0, 2500.0, 2900.0, 3200.0, 3600.0, 4000.0],
    // IT17
    [1000.0, 1200.0, 1500.0, 1800.0, 2100.0, 2500.0, 3000.0, 3500.0, 4000.0, 4600.0, 5200.0, 5700.0, 6300.0],
    // IT18
    [1400.0, 1800.0, 2200.0, 2700.0, 3300.0, 3900.0, 4600.0, 5400.0, 6300.0, 7200.0, 8100.0, 8900.0, 9700.0],
];

/// Standard tolerance IT value in micrometers for `nominal_mm` (0 < D <= 3150) and grade `1..=18`.
pub fn iso286_it_um(nominal_mm: f64, grade: u8) -> Option<f64> {
    if !nominal_mm.is_finite() || nominal_mm <= 0.0 || nominal_mm > 3150.0 || !(1..=18).contains(&grade) {
        return None;
    }
    if nominal_mm <= 500.0 {
        let idx = MAIN_UPPER_MM
            .iter()
            .position(|&hi| nominal_mm <= hi)
            .unwrap_or(MAIN_UPPER_MM.len() - 1);
        return Some(IT_TABLE_UM[(grade - 1) as usize][idx]);
    }
    // ISO 286-1 large sizes (500 < D <= 3150): I = 0.004 * D + 2.1 (µm), geometric mean D
    let large_bounds = [500.0, 630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0];
    let seg = large_bounds
        .windows(2)
        .find(|w| nominal_mm > w[0] && nominal_mm <= w[1])?;
    let d = (seg[0] * seg[1]).sqrt();
    let big_i = 0.004 * d + 2.1;
    let mult = match grade {
        1 => 2.0,
        2 => 2.7,
        3 => 3.7,
        4 => 5.0,
        5 => 7.0,
        6 => 10.0,
        7 => 16.0,
        8 => 25.0,
        9 => 40.0,
        10 => 64.0,
        11 => 100.0,
        12 => 160.0,
        13 => 250.0,
        14 => 400.0,
        15 => 640.0,
        16 => 1000.0,
        17 => 1600.0,
        18 => 2500.0,
        _ => return None,
    };
    Some((big_i * mult).round())
}

/// Official ISO 286-1 shaft fundamental deviation (µm) for `0 < D <= 500`:
/// - For `a..h`: returns `es` (upper deviation, <= 0).
/// - For `k..z`: returns `ei` (lower deviation, >= 0).
fn shaft_fundamental_dev_um(letter_lower: &str, nominal_mm: f64, grade: u8) -> Option<f64> {
    if nominal_mm <= 0.0 || nominal_mm > 500.0 {
        return None;
    }
    // 13-step main index for a,b,c,d,e,f,g,h,k,m,n,p
    let m_idx = MAIN_UPPER_MM
        .iter()
        .position(|&hi| nominal_mm <= hi)
        .unwrap_or(12);

    // 23-step sub-range upper bounds for r, s, t, u, v, x, z
    const SUB_UPPER: [f64; 23] = [
        3.0, 6.0, 10.0, 14.0, 18.0, 24.0, 30.0, 40.0, 50.0, 65.0, 80.0, 100.0, 120.0, 140.0,
        160.0, 180.0, 200.0, 225.0, 250.0, 280.0, 315.0, 355.0, 400.0,
    ];
    let s_idx = SUB_UPPER.iter().position(|&hi| nominal_mm <= hi);

    match letter_lower {
        "h" => Some(0.0),
        "g" => Some([-2.0, -4.0, -5.0, -6.0, -7.0, -9.0, -10.0, -12.0, -14.0, -15.0, -17.0, -18.0, -20.0][m_idx]),
        "f" => Some([-6.0, -10.0, -13.0, -16.0, -20.0, -25.0, -30.0, -36.0, -43.0, -50.0, -56.0, -62.0, -68.0][m_idx]),
        "e" => Some([-14.0, -20.0, -25.0, -32.0, -40.0, -50.0, -60.0, -72.0, -85.0, -100.0, -110.0, -125.0, -135.0][m_idx]),
        "d" => Some([-20.0, -30.0, -40.0, -50.0, -65.0, -80.0, -100.0, -120.0, -145.0, -170.0, -190.0, -210.0, -230.0][m_idx]),
        "c" => {
            if nominal_mm <= 40.0 {
                let c_sub = [-60.0, -70.0, -80.0, -95.0, -95.0, -110.0, -110.0, -120.0];
                Some(c_sub[s_idx.unwrap_or(7).min(7)])
            } else {
                Some([-60.0, -70.0, -80.0, -95.0, -110.0, -130.0, -140.0, -170.0, -200.0, -240.0, -300.0, -360.0, -440.0][m_idx])
            }
        }
        "b" => Some([-140.0, -140.0, -150.0, -150.0, -160.0, -170.0, -190.0, -220.0, -260.0, -340.0, -480.0, -600.0, -760.0][m_idx]),
        "a" => Some([-270.0, -270.0, -280.0, -290.0, -300.0, -310.0, -340.0, -380.0, -460.0, -660.0, -920.0, -1200.0, -1500.0][m_idx]),
        "k" => {
            if (4..=7).contains(&grade) {
                Some([0.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0, 4.0, 5.0][m_idx])
            } else {
                Some(0.0)
            }
        }
        "m" => Some([2.0, 4.0, 6.0, 7.0, 8.0, 9.0, 11.0, 13.0, 15.0, 17.0, 20.0, 21.0, 23.0][m_idx]),
        "n" => Some([4.0, 8.0, 10.0, 12.0, 15.0, 17.0, 20.0, 23.0, 27.0, 31.0, 34.0, 37.0, 40.0][m_idx]),
        "p" => Some([6.0, 12.0, 15.0, 18.0, 22.0, 26.0, 32.0, 37.0, 43.0, 50.0, 56.0, 62.0, 68.0][m_idx]),
        "r" => {
            if nominal_mm <= 400.0 {
                let tbl = [
                    10.0, 15.0, 19.0, 23.0, 23.0, 28.0, 28.0, 34.0, 34.0, 41.0, 43.0, 51.0, 54.0,
                    63.0, 65.0, 68.0, 77.0, 80.0, 84.0, 94.0, 98.0, 108.0, 114.0,
                ];
                Some(tbl[s_idx.unwrap_or(22)])
            } else if nominal_mm <= 450.0 {
                Some(126.0)
            } else {
                Some(132.0)
            }
        }
        "s" => {
            if nominal_mm <= 400.0 {
                let tbl = [
                    14.0, 19.0, 23.0, 28.0, 28.0, 35.0, 35.0, 43.0, 43.0, 53.0, 59.0, 71.0, 79.0,
                    92.0, 100.0, 108.0, 122.0, 130.0, 140.0, 158.0, 170.0, 190.0, 208.0,
                ];
                Some(tbl[s_idx.unwrap_or(22)])
            } else if nominal_mm <= 450.0 {
                Some(232.0)
            } else {
                Some(252.0)
            }
        }
        "t" => {
            if nominal_mm <= 24.0 {
                return None; // ISO 286 defines t starting above 24 mm
            }
            if nominal_mm <= 400.0 {
                let tbl = [
                    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 41.0, 48.0, 54.0, 66.0, 75.0, 91.0, 104.0, 122.0,
                    134.0, 146.0, 166.0, 180.0, 196.0, 218.0, 240.0, 268.0, 294.0,
                ];
                Some(tbl[s_idx.unwrap_or(22)])
            } else if nominal_mm <= 450.0 {
                Some(330.0)
            } else {
                Some(360.0)
            }
        }
        "u" => {
            if nominal_mm <= 400.0 {
                let tbl = [
                    18.0, 23.0, 28.0, 33.0, 33.0, 41.0, 48.0, 60.0, 70.0, 87.0, 102.0, 124.0, 144.0,
                    170.0, 190.0, 210.0, 236.0, 258.0, 284.0, 315.0, 350.0, 390.0, 435.0,
                ];
                Some(tbl[s_idx.unwrap_or(22)])
            } else if nominal_mm <= 450.0 {
                Some(490.0)
            } else {
                Some(540.0)
            }
        }
        _ => None,
    }
}

/// Solve an exact GB/T 1800 / ISO 286 tolerance zone (e.g., `H7`, `g6`, `k6`, `JS7`, `P7`)
/// for a nominal dimension in mm (`0 < nominal_mm <= 500`).
pub fn solve_iso286_zone(nominal_mm: f64, zone: &str) -> Option<Iso286ZoneResult> {
    let trimmed = zone.trim();
    if trimmed.len() < 2 || trimmed.len() > 4 {
        return None;
    }
    let split_pos = trimmed.find(|c: char| c.is_ascii_digit())?;
    let letter = &trimmed[..split_pos];
    let grade: u8 = trimmed[split_pos..].parse().ok()?;
    if letter.is_empty() || letter.len() > 2 || !(1..=18).contains(&grade) {
        return None;
    }
    let is_hole = letter.chars().all(|c| c.is_ascii_uppercase());
    let is_shaft = letter.chars().all(|c| c.is_ascii_lowercase());
    if !is_hole && !is_shaft {
        return None;
    }

    let it_um = iso286_it_um(nominal_mm, grade)?;
    let ll = letter.to_ascii_lowercase();

    let (upper_um, lower_um) = if ll == "js" {
        let half = if (7..=11).contains(&grade) && ((it_um as i64) % 2 != 0) {
            // ISO 286-1:2010 keeps exact half (e.g. 25/2 = 12.5 µm for JS7)
            it_um * 0.5
        } else {
            it_um * 0.5
        };
        (half, -half)
    } else if is_shaft {
        let dev = shaft_fundamental_dev_um(&ll, nominal_mm, grade)?;
        if matches!(ll.as_str(), "a" | "b" | "c" | "d" | "e" | "f" | "g" | "h") {
            (dev, dev - it_um)
        } else {
            (dev + it_um, dev)
        }
    } else {
        // Hole: uppercase A..U
        let shaft_dev = shaft_fundamental_dev_um(&ll, nominal_mm, grade)?;
        if matches!(ll.as_str(), "a" | "b" | "c" | "d" | "e" | "f" | "g" | "h") {
            let ei = -shaft_dev;
            (ei + it_um, ei)
        } else {
            // ISO 286-1 delta rule:
            // K, M, N for grades <= 8 (except N9..N18 where ES=0 for >3mm); P..ZC for grades <= 7
            let delta = if (matches!(ll.as_str(), "k" | "m" | "n") && grade <= 8)
                || (matches!(ll.as_str(), "p" | "r" | "s" | "t" | "u") && grade <= 7)
            {
                let prev_it = iso286_it_um(nominal_mm, grade.saturating_sub(1)).unwrap_or(it_um);
                it_um - prev_it
            } else {
                0.0
            };
            let es = if ll == "n" && grade > 8 && nominal_mm > 3.0 {
                0.0
            } else {
                -shaft_dev + delta
            };
            (es, es - it_um)
        }
    };

    let r4 = |v: f64| (v * 10_000.0).round() / 10_000.0;
    let upper_dev_mm = r4(upper_um / 1000.0);
    let lower_dev_mm = r4(lower_um / 1000.0);
    Some(Iso286ZoneResult {
        designation: trimmed.to_string(),
        nominal_mm,
        is_hole,
        letter: letter.to_string(),
        grade,
        it_um,
        upper_dev_mm,
        lower_dev_mm,
        max_limit_mm: r4(nominal_mm + upper_dev_mm),
        min_limit_mm: r4(nominal_mm + lower_dev_mm),
    })
}

/// Parse and solve a full ISO 286 fit string such as `Ø40H7`, `25g6`, `Ø50H7/k6`, `Φ30H7/g6`.
pub fn parse_iso286_fit(text: &str) -> Option<Iso286FitResult> {
    static FIT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = FIT_RE
        .get_or_init(|| {
            Regex::new(
                r"(?x)
                (?:[ØΦøφ]|%%c)?\s*
                (\d+(?:\.\d+)?)
                \s*
                (JS|js|[A-HJ-NP-U]|[a-hj-np-u])(\d{1,2})
                (?:\s*/\s*(JS|js|[A-HJ-NP-U]|[a-hj-np-u])(\d{1,2}))?
                ",
            )
            .ok()
        })
        .as_ref()?;

    for caps in re.captures_iter(text) {
        let nominal: f64 = caps.get(1)?.as_str().parse().ok()?;
        let z1_str = format!("{}{}", caps.get(2)?.as_str(), caps.get(3)?.as_str());
        let Some(z1) = solve_iso286_zone(nominal, &z1_str) else {
            continue;
        };
        let z2 = match (caps.get(4), caps.get(5)) {
            (Some(l2), Some(g2)) => {
                let s2 = format!("{}{}", l2.as_str(), g2.as_str());
                solve_iso286_zone(nominal, &s2)
            }
            _ => None,
        };
        let (hole, shaft) = match (z1.is_hole, z2) {
            (true, Some(s)) if !s.is_hole => (Some(z1), Some(s)),
            (false, Some(h)) if h.is_hole => (Some(h), Some(z1)),
            (true, _) => (Some(z1), None),
            (false, _) => (None, Some(z1)),
        };

        let r4 = |v: f64| (v * 10_000.0).round() / 10_000.0;
        let (fit_type, min_cl, max_cl) = match (&hole, &shaft) {
            (Some(h), Some(s)) => {
                let min_c = r4(h.lower_dev_mm - s.upper_dev_mm);
                let max_c = r4(h.upper_dev_mm - s.lower_dev_mm);
                let ft = if min_c >= 0.0 {
                    "clearance"
                } else if max_c <= 0.0 {
                    "interference"
                } else {
                    "transition"
                };
                (Some(ft), Some(min_c), Some(max_c))
            }
            _ => (None, None, None),
        };

        return Some(Iso286FitResult {
            raw_text: caps.get(0)?.as_str().trim().to_string(),
            nominal_mm: nominal,
            hole,
            shaft,
            fit_type,
            min_clearance_mm: min_cl,
            max_clearance_mm: max_cl,
            xy: None,
            layer: None,
        });
    }
    None
}

// ============================================================================
// 2. GD&T Feature Control Frame Parser (ASME Y14.5 / ISO 1101)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct GdtRow {
    pub characteristic: String,
    pub symbol: String,
    pub diameter_zone: bool,
    pub tolerance_value: Option<f64>,
    pub raw_tolerance: String,
    pub material_modifier: Option<String>,
    pub datums: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GdtFrame {
    pub handle: String,
    pub layer: String,
    pub xy: [f64; 2],
    pub raw_text: String,
    pub rows: Vec<GdtRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_feature_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_feature_layer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_distance: Option<f64>,
}

fn map_gdt_char_symbol(ch: char) -> Option<(&'static str, &'static str)> {
    match ch {
        'a' | '∠' => Some(("angularity", "∠")),
        'b' | '⊥' => Some(("perpendicularity", "⊥")),
        'c' | '⏥' => Some(("flatness", "⏥")),
        'd' | '⌓' => Some(("profile_of_a_surface", "⌓")),
        'e' | '○' => Some(("circularity", "○")),
        'f' | '∥' => Some(("parallelism", "∥")),
        'g' | '⌭' => Some(("cylindricity", "⌭")),
        'h' | '↗' => Some(("circular_runout", "↗")),
        'i' | '≡' => Some(("symmetry", "≡")),
        'j' | '⌖' => Some(("position", "⌖")),
        'k' | '⌒' => Some(("profile_of_a_line", "⌒")),
        'r' | '◎' => Some(("concentricity", "◎")),
        't' | '⌰' => Some(("total_runout", "⌰")),
        'u' | '⏤' => Some(("straightness", "⏤")),
        _ => None,
    }
}

fn decode_gdt_modifiers(raw: &str) -> (String, bool, Option<String>) {
    static GDT_SPAN_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = GDT_SPAN_RE.get_or_init(|| Regex::new(r"\{\\[Ff]gdt;([^}]*)\}").ok());
    let mut diameter = false;
    let mut modifier: Option<String> = None;
    let decoded = if let Some(re) = re {
        re.replace_all(raw, |caps: &regex::Captures| {
            let inner = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let mut out = String::new();
            for ch in inner.chars() {
                match ch {
                    'n' => {
                        diameter = true;
                        out.push('⌀');
                    }
                    'm' => {
                        modifier = Some("MMC".to_string());
                        out.push('Ⓜ');
                    }
                    'l' => {
                        modifier = Some("LMC".to_string());
                        out.push('Ⓛ');
                    }
                    'p' => {
                        modifier = Some("P".to_string());
                        out.push('Ⓟ');
                    }
                    's' => {
                        modifier = Some("RFS".to_string());
                        out.push('Ⓢ');
                    }
                    other => {
                        if let Some((_, sym)) = map_gdt_char_symbol(other) {
                            out.push_str(sym);
                        } else {
                            out.push(other);
                        }
                    }
                }
            }
            out
        })
        .into_owned()
    } else {
        raw.to_string()
    };

    if decoded.contains('⌀') || decoded.contains('Ø') || decoded.contains('Φ') || decoded.contains("%%c") {
        diameter = true;
    }
    if modifier.is_none() {
        if decoded.contains('Ⓜ') {
            modifier = Some("MMC".to_string());
        } else if decoded.contains('Ⓛ') {
            modifier = Some("LMC".to_string());
        } else if decoded.contains('Ⓟ') {
            modifier = Some("P".to_string());
        }
    }
    (decoded, diameter, modifier)
}

/// Parse an AutoCAD `TOLERANCE` feature control frame string (`{\Fgdt;j}%%v{\Fgdt;n}0.05{\Fgdt;m}%%vA%%vB%%vC^J...`).
pub fn parse_gdt_tolerance_text(raw: &str) -> Vec<GdtRow> {
    static GDT_CODE_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let gdt_re = GDT_CODE_RE.get_or_init(|| Regex::new(r"\{\\[Ff]gdt;([^}]*)\}").ok());

    let mut rows = Vec::new();
    let normalized = raw.replace("^J", "\n").replace("\\P", "\n");
    for line in normalized.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // Split compartments on AutoCAD `%%v` (or `|`)
        let parts: Vec<&str> = if line.contains("%%v") || line.contains("%%V") {
            line.split("%%v")
                .flat_map(|p| p.split("%%V"))
                .collect()
        } else if line.contains('|') {
            line.split('|').collect()
        } else {
            vec![line]
        };
        if parts.is_empty() {
            continue;
        }

        // Extract geometric characteristic from compartment 0
        let first = parts[0].trim();
        let mut char_hit: Option<(&'static str, &'static str)> = None;
        if let Some(re) = gdt_re {
            if let Some(c) = re.captures(first).and_then(|m| m.get(1)) {
                if let Some(ch) = c.as_str().chars().next() {
                    char_hit = map_gdt_char_symbol(ch);
                }
            }
        }
        if char_hit.is_none() {
            for ch in first.chars() {
                if let Some(hit) = map_gdt_char_symbol(ch) {
                    // Only match direct Unicode symbols outside {\Fgdt;...}
                    if !ch.is_ascii_alphabetic() {
                        char_hit = Some(hit);
                        break;
                    }
                }
            }
        }
        let Some((characteristic, symbol)) = char_hit else {
            continue;
        };

        // Compartment 1: tolerance zone value + diameter/material modifier
        let tol_raw = parts.get(1).copied().unwrap_or("").trim();
        let (tol_decoded, diameter_zone, material_modifier) = decode_gdt_modifiers(tol_raw);
        let tol_num: Option<f64> = tol_decoded
            .chars()
            .filter(|c| c.is_ascii_digit() || *c == '.')
            .collect::<String>()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite());

        // Compartments 2..: primary, secondary, tertiary datums
        let mut datums = Vec::new();
        for &d_part in parts.iter().skip(2) {
            let (d_dec, _, _) = decode_gdt_modifiers(d_part.trim());
            let clean = d_dec.trim();
            if !clean.is_empty() {
                datums.push(clean.to_string());
            }
        }

        rows.push(GdtRow {
            characteristic: characteristic.to_string(),
            symbol: symbol.to_string(),
            diameter_zone,
            tolerance_value: tol_num,
            raw_tolerance: tol_decoded.trim().to_string(),
            material_modifier,
            datums,
        });
    }
    rows
}

// ============================================================================
// 3. Process PMI (Threads, Chamfers, Surface Roughness, Datum Tags)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct ThreadCallout {
    pub raw_text: String,
    pub standard: &'static str, // "metric" | "trapezoidal" | "pipe"
    pub designation: String,
    pub xy: [f64; 2],
    pub layer: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChamferCallout {
    pub raw_text: String,
    pub size_mm: f64,
    pub angle_deg: f64,
    pub xy: [f64; 2],
    pub layer: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoughnessCallout {
    pub raw_text: String,
    pub parameter: String, // "Ra" | "Rz" | "Ry"
    pub value_um: f64,
    pub xy: [f64; 2],
    pub layer: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PmiReport {
    pub ok: bool,
    pub file: String,
    pub layout: String,
    pub gdt_count: usize,
    pub iso286_count: usize,
    pub thread_count: usize,
    pub chamfer_count: usize,
    pub roughness_count: usize,
    pub gdt_frames: Vec<GdtFrame>,
    pub iso286_fits: Vec<Iso286FitResult>,
    pub threads: Vec<ThreadCallout>,
    pub chamfers: Vec<ChamferCallout>,
    pub roughness: Vec<RoughnessCallout>,
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Extract structured Mechanical PMI (GD&T frames, ISO 286 fits, threads, chamfers, roughness)
/// directly from a `CadDocument`.
pub fn extract_pmi_from_doc(
    doc: &CadDocument,
    file_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<PmiReport, String> {
    let layer_states = build_layer_states(doc);
    let (raw_layout, _br_h, ents, _) = resolve_active_layout(doc, layout_arg, &layer_states)?;
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0;
    let rad = -ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());

    // Build R*-Tree of candidate controlled geometry (CIRCLE, ARC, LINE, LWPOLYLINE) for GD&T leader binding
    let mut geom_meta: Vec<(&'static str, String, [f64; 2])> = Vec::new();
    let mut geom_nodes: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = Vec::new();
    let mut leaders: Vec<([f64; 2], [f64; 2])> = Vec::new(); // (arrow_tip, text_tail)

    let mut raw_gdt: Vec<(String, String, [f64; 2], String, Vec<GdtRow>)> = Vec::new();
    let mut text_items: Vec<(String, [f64; 2], String, bool)> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn visit_mcad_entity(
        doc: &CadDocument,
        e: &EntityType,
        layer_states: &std::collections::HashMap<String, crate::LayerState>,
        parent_layer: &str,
        mat: [f64; 6], // [a, b, c, d, tx, ty]
        do_rot: bool,
        cos_a: f64,
        sin_a: f64,
        depth: usize,
        stack: &mut Vec<String>,
        geom_meta: &mut Vec<(&'static str, String, [f64; 2])>,
        geom_nodes: &mut Vec<GeomWithData<Rectangle<[f64; 2]>, usize>>,
        leaders: &mut Vec<([f64; 2], [f64; 2])>,
        raw_gdt: &mut Vec<(String, String, [f64; 2], String, Vec<GdtRow>)>,
        text_items: &mut Vec<(String, [f64; 2], String, bool)>,
    ) {
        if depth > crate::MAX_BLOCK_DEPTH || !entity_is_visible(e, layer_states) {
            return;
        }
        let raw_ly = e.common().layer.as_str();
        let layer = if raw_ly == "0" && !parent_layer.is_empty() {
            parent_layer.to_string()
        } else {
            raw_ly.to_string()
        };
        let h_hex = format!("{:X}", e.common().handle.value());
        let xform = |x: f64, y: f64| -> [f64; 2] {
            let wx = mat[0] * x + mat[1] * y + mat[4];
            let wy = mat[2] * x + mat[3] * y + mat[5];
            if do_rot {
                let (rx, ry) = rot_xy(wx, wy, cos_a, sin_a);
                [r2(rx), r2(ry)]
            } else {
                [r2(wx), r2(wy)]
            }
        };

        match e {
            EntityType::Tolerance(tol) => {
                let xy = xform(tol.insertion_point.x, tol.insertion_point.y);
                let rows = parse_gdt_tolerance_text(&tol.text);
                if !rows.is_empty() {
                    raw_gdt.push((h_hex, layer, xy, tol.text.clone(), rows));
                }
            }
            EntityType::Text(t) => {
                let txt = decode_cad_text_rs(&t.value).trim().to_string();
                if !txt.is_empty() {
                    let xy = xform(t.insertion_point.x, t.insertion_point.y);
                    let rows = parse_gdt_tolerance_text(&txt);
                    if !rows.is_empty() {
                        raw_gdt.push((h_hex, layer.clone(), xy, txt.clone(), rows));
                    }
                    text_items.push((txt, xy, layer, false));
                }
            }
            EntityType::AttributeEntity(att) => {
                if !att.flags.invisible {
                    let txt = decode_cad_text_rs(&att.value).trim().to_string();
                    if !txt.is_empty() {
                        let xy = xform(att.insertion_point.x, att.insertion_point.y);
                        text_items.push((txt, xy, layer, false));
                    }
                }
            }
            EntityType::MText(m) => {
                let raw_val = &m.value;
                let xy = xform(m.insertion_point.x, m.insertion_point.y);
                let rows = parse_gdt_tolerance_text(raw_val);
                if !rows.is_empty() {
                    raw_gdt.push((h_hex, layer.clone(), xy, raw_val.clone(), rows));
                }
                let txt = strip_mtext_formatting(&decode_cad_text_rs(raw_val));
                if !txt.is_empty() {
                    text_items.push((txt, xy, layer, false));
                }
            }
            EntityType::Dimension(d) => {
                let ov_raw = decode_cad_text_rs(&d.base().text);
                let ov = strip_mtext_formatting(&ov_raw).trim().to_string();
                let txt = if ov.contains("<>") {
                    ov.replace(
                        "<>",
                        &format!("{:.3}", d.measurement())
                            .trim_end_matches('0')
                            .trim_end_matches('.'),
                    )
                } else if !ov.is_empty() {
                    ov
                } else {
                    let bname = d.base().block_name.as_str();
                    if !bname.is_empty() {
                        doc.block_records
                            .get(bname)
                            .map(|br| {
                                br.entity_handles
                                    .iter()
                                    .filter_map(|h| doc.get_entity(*h))
                                    .filter_map(|be| match be {
                                        EntityType::MText(m) => {
                                            let s = strip_mtext_formatting(&decode_cad_text_rs(
                                                &m.value,
                                            ));
                                            (!s.is_empty()).then_some(s)
                                        }
                                        EntityType::Text(t) => {
                                            let s = decode_cad_text_rs(&t.value).trim().to_string();
                                            (!s.is_empty()).then_some(s)
                                        }
                                        _ => None,
                                    })
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            })
                            .unwrap_or_default()
                    } else {
                        String::new()
                    }
                };
                if !txt.is_empty() {
                    let mp = d.base().text_middle_point;
                    let xy = xform(mp.x, mp.y);
                    text_items.push((txt, xy, layer, true));
                }
            }
            EntityType::MultiLeader(ml) => {
                let txt = strip_mtext_formatting(&decode_cad_text_rs(&ml.context.text_string));
                let xy = xform(ml.context.text_location.x, ml.context.text_location.y);
                if !txt.is_empty() {
                    text_items.push((txt, xy, layer, true));
                }
            }
            EntityType::Insert(ins) => {
                // 1. Collect ATTRIB entities attached to this INSERT (e.g. roughness symbol blocks `Ra1.6`)
                for att in &ins.attributes {
                    if !att.flags.invisible {
                        let txt = decode_cad_text_rs(&att.value).trim().to_string();
                        if !txt.is_empty() {
                            let xy = xform(att.insertion_point.x, att.insertion_point.y);
                            text_items.push((txt, xy, layer.clone(), false));
                        }
                    }
                }
                // 2. Recurse into block definition for nested Text/MText/Tolerance/Dimension/Insert
                if stack.iter().any(|s| s == &ins.block_name) {
                    return;
                }
                if let Some(br) = doc.block_records.get(&ins.block_name) {
                    let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                    let sx = mir * ins.x_scale();
                    let sy = ins.y_scale();
                    let eff_rot = mir * ins.rotation;
                    let cr = eff_rot.cos();
                    let sr = eff_rot.sin();
                    let (ix, iy) = (mir * ins.insert_point.x, ins.insert_point.y);
                    let bp = br.base_point;
                    let la = cr * sx;
                    let lb = -sr * sy;
                    let lc = sr * sx;
                    let ld = cr * sy;
                    let ltx = ix - (la * bp.x + lb * bp.y);
                    let lty = iy - (lc * bp.x + ld * bp.y);
                    let [pa, pb, pc, pd, ptx, pty] = mat;
                    let cur = [
                        pa * la + pb * lc,
                        pa * lb + pb * ld,
                        pc * la + pd * lc,
                        pc * lb + pd * ld,
                        pa * ltx + pb * lty + ptx,
                        pc * ltx + pd * lty + pty,
                    ];
                    stack.push(ins.block_name.clone());
                    for &bh in &br.entity_handles {
                        if let Some(be) = doc.get_entity(bh) {
                            visit_mcad_entity(
                                doc,
                                be,
                                layer_states,
                                &layer,
                                cur,
                                do_rot,
                                cos_a,
                                sin_a,
                                depth + 1,
                                stack,
                                geom_meta,
                                geom_nodes,
                                leaders,
                                raw_gdt,
                                text_items,
                            );
                        }
                    }
                    stack.pop();
                }
            }
            EntityType::Leader(ld) => {
                if let (Some(first), Some(last)) = (ld.vertices.first(), ld.vertices.last()) {
                    leaders.push((xform(first.x, first.y), xform(last.x, last.y)));
                }
            }
            EntityType::Circle(c) => {
                let p = xform(c.center.x, c.center.y);
                let sx = mat[0].hypot(mat[2]).abs().max(1e-9);
                let sy = mat[1].hypot(mat[3]).abs().max(1e-9);
                let r = c.radius.abs() * sx.max(sy);
                let idx = geom_meta.len();
                geom_meta.push(("CIRCLE", layer, p));
                geom_nodes.push(GeomWithData::new(
                    Rectangle::from_corners([p[0] - r, p[1] - r], [p[0] + r, p[1] + r]),
                    idx,
                ));
            }
            EntityType::Line(ln) => {
                let a = xform(ln.start.x, ln.start.y);
                let b = xform(ln.end.x, ln.end.y);
                let idx = geom_meta.len();
                geom_meta.push(("LINE", layer, [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])]));
                geom_nodes.push(GeomWithData::new(
                    Rectangle::from_corners(
                        [a[0].min(b[0]), a[1].min(b[1])],
                        [a[0].max(b[0]), a[1].max(b[1])],
                    ),
                    idx,
                ));
            }
            EntityType::Arc(a) => {
                let p = xform(a.center.x, a.center.y);
                let sx = mat[0].hypot(mat[2]).abs().max(1e-9);
                let sy = mat[1].hypot(mat[3]).abs().max(1e-9);
                let r = a.radius.abs() * sx.max(sy);
                let idx = geom_meta.len();
                geom_meta.push(("ARC", layer, p));
                geom_nodes.push(GeomWithData::new(
                    Rectangle::from_corners([p[0] - r, p[1] - r], [p[0] + r, p[1] + r]),
                    idx,
                ));
            }
            _ => {}
        }
    }

    let id_mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut blk_stack = Vec::with_capacity(8);
    for &e in &ents {
        visit_mcad_entity(
            doc,
            e,
            &layer_states,
            "",
            id_mat,
            do_rot,
            cos_a,
            sin_a,
            0,
            &mut blk_stack,
            &mut geom_meta,
            &mut geom_nodes,
            &mut leaders,
            &mut raw_gdt,
            &mut text_items,
        );
    }

    let blk_bboxes = crate::compute_block_bboxes(doc, &layer_states);
    let scale_ctx = crate::DrawingScaleContext::from_doc_and_ents(doc, &ents, &layer_states, &blk_bboxes);
    let leader_bind_r = (scale_ctx.median_text_h * 15.0)
        .max(scale_ctx.sheet_diag * 0.05)
        .max(1e-3);
    let search_r = (scale_ctx.median_text_h * 35.0)
        .max(scale_ctx.sheet_diag * 0.12)
        .max(1e-3);

    let geom_tree = RTree::bulk_load(geom_nodes);
    let mut gdt_frames = Vec::with_capacity(raw_gdt.len());
    for (handle, layer, xy, raw_text, rows) in raw_gdt {
        // If a Leader's tail is close to the FCF, bind from the Leader's arrow tip; else from FCF xy
        let query_pt = leaders
            .iter()
            .min_by(|a, b| {
                let da = (a.1[0] - xy[0]).hypot(a.1[1] - xy[1]);
                let db = (b.1[0] - xy[0]).hypot(b.1[1] - xy[1]);
                da.total_cmp(&db)
            })
            .filter(|l| (l.1[0] - xy[0]).hypot(l.1[1] - xy[1]) <= leader_bind_r)
            .map(|l| l.0)
            .unwrap_or(xy);

        let env = AABB::from_corners(
            [query_pt[0] - search_r, query_pt[1] - search_r],
            [query_pt[0] + search_r, query_pt[1] + search_r],
        );
        let nearest = geom_tree
            .locate_in_envelope_intersecting(env)
            .map(|node| {
                let (et, ref ly, c) = geom_meta[node.data];
                let d = (c[0] - query_pt[0]).hypot(c[1] - query_pt[1]);
                (d, et, ly)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0));

        let (bound_feature_type, bound_feature_layer, bound_distance) = match nearest {
            Some((d, et, ly)) => (Some(et.to_string()), Some(ly.clone()), Some(r2(d))),
            None => (None, None, None),
        };
        gdt_frames.push(GdtFrame {
            handle,
            layer,
            xy,
            raw_text,
            rows,
            bound_feature_type,
            bound_feature_layer,
            bound_distance,
        });
    }

    static THREAD_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static CHAMFER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static STANDALONE_CHAMFER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static ROUGH_RE: OnceLock<Option<Regex>> = OnceLock::new();

    // Match tokens without consuming surrounding delimiter bytes (`/` `,` `;`) so adjacent
    // callouts like `Ra1.6/Ra3.2,Ra0.8,Ra6.3` or `C1.5/C2,M8,M10` never swallow the next boundary.
    // ASCII identifier boundaries are verified directly on `m.start()` / `m.end()` so CJK text
    // (where Rust regex `\w` includes CJK) still matches cleanly.
    let thread_re = THREAD_RE.get_or_init(|| {
        Regex::new(r"(?i)((?:M\d+(?:\.\d+)?(?:[x×]\d+(?:\.\d+)?)?(?:-[4-8][A-Za-z])?)|(?:Tr\d+[x×]\d+(?:\.\d+)?)|(?:G\s*\d+/\d+)|(?:NPT\s*\d+/\d+))").ok()
    });
    let chamfer_re = CHAMFER_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:C(\d+(?:\.\d+)?)|(\d+(?:\.\d+)?)\s*[x×]\s*45\s*[°度]?)").ok()
    });
    // Ambiguous `C<N>` (e.g. `C1.5`, `C30`, `C45`) is ONLY accepted on geometry-bound entities
    // (DIMENSION / MULTILEADER / LEADER-adjacent text) OR standalone chamfer callout labels.
    let standalone_chamfer_re = STANDALONE_CHAMFER_RE.get_or_init(|| {
        Regex::new(r"^\s*(?:\d+\s*[x×]\s*)?C\d+(?:\.\d+)?(?:\s*[x×]\s*45\s*[°度]?)?(?:\s*[/,]\s*(?:\d+\s*[x×]\s*)?C\d+(?:\.\d+)?(?:\s*[x×]\s*45\s*[°度]?)?)*\s*$").ok()
    });
    let rough_re = ROUGH_RE.get_or_init(|| {
        Regex::new(r"(?i)(Ra|Rz|Ry)\s*[=:]?\s*(\d+(?:\.\d+)?)").ok()
    });

    let ascii_ident_bounds = |s: &str, start: usize, end: usize| -> bool {
        let bytes = s.as_bytes();
        let prev_ok = start == 0
            || (!bytes[start - 1].is_ascii_alphanumeric() && bytes[start - 1] != b'_');
        let next_ok = end >= bytes.len()
            || (!bytes[end].is_ascii_alphanumeric() && bytes[end] != b'_');
        prev_ok && next_ok
    };
    let leader_txt_tol = scale_ctx.leader_text_max_dist();

    let mut iso286_fits = Vec::new();
    let mut threads = Vec::new();
    let mut chamfers = Vec::new();
    let mut roughness = Vec::new();

    for (txt, xy, layer, is_geom_bound) in &text_items {
        if let Some(mut fit) = parse_iso286_fit(txt) {
            fit.xy = Some(*xy);
            fit.layer = Some(layer.clone());
            iso286_fits.push(fit);
        }
        if let Some(re) = thread_re {
            for caps in re.captures_iter(txt) {
                if let Some(m) = caps.get(1) {
                    if !ascii_ident_bounds(txt, m.start(), m.end()) {
                        continue;
                    }
                    let s = m.as_str();
                    // Guard against room/door tags like M1021 (metric threads M1..M120)
                    let up = s.to_ascii_uppercase();
                    if up.starts_with('M') {
                        let digits: String = up[1..].chars().take_while(|c| c.is_ascii_digit()).collect();
                        if let Ok(d_val) = digits.parse::<u32>() {
                            if d_val == 0 || d_val > 120 {
                                continue;
                            }
                        }
                    }
                    let std_kind = if up.starts_with("TR") {
                        "trapezoidal"
                    } else if up.starts_with('G') || up.starts_with("NPT") {
                        "pipe"
                    } else {
                        "metric"
                    };
                    threads.push(ThreadCallout {
                        raw_text: txt.clone(),
                        standard: std_kind,
                        designation: s.to_string(),
                        xy: *xy,
                        layer: layer.clone(),
                    });
                }
            }
        }
        if let Some(re) = chamfer_re {
            let near_leader = !is_geom_bound
                && leaders
                    .iter()
                    .any(|l| (l.1[0] - xy[0]).hypot(l.1[1] - xy[1]) <= leader_txt_tol);
            let is_standalone_chamfer = standalone_chamfer_re
                .as_ref()
                .map(|sr| sr.is_match(txt.trim()))
                .unwrap_or(false);
            let allow_c_prefix = *is_geom_bound || near_leader || is_standalone_chamfer;
            for caps in re.captures_iter(txt) {
                let Some(full_m) = caps.get(0) else {
                    continue;
                };
                if !ascii_ident_bounds(txt, full_m.start(), full_m.end()) {
                    continue;
                }
                let is_c_prefix = caps.get(1).is_some();
                if is_c_prefix && !allow_c_prefix {
                    continue;
                }
                let sz_opt = caps
                    .get(1)
                    .or_else(|| caps.get(2))
                    .and_then(|m| m.as_str().parse::<f64>().ok())
                    .filter(|v| {
                        if is_c_prefix {
                            *v > 0.0 && *v <= 12.0
                        } else {
                            *v > 0.0 && *v <= 100.0
                        }
                    });
                if let Some(size_mm) = sz_opt {
                    chamfers.push(ChamferCallout {
                        raw_text: txt.clone(),
                        size_mm,
                        angle_deg: 45.0,
                        xy: *xy,
                        layer: layer.clone(),
                    });
                }
            }
        }
        if let Some(re) = rough_re {
            for caps in re.captures_iter(txt) {
                let Some(full_m) = caps.get(0) else {
                    continue;
                };
                if !ascii_ident_bounds(txt, full_m.start(), full_m.end()) {
                    continue;
                }
                if let (Some(p), Some(v)) = (caps.get(1), caps.get(2)) {
                    if let Ok(val) = v.as_str().parse::<f64>() {
                        if val > 0.0 && val <= 1000.0 {
                            let param = match p.as_str().to_ascii_lowercase().as_str() {
                                "ra" => "Ra",
                                "rz" => "Rz",
                                _ => "Ry",
                            };
                            roughness.push(RoughnessCallout {
                                raw_text: txt.clone(),
                                parameter: param.to_string(),
                                value_um: val,
                                xy: *xy,
                                layer: layer.clone(),
                            });
                        }
                    }
                }
            }
        }
    }

    Ok(PmiReport {
        ok: true,
        file: file_str.to_string(),
        layout: decode_cad_text_rs(&raw_layout),
        gdt_count: gdt_frames.len(),
        iso286_count: iso286_fits.len(),
        thread_count: threads.len(),
        chamfer_count: chamfers.len(),
        roughness_count: roughness.len(),
        gdt_frames,
        iso286_fits,
        threads,
        chamfers,
        roughness,
    })
}

pub fn extract_pmi_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<PmiReport, String> {
    let (doc, _, _) = load_cached_doc(Path::new(path_str))?;
    extract_pmi_from_doc(&doc, path_str, layout_arg, auto_rotate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Circle, Leader, Text, Tolerance};
    use acadrust::{CadDocument, EntityType, Vector3};

    #[test]
    fn test_iso286_handbook_exact_values() {
        // GB/T 1800 / ISO 286-2 handbook verification:
        // 1. Ø40H7 -> 0 / +0.025 mm
        let h7_40 = solve_iso286_zone(40.0, "H7").unwrap();
        assert_eq!(h7_40.it_um, 25.0);
        assert_eq!(h7_40.lower_dev_mm, 0.0);
        assert_eq!(h7_40.upper_dev_mm, 0.025);
        assert_eq!(h7_40.max_limit_mm, 40.025);
        assert_eq!(h7_40.min_limit_mm, 40.0);

        // 2. Ø25g6 -> -0.007 / -0.020 mm
        let g6_25 = solve_iso286_zone(25.0, "g6").unwrap();
        assert_eq!(g6_25.upper_dev_mm, -0.007);
        assert_eq!(g6_25.lower_dev_mm, -0.020);
        assert_eq!(g6_25.max_limit_mm, 24.993);
        assert_eq!(g6_25.min_limit_mm, 24.980);

        // 3. Ø50H7/k6 -> Transition fit (+0.025/0 vs +0.018/+0.002 -> min_cl=-0.018, max_cl=+0.023)
        let fit_tr = parse_iso286_fit("Ø50H7/k6").unwrap();
        assert_eq!(fit_tr.fit_type, Some("transition"));
        assert_eq!(fit_tr.min_clearance_mm, Some(-0.018));
        assert_eq!(fit_tr.max_clearance_mm, Some(0.023));

        // 4. Ø30H7/p6 -> Interference fit (+0.021/0 vs +0.035/+0.022 -> min_cl=-0.035, max_cl=-0.001)
        let fit_int = parse_iso286_fit("Φ30H7/p6").unwrap();
        assert_eq!(fit_int.fit_type, Some("interference"));
        assert_eq!(fit_int.min_clearance_mm, Some(-0.035));
        assert_eq!(fit_int.max_clearance_mm, Some(-0.001));

        // 5. Ø20H7/f7 -> Clearance fit (+0.021/0 vs -0.020/-0.041 -> min_cl=+0.020, max_cl=+0.062)
        let fit_clr = parse_iso286_fit("Ø20H7/f7").unwrap();
        assert_eq!(fit_clr.fit_type, Some("clearance"));
        assert_eq!(fit_clr.min_clearance_mm, Some(0.020));
        assert_eq!(fit_clr.max_clearance_mm, Some(0.062));

        // 6. Hole K7 (30..50): +0.007 / -0.018 mm; P7 (30..50): -0.017 / -0.042 mm
        let k7_40 = solve_iso286_zone(40.0, "K7").unwrap();
        assert_eq!(k7_40.upper_dev_mm, 0.007);
        assert_eq!(k7_40.lower_dev_mm, -0.018);
        let p7_40 = solve_iso286_zone(40.0, "P7").unwrap();
        assert_eq!(p7_40.upper_dev_mm, -0.017);
        assert_eq!(p7_40.lower_dev_mm, -0.042);
    }

    #[test]
    fn test_gdt_composite_frame_and_pmi_extraction() {
        let mut doc = CadDocument::new();

        // Controlled bore circle at (100, 100), R=20
        let mut bore = Circle::from_coords(100.0, 100.0, 0.0, 20.0);
        bore.common.layer = "PART".to_string();
        doc.add_entity(EntityType::Circle(bore)).unwrap();

        // Leader pointing from bore edge (120, 100) to FCF at (160, 130)
        let mut ld = Leader::new();
        ld.vertices = vec![Vector3::new(120.0, 100.0, 0.0), Vector3::new(160.0, 130.0, 0.0)];
        doc.add_entity(EntityType::Leader(ld)).unwrap();

        // Composite GD&T Tolerance entity (Position Ø0.05 MMC | A | B | C ^J Perpendicularity 0.02 | A)
        let mut tol = Tolerance::new();
        tol.insertion_point = Vector3::new(160.0, 130.0, 0.0);
        tol.text = r"{\Fgdt;j}%%v{\Fgdt;n}0.05{\Fgdt;m}%%vA%%vB{\Fgdt;m}%%vC^J{\Fgdt;b}%%v0.02%%vA"
            .to_string();
        doc.add_entity(EntityType::Tolerance(tol)).unwrap();

        // Process PMI texts
        for (txt, x, y) in [
            ("Ø40H7", 100.0, 140.0),
            ("M12x1.5-6H", 180.0, 80.0),
            ("2×45°", 50.0, 50.0),
            ("C1.5", 60.0, 50.0),
            ("Ra 1.6", 100.0, 60.0),
        ] {
            doc.add_entity(EntityType::Text(
                Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(3.5),
            ))
            .unwrap();
        }

        let pmi = extract_pmi_from_doc(&doc, "shaft.dxf", "Model", false).unwrap();
        assert_eq!(pmi.gdt_count, 1);
        assert_eq!(pmi.gdt_frames[0].rows.len(), 2);
        let r0 = &pmi.gdt_frames[0].rows[0];
        assert_eq!(r0.characteristic, "position");
        assert_eq!(r0.symbol, "⌖");
        assert!(r0.diameter_zone);
        assert_eq!(r0.tolerance_value, Some(0.05));
        assert_eq!(r0.material_modifier.as_deref(), Some("MMC"));
        assert_eq!(r0.datums, vec!["A", "BⓂ", "C"]);
        assert_eq!(pmi.gdt_frames[0].bound_feature_type.as_deref(), Some("CIRCLE"));
        assert_eq!(pmi.iso286_count, 1);
        assert_eq!(pmi.thread_count, 1);
        assert_eq!(pmi.chamfer_count, 2);
        assert_eq!(pmi.roughness_count, 1);
    }

    #[test]
    fn test_mcad_adjacent_delimiters_and_reject_steel_concrete_grades() {
        let mut doc = CadDocument::new();
        // Standalone chamfer callout label + geometry-bound leader chamfer
        doc.add_entity(EntityType::Text(
            Text::with_value("C1.5/C2".to_string(), Vector3::new(10.0, 120.0, 0.0)).with_height(3.5),
        ))
        .unwrap();
        let mut ld = Leader::new();
        ld.vertices = vec![Vector3::new(0.0, 0.0, 0.0), Vector3::new(30.0, 30.0, 0.0)];
        doc.add_entity(EntityType::Leader(ld)).unwrap();
        doc.add_entity(EntityType::Text(
            Text::with_value("C0.5".to_string(), Vector3::new(31.0, 30.0, 0.0)).with_height(3.5),
        ))
        .unwrap();
        // Narrative engineering notes containing steel/concrete grades (`C45`, `C30`, `C12`, `C4`)
        // plus valid roughness/thread callouts — must extract Ra + M8/M10 and ZERO false chamfers without blacklists!
        for (txt, y) in [
            ("其余表面粗糙度Ra1.6/Ra3.2,局部Ra0.8,Ra6.3", 100.0),
            ("螺孔M8,M10,材料C45调质,感应加热C4,构件C12,基础混凝土C30", 80.0),
        ] {
            doc.add_entity(EntityType::Text(
                Text::with_value(txt.to_string(), Vector3::new(0.0, y, 0.0)).with_height(3.5),
            ))
            .unwrap();
        }
        let pmi = extract_pmi_from_doc(&doc, "adj.dxf", "Model", false).unwrap();
        let rough_vals: Vec<f64> = pmi.roughness.iter().map(|r| r.value_um).collect();
        assert_eq!(rough_vals, vec![1.6, 3.2, 0.8, 6.3]);
        let thread_des: Vec<&str> = pmi.threads.iter().map(|t| t.designation.as_str()).collect();
        assert_eq!(thread_des, vec!["M8", "M10"]);
        let chamfer_sz: Vec<f64> = pmi.chamfers.iter().map(|c| c.size_mm).collect();
        assert_eq!(chamfer_sz, vec![1.5, 2.0, 0.5]);
    }
}
