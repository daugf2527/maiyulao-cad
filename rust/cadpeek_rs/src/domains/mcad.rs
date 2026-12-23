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

use crate::domains::arrow_attr::{extract_arrow_attributions_from_scene, AnnotationAttribution};
use crate::scene_ir::spatial::Representation;
use crate::scene_ir::NormalizedScene;
use crate::{collect_layouts, compute_smart_bbox_rs};
use acadrust::CadDocument;
use regex::Regex;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_layout: Option<String>,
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
    // Official ISO 286-1 Table 1 tabulated values (µm) for large sizes (500 < D <= 3150 mm).
    // 8 steps: >500..630, >630..800, >800..1000, >1000..1250, >1250..1600, >1600..2000, >2000..2500, >2500..3150.
    const LARGE_UPPER_MM: [f64; 8] = [
        630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0,
    ];
    const IT_LARGE_TABLE_UM: [[f64; 8]; 18] = [
        // IT1..IT5
        [9.0, 10.0, 11.0, 13.0, 15.0, 18.0, 22.0, 26.0],
        [11.0, 13.0, 15.0, 18.0, 21.0, 25.0, 30.0, 36.0],
        [16.0, 18.0, 21.0, 24.0, 29.0, 35.0, 41.0, 50.0],
        [22.0, 25.0, 28.0, 33.0, 39.0, 46.0, 55.0, 68.0],
        [32.0, 36.0, 40.0, 47.0, 55.0, 65.0, 78.0, 96.0],
        // IT6..IT10
        [44.0, 50.0, 56.0, 66.0, 78.0, 92.0, 110.0, 135.0],
        [70.0, 80.0, 90.0, 105.0, 125.0, 150.0, 175.0, 210.0],
        [110.0, 125.0, 140.0, 165.0, 195.0, 230.0, 280.0, 330.0],
        [175.0, 200.0, 230.0, 260.0, 310.0, 370.0, 440.0, 540.0],
        [280.0, 320.0, 360.0, 420.0, 500.0, 600.0, 700.0, 860.0],
        // IT11..IT15 (10x IT6..IT10)
        [440.0, 500.0, 560.0, 660.0, 780.0, 920.0, 1100.0, 1350.0],
        [700.0, 800.0, 900.0, 1050.0, 1250.0, 1500.0, 1750.0, 2100.0],
        [1100.0, 1250.0, 1400.0, 1650.0, 1950.0, 2300.0, 2800.0, 3300.0],
        [1750.0, 2000.0, 2300.0, 2600.0, 3100.0, 3700.0, 4400.0, 5400.0],
        [2800.0, 3200.0, 3600.0, 4200.0, 5000.0, 6000.0, 7000.0, 8600.0],
        // IT16..IT18 (10x IT11..IT13)
        [4400.0, 5000.0, 5600.0, 6600.0, 7800.0, 9200.0, 11000.0, 13500.0],
        [7000.0, 8000.0, 9000.0, 10500.0, 12500.0, 15000.0, 17500.0, 21000.0],
        [11000.0, 12500.0, 14000.0, 16500.0, 19500.0, 23000.0, 28000.0, 33000.0],
    ];
    let idx = LARGE_UPPER_MM.iter().position(|&hi| nominal_mm <= hi)?;
    Some(IT_LARGE_TABLE_UM[(grade - 1) as usize][idx])
}

/// Official ISO 286-1 shaft fundamental deviation (µm) for `0 < D <= 500`:
/// - For `a..h`: returns `es` (upper deviation, <= 0).
/// - For `k..z`: returns `ei` (lower deviation, >= 0).
fn shaft_fundamental_dev_um(letter_lower: &str, nominal_mm: f64, grade: u8) -> Option<f64> {
    if nominal_mm <= 0.0 || nominal_mm > 500.0 {
        return None;
    }
    // 13-step main index for d,e,f,g,h,k,m,n,p
    let m_idx = MAIN_UPPER_MM
        .iter()
        .position(|&hi| nominal_mm <= hi)
        .unwrap_or(12);

    // 25-step sub-range upper bounds for a, b, c, r, s, t, u, v, x, z
    const SUB_UPPER: [f64; 25] = [
        3.0, 6.0, 10.0, 14.0, 18.0, 24.0, 30.0, 40.0, 50.0, 65.0, 80.0, 100.0, 120.0, 140.0,
        160.0, 180.0, 200.0, 225.0, 250.0, 280.0, 315.0, 355.0, 400.0, 450.0, 500.0,
    ];
    let s_idx = SUB_UPPER.iter().position(|&hi| nominal_mm <= hi);

    match letter_lower {
        "h" => Some(0.0),
        "g" => Some([-2.0, -4.0, -5.0, -6.0, -7.0, -9.0, -10.0, -12.0, -14.0, -15.0, -17.0, -18.0, -20.0][m_idx]),
        "f" => Some([-6.0, -10.0, -13.0, -16.0, -20.0, -25.0, -30.0, -36.0, -43.0, -50.0, -56.0, -62.0, -68.0][m_idx]),
        "e" => Some([-14.0, -20.0, -25.0, -32.0, -40.0, -50.0, -60.0, -72.0, -85.0, -100.0, -110.0, -125.0, -135.0][m_idx]),
        "d" => Some([-20.0, -30.0, -40.0, -50.0, -65.0, -80.0, -100.0, -120.0, -145.0, -170.0, -190.0, -210.0, -230.0][m_idx]),
        // ISO 286-2:2010, Table 2. A/B/C lower deviations mirror shaft upper deviations.
        "a" | "b" | "c" => {
            let deviations: [i16; 25] = match letter_lower {
                "a" => [270,270,280,290,290,300,300,310,320,340,360,380,410,460,520,580,660,740,820,920,1050,1200,1350,1500,1650],
                "b" => [140,140,150,150,150,160,160,170,180,190,200,220,240,260,280,310,340,380,420,480,540,600,680,760,840],
                _ => [60,70,80,95,95,110,110,120,130,140,150,170,180,200,210,230,240,260,280,300,330,360,400,440,480],
            };
            Some(-f64::from(deviations[s_idx?]))
        }
        "j" => match grade {
            5 | 6 => Some([-2.0, -2.0, -2.0, -3.0, -4.0, -5.0, -7.0, -9.0, -11.0, -13.0, -16.0, -18.0, -20.0][m_idx]),
            7 => Some([-4.0, -4.0, -5.0, -6.0, -8.0, -10.0, -12.0, -15.0, -18.0, -21.0, -26.0, -28.0, -32.0][m_idx]),
            8 => Some([-6.0, -8.0, -10.0, -12.0, -13.0, -15.0, -18.0, -20.0, -25.0, -30.0, -35.0, -40.0, -45.0][m_idx]),
            _ => None,
        },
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
    crate::rule_telemetry::record_hit("mcad.solve_iso286_zone");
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
        if ll == "j" {
            if nominal_mm > 500.0 {
                return None;
            }
            let m_idx = MAIN_UPPER_MM
                .iter()
                .position(|&hi| nominal_mm <= hi)?;
            let es = match grade {
                6 => [2.0, 5.0, 5.0, 6.0, 8.0, 10.0, 13.0, 16.0, 18.0, 22.0, 25.0, 29.0, 33.0][m_idx],
                7 => [4.0, 6.0, 8.0, 10.0, 12.0, 14.0, 18.0, 22.0, 26.0, 30.0, 36.0, 39.0, 43.0][m_idx],
                8 => [6.0, 10.0, 12.0, 15.0, 20.0, 24.0, 28.0, 34.0, 41.0, 47.0, 55.0, 60.0, 66.0][m_idx],
                _ => return None,
            };
            (es, es - it_um)
        } else {
            // ISO 286-1 Table 3: Hole K for grades <= IT8 uses shaft `k` IT4..IT7 column (pass grade=6).
            let lookup_grade = if ll == "k" && grade <= 8 { 6 } else { grade };
            let shaft_dev = shaft_fundamental_dev_um(&ll, nominal_mm, lookup_grade)?;
            if matches!(ll.as_str(), "a" | "b" | "c" | "d" | "e" | "f" | "g" | "h") {
                let ei = -shaft_dev + 0.0;
                (ei + it_um, ei)
            } else {
                // ISO 286-1 Table 3 delta rule: Delta applies ONLY for nominal_mm > 3 mm
                // (K, M, N for grades <= 8; P..U for grades <= 7). For <= 3 mm, Delta = 0.
                let delta = if nominal_mm > 3.0
                    && ((matches!(ll.as_str(), "k" | "m" | "n") && grade <= 8)
                        || (matches!(ll.as_str(), "p" | "r" | "s" | "t" | "u") && grade <= 7))
                {
                    let prev_it = iso286_it_um(nominal_mm, grade.saturating_sub(1)).unwrap_or(it_um);
                    it_um - prev_it
                } else {
                    0.0
                };
                let es = if ll == "n" && grade > 8 && nominal_mm > 3.0 {
                    0.0
                } else {
                    -shaft_dev + delta + 0.0
                };
                (es, es - it_um)
            }
        }
    };

    let r4_norm = |v: f64| ((v * 10_000.0).round() / 10_000.0) + 0.0;
    let upper_dev_mm = r4_norm(upper_um / 1000.0);
    let lower_dev_mm = r4_norm(lower_um / 1000.0);
    Some(Iso286ZoneResult {
        designation: trimmed.to_string(),
        nominal_mm,
        is_hole,
        letter: letter.to_string(),
        grade,
        it_um,
        upper_dev_mm,
        lower_dev_mm,
        max_limit_mm: r4_norm(nominal_mm + upper_dev_mm),
        min_limit_mm: r4_norm(nominal_mm + lower_dev_mm),
    })
}

