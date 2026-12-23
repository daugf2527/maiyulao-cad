//! Single-source-of-truth built-in CAD (`acad.pat`) hatch pattern definitions.
//!
//! Shared between the renderer (`cad-scene-ir::hatch_table`) and the native CAD writer
//! (`drawing::properties`) so generated and rendered patterns stay geometrically aligned.

use acadrust::{entities::hatch::HatchPatternLine, Vector2};

/// Look up a built-in standard `acad.pat` pattern (case-sensitive uppercase name).
/// Returns `None` for unknown pattern names so writers can reject typos explicitly.
pub fn builtin_pat_lines(
    name_upper: &str,
    scale: f64,
    extra_angle_rad: f64,
) -> Option<Vec<HatchPatternLine>> {
    let sc = if scale.is_finite() && scale > 1e-5 {
        scale
    } else {
        1.0
    };
    let raw = raw_pat_def(name_upper)?;
    Some(materialize_pat_lines(raw, sc, extra_angle_rad))
}

/// Look up a built-in standard `acad.pat` pattern, falling back to `ANSI31` for unknown
/// legacy names encountered while rendering arbitrary third-party drawings.
pub fn builtin_pat_lines_or_ansi31(
    name_upper: &str,
    scale: f64,
    extra_angle_rad: f64,
) -> Vec<HatchPatternLine> {
    let sc = if scale.is_finite() && scale > 1e-5 {
        scale
    } else {
        1.0
    };
    let raw = raw_pat_def(name_upper).unwrap_or(&ANSI31_RAW);
    materialize_pat_lines(raw, sc, extra_angle_rad)
}

type RawPatLine<'a> = (&'a [f64], &'a [f64]);

const ANSI31_RAW: [RawPatLine<'static>; 1] = [(&[45.0, 0.0, 0.0, 0.0, 3.175], &[])];

fn raw_pat_def(name_upper: &str) -> Option<&'static [RawPatLine<'static>]> {
    // (angle_deg, bx, by, local_dx, local_dy, dashes)
    match name_upper {
        "ANSI31" | "STEEL" => Some(&ANSI31_RAW),
        "ANSI32" => Some(&[
            (&[45.0, 0.0, 0.0, 0.0, 9.525], &[]),
            (&[45.0, 4.49013, 0.0, 0.0, 9.525], &[]),
        ]),
        "ANSI33" => Some(&[
            (&[45.0, 0.0, 0.0, 0.0, 6.35], &[]),
            (&[45.0, 4.49013, 0.0, 0.0, 6.35], &[3.175, -1.5875]),
        ]),
        "ANSI34" => Some(&[
            (&[45.0, 0.0, 0.0, 0.0, 19.05], &[]),
            (&[45.0, 4.49013, 0.0, 0.0, 19.05], &[]),
            (&[45.0, 8.98026, 0.0, 0.0, 19.05], &[]),
            (&[45.0, 13.47039, 0.0, 0.0, 19.05], &[]),
        ]),
        "ANSI35" => Some(&[
            (&[45.0, 0.0, 0.0, 0.0, 6.35], &[]),
            (&[45.0, 4.49013, 0.0, 0.0, 6.35], &[7.9375, -1.5875, 0.0, -1.5875]),
        ]),
        "ANSI36" => Some(&[(&[45.0, 0.0, 0.0, 0.0, 3.175], &[7.9375, -1.5875, 0.0, -1.5875])]),
        "ANSI37" | "CROSS" | "NET" => Some(&[
            (&[45.0, 0.0, 0.0, 0.0, 3.175], &[]),
            (&[135.0, 0.0, 0.0, 0.0, 3.175], &[]),
        ]),
        "ANSI38" => Some(&[
            (&[45.0, 0.0, 0.0, 0.0, 3.175], &[]),
            (&[135.0, 0.0, 0.0, 0.0, 3.175], &[3.175, -1.5875]),
        ]),
        "DOTS" => Some(&[(&[0.0, 0.0, 0.0, 0.79375, 1.5875], &[0.0, -1.5875])]),
        "DASH" => Some(&[(&[0.0, 0.0, 0.0, 3.175, 3.175], &[3.175, -3.175])]),
        "AR-SAND" => Some(&[
            (&[29.0, 0.0, 0.0, 3.3, 4.2], &[0.0, -7.8]),
            (&[83.0, 1.7, 2.3, 2.9, 5.1], &[0.0, -6.9]),
            (&[147.0, 4.1, 1.1, 3.7, 4.7], &[0.0, -8.3]),
        ]),
        "AR-CONC" => Some(&[
            (&[50.0, 0.0, 0.0, 6.2, 8.7], &[2.4, -14.5]),
            (&[170.0, 1.54, 1.84, 6.2, 8.7], &[2.4, -14.5]),
            (&[290.0, -0.82, 2.26, 6.2, 8.7], &[2.4, -14.5]),
            (&[23.0, 3.1, 1.4, 4.3, 5.9], &[0.0, -9.2]),
            (&[113.0, 0.9, 4.8, 3.8, 6.4], &[0.0, -10.5]),
        ]),
        "GRAVEL" => Some(&[
            (&[0.0, 0.0, 0.0, 5.0, 6.5], &[2.2, -7.8]),
            (&[60.0, 2.2, 0.0, 5.0, 6.5], &[2.0, -8.0]),
            (&[120.0, 3.2, 1.73, 5.0, 6.5], &[2.0, -8.0]),
            (&[35.0, 1.1, 3.2, 4.4, 5.5], &[0.0, -6.4]),
        ]),
        "AR-HBONE" => Some(&[
            (&[45.0, 0.0, 0.0, 4.0, 4.0], &[12.0, -4.0]),
            (&[135.0, 0.0, 0.0, 4.0, 4.0], &[12.0, -4.0]),
        ]),
        "AR-BRSTD" | "BRICK" | "AR-B816" => Some(&[
            (&[0.0, 0.0, 0.0, 0.0, 4.0], &[]),
            (&[90.0, 0.0, 0.0, 4.0, 8.0], &[4.0, -4.0]),
        ]),
        "EARTH" => Some(&[
            (&[0.0, 0.0, 0.0, 4.5, 4.5], &[4.5, -4.5]),
            (&[0.0, 0.0, 1.5, 4.5, 4.5], &[4.5, -4.5]),
            (&[90.0, 4.5, 0.0, 4.5, 4.5], &[4.5, -4.5]),
            (&[90.0, 6.0, 0.0, 4.5, 4.5], &[4.5, -4.5]),
        ]),
        "CLAY" => Some(&[
            (&[0.0, 0.0, 0.0, 0.0, 3.175], &[]),
            (&[0.0, 0.0, 1.5875, 4.7625, 3.175], &[4.7625, -4.7625]),
        ]),
        "PLAST" | "PLASTI" => Some(&[
            (&[45.0, 0.0, 0.0, 0.0, 6.35], &[3.175, -1.5875]),
            (&[45.0, 1.8, 0.0, 0.0, 6.35], &[]),
        ]),
        _ => None,
    }
}