/// Parse all ISO 286 fits alongside their byte spans `(start, end)` in `text`.
fn parse_all_iso286_fits_with_spans(text: &str) -> Vec<(Iso286FitResult, (usize, usize))> {
    static FIT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = FIT_RE
        .get_or_init(|| {
            Regex::new(
                r"(?x)
                (?:(?:[ØΦøφ∅⌀\u{FF26}]|%%[cC])\s*)?
                ((?:\d+(?:[.,]\d+)?|[.,]\d+))
                \s*
                (JS|js|[A-HJ-NP-U]|[a-hj-np-u])(\d{1,2})
                (?:\s*/\s*(JS|js|[A-HJ-NP-U]|[a-hj-np-u])(\d{1,2}))?
                ",
            )
            .ok()
        })
        .as_ref()
    else {
        return Vec::new();
    };

    let bytes = text.as_bytes();
    let mut out = Vec::new();
    for caps in re.captures_iter(text) {
        let Some(full_m) = caps.get(0) else {
            continue;
        };
        // Reject tokens glued onto an ASCII identifier prefix (like "M6H7" or "A10g6")
        // or glued decimal comma/dot unless preceded by a diameter sign.
        let raw_slice = full_m.as_str();
        let lead_ws = raw_slice.len() - raw_slice.trim_start().len();
        let s_idx = full_m.start() + lead_ws;
        let e_idx = full_m.end();
        let trimmed = raw_slice.trim_start();
        let has_dia_prefix = trimmed.starts_with(['Ø', 'Φ', 'ø', 'φ', '∅', '⌀', '\u{FF26}'])
            || trimmed.starts_with("%%c")
            || trimmed.starts_with("%%C");
        if !has_dia_prefix
            && s_idx > 0
            && (bytes[s_idx - 1].is_ascii_alphanumeric()
                || bytes[s_idx - 1] == b'_'
                || ((bytes[s_idx - 1] == b',' || bytes[s_idx - 1] == b'.')
                    && s_idx >= 2
                    && bytes[s_idx - 2].is_ascii_digit()))
        {
            continue;
        }
        if e_idx < bytes.len() && (bytes[e_idx].is_ascii_alphanumeric() || bytes[e_idx] == b'_') {
            continue;
        }
        let (Some(m1), Some(m2), Some(m3)) = (caps.get(1), caps.get(2), caps.get(3)) else {
            continue;
        };
        let Ok(nominal) = m1.as_str().replace(',', ".").parse::<f64>() else {
            continue;
        };
        let z1_str = format!("{}{}", m2.as_str(), m3.as_str());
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

        let r4_norm = |v: f64| ((v * 10_000.0).round() / 10_000.0) + 0.0;
        let (fit_type, min_cl, max_cl) = match (&hole, &shaft) {
            (Some(h), Some(s)) => {
                let min_c = r4_norm(h.lower_dev_mm - s.upper_dev_mm);
                let max_c = r4_norm(h.upper_dev_mm - s.lower_dev_mm);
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

        out.push((
            Iso286FitResult {
                raw_text: full_m.as_str().trim().to_string(),
                nominal_mm: nominal,
                hole,
                shaft,
                fit_type,
                min_clearance_mm: min_cl,
                max_clearance_mm: max_cl,
                xy: None,
                layer: None,
                source_layout: None,
            },
            (s_idx, e_idx),
        ));
    }
    out
}

/// Parse and solve all ISO 286 fit tokens embedded in `text`, including `∅` (U+2205),
/// `⌀` (U+2300), `Ø`/`ø`, `Φ`/`φ`, fullwidth `Ｆ`, and `%%c` prefixes (e.g., `∅6 H7`,
/// `⌀40H7`, `Ø50H7/k6`, `25g6`, `BORE ∅6 H7 THRU`, `BORE 25H7`).
pub fn parse_all_iso286_fits(text: &str) -> Vec<Iso286FitResult> {
    parse_all_iso286_fits_with_spans(text)
        .into_iter()
        .map(|(fit, _)| fit)
        .collect()
}

/// Parse and solve the first ISO 286 fit string such as `Ø40H7`, `∅6 H7`, `⌀25g6`, `Ø50H7/k6`.
pub fn parse_iso286_fit(text: &str) -> Option<Iso286FitResult> {
    parse_all_iso286_fits(text).into_iter().next()
}

// ============================================================================
// 1B. Built-in GB/T 1804-2000 & ISO 2768-1 / ISO 2768-2 General Tolerance Engine
// ============================================================================

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GeneralToleranceSpec {
    pub standard: String,      // "GB/T 1804-2000" | "ISO 2768-1"
    pub linear_class: String,  // "f" | "m" | "c" | "v"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub geometric_class: Option<String>, // "H" | "K" | "L" (ISO 2768-2)
    pub designation: String,   // e.g. "GB/T 1804-m" | "ISO 2768-mK"
    pub raw_note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GeneralTolerancedDim {
    pub handle: String,
    pub raw_text: String,
    pub dim_kind: &'static str, // "linear" | "diameter" | "radius" | "chamfer" | "angular"
    pub unit: &'static str,     // "mm" | "deg"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nominal_mm: Option<f64>,
    pub standard_class: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sym_tol_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upper_dev_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lower_dev_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_limit_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_limit_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nominal_deg: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sym_tol_deg: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upper_dev_deg: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lower_dev_deg: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_limit_deg: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_limit_deg: Option<f64>,
    pub xy: [f64; 2],
    pub layer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_layout: Option<String>,
}

/// Exact GB/T 1804-2000 Table 1 / ISO 2768-1 Table 1 linear general tolerance (± mm).
/// Ranges: `0.5..=3`, `>3..=6`, `>6..=30`, `>30..=120`, `>120..=400`, `>400..=1000`, `>1000..=2000`, `>2000..=4000`.
pub fn lookup_gbt1804_linear_tol_mm(nominal_mm: f64, class: char) -> Option<f64> {
    if !nominal_mm.is_finite() || nominal_mm < 0.5 || nominal_mm > 4000.0 {
        return None;
    }
    const UPPER: [f64; 8] = [3.0, 6.0, 30.0, 120.0, 400.0, 1000.0, 2000.0, 4000.0];
    let idx = UPPER.iter().position(|&hi| nominal_mm <= hi)?;
    match class.to_ascii_lowercase() {
        'f' => [Some(0.05), Some(0.05), Some(0.1), Some(0.15), Some(0.2), Some(0.3), Some(0.5), None][idx],
        'm' => [Some(0.1), Some(0.1), Some(0.2), Some(0.3), Some(0.5), Some(0.8), Some(1.2), Some(2.0)][idx],
        'c' => [Some(0.2), Some(0.3), Some(0.5), Some(0.8), Some(1.2), Some(2.0), Some(3.0), Some(4.0)][idx],
        'v' => [None, Some(0.5), Some(1.0), Some(1.5), Some(2.5), Some(4.0), Some(6.0), Some(8.0)][idx],
        _ => None,
    }
}

/// Exact GB/T 1804-2000 Table 2 (4 bands incl. >30 mm) / ISO 2768-1 Table 2 (3 bands)
/// broken edges (external radius & chamfer height, ± mm).
pub fn lookup_gbt1804_chamfer_radius_tol_mm_for_standard(
    nominal_mm: f64,
    class: char,
    is_gbt1804: bool,
) -> Option<f64> {
    if !nominal_mm.is_finite() || nominal_mm < 0.5 {
        return None;
    }
    let idx = if nominal_mm <= 3.0 {
        0
    } else if nominal_mm <= 6.0 {
        1
    } else if !is_gbt1804 || nominal_mm <= 30.0 {
        2
    } else {
        3
    };
    match class.to_ascii_lowercase() {
        'f' | 'm' => Some([0.2, 0.5, 1.0, 2.0][idx]),
        'c' | 'v' => Some([0.4, 1.0, 2.0, 4.0][idx]),
        _ => None,
    }
}

/// Exact GB/T 1804-2000 Table 2 broken edges (external radius & chamfer height, ± mm).
pub fn lookup_gbt1804_chamfer_radius_tol_mm(nominal_mm: f64, class: char) -> Option<f64> {
    lookup_gbt1804_chamfer_radius_tol_mm_for_standard(nominal_mm, class, true)
}

/// Exact GB/T 1804-2000 Table 3 / ISO 2768-1 Table 3 angular tolerance (± degrees) by shorter side length (mm).
pub fn lookup_gbt1804_angular_tol_deg(shorter_side_mm: f64, class: char) -> Option<f64> {
    if !shorter_side_mm.is_finite() || shorter_side_mm <= 0.0 {
        return None;
    }
    let idx = if shorter_side_mm <= 10.0 {
        0
    } else if shorter_side_mm <= 50.0 {
        1
    } else if shorter_side_mm <= 120.0 {
        2
    } else if shorter_side_mm <= 400.0 {
        3
    } else {
        4
    };
    match class.to_ascii_lowercase() {
        'f' | 'm' => Some([1.0, 0.5, 1.0 / 3.0, 1.0 / 6.0, 1.0 / 12.0][idx]),
        'c' => Some([1.5, 1.0, 0.5, 0.25, 1.0 / 6.0][idx]),
        'v' => Some([3.0, 2.0, 1.0, 0.5, 1.0 / 3.0][idx]),
        _ => None,
    }
}

/// Exact ISO 2768-2 Table 1 straightness & flatness general tolerance (mm) for classes `H`, `K`, `L`.
pub fn lookup_iso2768_2_flatness_mm(nominal_mm: f64, geom_class: char) -> Option<f64> {
    if !nominal_mm.is_finite() || nominal_mm <= 0.0 || nominal_mm > 3000.0 {
        return None;
    }
    const UPPER: [f64; 6] = [10.0, 30.0, 100.0, 300.0, 1000.0, 3000.0];
    let idx = UPPER.iter().position(|&hi| nominal_mm <= hi)?;
    match geom_class.to_ascii_uppercase() {
        'H' => Some([0.02, 0.05, 0.1, 0.2, 0.3, 0.4][idx]),
        'K' => Some([0.05, 0.1, 0.2, 0.4, 0.6, 0.8][idx]),
        'L' => Some([0.1, 0.2, 0.4, 0.8, 1.2, 1.6][idx]),
        _ => None,
    }
}

/// Parse general tolerance specification from engineering notes (e.g.,
/// `"未注线性尺寸公差按 GB/T 1804-m"`, `"GB/T1804-2000-f"`, `"ISO 2768-mK"`, `"ISO 2768-1 c"`).
pub fn parse_general_tolerance_spec(text: &str) -> Option<GeneralToleranceSpec> {
    static GBT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static ISO_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let gbt_re = GBT_RE.get_or_init(|| {
        Regex::new(r"(?i)GB\s*/?\s*T?\s*1804(?:\s*[-—]\s*2000)?\s*[-—\s]\s*([fmcv])(?:[^A-Za-z]|$)").ok()
    });
    let iso_re = ISO_RE.get_or_init(|| {
        Regex::new(r"(?i)ISO\s*2768(?:\s*-\s*[12])?\s*[-—\s]\s*([fmcv])([HKL])?(?:[^A-Za-z]|$)").ok()
    });

    if let Some(re) = gbt_re {
        if let Some(caps) = re.captures(text) {
            let cls = caps.get(1)?.as_str().to_ascii_lowercase();
            return Some(GeneralToleranceSpec {
                standard: "GB/T 1804-2000".to_string(),
                designation: format!("GB/T 1804-{cls}"),
                linear_class: cls,
                geometric_class: None,
                raw_note: text.trim().to_string(),
            });
        }
    }
    if let Some(re) = iso_re {
        if let Some(caps) = re.captures(text) {
            let cls = caps.get(1)?.as_str().to_ascii_lowercase();
            let gcls = caps.get(2).map(|m| m.as_str().to_ascii_uppercase());
            let des = match &gcls {
                Some(g) => format!("ISO 2768-{cls}{g}"),
                None => format!("ISO 2768-{cls}"),
            };
            return Some(GeneralToleranceSpec {
                standard: "ISO 2768-1".to_string(),
                linear_class: cls,
                geometric_class: gcls,
                designation: des,
                raw_note: text.trim().to_string(),
            });
        }
    }
    None
}

// ============================================================================
// 1C. AS9102 / PPAP Deterministic Inspection Ballooning
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct InspectionBalloon {
    pub balloon_no: usize,
    /// `"iso286_fit"` | `"gdt"` | `"thread"` | `"chamfer"` | `"roughness"` | `"general_tolerance"` | `"dimension"`
    pub category: &'static str,
    pub raw_callout: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nominal: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upper_dev: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lower_dev: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_limit: Option<f64>,
    pub suggested_gauge: &'static str,
    #[serde(default, skip_serializing_if = "str::is_empty")]
    pub unit: &'static str,
    pub xy: [f64; 2],
    pub bbox: [f64; 4],
    pub layer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_layout: Option<String>,
}

// ============================================================================
// 2. GD&T Feature Control Frame Parser (re-exported from kernel `protocol`)
// ============================================================================

pub use crate::protocol::{parse_gdt_tolerance_text, GdtRow};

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_layout: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_layout: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChamferCallout {
    pub raw_text: String,
    pub size_mm: f64,
    pub angle_deg: f64,
    pub xy: [f64; 2],
    pub layer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_layout: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoughnessCallout {
    pub raw_text: String,
    pub parameter: String, // "Ra" | "Rz" | "Ry"
    pub value_um: f64,
    pub xy: [f64; 2],
    pub layer: String,
    /// `"text"` | `"stroked_symbol"` | `"proxy_symbol"`
    pub source: &'static str,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_layout: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PmiReport {
    pub ok: bool,
    pub file: String,
    pub layout: String,
    pub unit_to_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_unavailable_reason: Option<String>,
    #[serde(flatten)]
    pub degradation: cad_kernel::DegradationMeta,
    pub gdt_count: usize,
    pub iso286_count: usize,
    pub thread_count: usize,
    pub chamfer_count: usize,
    pub roughness_count: usize,
    pub proxy_entities_decoded: usize,
    pub general_toleranced_count: usize,
    pub balloon_count: usize,
    pub gdt_frames: Vec<GdtFrame>,
    pub iso286_fits: Vec<Iso286FitResult>,
    pub threads: Vec<ThreadCallout>,
    pub chamfers: Vec<ChamferCallout>,
    pub roughness: Vec<RoughnessCallout>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub general_tolerance_spec: Option<GeneralToleranceSpec>,
    pub general_toleranced_dims: Vec<GeneralTolerancedDim>,
    pub balloons: Vec<InspectionBalloon>,
    pub annotation_attributions: Vec<AnnotationAttribution>,
}

fn r2(v: f64) -> f64 {
    ((v * 100.0).round() / 100.0) + 0.0
}

fn r4(v: f64) -> f64 {
    ((v * 10_000.0).round() / 10_000.0) + 0.0
}

#[derive(Clone)]
struct McadStrokeSeg {
    a: [f64; 2],
    b: [f64; 2],
    layer: String,
    from_proxy: bool,
}

#[derive(Clone)]
struct ExtractedDimInfo {
    handle: String,
    raw_text: String,
    dim_kind: &'static str, // "linear" | "diameter" | "radius" | "chamfer" | "angular"
    nominal_mm: Option<f64>,
    shorter_leg_mm: Option<f64>,
    leg_scale_inv: f64,
    ang_leg1: Option<([f64; 2], [f64; 2])>,
    ang_leg2: Option<([f64; 2], [f64; 2])>,
    explicit_tol: Option<(f64, f64)>, // (upper_dev_mm, lower_dev_mm)
    has_iso286_fit: bool,
    is_thread: bool,
    is_reference: bool,
    xy: [f64; 2],
    layer: String,
    source_layout: Option<String>,
}

fn normalize_gdt_diameter_signs(raw: &str) -> String {
    raw.replace('\u{2205}', "⌀")
        .replace('ø', "⌀")
        .replace('φ', "⌀")
        .replace("%%c", "⌀")
        .replace("%%C", "⌀")
}

fn is_chamfer_dim_override(txt: &str) -> Option<f64> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = RE
        .get_or_init(|| {
            Regex::new(r"(?i)^\s*(?:\d+\s*[-x×]\s*)?C(\d+(?:\.\d+)?)(?:\s*[x×]\s*45\s*[°度]?)?\s*$")
                .ok()
        })
        .as_ref()?;
    let caps = re.captures(txt.trim())?;
    let sz: f64 = caps.get(1)?.as_str().parse().ok()?;
    if sz > 0.0 && sz <= 12.0 {
        Some(sz)
    } else {
        None
    }
}

fn is_thread_dim_override(txt: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = RE
        .get_or_init(|| {
            Regex::new(r"^\s*(?:\d+\s*[-xX×]\s*)?(?:M\d+(?:\.\d+)?(?:[xX×]\d+(?:\.\d+)?)?(?:-[4-8][A-Za-z])?|(?i:Tr)\d+[xX×]\d+(?:\.\d+)?|(?i:G)\s*\d+/\d+|(?i:NPT)\s*\d+/\d+)\s*$")
                .ok()
        })
        .as_ref()
    else {
        return false;
    };
    let trimmed = txt.trim();
    if !re.is_match(trimmed) {
        return false;
    }
    if let Some(rest) = trimmed
        .to_ascii_uppercase()
        .split('M')
        .nth(1)
    {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(d_val) = digits.parse::<u32>() {
            if d_val == 0 || d_val > 120 {
                return false;
            }
        }
    }
    true
}

/// Standard ISO 1302 / GB/T 131 surface roughness Ra/Rz preferred numeric series (µm).
fn is_standard_roughness_value(val: f64) -> bool {
    const SERIES: [f64; 39] = [
        0.008, 0.01, 0.012, 0.016, 0.02, 0.025, 0.032, 0.04, 0.05, 0.063, 0.08, 0.1, 0.125, 0.16,
        0.2, 0.25, 0.32, 0.4, 0.5, 0.63, 0.8, 1.0, 1.25, 1.6, 2.0, 2.5, 3.2, 4.0, 5.0, 6.3, 8.0,
        10.0, 12.5, 16.0, 20.0, 25.0, 32.0, 40.0, 50.0,
    ];
    SERIES.iter().any(|&s| (val - s).abs() <= s * 0.02 + 1e-4)
}

/// Parse a standalone roughness numeric token (e.g. `"1.6"`, `"3.2"`, `"Ra 0.8"`, `"Rz6.3"`)
/// near a stroked roughness checkmark.
/// Returns `(parameter, value_um, strict_integer_tick)`.
fn parse_stroked_roughness_label(txt: &str) -> Option<(String, f64, bool)> {
    let trimmed = txt.trim();
    if trimmed.is_empty() || trimmed.len() > 16 {
        return None;
    }
    static LAB_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = LAB_RE
        .get_or_init(|| Regex::new(r"(?i)^\s*(Ra|Rz|Ry)?\s*[=:]?\s*((?:\d+(?:[.,]\d+)?|[.,]\d+))\s*$").ok())
        .as_ref()?;
    let caps = re.captures(trimmed)?;
    let num_str = caps.get(2)?.as_str();
    let val: f64 = num_str.replace(',', ".").parse().ok()?;
    let explicit_param = caps.get(1).map(|m| match m.as_str().to_ascii_lowercase().as_str() {
        "ra" => "Ra".to_string(),
        "rz" => "Rz".to_string(),
        _ => "Ry".to_string(),
    });
    if let Some(param) = explicit_param {
        if val > 0.0 && val <= 1000.0 {
            return Some((param, val, false));
        }
        return None;
    }
    // Without an explicit Ra/Rz/Ry prefix:
    // NEVER accept bare single-digit integers like "1", "2", "4", "5", "8".
    // Only accept canonical decimal ISO 1302 values (with non-zero fractional part),
    // or "25" / "50" / "100" strictly when accompanied by a closed-triangle / [52..68] deg tick.
    if matches!(num_str, "25" | "50" | "100") {
        return Some(("Ra".to_string(), val, true));
    }
    if num_str.contains('.')
        && (val - val.round()).abs() > 1e-6
        && is_standard_roughness_value(val)
    {
        Some(("Ra".to_string(), val, false))
    } else {
        None
    }
}

/// Parse explicit bilateral/symmetric tolerances from a dimension text, e.g. `"50±0.05"`,
/// `"50 +-0.1"`, `"1.250 +/-.005"`, `"20 +0.02/-0.01"`, `"20 +0.02 -0.01"`.
fn parse_explicit_dim_tolerance(txt: &str) -> Option<(f64, f64)> {
    let normalized = txt.replace(',', ".");
    let txt = normalized.as_str();
    static SYM_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static ASYM_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let sym_re = SYM_RE.get_or_init(|| {
        Regex::new(r"(?:±|\+/-|\+-|%%p|%%P)\s*((?:\d+(?:\.\d+)?|\.\d+))").ok()
    });
    if let Some(re) = sym_re {
        if let Some(caps) = re.captures(txt) {
            if let Some(m1) = caps.get(1) {
                if let Ok(v) = m1.as_str().parse::<f64>() {
                    if v > 0.0 && v < 100.0 {
                        return Some((r4(v), r4(-v)));
                    }
                }
            }
        }
    }
    let asym_re = ASYM_RE.get_or_init(|| {
        Regex::new(r"([+-]\s*(?:\d+(?:\.\d+)?|\.\d+)|0)\s*[/\^]\s*([+-]\s*(?:\d+(?:\.\d+)?|\.\d+)|0)|([+-]\s*(?:\d+(?:\.\d+)?|\.\d+))\s+([+-]\s*(?:\d+(?:\.\d+)?|\.\d+))").ok()
    });
    if let Some(re) = asym_re {
        if let Some(caps) = re.captures(txt) {
            let (m1, m2) = match (caps.get(1), caps.get(2)) {
                (Some(a), Some(b)) => (a.as_str(), b.as_str()),
                _ => match (caps.get(3), caps.get(4)) {
                    (Some(a), Some(b)) => (a.as_str(), b.as_str()),
                    _ => return None,
                },
            };
            let s1 = m1.replace(' ', "");
            let s2 = m2.replace(' ', "");
            if let (Ok(v1), Ok(v2)) = (s1.parse::<f64>(), s2.parse::<f64>()) {
                if v1.abs() < 100.0 && v2.abs() < 100.0 && (v1 != 0.0 || v2 != 0.0) {
                    return Some((r4(v1.max(v2)), r4(v1.min(v2))));
                }
            }
        }
    }
    None
}

/// Factor from the number shown in a dimension to the reported unit, for the nominal value and
/// its deviations alike: degrees stay degrees and chamfer sizes are already in millimetres.
fn dim_text_to_mm(dim_kind: &str, insunits_to_mm: Option<f64>) -> Option<f64> {
    match dim_kind {
        "angular" => Some(1.0),
        "chamfer" => insunits_to_mm.map(|_| 1.0),
        _ => insunits_to_mm,
    }
}

fn is_roughness_ignored_layer(layer: &str) -> bool {
    let up = layer.trim().to_ascii_uppercase();
    up.starts_with("WALL")
        || up.contains("-WALL")
        || up.starts_with("AXIS")
        || up.starts_with("GRID")
        || up.starts_with("BORDER")
        || up.starts_with("FRAME")
        || layer.contains('墙')
        || layer.contains('轴')
        || layer.contains("图框")
}

/// Detect 2-4 stroke hand-drawn surface roughness checkmarks (ISO 1302 / GB/T 131):
/// a characteristic ~60° asymmetric V-tick (short leg + ~2x long leg + optional horizontal shelf
/// or closed triangle bar) paired with a nearby standard roughness number (`0.4, 0.8, 1.6, 3.2...`).
fn detect_stroked_roughness(
    strokes: &[McadStrokeSeg],
    text_items: &[(String, [f64; 2], String, bool, bool)], // (txt, xy, layer, is_geom_bound, from_proxy)
    existing_roughness: &[RoughnessCallout],
    median_text_h: f64,
) -> Vec<RoughnessCallout> {
    if strokes.len() < 2 || text_items.is_empty() {
        return Vec::new();
    }
    let max_arm_len = median_text_h * 25.0;
    let min_arm_len = median_text_h * 0.45;

    // Filter candidate short/medium strokes (excluding wall/grid/border layers) to keep RTree tight
    let cands: Vec<&McadStrokeSeg> = strokes
        .iter()
        .filter(|s| {
            if is_roughness_ignored_layer(&s.layer) {
                return false;
            }
            let l = (s.b[0] - s.a[0]).hypot(s.b[1] - s.a[1]);
            l >= min_arm_len && l <= max_arm_len
        })
        .collect();
    if cands.len() < 2 {
        return Vec::new();
    }

    let long_nodes: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = strokes
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            let l = (s.b[0] - s.a[0]).hypot(s.b[1] - s.a[1]);
            l > max_arm_len || is_roughness_ignored_layer(&s.layer)
        })
        .map(|(i, s)| {
            GeomWithData::new(
                Rectangle::from_corners(
                    [s.a[0].min(s.b[0]), s.a[1].min(s.b[1])],
                    [s.a[0].max(s.b[0]), s.a[1].max(s.b[1])],
                ),
                i,
            )
        })
        .collect();
    let long_tree = RTree::bulk_load(long_nodes);
    let touches_long_line: Vec<bool> = cands
        .iter()
        .map(|s| {
            let l = (s.b[0] - s.a[0]).hypot(s.b[1] - s.a[1]);
            let tol = (l * 0.15).clamp(median_text_h * 0.05, median_text_h);
            let env = AABB::from_corners(
                [s.a[0].min(s.b[0]) - tol, s.a[1].min(s.b[1]) - tol],
                [s.a[0].max(s.b[0]) + tol, s.a[1].max(s.b[1]) + tol],
            );
            long_tree.locate_in_envelope_intersecting(env).any(|nb| {
                let ls = &strokes[nb.data];
                let d1 = crate::dist_pt_seg(s.a, ls.a, ls.b);
                let d2 = crate::dist_pt_seg(s.b, ls.a, ls.b);
                d1 <= tol || d2 <= tol
            })
        })
        .collect();

    let nodes: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = cands
        .iter()
        .enumerate()
        .map(|(i, s)| {
            GeomWithData::new(
                Rectangle::from_corners(
                    [s.a[0].min(s.b[0]), s.a[1].min(s.b[1])],
                    [s.a[0].max(s.b[0]), s.a[1].max(s.b[1])],
                ),
                i,
            )
        })
        .collect();
    let tree = RTree::bulk_load(nodes);

    // Pre-filter candidate roughness numeric texts
    let rough_texts: Vec<(usize, String, f64, bool)> = text_items
        .iter()
        .enumerate()
        .filter_map(|(i, (txt, _, _, _, _))| {
            let (param, val, strict_tick) = parse_stroked_roughness_label(txt)?;
            Some((i, param, val, strict_tick))
        })
        .collect();
    if rough_texts.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut used_text_indices: HashSet<usize> = HashSet::new();
    let mut seen_vertices: Vec<[f64; 2]> = Vec::new();

    for i in 0..cands.len() {
        let sa = cands[i];
        let la = (sa.b[0] - sa.a[0]).hypot(sa.b[1] - sa.a[1]);
        let snap = (la * 0.12).clamp(median_text_h * 0.05, median_text_h);
        let env = AABB::from_corners(
            [sa.a[0].min(sa.b[0]) - snap, sa.a[1].min(sa.b[1]) - snap],
            [sa.a[0].max(sa.b[0]) + snap, sa.a[1].max(sa.b[1]) + snap],
        );
        for nb in tree.locate_in_envelope_intersecting(env) {
            let j = nb.data;
            if j <= i {
                continue;
            }
            let sb = cands[j];
            let lb = (sb.b[0] - sb.a[0]).hypot(sb.b[1] - sb.a[1]);
            // Find shared vertex V between sa and sb
            let pairs = [
                (sa.a, sa.b, sb.a, sb.b),
                (sa.a, sa.b, sb.b, sb.a),
                (sa.b, sa.a, sb.a, sb.b),
                (sa.b, sa.a, sb.b, sb.a),
            ];
            let Some((va, oa, vb, ob)) = pairs
                .into_iter()
                .min_by(|p, q| {
                    let dp = (p.0[0] - p.2[0]).hypot(p.0[1] - p.2[1]);
                    let dq = (q.0[0] - q.2[0]).hypot(q.0[1] - q.2[1]);
                    dp.total_cmp(&dq)
                })
                .filter(|p| (p.0[0] - p.2[0]).hypot(p.0[1] - p.2[1]) <= snap)
            else {
                continue;
            };
            let v_tip = [0.5 * (va[0] + vb[0]), 0.5 * (va[1] + vb[1])];
            let (l_short, l_long, p_short, p_long) = if la <= lb {
                (la, lb, oa, ob)
            } else {
                (lb, la, ob, oa)
            };
            let ratio = l_long / l_short.max(1e-9);
            // Standard ISO 1302 tick has long_leg ≈ 2 * short_leg (allow 1.45..3.2)
            if !(1.45..=3.2).contains(&ratio) {
                continue;
            }
            let vs = [(p_short[0] - v_tip[0]) / l_short, (p_short[1] - v_tip[1]) / l_short];
            let vl = [(p_long[0] - v_tip[0]) / l_long, (p_long[1] - v_tip[1]) / l_long];
            let cos_th = (vs[0] * vl[0] + vs[1] * vl[1]).clamp(-1.0, 1.0);
            let ang_deg = cos_th.acos().to_degrees();
            // Standard tick angle is 60 deg (allow 42..78 deg)
            if !(42.0..=78.0).contains(&ang_deg) {
                continue;
            }

            // Optional 3rd stroke: horizontal/shelf line attached at p_long OR closed triangle bar from p_short
            let shelf_snap = (l_short * 0.25).max(snap);
            let shelf_env = AABB::from_corners(
                [p_long[0] - shelf_snap, p_long[1] - shelf_snap],
                [p_long[0] + shelf_snap, p_long[1] + shelf_snap],
            );
            let mut shelf_far_pt: Option<[f64; 2]> = None;
            for snode in tree.locate_in_envelope_intersecting(shelf_env) {
                let k = snode.data;
                if k == i || k == j {
                    continue;
                }
                let sc = cands[k];
                let d1 = (sc.a[0] - p_long[0]).hypot(sc.a[1] - p_long[1]);
                let d2 = (sc.b[0] - p_long[0]).hypot(sc.b[1] - p_long[1]);
                if d1 <= shelf_snap {
                    shelf_far_pt = Some(sc.b);
                    break;
                } else if d2 <= shelf_snap {
                    shelf_far_pt = Some(sc.a);
                    break;
                }
            }
            let tri_env = AABB::from_corners(
                [p_short[0] - shelf_snap, p_short[1] - shelf_snap],
                [p_short[0] + shelf_snap, p_short[1] + shelf_snap],
            );
            let has_closed_triangle = tree.locate_in_envelope_intersecting(tri_env).any(|tnode| {
                let k = tnode.data;
                if k == i || k == j {
                    return false;
                }
                let sc = cands[k];
                let d_sa = (sc.a[0] - p_short[0]).hypot(sc.a[1] - p_short[1]);
                let d_sb = (sc.b[0] - p_short[0]).hypot(sc.b[1] - p_short[1]);
                if d_sa <= shelf_snap {
                    crate::dist_pt_seg(sc.b, v_tip, p_long) <= shelf_snap
                } else if d_sb <= shelf_snap {
                    crate::dist_pt_seg(sc.a, v_tip, p_long) <= shelf_snap
                } else {
                    false
                }
            });

            // Deduplicate vertex if already matched
            if seen_vertices
                .iter()
                .any(|sv| (sv[0] - v_tip[0]).hypot(sv[1] - v_tip[1]) <= l_short * 0.5)
            {
                continue;
            }

            // Compute symbol interior region (bisector between short & long arm, and near optional shelf)
            let bx = vs[0] + vl[0];
            let by = vs[1] + vl[1];
            let blen = bx.hypot(by).max(1e-9);
            let anchor = [
                v_tip[0] + (bx / blen) * (l_short * 1.1),
                v_tip[1] + (by / blen) * (l_short * 1.1),
            ];
            let search_r = (l_long * 1.35).max(median_text_h * 3.5);
            let tick_isolated = !touches_long_line[i] && !touches_long_line[j];
            let tick_strict_geom = (52.0..=68.0).contains(&ang_deg)
                && (1.7..=3.2).contains(&ratio)
                && tick_isolated
                && (has_closed_triangle || shelf_far_pt.is_some());

            let best_txt = rough_texts
                .iter()
                .filter(|(ti, _, _, strict_tick)| {
                    !used_text_indices.contains(ti) && (!*strict_tick || tick_strict_geom)
                })
                .filter_map(|&(ti, ref param, val, _)| {
                    let (_, txy, _, _, _) = &text_items[ti];
                    let d_anchor = (txy[0] - anchor[0]).hypot(txy[1] - anchor[1]);
                    let d_shelf = shelf_far_pt
                        .map(|sf| {
                            let sm = [0.5 * (p_long[0] + sf[0]), 0.5 * (p_long[1] + sf[1])];
                            (txy[0] - sm[0]).hypot(txy[1] - sm[1])
                        })
                        .unwrap_or(f64::INFINITY);
                    let d = d_anchor.min(d_shelf);
                    if d <= search_r {
                        Some((d, ti, param.clone(), val))
                    } else {
                        None
                    }
                })
                .min_by(|a, b| a.0.total_cmp(&b.0));

            let Some((_, ti, param, val)) = best_txt else {
                continue;
            };

            // Avoid duplicating an explicit text-based roughness already recorded at the same spot
            let (ref raw_txt, txy, ref tlayer, _, from_proxy_txt) = text_items[ti];
            let already = existing_roughness.iter().any(|r| {
                (r.value_um - val).abs() < 1e-4
                    && (r.xy[0] - txy[0]).hypot(r.xy[1] - txy[1]) <= search_r
            });
            if already {
                continue;
            }

            used_text_indices.insert(ti);
            seen_vertices.push(v_tip);
            let src = if sa.from_proxy || sb.from_proxy || from_proxy_txt {
                "proxy_symbol"
            } else {
                "stroked_symbol"
            };
            out.push(RoughnessCallout {
                raw_text: raw_txt.clone(),
                parameter: param,
                value_um: val,
                xy: [r2(v_tip[0]), r2(v_tip[1])],
                layer: if tlayer == "0" && sa.layer != "0" {
                    sa.layer.clone()
                } else {
                    tlayer.clone()
                },
                source: src,
                source_layout: None,
            });
        }
    }

    out
}

fn suggest_gauge(category: &str, tol_width: Option<f64>, is_hole: Option<bool>) -> &'static str {
    match category {
        "iso286_fit" => {
            let tw = tol_width.unwrap_or(0.05);
            if is_hole == Some(true) {
                if tw <= 0.015 {
                    "CMM / Air Gauge / Pin Gauge (Go/No-Go)"
                } else if tw <= 0.05 {
                    "Plug Gauge (Go/No-Go) / Bore Micrometer"
                } else {
                    "Bore Gauge / Digital Caliper"
                }
            } else if tw <= 0.02 {
                "Outside Micrometer / Snap Gauge"
            } else {
                "Digital Micrometer / Caliper"
            }
        }
        "gdt" => "CMM / Dial Indicator & Surface Plate",
        "thread" => "Thread Go/No-Go Plug/Ring Gauge",
        "roughness" => "Surface Profilometer (Stylus Ra)",
        "chamfer" => "Chamfer Gauge / Optical Comparator",
        "general_tolerance_angular" | "dimension_angular" => {
            "Bevel Protractor / Sine Bar / Optical Comparator"
        }
        "general_tolerance" | "dimension" => {
            let tw = tol_width.unwrap_or(0.6);
            if tw <= 0.04 {
                "Micrometer / CMM"
            } else if tw <= 0.25 {
                "Digital Caliper (0.01mm)"
            } else {
                "Vernier Caliper / Height Gauge"
            }
        }
        _ => "Digital Caliper",
    }
}