fn materialize_pat_lines(
    raw: &[RawPatLine<'_>],
    sc: f64,
    extra_angle_rad: f64,
) -> Vec<HatchPatternLine> {
    let mut out = Vec::with_capacity(raw.len());
    let cea = extra_angle_rad.cos();
    let sea = extra_angle_rad.sin();
    for &(hdr, dashes) in raw {
        let ang = hdr[0].to_radians() + extra_angle_rad;
        let ca = ang.cos();
        let sa = ang.sin();
        let bx = (hdr[1] * cea - hdr[2] * sea) * sc;
        let by = (hdr[1] * sea + hdr[2] * cea) * sc;
        let ldx = hdr[3] * sc;
        let ldy = hdr[4] * sc;
        let ox = ldx * ca - ldy * sa;
        let oy = ldx * sa + ldy * ca;
        out.push(HatchPatternLine {
            angle: ang,
            base_point: Vector2::new(bx, by),
            offset: Vector2::new(ox, oy),
            dash_lengths: dashes.iter().map(|&d| d * sc).collect(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_and_unknown_patterns() {
        assert_eq!(builtin_pat_lines("ANSI31", 1.0, 0.0).map(|v| v.len()), Some(1));
        assert_eq!(builtin_pat_lines("AR-CONC", 1.0, 0.0).map(|v| v.len()), Some(5));
        assert_eq!(builtin_pat_lines("BRICK", 1.0, 0.0).map(|v| v.len()), Some(2));
        assert!(builtin_pat_lines("NO_SUCH_PAT", 1.0, 0.0).is_none());
        assert_eq!(builtin_pat_lines_or_ansi31("NO_SUCH_PAT", 1.0, 0.0).len(), 1);
    }
}