#[derive(Default)]
struct McadLayoutSpace {
    source_layout: Option<String>,
    geom_meta: Vec<(&'static str, String, [f64; 2])>,
    geom_nodes: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    leaders: Vec<([f64; 2], [f64; 2])>,
    raw_gdt: Vec<(String, String, [f64; 2], String, Vec<GdtRow>)>,
    text_items: Vec<(String, [f64; 2], String, bool, bool)>,
    stroke_segs: Vec<McadStrokeSeg>,
    extracted_dims: Vec<ExtractedDimInfo>,
}

fn scale_context_from_scene(scene: &NormalizedScene) -> cad_kernel::ScaleContext {
    let mut boxes: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(scene.entities.len().min(4096));
    let mut text_hs: Vec<f64> = Vec::with_capacity(256);
    for ent in &scene.entities {
        if ent.occluded_by_wipeout {
            continue;
        }
        if ent.bbox.iter().all(|v| v.is_finite()) {
            boxes.push((ent.bbox[0], ent.bbox[1], ent.bbox[2], ent.bbox[3]));
        }
        if text_hs.len() < 2048
            && matches!(ent.etype.as_str(), "TEXT" | "MTEXT" | "ATTRIB")
            && ent.height.is_finite()
            && ent.height.abs() > 1e-6
        {
            text_hs.push(ent.height.abs());
        }
    }
    let (sw, sh) = compute_smart_bbox_rs(&boxes)
        .map(|b| ((b.xmax - b.xmin).abs(), (b.ymax - b.ymin).abs()))
        .unwrap_or((100.0, 100.0));
    cad_kernel::ScaleContext::new(
        sw,
        sh,
        &text_hs,
        scene.units.insunits_code,
        scene.units.to_mm,
    )
}

fn scene_has_top_level_pmi_entities(scene: &NormalizedScene) -> bool {
    scene.entities.iter().any(|ent| {
        !ent.occluded_by_wipeout
            && !scene.space_scales.contains_key(&ent.space)
            && ent.insert_handle_path.is_empty()
            && matches!(
                ent.etype.as_str(),
                "DIMENSION" | "TOLERANCE" | "MULTILEADER" | "LEADER" | "TEXT" | "MTEXT"
            )
    })
}

fn collect_mcad_space_from_scene(
    scene: &NormalizedScene,
    source_layout: Option<String>,
    skip_viewport_pmi: bool,
    insunits_code: i16,
    insunits_to_mm: Option<f64>,
    proxy_entities_decoded: &mut usize,
) -> McadLayoutSpace {
    let mut space = McadLayoutSpace {
        source_layout: source_layout.clone(),
        ..Default::default()
    };
    let mut decoded_proxy_keys: HashSet<(usize, u64, Arc<[String]>)> = HashSet::new();

    for ent in &scene.entities {
        if ent.occluded_by_wipeout {
            continue;
        }
        let in_viewport = scene.space_scales.contains_key(&ent.space);
        let vp_scale = scene
            .space_scales
            .get(&ent.space)
            .copied()
            .filter(|s| s.is_finite() && *s > 1e-12);
        let leg_scale_inv = vp_scale.map_or(1.0, |s| 1.0 / s);
        let anchor_xy = ent.points.first().copied().unwrap_or([
            0.5 * (ent.bbox[0] + ent.bbox[2]),
            0.5 * (ent.bbox[1] + ent.bbox[3]),
        ]);

        if ent.representation == Representation::Tolerance || ent.etype == "TOLERANCE" {
            if skip_viewport_pmi && in_viewport {
                continue;
            }
            let raw_str = ent
                .raw_text
                .as_deref()
                .or(ent.text.as_deref())
                .unwrap_or("");
            let norm_tol = normalize_gdt_diameter_signs(raw_str);
            let rows = parse_gdt_tolerance_text(&norm_tol);
            if !rows.is_empty() {
                space.raw_gdt.push((
                    ent.handle_hex.clone(),
                    ent.layer.clone(),
                    anchor_xy,
                    raw_str.to_string(),
                    rows,
                ));
            }
            continue;
        }

        if ent.representation == Representation::ProxyText {
            if skip_viewport_pmi && in_viewport {
                continue;
            }
            decoded_proxy_keys.insert((
                ent.source_document_id,
                ent.handle,
                Arc::clone(&ent.insert_handle_path),
            ));
            let display_txt = ent.text.as_deref().map(str::trim).unwrap_or("");
            let gdt_src = ent.raw_text.as_deref().unwrap_or(display_txt);
            if !gdt_src.is_empty() {
                let norm_raw = normalize_gdt_diameter_signs(gdt_src);
                let rows = parse_gdt_tolerance_text(&norm_raw);
                if !rows.is_empty() {
                    space.raw_gdt.push((
                        ent.handle_hex.clone(),
                        ent.layer.clone(),
                        anchor_xy,
                        gdt_src.to_string(),
                        rows,
                    ));
                }
            }
            if !display_txt.is_empty() {
                space.text_items.push((
                    display_txt.to_string(),
                    anchor_xy,
                    ent.layer.clone(),
                    true,
                    true,
                ));
            }
            continue;
        }

        if ent.representation == Representation::ProxyStroke {
            if skip_viewport_pmi && in_viewport {
                continue;
            }
            decoded_proxy_keys.insert((
                ent.source_document_id,
                ent.handle,
                Arc::clone(&ent.insert_handle_path),
            ));
            for win in ent.points.windows(2) {
                if (win[1][0] - win[0][0]).hypot(win[1][1] - win[0][1]) > 1e-5 {
                    space.stroke_segs.push(McadStrokeSeg {
                        a: win[0],
                        b: win[1],
                        layer: ent.layer.clone(),
                        from_proxy: true,
                    });
                }
            }
            continue;
        }

        if let Some(ref ml_geom) = ent.multileader {
            if skip_viewport_pmi && in_viewport {
                continue;
            }
            if let Some(txt) = ent.text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let xy = ml_geom
                    .content_at
                    .or_else(|| ent.points.last().copied())
                    .unwrap_or(anchor_xy);
                space
                    .text_items
                    .push((txt.to_string(), xy, ent.layer.clone(), true, false));
            }
            continue;
        }

        if ent.representation == Representation::Leader {
            if skip_viewport_pmi && in_viewport {
                continue;
            }
            if let (Some(&first), Some(&last)) = (ent.points.first(), ent.points.last()) {
                space.leaders.push((first, last));
            }
            continue;
        }

        if let Some(ref dim_geom) = ent.dimension {
            if skip_viewport_pmi && in_viewport {
                continue;
            }
            // Skip AutoCAD parametric dynamic constraint dimensions (non-plotting expressions
            // such as `BHtopLeft=BOLTHOLE` on `*LayerNameForDynamicConstraint`, #8.10).
            if ent.layer.eq_ignore_ascii_case("*LayerNameForDynamicConstraint") {
                continue;
            }
            let cad_kernel::entity_geom::dimension::DimensionGeometry {
                dimension_type,
                defpoint1,
                defpoint2,
                angle_vertex,
                defpoint3,
                text_middle_point,
                measured_cad,
                override_text,
                dimlfac,
                style_name,
                ..
            } = dim_geom.as_ref();

            let Some(xy) = *text_middle_point else {
                continue;
            };
            let mut txt = ent.text.as_deref().unwrap_or("").trim().to_string();
            // Preserve diameter sign if it's a Diameter dimension whose shown text omitted it
            if *dimension_type == "diameter"
                && !txt.is_empty()
                && !txt.contains(['Ø', 'Φ', 'ø', 'φ', '∅', '⌀'])
                && !txt.contains("%%c")
                && !txt.contains("%%C")
            {
                txt = format!("∅{txt}");
            }
            if !txt.is_empty() {
                space
                    .text_items
                    .push((txt.clone(), xy, ent.layer.clone(), true, false));
            }
            let is_angular = matches!(*dimension_type, "angular_2ln" | "angular_3pt");
            let mut dim_kind = match *dimension_type {
                "diameter" => "diameter",
                "radius" | "large_radial" => "radius",
                "angular_2ln" | "angular_3pt" => "angular",
                _ => "linear",
            };
            let chamfer_override_sz = is_chamfer_dim_override(&txt);
            let is_thread = is_thread_dim_override(&txt);
            if chamfer_override_sz.is_some() {
                dim_kind = "chamfer";
            }
            let shorter_leg = |a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]| {
                let scale = insunits_to_mm?;
                let l1 = (b[0] - a[0]).hypot(b[1] - a[1]) * leg_scale_inv * scale;
                let l2 = (d[0] - c[0]).hypot(d[1] - c[1]) * leg_scale_inv * scale;
                (l1 > 1e-6 && l2 > 1e-6).then_some(l1.min(l2))
            };
            let (shorter_leg_mm, ang_leg1, ang_leg2) = match *dimension_type {
                "angular_2ln" => match (*defpoint1, *defpoint2, *angle_vertex, *defpoint3) {
                    (Some(p1a), Some(p1b), Some(p2a), Some(p2b)) => {
                        let sl = shorter_leg(p1a, p1b, p2a, p2b);
                        (sl, Some((p1a, p1b)), Some((p2a, p2b)))
                    }
                    _ => (None, None, None),
                },
                "angular_3pt" => match (*angle_vertex, *defpoint1, *defpoint2) {
                    (Some(v), Some(p1), Some(p2)) => {
                        let sl = shorter_leg(v, p1, v, p2);
                        (sl, Some((v, p1)), Some((v, p2)))
                    }
                    _ => (None, None, None),
                },
                _ => (None, None, None),
            };
            let raw_measured = measured_cad.unwrap_or(ent.length);
            let eff_measured_cad = if is_angular {
                raw_measured
            } else {
                raw_measured * leg_scale_inv
            };
            let dimlfac_eff = if is_angular {
                1.0
            } else {
                dimlfac.unwrap_or(1.0)
            };
            let shown_numeric = if is_angular {
                eff_measured_cad
            } else {
                eff_measured_cad * dimlfac_eff
            };
            let is_explicit_override = override_text.as_deref().is_some_and(|ov| {
                let clean = crate::strip_mtext_formatting_with_font(ov, "");
                let clean = clean.trim();
                !clean.is_empty() && !ov.contains("<>") && !clean.contains("<>")
            });
            let is_ezdxf_bogus_lfac = !is_explicit_override
                && dimlfac_eff >= 99.9
                && eff_measured_cad.is_finite()
                && eff_measured_cad > 0.0
                && (style_name
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("EZDXF"))
                    || (insunits_code == 4
                        && eff_measured_cad <= 4000.0
                        && shown_numeric > 4000.0));
            let nominal_val = if let Some(csz) = chamfer_override_sz {
                csz
            } else if is_ezdxf_bogus_lfac {
                eff_measured_cad
            } else if shown_numeric.is_finite() && shown_numeric > 0.0 {
                shown_numeric
            } else {
                eff_measured_cad
            };
            if is_ezdxf_bogus_lfac && (txt.is_empty() || txt.trim().parse::<f64>().is_ok()) {
                txt = crate::format_dimension_number(nominal_val);
            }
            if nominal_val.is_finite() && nominal_val > 0.0 {
                let text_to_mm = dim_text_to_mm(dim_kind, insunits_to_mm);
                let nominal_mm = text_to_mm.map(|scale| nominal_val * scale);
                let trimmed = txt.trim();
                let is_ref = trimmed.starts_with('(') && trimmed.ends_with(')');
                let has_fit = !parse_all_iso286_fits(&txt).is_empty();
                let explicit_tol = parse_explicit_dim_tolerance(&txt).map(|(upper, lower)| {
                    let scale = text_to_mm.unwrap_or(1.0);
                    (r4(upper * scale), r4(lower * scale))
                });
                space.extracted_dims.push(ExtractedDimInfo {
                    handle: ent.handle_hex.clone(),
                    raw_text: if txt.is_empty() {
                        crate::format_dimension_number(nominal_val)
                    } else {
                        txt
                    },
                    dim_kind,
                    nominal_mm: nominal_mm.filter(|v| v.is_finite()).map(r4),
                    shorter_leg_mm,
                    leg_scale_inv,
                    ang_leg1,
                    ang_leg2,
                    explicit_tol,
                    has_iso286_fit: has_fit,
                    is_thread,
                    is_reference: is_ref,
                    xy,
                    layer: ent.layer.clone(),
                    source_layout: source_layout.clone(),
                });
            }
            continue;
        }

        match ent.etype.as_str() {
            "TEXT" => {
                if skip_viewport_pmi && in_viewport {
                    continue;
                }
                if let Some(txt) = ent.text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let norm_txt = normalize_gdt_diameter_signs(txt);
                    let rows = parse_gdt_tolerance_text(&norm_txt);
                    if !rows.is_empty() {
                        space.raw_gdt.push((
                            ent.handle_hex.clone(),
                            ent.layer.clone(),
                            anchor_xy,
                            txt.to_string(),
                            rows,
                        ));
                    }
                    space
                        .text_items
                        .push((txt.to_string(), anchor_xy, ent.layer.clone(), false, false));
                }
            }
            "MTEXT" => {
                if skip_viewport_pmi && in_viewport {
                    continue;
                }
                let display_txt = ent.text.as_deref().map(str::trim).unwrap_or("");
                let gdt_src = ent.raw_text.as_deref().unwrap_or(display_txt);
                if !gdt_src.is_empty() {
                    let norm_raw = normalize_gdt_diameter_signs(gdt_src);
                    let rows = parse_gdt_tolerance_text(&norm_raw);
                    if !rows.is_empty() {
                        space.raw_gdt.push((
                            ent.handle_hex.clone(),
                            ent.layer.clone(),
                            anchor_xy,
                            gdt_src.to_string(),
                            rows,
                        ));
                    }
                }
                if !display_txt.is_empty() {
                    space.text_items.push((
                        display_txt.to_string(),
                        anchor_xy,
                        ent.layer.clone(),
                        false,
                        false,
                    ));
                }
            }
            "ATTRIB" => {
                if skip_viewport_pmi && in_viewport {
                    continue;
                }
                if let Some(txt) = ent.text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    space
                        .text_items
                        .push((txt.to_string(), anchor_xy, ent.layer.clone(), false, false));
                }
            }
            "CIRCLE" | "ARC" => {
                let kind_str: &'static str = if ent.etype == "CIRCLE" {
                    "CIRCLE"
                } else {
                    "ARC"
                };
                let idx = space.geom_meta.len();
                if let Some(pa) = ent.projected_arc.as_deref() {
                    let p = [pa.center.0, pa.center.1];
                    let r = pa.u.0.hypot(pa.u.1).max(pa.v.0.hypot(pa.v.1));
                    space.geom_meta.push((kind_str, ent.layer.clone(), p));
                    space.geom_nodes.push(GeomWithData::new(
                        Rectangle::from_corners([p[0] - r, p[1] - r], [p[0] + r, p[1] + r]),
                        idx,
                    ));
                } else {
                    let p = [
                        0.5 * (ent.bbox[0] + ent.bbox[2]),
                        0.5 * (ent.bbox[1] + ent.bbox[3]),
                    ];
                    space.geom_meta.push((kind_str, ent.layer.clone(), p));
                    space.geom_nodes.push(GeomWithData::new(
                        Rectangle::from_corners([ent.bbox[0], ent.bbox[1]], [ent.bbox[2], ent.bbox[3]]),
                        idx,
                    ));
                }
            }
            "LINE" => {
                if ent.points.len() >= 2 {
                    let a = ent.points[0];
                    let b = ent.points[1];
                    if !(skip_viewport_pmi && in_viewport)
                        && (b[0] - a[0]).hypot(b[1] - a[1]) > 1e-6
                    {
                        space.stroke_segs.push(McadStrokeSeg {
                            a,
                            b,
                            layer: ent.layer.clone(),
                            from_proxy: false,
                        });
                    }
                    let idx = space.geom_meta.len();
                    space.geom_meta.push((
                        "LINE",
                        ent.layer.clone(),
                        [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])],
                    ));
                    space.geom_nodes.push(GeomWithData::new(
                        Rectangle::from_corners(
                            [a[0].min(b[0]), a[1].min(b[1])],
                            [a[0].max(b[0]), a[1].max(b[1])],
                        ),
                        idx,
                    ));
                }
            }
            "LWPOLYLINE" | "POLYLINE2D" => {
                if skip_viewport_pmi && in_viewport {
                    continue;
                }
                if ent.points.len() >= 2 {
                    for win in ent.points.windows(2) {
                        if (win[1][0] - win[0][0]).hypot(win[1][1] - win[0][1]) > 1e-6 {
                            space.stroke_segs.push(McadStrokeSeg {
                                a: win[0],
                                b: win[1],
                                layer: ent.layer.clone(),
                                from_proxy: false,
                            });
                        }
                    }
                    if ent.closed && ent.points.len() >= 3 {
                        if let (Some(&first), Some(&last)) = (ent.points.first(), ent.points.last())
                        {
                            if (first[0] - last[0]).hypot(first[1] - last[1]) > 1e-6 {
                                space.stroke_segs.push(McadStrokeSeg {
                                    a: last,
                                    b: first,
                                    layer: ent.layer.clone(),
                                    from_proxy: false,
                                });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    *proxy_entities_decoded += decoded_proxy_keys.len();
    space
}

/// Extract structured Mechanical PMI directly from a pre-built [`NormalizedScene`]
/// (zero `&CadDocument` traversal; honors XCLIP, WIPEOUT occlusion, PaperSpace viewports,
/// and unbounded MINSERT grids).
pub fn extract_pmi_from_scene(
    scene: &NormalizedScene,
    file_str: &str,
    pack: Option<&cad_plugin_api::RulePack>,
) -> PmiReport {
    extract_pmi_from_scene_with_harvester(scene, file_str, pack, Vec::new)
}

fn extract_pmi_from_scene_with_harvester(
    primary_scene: &NormalizedScene,
    file_str: &str,
    pack: Option<&cad_plugin_api::RulePack>,
    mut harvest_other_layouts: impl FnMut() -> Vec<Arc<NormalizedScene>>,
) -> PmiReport {
    crate::rule_telemetry::record_hit("mcad.extract_pmi");

    let insunits_code = primary_scene.units.insunits_code;
    let insunits_to_mm = crate::rule_pack_ctx::model_unit_mm(pack, insunits_code);
    let mut proxy_entities_decoded: usize = 0;

    let mut spaces: Vec<McadLayoutSpace> = Vec::new();
    let primary_space = collect_mcad_space_from_scene(
        primary_scene,
        None,
        false,
        insunits_code,
        insunits_to_mm,
        &mut proxy_entities_decoded,
    );
    let primary_empty = primary_space.extracted_dims.is_empty()
        && primary_space.raw_gdt.is_empty()
        && !primary_space
            .text_items
            .iter()
            .any(|(t, _, _, _, _)| !parse_all_iso286_fits(t).is_empty());
    spaces.push(primary_space);

    // AutoCAD Mechanical drawings frequently place 1:1 part geometry in `Model` and ALL
    // `DIMENSION`/`TOLERANCE`/fit callouts on Paper Space (`Layout1`). Keep harvested layouts in
    // separate `McadLayoutSpace` buckets so their geometry indexes never mix with Model Space
    // coordinates and every item carries `source_layout` (#8.11).
    let mut harvested_layouts: Vec<String> = Vec::new();
    if primary_scene.active_layout.eq_ignore_ascii_case("model") && primary_empty {
        for ps_scene in harvest_other_layouts() {
            if !scene_has_top_level_pmi_entities(&ps_scene) {
                continue;
            }
            let decoded_lname = ps_scene.active_layout.clone();
            let ps_space = collect_mcad_space_from_scene(
                &ps_scene,
                Some(decoded_lname.clone()),
                true,
                insunits_code,
                insunits_to_mm,
                &mut proxy_entities_decoded,
            );
            if !ps_space.extracted_dims.is_empty()
                || !ps_space.raw_gdt.is_empty()
                || !ps_space.text_items.is_empty()
            {
                harvested_layouts.push(decoded_lname);
                spaces.push(ps_space);
            }
        }
    }

    let scale_ctx = scale_context_from_scene(primary_scene);
    let leader_bind_r = (scale_ctx.median_text_h * 15.0)
        .max(scale_ctx.sheet_diag * 0.05)
        .max(1e-3);
    let search_r = (scale_ctx.median_text_h * 35.0)
        .max(scale_ctx.sheet_diag * 0.12)
        .max(1e-3);

    static THREAD_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static CHAMFER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static STANDALONE_CHAMFER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static ROUGH_RE: OnceLock<Option<Regex>> = OnceLock::new();

    // Case-sensitive `M` prevents lowercase shaft tolerance `m6` (`H7/m6`) and unit `m2`/`m3` (#8.6).
    let thread_re = THREAD_RE.get_or_init(|| {
        Regex::new(r"((?:M\d+(?:\.\d+)?(?:[xX×]\d+(?:\.\d+)?)?(?:-[4-8][A-Za-z])?)|(?:(?i:Tr)\d+[xX×]\d+(?:\.\d+)?)|(?:(?i:G)\s*\d+/\d+)|(?:(?i:NPT)\s*\d+/\d+))").ok()
    });
    let chamfer_re = CHAMFER_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:C(\d+(?:\.\d+)?)|(\d+(?:\.\d+)?)\s*[x×]\s*45\s*[°度]?)").ok()
    });
    let standalone_chamfer_re = STANDALONE_CHAMFER_RE.get_or_init(|| {
        Regex::new(r"^\s*(?:\d+\s*[x×]\s*)?C\d+(?:\.\d+)?(?:\s*[x×]\s*45\s*[°度]?)?(?:\s*[/,]\s*(?:\d+\s*[x×]\s*)?C\d+(?:\.\d+)?(?:\s*[x×]\s*45\s*[°度]?)?)*\s*$").ok()
    });
    let rough_re = ROUGH_RE.get_or_init(|| {
        Regex::new(r"(?i)(Ra|Rz|Ry)\s*[=:]?\s*((?:\d+(?:[.,]\d+)?|[.,]\d+))").ok()
    });

    let ascii_ident_bounds = |s: &str, start: usize, end: usize| -> bool {
        let bytes = s.as_bytes();
        let prev_ok = start == 0
            || (!bytes[start - 1].is_ascii_alphanumeric() && bytes[start - 1] != b'_');
        let next_ok = end >= bytes.len()
            || (!bytes[end].is_ascii_alphanumeric() && bytes[end] != b'_');
        prev_ok && next_ok
    };
    let thread_ident_bounds = |s: &str, start: usize, end: usize| -> bool {
        let bytes = s.as_bytes();
        let prev_qty_x = start >= 2
            && (bytes[start - 1] == b'X' || bytes[start - 1] == b'x')
            && bytes[start - 2].is_ascii_digit();
        let prev_ok = start == 0
            || prev_qty_x
            || (!bytes[start - 1].is_ascii_alphanumeric() && bytes[start - 1] != b'_');
        let next_ok = end >= bytes.len()
            || (!bytes[end].is_ascii_alphanumeric() && bytes[end] != b'_');
        prev_ok && next_ok
    };
    let leader_txt_tol = scale_ctx.leader_text_max_dist();

    let mut gdt_frames = Vec::new();
    let mut iso286_fits = Vec::new();
    let mut threads = Vec::new();
    let mut chamfers = Vec::new();
    let mut roughness = Vec::new();
    let mut extracted_dims: Vec<ExtractedDimInfo> = Vec::new();
    let mut general_tolerance_spec: Option<GeneralToleranceSpec> = None;

    for mut space in spaces {
        let src_lay = space.source_layout.clone();
        let geom_tree = RTree::bulk_load(space.geom_nodes);
        for (handle, layer, xy, raw_text, rows) in space.raw_gdt {
            // If a Leader's tail is close to the FCF, bind from the Leader's arrow tip; else from FCF xy
            let query_pt = space
                .leaders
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
                    let (et, ref ly, c) = space.geom_meta[node.data];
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
                source_layout: src_lay.clone(),
            });
        }

        for (txt, xy, layer, is_geom_bound, from_proxy) in &space.text_items {
            if general_tolerance_spec.is_none() {
                if let Some(spec) = parse_general_tolerance_spec(txt) {
                    general_tolerance_spec = Some(spec);
                }
            }
            let fits_with_spans = parse_all_iso286_fits_with_spans(txt);
            let fit_spans: Vec<(usize, usize)> = fits_with_spans.iter().map(|(_, sp)| *sp).collect();
            for (mut fit, _) in fits_with_spans {
                fit.xy = Some(*xy);
                fit.layer = Some(layer.clone());
                fit.source_layout = src_lay.clone();
                iso286_fits.push(fit);
            }
            if let Some(re) = thread_re {
                for caps in re.captures_iter(txt) {
                    if let Some(m) = caps.get(1) {
                        if !thread_ident_bounds(txt, m.start(), m.end()) {
                            continue;
                        }
                        if fit_spans.iter().any(|&(fs, fe)| m.start() < fe && m.end() > fs) {
                            continue;
                        }
                        let s = m.as_str();
                        let up = s.to_ascii_uppercase();
                        if s.starts_with('M') {
                            let digits: String =
                                s[1..].chars().take_while(|c| c.is_ascii_digit()).collect();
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
                            source_layout: src_lay.clone(),
                        });
                    }
                }
            }
            if let Some(re) = chamfer_re {
                if re.is_match(txt) {
                    let near_leader = !is_geom_bound
                        && space
                            .leaders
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
                                source_layout: src_lay.clone(),
                            });
                        }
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
                        if let Ok(val) = v.as_str().replace(',', ".").parse::<f64>() {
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
                                    source: if *from_proxy { "proxy_symbol" } else { "text" },
                                    source_layout: src_lay.clone(),
                                });
                            }
                        }
                    }
                }
            }
        }

        // 3-Line Stroked Surface-Roughness Symbol Graph Matcher (strictly within same layout space)
        let mut stroked_rough = detect_stroked_roughness(
            &space.stroke_segs,
            &space.text_items,
            &roughness,
            scale_ctx.median_text_h,
        );
        for sr in &mut stroked_rough {
            sr.source_layout = src_lay.clone();
        }
        roughness.extend(stroked_rough);

        // Resolve angular dimension shorter-leg length strictly within the same layout space
        for d in &mut space.extracted_dims {
            if d.dim_kind != "angular" {
                continue;
            }
            let resolve_leg_mm = |leg: Option<([f64; 2], [f64; 2])>| -> Option<f64> {
                let insunits_to_mm = insunits_to_mm?;
                let (pa, pb) = leg?;
                let dx = pb[0] - pa[0];
                let dy = pb[1] - pa[1];
                let l = dx.hypot(dy);
                if l > 1e-6 {
                    let ux = dx / l;
                    let uy = dy / l;
                    let mut best_seg_len = l;
                    for s in &space.stroke_segs {
                        let sdx = s.b[0] - s.a[0];
                        let sdy = s.b[1] - s.a[1];
                        let sl = sdx.hypot(sdy);
                        if sl <= l {
                            continue;
                        }
                        let dot = ((sdx / sl) * ux + (sdy / sl) * uy).abs();
                        if dot < 0.998 {
                            continue;
                        }
                        let tol = (0.02 * sl)
                            .clamp(scale_ctx.median_text_h * 0.004, scale_ctx.median_text_h * 0.1);
                        if crate::dist_pt_seg(pa, s.a, s.b) <= tol
                            && crate::dist_pt_seg(pb, s.a, s.b) <= tol
                        {
                            best_seg_len = best_seg_len.max(sl);
                        }
                    }
                    Some(best_seg_len * d.leg_scale_inv * insunits_to_mm)
                } else {
                    let mut best_seg_len = 0.0_f64;
                    for s in &space.stroke_segs {
                        let sl = (s.b[0] - s.a[0]).hypot(s.b[1] - s.a[1]);
                        if (s.a[0] - pa[0]).hypot(s.a[1] - pa[1]) <= scale_ctx.median_text_h * 0.02
                            || (s.b[0] - pa[0]).hypot(s.b[1] - pa[1])
                                <= scale_ctx.median_text_h * 0.02
                        {
                            if best_seg_len <= 0.0 || sl < best_seg_len {
                                best_seg_len = sl;
                            }
                        }
                    }
                    if best_seg_len > 1e-6 {
                        Some(best_seg_len * d.leg_scale_inv * insunits_to_mm)
                    } else {
                        None
                    }
                }
            };
            if let (Some(l1), Some(l2)) = (resolve_leg_mm(d.ang_leg1), resolve_leg_mm(d.ang_leg2)) {
                d.shorter_leg_mm = Some(l1.min(l2));
            }
        }
        extracted_dims.extend(space.extracted_dims);
    }

    // Apply GB/T 1804 / ISO 2768 general tolerance table to every untoleranced dimension
    // Fall back to user-confirmed `--context general_standard` when sheet text lacks a general tolerance note.
    if general_tolerance_spec.is_none() {
        if let Some(ctx_std) = pack.and_then(|p| p.context.general_standard.as_deref()) {
            if let Some(spec) = parse_general_tolerance_spec(ctx_std) {
                general_tolerance_spec = Some(spec);
            }
        }
    }

    let mut general_toleranced_dims: Vec<GeneralTolerancedDim> = Vec::new();
    if let Some(ref spec) = general_tolerance_spec {
        let cls_ch = spec.linear_class.chars().next().unwrap_or('m');
        let is_gbt1804 = spec.standard.starts_with("GB/T 1804");
        for d in &extracted_dims {
            let Some(nominal_val) = d.nominal_mm else { continue };
            if d.is_reference || d.has_iso286_fit || d.explicit_tol.is_some() || d.is_thread {
                continue;
            }
            let sym_opt = match d.dim_kind {
                "radius" | "chamfer" => {
                    lookup_gbt1804_chamfer_radius_tol_mm_for_standard(nominal_val, cls_ch, is_gbt1804)
                }
                "angular" => d
                    .shorter_leg_mm
                    .and_then(|leg_mm| lookup_gbt1804_angular_tol_deg(leg_mm, cls_ch)),
                _ => lookup_gbt1804_linear_tol_mm(nominal_val, cls_ch),
            };
            if let Some(sym) = sym_opt {
                let sym_r = r4(sym);
                let is_ang = d.dim_kind == "angular";
                general_toleranced_dims.push(GeneralTolerancedDim {
                    handle: d.handle.clone(),
                    raw_text: d.raw_text.clone(),
                    dim_kind: d.dim_kind,
                    unit: if is_ang { "deg" } else { "mm" },
                    nominal_mm: (!is_ang).then_some(nominal_val),
                    standard_class: spec.designation.clone(),
                    sym_tol_mm: (!is_ang).then_some(sym_r),
                    upper_dev_mm: (!is_ang).then_some(sym_r),
                    lower_dev_mm: (!is_ang).then_some(r4(-sym_r)),
                    min_limit_mm: (!is_ang).then_some(r4(nominal_val - sym_r)),
                    max_limit_mm: (!is_ang).then_some(r4(nominal_val + sym_r)),
                    nominal_deg: is_ang.then_some(nominal_val),
                    sym_tol_deg: is_ang.then_some(sym_r),
                    upper_dev_deg: is_ang.then_some(sym_r),
                    lower_dev_deg: is_ang.then_some(r4(-sym_r)),
                    min_limit_deg: is_ang.then_some(r4(nominal_val - sym_r)),
                    max_limit_deg: is_ang.then_some(r4(nominal_val + sym_r)),
                    xy: d.xy,
                    layer: d.layer.clone(),
                    source_layout: d.source_layout.clone(),
                });
            }
        }
    }

    // Build deterministic AS9102 / PPAP inspection balloons
    let pad = scale_ctx.median_text_h * 2.5;
    let make_bbox = |xy: [f64; 2]| [r2(xy[0] - pad), r2(xy[1] - pad), r2(xy[0] + pad), r2(xy[1] + pad)];
    let mut balloons: Vec<InspectionBalloon> = Vec::new();

    for f in &iso286_fits {
        let xy = f.xy.unwrap_or([0.0, 0.0]);
        let primary = f.hole.as_ref().or(f.shaft.as_ref());
        let (up, lo, mn, mx, tw, is_h) = match primary {
            Some(z) => (
                Some(z.upper_dev_mm),
                Some(z.lower_dev_mm),
                Some(z.min_limit_mm),
                Some(z.max_limit_mm),
                Some((z.upper_dev_mm - z.lower_dev_mm).abs()),
                Some(z.is_hole),
            ),
            None => (None, None, None, None, None, None),
        };
        balloons.push(InspectionBalloon {
            balloon_no: 0,
            category: "iso286_fit",
            raw_callout: f.raw_text.clone(),
            nominal: Some(f.nominal_mm),
            upper_dev: up,
            lower_dev: lo,
            min_limit: mn,
            max_limit: mx,
            suggested_gauge: suggest_gauge("iso286_fit", tw, is_h),
            unit: "mm",
            xy,
            bbox: make_bbox(xy),
            layer: f.layer.clone().unwrap_or_default(),
            source_layout: f.source_layout.clone(),
        });
    }
    for g in &gdt_frames {
        let tol_v = g.rows.first().and_then(|r| r.tolerance_value);
        balloons.push(InspectionBalloon {
            balloon_no: 0,
            category: "gdt",
            raw_callout: g.raw_text.clone(),
            nominal: None,
            upper_dev: tol_v,
            lower_dev: tol_v.map(|_| 0.0),
            min_limit: None,
            max_limit: tol_v,
            suggested_gauge: suggest_gauge("gdt", tol_v, None),
            unit: "mm",
            xy: g.xy,
            bbox: make_bbox(g.xy),
            layer: g.layer.clone(),
            source_layout: g.source_layout.clone(),
        });
    }
    for th in &threads {
        balloons.push(InspectionBalloon {
            balloon_no: 0,
            category: "thread",
            raw_callout: th.designation.clone(),
            nominal: None,
            upper_dev: None,
            lower_dev: None,
            min_limit: None,
            max_limit: None,
            suggested_gauge: suggest_gauge("thread", None, None),
            unit: "",
            xy: th.xy,
            bbox: make_bbox(th.xy),
            layer: th.layer.clone(),
            source_layout: th.source_layout.clone(),
        });
    }
    let mut gt_handles: HashSet<String> = HashSet::new();
    let mut gt_chamfer_keys: HashSet<(i64, i64, String)> = HashSet::new();
    let mut emitted_chamfer_keys: HashSet<(i64, i64, String)> = HashSet::new();
    let callout_key = |xy: [f64; 2], raw: &str| -> (i64, i64, String) {
        (
            (xy[0] * 100.0).round() as i64,
            (xy[1] * 100.0).round() as i64,
            raw.trim().to_string(),
        )
    };
    for gtd in &general_toleranced_dims {
        gt_handles.insert(gtd.handle.clone());
        if gtd.dim_kind == "chamfer" {
            gt_chamfer_keys.insert(callout_key(gtd.xy, &gtd.raw_text));
        }
        let is_ang = gtd.dim_kind == "angular";
        let (nom, up, lo, mn, mx, sym) = if is_ang {
            (
                gtd.nominal_deg,
                gtd.upper_dev_deg,
                gtd.lower_dev_deg,
                gtd.min_limit_deg,
                gtd.max_limit_deg,
                gtd.sym_tol_deg,
            )
        } else {
            (
                gtd.nominal_mm,
                gtd.upper_dev_mm,
                gtd.lower_dev_mm,
                gtd.min_limit_mm,
                gtd.max_limit_mm,
                gtd.sym_tol_mm,
            )
        };
        balloons.push(InspectionBalloon {
            balloon_no: 0,
            category: "general_tolerance",
            raw_callout: format!("{} ({})", gtd.raw_text, gtd.standard_class),
            nominal: nom,
            upper_dev: up,
            lower_dev: lo,
            min_limit: mn,
            max_limit: mx,
            suggested_gauge: suggest_gauge(
                if is_ang {
                    "general_tolerance_angular"
                } else {
                    "general_tolerance"
                },
                sym.map(|s| 2.0 * s),
                None,
            ),
            unit: gtd.unit,
            xy: gtd.xy,
            bbox: make_bbox(gtd.xy),
            layer: gtd.layer.clone(),
            source_layout: gtd.source_layout.clone(),
        });
    }
    for ch in &chamfers {
        let key = callout_key(ch.xy, &ch.raw_text);
        if gt_chamfer_keys.contains(&key) {
            continue;
        }
        emitted_chamfer_keys.insert(key);
        balloons.push(InspectionBalloon {
            balloon_no: 0,
            category: "chamfer",
            raw_callout: ch.raw_text.clone(),
            nominal: Some(ch.size_mm),
            upper_dev: None,
            lower_dev: None,
            min_limit: None,
            max_limit: None,
            suggested_gauge: suggest_gauge("chamfer", None, None),
            unit: "mm",
            xy: ch.xy,
            bbox: make_bbox(ch.xy),
            layer: ch.layer.clone(),
            source_layout: ch.source_layout.clone(),
        });
    }
    for r in &roughness {
        balloons.push(InspectionBalloon {
            balloon_no: 0,
            category: "roughness",
            raw_callout: format!("{} {}", r.parameter, r.value_um),
            nominal: Some(r.value_um),
            upper_dev: None,
            lower_dev: None,
            min_limit: None,
            max_limit: Some(r.value_um),
            suggested_gauge: suggest_gauge("roughness", None, None),
            unit: "um",
            xy: r.xy,
            bbox: make_bbox(r.xy),
            layer: r.layer.clone(),
            source_layout: r.source_layout.clone(),
        });
    }
    // Also balloon explicitly toleranced dimensions (and remaining untoleranced dimensions when no general spec)
    for d in &extracted_dims {
        if d.has_iso286_fit || d.is_thread || gt_handles.contains(&d.handle) || d.is_reference {
            continue;
        }
        if d.dim_kind == "chamfer" && emitted_chamfer_keys.contains(&callout_key(d.xy, &d.raw_text))
        {
            continue;
        }
        let (up, lo, mn, mx, tw) = match d.explicit_tol.zip(d.nominal_mm) {
            Some(((u, l), nominal)) => (
                Some(u),
                Some(l),
                Some(r4(nominal + l)),
                Some(r4(nominal + u)),
                Some((u - l).abs()),
            ),
            None => (None, None, None, None, None),
        };
        let is_ang = d.dim_kind == "angular";
        balloons.push(InspectionBalloon {
            balloon_no: 0,
            category: "dimension",
            raw_callout: d.raw_text.clone(),
            nominal: d.nominal_mm,
            upper_dev: up,
            lower_dev: lo,
            min_limit: mn,
            max_limit: mx,
            suggested_gauge: suggest_gauge(
                if is_ang { "dimension_angular" } else { "dimension" },
                tw,
                None,
            ),
            unit: if is_ang { "deg" } else { "mm" },
            xy: d.xy,
            bbox: make_bbox(d.xy),
            layer: d.layer.clone(),
            source_layout: d.source_layout.clone(),
        });
    }

    // Deterministic reading-order sorting (top-to-bottom bands, left-to-right, category, raw_callout)
    let row_band = scale_ctx.median_text_h * 3.0;
    balloons.sort_by(|a, b| {
        let ba = (a.xy[1] / row_band).round() as i64;
        let bb = (b.xy[1] / row_band).round() as i64;
        bb.cmp(&ba)
            .then_with(|| a.xy[0].total_cmp(&b.xy[0]))
            .then_with(|| a.category.cmp(b.category))
            .then_with(|| a.raw_callout.cmp(&b.raw_callout))
    });
    for (idx, b) in balloons.iter_mut().enumerate() {
        b.balloon_no = idx + 1;
    }

    // Universal arrow & hand-drawn leader attribution (D3) — reuse primary NormalizedScene directly.
    let annotation_attributions = extract_arrow_attributions_from_scene(primary_scene);

    let mut degradation = cad_kernel::DegradationMeta::new();
    let unit_unavailable_reason = if insunits_to_mm.is_none() {
        let reason = format!("unitless_or_unknown_insunits({insunits_code})");
        degradation.push(reason.clone());
        Some(reason)
    } else {
        None
    };
    if primary_scene.truncated {
        degradation.push("scene_entity_limit_truncated");
    }
    if primary_scene.depth_truncated_count > 0 {
        degradation.push(format!(
            "block_depth_truncated({})",
            primary_scene.depth_truncated_count
        ));
    }
    if primary_scene.cycle_refs_count > 0 {
        degradation.push(format!(
            "block_cycle_refs({})",
            primary_scene.cycle_refs_count
        ));
    }
    for hl in &harvested_layouts {
        degradation.push(format!("pmi_harvested_from_other_layout:{hl}"));
    }

    PmiReport {
        ok: true,
        file: file_str.to_string(),
        layout: primary_scene.active_layout.clone(),
        unit_to_mm: insunits_to_mm,
        unit_unavailable_reason,
        degradation,
        gdt_count: gdt_frames.len(),
        iso286_count: iso286_fits.len(),
        thread_count: threads.len(),
        chamfer_count: chamfers.len(),
        roughness_count: roughness.len(),
        proxy_entities_decoded,
        general_toleranced_count: general_toleranced_dims.len(),
        balloon_count: balloons.len(),
        gdt_frames,
        iso286_fits,
        threads,
        chamfers,
        roughness,
        general_tolerance_spec,
        general_toleranced_dims,
        balloons,
        annotation_attributions,
    }
}

/// Extract structured Mechanical PMI (GD&T frames, ISO 286 fits, threads, chamfers, roughness,
/// proxy symbol decoding, 3-line stroked roughness, GB/T 1804 / ISO 2768 general tolerances,
/// AS9102/PPAP auto-balloons, and arrow attributions) from a `CadDocument` via `NormalizedScene`.
pub fn extract_pmi_from_doc(
    doc: &CadDocument,
    file_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<PmiReport, String> {
    extract_pmi_from_doc_with_pack(doc, file_str, layout_arg, auto_rotate, None)
}

/// Explicit-RulePack variant of [`extract_pmi_from_doc`] (zero TLS dependency).
pub fn extract_pmi_from_doc_with_pack(
    doc: &CadDocument,
    file_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    pack: Option<&cad_plugin_api::RulePack>,
) -> Result<PmiReport, String> {
    let parent_path = (!file_str.is_empty())
        .then(|| Path::new(file_str))
        .filter(|p| p.exists());
    let primary_scene = crate::scene_ir::build_normalized_scene_with_opts(
        doc,
        parent_path,
        layout_arg,
        auto_rotate,
        &[],
    )?;
    Ok(extract_pmi_from_scene_with_harvester(
        &primary_scene,
        file_str,
        pack,
        || {
            let mut other_layouts: Vec<String> = collect_layouts(doc)
                .into_iter()
                .map(|(lname, _)| lname)
                .filter(|lname| !lname.eq_ignore_ascii_case("model"))
                .collect();
            other_layouts.sort();
            other_layouts
                .into_iter()
                .filter_map(|lname| {
                    crate::scene_ir::build_normalized_scene_with_opts(
                        doc,
                        parent_path,
                        &lname,
                        false,
                        &[],
                    )
                    .ok()
                    .map(Arc::new)
                })
                .collect()
        },
    ))
}

pub fn extract_pmi_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<PmiReport, String> {
    extract_pmi_rs_with_pack(path_str, layout_arg, auto_rotate, None)
}

pub fn extract_pmi_rs_with_pack(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    pack: Option<&cad_plugin_api::RulePack>,
) -> Result<PmiReport, String> {
    extract_pmi_rs_with_scene(path_str, layout_arg, auto_rotate, pack, None)
}

pub(crate) fn extract_pmi_rs_with_scene(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    pack: Option<&cad_plugin_api::RulePack>,
    precomputed_scene: Option<&NormalizedScene>,
) -> Result<PmiReport, String> {
    let owned_scene: Option<Arc<NormalizedScene>> = if precomputed_scene.is_some() {
        None
    } else if let Some(sc) =
        crate::doc_loader::request_cached_scene(path_str, layout_arg, auto_rotate)
    {
        Some(sc)
    } else {
        let sc =
            crate::scene_ir::load_or_build_scene_with_rotate(path_str, layout_arg, auto_rotate)?;
        crate::doc_loader::record_request_scene(path_str, layout_arg, auto_rotate, &sc);
        Some(sc)
    };
    let primary_scene = precomputed_scene
        .or(owned_scene.as_deref())
        .ok_or_else(|| "NormalizedScene unavailable for MCAD PMI extraction".to_string())?;

    Ok(extract_pmi_from_scene_with_harvester(
        primary_scene,
        path_str,
        pack,
        || {
            let mut other_layouts: Vec<String> = crate::list_target_layouts_for_all_file(path_str)
                .unwrap_or_default()
                .into_iter()
                .filter(|lname| !lname.eq_ignore_ascii_case("model"))
                .collect();
            other_layouts.sort();
            other_layouts
                .into_iter()
                .filter_map(|lname| {
                    if let Some(sc) = crate::doc_loader::request_cached_scene(path_str, &lname, false)
                    {
                        return Some(sc);
                    }
                    let sc = crate::scene_ir::load_or_build_scene_with_rotate(
                        path_str, &lname, false,
                    )
                    .ok()?;
                    crate::doc_loader::record_request_scene(path_str, &lname, false, &sc);
                    Some(sc)
                })
                .collect()
        },
    ))
}

/// Read-only `DomainAnalyzer` plugin for Mechanical / Manufacturing PMI semantics.
#[derive(Debug, Default, Clone, Copy)]
pub struct McadDomainAnalyzer;

impl McadDomainAnalyzer {
    fn detect_evidence(
        &self,
        scene: &cad_plugin_api::SceneSummaryView,
    ) -> cad_plugin_api::TieredDetection {
        use cad_plugin_api::EvidenceTier;
        let has_tol_note = scene.calibrating_dim_stats.has_general_tolerance_note;
        let has_untol_dims = scene.calibrating_dim_stats.has_untoleranced_dims
            && scene.calibrating_dim_stats.total_dims >= 3;
        let has_part_span = scene.sheet_dimensions().is_some_and(|(w, h)| {
            let max_span = w.max(h);
            max_span > 5.0 && max_span <= 1250.0
        });
        let has_mech_layer = !cad_kernel::domain_lexicons_disabled()
            && scene.layer_distribution.keys().any(|ly| {
                let u = ly.to_ascii_uppercase();
                u.contains("CENTER")
                    || u.contains("HIDDEN")
                    || u.contains("THREAD")
                    || u.contains("AM_")
                    || u.contains("HATCH")
            });
        cad_plugin_api::TieredDetection::from_signals(&[
            (EvidenceTier::StrongStructural, "mcad.general_tolerance_note", has_tol_note),
            (EvidenceTier::GeometricAnnotation, "mcad.untoleranced_dims", has_untol_dims),
            (EvidenceTier::GeometricAnnotation, "mcad.part_sheet_span", has_part_span),
            (EvidenceTier::AuxiliaryMetadata, "mcad.mech_layer_lexicon", has_mech_layer),
        ])
    }
}

impl cad_plugin_api::DomainAnalyzer for McadDomainAnalyzer {
    fn domain_id(&self) -> &'static str {
        "mcad"
    }

    fn auto_detect_score(&self, scene: &cad_plugin_api::SceneSummaryView) -> f32 {
        self.detect_evidence(scene).confidence()
    }

    fn analyze(
        &self,
        scene: &cad_plugin_api::SceneSummaryView,
        pack: &cad_plugin_api::RulePack,
        _elicit: &mut cad_plugin_api::ElicitationCollector,
    ) -> cad_plugin_api::DomainAnalysisReport {
        crate::rule_telemetry::record_hit("mcad.domain_analyzer");
        let evidence = self.detect_evidence(scene);
        cad_plugin_api::DomainAnalysisReport::Mcad(cad_plugin_api::McadAnalysisReport {
            score: evidence.confidence(),
            has_general_tolerance_note: scene.calibrating_dim_stats.has_general_tolerance_note,
            has_untoleranced_dims: scene.calibrating_dim_stats.has_untoleranced_dims,
            general_standard_context: pack.context.general_standard.clone(),
            projection_context: pack.context.projection.clone(),
            matched_signals: evidence.signal_names(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Circle, Dimension, Leader, Text, Tolerance};
    use acadrust::{CadDocument, EntityType, Vector3};

    #[test]
    fn review_iso_subranges_and_decimal_comma() {
        for (d, zone, expected) in [(40., "a", -310.), (45., "a", -320.), (45., "b", -180.),
            (70., "c", -150.), (110., "c", -180.), (500., "b", -840.)] {
            assert_eq!(shaft_fundamental_dev_um(zone, d, 11), Some(expected));
            let hole = solve_iso286_zone(d, &format!("{}11", zone.to_uppercase())).unwrap();
            assert!((hole.lower_dev_mm + expected / 1000.).abs() < 1e-10);
        }
        assert_eq!(parse_iso286_fit("Ø25,5H7").unwrap().nominal_mm, 25.5);
        assert_eq!(parse_stroked_roughness_label("Ra 1,6").unwrap().1, 1.6);
        assert_eq!(parse_explicit_dim_tolerance("50±0,05"), Some((0.05,-0.05)));
    }

    #[test]
    fn us_plus_slash_minus_tolerance_is_explicit() {
        // The US notation `+/-` (often with a leading-dot decimal) matched neither the
        // symmetric nor the asymmetric pattern, so the explicit tolerance was lost and the
        // dimension fell back to the general tolerance.
        assert_eq!(parse_explicit_dim_tolerance("1.250 +/-.005"), Some((0.005, -0.005)));
        assert_eq!(parse_explicit_dim_tolerance("50+/-0.1"), Some((0.1, -0.1)));
        assert_eq!(parse_explicit_dim_tolerance("±.005"), Some((0.005, -0.005)));
    }

    #[test]
    fn explicit_tolerances_are_converted_with_the_nominal_value() {
        use acadrust::entities::DimensionLinear;

        let balloon = |insunits: i16, length: f64, text: &str| {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = insunits;
            let mut dim =
                DimensionLinear::new(Vector3::new(0.0, 0.0, 0.0), Vector3::new(length, 0.0, 0.0));
            dim.base.definition_point = Vector3::new(length, -length, 0.0);
            dim.base.text_middle_point = Vector3::new(length / 2.0, -length, 0.0);
            dim.base.text = text.to_string();
            doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim)))).unwrap();
            let pmi = extract_pmi_from_doc(&doc, "part.dxf", "Model", false).unwrap();
            let b = pmi.balloons.into_iter().find(|b| b.category == "dimension").unwrap();
            assert_eq!(b.unit, "mm");
            [b.nominal, b.upper_dev, b.lower_dev, b.min_limit, b.max_limit].map(Option::unwrap)
        };
        let close = |got: [f64; 5], want: [f64; 5]| {
            assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-6), "{got:?} != {want:?}");
        };

        // 1.25 in +/-.005 in, then an asymmetric tolerance.
        close(balloon(1, 1.25, "1.250 +/-.005"), [31.75, 0.127, -0.127, 31.623, 31.877]);
        close(balloon(1, 2.0, "2.000 +.010/-.002"), [50.8, 0.254, -0.0508, 50.7492, 51.054]);
        // Millimetre drawings are unchanged.
        close(balloon(4, 50.0, "50 +0.02/-0.01"), [50.0, 0.02, -0.01, 49.99, 50.02]);
    }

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

    #[test]
    fn test_unicode_diameter_gbt1804_stroked_roughness_and_balloons() {
        use acadrust::entities::{DimensionLinear, Line, LwPolyline, LwVertex, MText};
        use acadrust::Vector2;

        // 1. U+2205 `∅` and U+2300 `⌀` diameter signs + embedded callout token
        let f1 = parse_iso286_fit("∅6 H7").expect("∅6 H7");
        assert_eq!(f1.nominal_mm, 6.0);
        let h1 = f1.hole.as_ref().unwrap();
        assert_eq!(h1.designation, "H7");
        assert_eq!(h1.upper_dev_mm, 0.012);
        assert_eq!(h1.lower_dev_mm, 0.0);

        let f2 = parse_iso286_fit("BORE ⌀25g6 THRU").expect("⌀25g6");
        assert_eq!(f2.nominal_mm, 25.0);
        assert_eq!(f2.shaft.as_ref().unwrap().upper_dev_mm, -0.007);

        // 2. GB/T 1804-2000 & ISO 2768 exact lookup tables
        assert_eq!(lookup_gbt1804_linear_tol_mm(2.0, 'f'), Some(0.05));
        assert_eq!(lookup_gbt1804_linear_tol_mm(80.0, 'm'), Some(0.3));
        assert_eq!(lookup_gbt1804_linear_tol_mm(250.0, 'c'), Some(1.2));
        assert_eq!(lookup_gbt1804_linear_tol_mm(1500.0, 'v'), Some(6.0));
        assert_eq!(lookup_gbt1804_chamfer_radius_tol_mm(2.0, 'm'), Some(0.2));
        assert_eq!(lookup_iso2768_2_flatness_mm(80.0, 'K'), Some(0.2));

        let spec = parse_general_tolerance_spec("技术要求：1. 未注线性尺寸公差按 GB/T 1804-m 执行。").unwrap();
        assert_eq!(spec.designation, "GB/T 1804-m");
        let spec_iso = parse_general_tolerance_spec("General tolerances ISO 2768-mK").unwrap();
        assert_eq!(spec_iso.designation, "ISO 2768-mK");
        assert_eq!(spec_iso.geometric_class.as_deref(), Some("K"));

        // 3. Full synthetic MCAD part with linear dim (80mm), GB/T 1804-m note, 3-line stroked
        //    roughness `1.6`, and hand-drawn 2-line arrow pointing to part edge.
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        let mut poly = LwPolyline::new();
        poly.common.layer = "PART".to_string();
        poly.is_closed = true;
        for (x, y) in [(0.0, 0.0), (80.0, 0.0), (80.0, 50.0), (0.0, 50.0)] {
            poly.vertices.push(LwVertex::new(Vector2::new(x, y)));
        }
        let part_h = doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        let part_hex = format!("{:X}", part_h.value());

        let mut dlin = DimensionLinear::new(Vector3::new(0.0, 0.0, 0.0), Vector3::new(80.0, 0.0, 0.0));
        dlin.base.definition_point = Vector3::new(80.0, -15.0, 0.0);
        dlin.base.text_middle_point = Vector3::new(40.0, -15.0, 0.0);
        dlin.base.text = "<>".to_string();
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dlin)))).unwrap();

        let mut note = MText::new();
        note.insertion_point = Vector3::new(0.0, 95.0, 0.0);
        note.height = 3.5;
        note.value = r"技术要求：\P1. 未注线性尺寸公差按 GB/T 1804-m 执行。".to_string();
        doc.add_entity(EntityType::MText(Box::new(note))).unwrap();

        // 3-line stroked roughness checkmark + "1.6"
        doc.add_entity(EntityType::Line(Line::from_coords(27.0, 55.0, 0.0, 30.0, 50.0, 0.0))).unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(30.0, 50.0, 0.0, 36.0, 60.0, 0.0))).unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(36.0, 60.0, 0.0, 44.0, 60.0, 0.0))).unwrap();
        doc.add_entity(EntityType::Text(
            Text::with_value("1.6".to_string(), Vector3::new(29.5, 55.5, 0.0)).with_height(2.8),
        ))
        .unwrap();

        // Hand-drawn 2-line arrow pointing to right edge (80, 25)
        doc.add_entity(EntityType::Line(Line::from_coords(105.0, 40.0, 0.0, 92.0, 40.0, 0.0))).unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(92.0, 40.0, 0.0, 80.0, 25.0, 0.0))).unwrap();
        doc.add_entity(EntityType::Text(
            Text::with_value("淬火HRC45".to_string(), Vector3::new(93.0, 41.5, 0.0)).with_height(3.0),
        ))
        .unwrap();

        let pmi = extract_pmi_from_doc(&doc, "mcad_full.dxf", "Model", false).unwrap();
        doc.header.insertion_units = 0;
        let unknown = extract_pmi_from_doc(&doc, "unitless.dxf", "Model", false).unwrap();
        assert!(unknown.general_toleranced_dims.is_empty());
        let raw = unknown.balloons.iter().find(|b| b.category == "dimension").unwrap();
        assert!(raw.nominal.is_none() && raw.min_limit.is_none() && raw.max_limit.is_none());
        assert!(!raw.raw_callout.is_empty());
        assert_eq!(pmi.roughness_count, 1, "roughness={:?}", pmi.roughness);
        assert_eq!(pmi.roughness[0].source, "stroked_symbol");
        assert!((pmi.roughness[0].value_um - 1.6).abs() < 1e-4);

        assert!(
            pmi.general_toleranced_dims
                .iter()
                .any(|g| g.nominal_mm.is_some_and(|n| (n - 80.0).abs() < 0.1)
                    && g.sym_tol_mm.is_some_and(|t| (t - 0.3).abs() < 0.01)),
            "general_toleranced_dims={:?}",
            pmi.general_toleranced_dims
        );
        assert!(pmi.balloons.len() >= 2, "balloons={:?}", pmi.balloons);
        assert_eq!(pmi.balloons[0].balloon_no, 1);
        assert_eq!(pmi.balloons[1].balloon_no, 2);
        assert!(
            pmi.annotation_attributions
                .iter()
                .any(|a| a.points_to_handle.as_deref() == Some(part_hex.as_str())),
            "attrs={:?}",
            pmi.annotation_attributions
        );
    }

    #[test]
    fn test_angular_gbt1804_shorter_leg_and_bare_digit_gdt_chamfer_thread_dedup() {
        use acadrust::entities::{Line, MText};
        // 1. Bare single-digit integers without Ra/Rz/Ry prefix must NEVER match stroked roughness
        for bare in ["1", "2", "4", "5", "8"] {
            assert!(
                parse_stroked_roughness_label(bare).is_none(),
                "bare digit {bare} should be rejected"
            );
        }
        assert!(parse_stroked_roughness_label("Ra 1").is_some());
        assert!(parse_stroked_roughness_label("1.6").is_some());

        // 2. Diameter sign normalization before GD&T parsing
        for sym in ['\u{2205}', 'ø', 'φ'] {
            let norm = normalize_gdt_diameter_signs(&format!("⌖|{sym}0.05|A"));
            let rows = parse_gdt_tolerance_text(&norm);
            assert_eq!(rows.len(), 1);
            assert!(rows[0].diameter_zone, "failed for {sym}");
        }
        let rows_c = parse_gdt_tolerance_text(&normalize_gdt_diameter_signs("⌖|%%C0.05|A"));
        assert_eq!(rows_c.len(), 1);
        assert!(rows_c[0].diameter_zone);

        // 3. Angular general tolerance uses physical shorter_leg_mm (5mm -> <=10mm bracket -> ±1.0°)
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm
        doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 5.0, 0.0, 0.0))).unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 0.0, 5.0, 0.0))).unwrap();
        let mut ang = acadrust::entities::DimensionAngular2Ln::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(5.0, 0.0, 0.0),
            Vector3::new(0.0, 5.0, 0.0),
        );
        ang.dimension_arc = Vector3::new(3.0, 3.0, 0.0);
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Angular2Ln(ang)))).unwrap();
        doc.add_entity(EntityType::MText(Box::new(
            MText::with_value("未注公差按 GB/T 1804-m 执行。".to_string(), Vector3::new(0.0, 20.0, 0.0))
                .with_height(3.0),
        )))
        .unwrap();

        let pmi = extract_pmi_from_doc(&doc, "ang5mm.dxf", "Model", false).unwrap();
        let ang_item = pmi
            .general_toleranced_dims
            .iter()
            .find(|g| g.dim_kind == "angular")
            .expect("expected angular general tolerance item");
        assert!(
            ang_item.unit == "deg"
                && ang_item.sym_tol_mm.is_none()
                && ang_item.sym_tol_deg.is_some_and(|t| (t - 1.0).abs() < 1e-4),
            "expected ±1.0 deg for 5mm shorter leg under GB/T 1804-m, got {:?}",
            ang_item
        );
    }

    fn attach_xclip(doc: &mut CadDocument, ins_handle: acadrust::Handle, pts: Vec<acadrust::Vector2>) {
        use acadrust::objects::{Dictionary, ObjectType, SpatialFilter};

        let sf_h = doc.allocate_handle();
        let mut sf = SpatialFilter::new();
        sf.handle = sf_h;
        sf.boundary_points = pts;
        sf.display_enabled = true;

        let filter_h = doc.allocate_handle();
        let mut filter_dic = Dictionary::new();
        filter_dic.handle = filter_h;
        filter_dic.add_entry("SPATIAL", sf_h);

        let root_h = doc.allocate_handle();
        let mut root_dic = Dictionary::new();
        root_dic.handle = root_h;
        root_dic.owner = ins_handle;
        root_dic.add_entry("ACAD_FILTER", filter_h);

        sf.owner = filter_h;
        filter_dic.owner = root_h;

        doc.objects
            .insert(sf_h, ObjectType::SpatialFilter(Box::new(sf)));
        doc.objects
            .insert(filter_h, ObjectType::Dictionary(filter_dic));
        doc.objects
            .insert(root_h, ObjectType::Dictionary(root_dic));
    }

    #[test]
    fn test_wipeout_occluded_m20_pmi_not_extracted() {
        use acadrust::Vector2;

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;

        // Live PMI outside WIPEOUT
        doc.add_entity(EntityType::Text(
            Text::with_value("M12".to_string(), Vector3::new(10.0, 10.0, 0.0)).with_height(3.5),
        ))
        .unwrap();

        // Obsolete PMI covered by higher-draw-order WIPEOUT
        for (txt, x, y) in [
            ("M20", 210.0, 15.0),
            ("Ø40H7", 215.0, 22.0),
            ("Ra 1.6", 220.0, 8.0),
        ] {
            doc.add_entity(EntityType::Text(
                Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(3.5),
            ))
            .unwrap();
        }

        let wipe_ring = [
            Vector2::new(195.0, -5.0),
            Vector2::new(275.0, -5.0),
            Vector2::new(275.0, 40.0),
            Vector2::new(195.0, 40.0),
            Vector2::new(195.0, -5.0),
        ];
        doc.add_entity(EntityType::Wipeout(
            acadrust::entities::Wipeout::polygonal(&wipe_ring, 0.0),
        ))
        .unwrap();

        let pmi = extract_pmi_from_doc(&doc, "wipeout_pmi.dxf", "Model", false).unwrap();
        assert_eq!(pmi.thread_count, 1, "threads={:?}", pmi.threads);
        assert_eq!(pmi.threads[0].designation, "M12");
        assert!(
            !pmi.threads.iter().any(|t| t.designation == "M20"),
            "WIPEOUT-occluded M20 must not be extracted: {:?}",
            pmi.threads
        );
        assert_eq!(pmi.iso286_count, 0, "iso286_fits={:?}", pmi.iso286_fits);
        assert_eq!(pmi.roughness_count, 0, "roughness={:?}", pmi.roughness);
        assert!(
            !pmi.balloons.iter().any(|b| b.raw_callout.contains("M20")),
            "WIPEOUT-occluded M20 must not produce a balloon: {:?}",
            pmi.balloons
        );
    }

    #[test]
    fn test_xclip_outside_pmi_features_do_not_leak() {
        use acadrust::Vector2;

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;

        let mut br = acadrust::tables::BlockRecord::new("PMI_CLIP_BLK");
        let br_h = doc.allocate_handle();
        br.handle = br_h;
        doc.block_records.add(br).unwrap();

        // Inside XCLIP [0..50] x [0..50]
        for (txt, x, y) in [("M10", 15.0, 15.0), ("Ø20H7", 20.0, 30.0)] {
            let mut t =
                Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(3.0);
            t.common.owner_handle = br_h;
            doc.add_entity(EntityType::Text(t)).unwrap();
        }

        // Outside XCLIP boundary — must never leak into MCAD PMI output
        for (txt, x, y) in [
            ("M24", 140.0, 20.0),
            ("Ø50H7/k6", 145.0, 30.0),
            ("Ra 3.2", 150.0, 10.0),
        ] {
            let mut t =
                Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(3.0);
            t.common.owner_handle = br_h;
            doc.add_entity(EntityType::Text(t)).unwrap();
        }
        let mut clipped_tol = Tolerance::new();
        clipped_tol.insertion_point = Vector3::new(155.0, 35.0, 0.0);
        clipped_tol.text = r"{\Fgdt;j}%%v{\Fgdt;n}0.05%%vA".to_string();
        clipped_tol.common.owner_handle = br_h;
        doc.add_entity(EntityType::Tolerance(clipped_tol)).unwrap();

        let ins = acadrust::entities::Insert::new("PMI_CLIP_BLK", Vector3::new(0.0, 0.0, 0.0));
        let ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();
        attach_xclip(
            &mut doc,
            ins_h,
            vec![Vector2::new(0.0, 0.0), Vector2::new(50.0, 50.0)],
        );

        let pmi = extract_pmi_from_doc(&doc, "xclip_pmi.dxf", "Model", false).unwrap();
        assert_eq!(pmi.thread_count, 1, "threads={:?}", pmi.threads);
        assert_eq!(pmi.threads[0].designation, "M10");
        assert_eq!(pmi.iso286_count, 1, "iso286_fits={:?}", pmi.iso286_fits);
        assert!((pmi.iso286_fits[0].nominal_mm - 20.0).abs() < 1e-6);
        assert_eq!(pmi.roughness_count, 0, "roughness={:?}", pmi.roughness);
        assert_eq!(pmi.gdt_count, 0, "gdt_frames={:?}", pmi.gdt_frames);
    }

    #[test]
    fn test_minsert_400_cells_zero_truncation_pmi() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;

        let mut br = acadrust::tables::BlockRecord::new("M_THREAD_CELL");
        let br_h = doc.allocate_handle();
        br.handle = br_h;
        doc.block_records.add(br).unwrap();

        let mut t = Text::with_value("M8".to_string(), Vector3::new(0.0, 0.0, 0.0)).with_height(2.5);
        t.common.owner_handle = br_h;
        doc.add_entity(EntityType::Text(t)).unwrap();

        // 20 x 20 = 400 MINSERT cells (> old 256 truncation ceiling).
        let mut ins = acadrust::entities::Insert::new("M_THREAD_CELL", Vector3::new(0.0, 0.0, 0.0));
        ins.row_count = 20;
        ins.column_count = 20;
        ins.row_spacing = 20.0;
        ins.column_spacing = 20.0;
        doc.add_entity(EntityType::Insert(ins)).unwrap();

        let pmi = extract_pmi_from_doc(&doc, "minsert400_pmi.dxf", "Model", false).unwrap();
        assert_eq!(pmi.thread_count, 400, "expected all 400 MINSERT cells");
        assert!(
            !pmi.degradation.degraded,
            "unexpected degradation: {:?}",
            pmi.degradation
        );
    }
}
