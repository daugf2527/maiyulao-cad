//! Decoded presentation fields, before placement, text shaping or fill.
//! The field list is shared; comparison tolerances belong to the consumer.
use acadrust::entities::{Dimension, Hatch, HatchPatternLine};
use acadrust::{CadDocument, EntityType};
use serde::Serialize;
use std::hash::{Hash, Hasher};

/// Named witness geometry in the source coordinate system. Compare typed
/// numbers on readback, without comparing rounded JSON or the label.
#[derive(Serialize, PartialEq)]
#[serde(untagged)]
pub enum DimensionGeometry<N> {
    Linear {
        first_point: [N; 3],
        second_point: [N; 3],
        rotation_rad: N,
    },
    Aligned {
        first_point: [N; 3],
        second_point: [N; 3],
    },
    Radial {
        angle_vertex: [N; 3],
        leader_length: N,
    },
    TwoLines {
        first_point: [N; 3],
        second_point: [N; 3],
        angle_vertex: [N; 3],
        dimension_arc: [N; 3],
    },
    ThreePoints {
        first_point: [N; 3],
        second_point: [N; 3],
        angle_vertex: [N; 3],
    },
    Ordinate {
        feature_location: [N; 3],
        leader_endpoint: [N; 3],
        is_x: bool,
    },
    Arc {
        center: [N; 3],
        first_extension: [N; 3],
        second_extension: [N; 3],
        partial: bool,
        parameters: [N; 2],
        has_leader: bool,
        leader_points: [[N; 3]; 2],
    },
    LargeRadial {
        chord_point: [N; 3],
        jog_angle_rad: N,
        override_center: [N; 3],
        jog_point: [N; 3],
    },
}

pub fn dimension_geometry<N>(
    d: &Dimension,
    number: impl Fn(f64) -> N,
) -> DimensionGeometry<N> {
    use DimensionGeometry as G;
    let p = |v: acadrust::Vector3| [v.x, v.y, v.z].map(&number);
    match d {
        Dimension::Linear(x) => G::Linear {
            first_point: p(x.first_point),
            second_point: p(x.second_point),
            rotation_rad: number(x.rotation),
        },
        Dimension::Aligned(x) => G::Aligned {
            first_point: p(x.first_point),
            second_point: p(x.second_point),
        },
        Dimension::Radius(x) => G::Radial {
            angle_vertex: p(x.angle_vertex),
            leader_length: number(x.leader_length),
        },
        Dimension::Diameter(x) => G::Radial {
            angle_vertex: p(x.angle_vertex),
            leader_length: number(x.leader_length),
        },
        Dimension::Angular2Ln(x) => G::TwoLines {
            first_point: p(x.first_point),
            second_point: p(x.second_point),
            angle_vertex: p(x.angle_vertex),
            dimension_arc: p(x.dimension_arc),
        },
        Dimension::Angular3Pt(x) => G::ThreePoints {
            first_point: p(x.first_point),
            second_point: p(x.second_point),
            angle_vertex: p(x.angle_vertex),
        },
        Dimension::Ordinate(x) => G::Ordinate {
            feature_location: p(x.feature_location),
            leader_endpoint: p(x.leader_endpoint),
            is_x: x.is_ordinate_type_x,
        },
        Dimension::Arc(x) => G::Arc {
            center: p(x.center_point),
            first_extension: p(x.first_extension_point),
            second_extension: p(x.second_extension_point),
            partial: x.is_partial,
            parameters: [number(x.arc_start_parameter), number(x.arc_end_parameter)],
            has_leader: x.has_leader,
            leader_points: [p(x.first_leader_point), p(x.second_leader_point)],
        },
        Dimension::LargeRadial(x) => G::LargeRadial {
            chord_point: p(x.chord_point),
            jog_angle_rad: number(x.jog_angle),
            override_center: p(x.override_center),
            jog_point: p(x.jog_point),
        },
    }
}

#[derive(Serialize, Hash, PartialEq)]
#[serde(tag = "kind", rename_all = "UPPERCASE")]
pub enum Presentation<'a, N> {
    Text {
        style: &'a str,
        width_factor: N,
        oblique_angle_rad: N,
        generation_flags: i16,
        horizontal_alignment: i16,
        vertical_alignment: i16,
    },
    Mtext {
        style: &'a str,
        rectangle_width: N,
        attachment_point: i16,
        drawing_direction: i16,
        line_spacing_factor: N,
        line_spacing_style: i16,
    },
    Dimension {
        subtype: &'static str,
        style: &'a str,
        text_rotation_rad: N,
        insertion_rotation_rad: N,
        extension_rotation_rad: Option<N>,
        attachment_point: i16,
        line_spacing_factor: N,
        line_spacing_style: i16,
    },
    Hatch {
        pattern_name: &'a str,
        solid: bool,
        island_style: i16,
        double: bool,
        pattern_angle_rad: N,
        pattern_scale: N,
    },
}

// These are decoded OCS families, not a synthesized fallback from a PAT
// file. They already include pattern rotation and scale.
pub fn pattern_lines(hatch: &Hatch) -> &[HatchPatternLine] {
    &hatch.pattern.lines
}

#[derive(Serialize, PartialEq, Hash)]
pub struct PatternLine<N> {
    angle_rad: N,
    base_point: [N; 2],
    offset: [N; 2],
    dash_lengths: Vec<N>,
}

pub fn pattern_line<N>(
    line: &HatchPatternLine,
    number: impl Fn(Unit, f64) -> N,
) -> PatternLine<N> {
    let length = |v| number(Unit::Length, v);
    PatternLine {
        angle_rad: number(Unit::Angle, line.angle),
        base_point: [line.base_point.x, line.base_point.y].map(length),
        offset: [line.offset.x, line.offset.y].map(length),
        dash_lengths: line.dash_lengths.iter().copied().map(length).collect(),
    }
}

pub enum Unit {
    Length,
    Ratio,
    Angle,
}

pub fn read<N>(
    entity: &EntityType,
    number: impl Fn(Unit, f64) -> N,
) -> Option<Presentation<'_, N>> {
    use Unit::*;
    Some(match entity {
        EntityType::Text(t) => Presentation::Text {
            style: &t.style,
            width_factor: number(Ratio, t.width_factor),
            oblique_angle_rad: number(Angle, t.oblique_angle),
            generation_flags: t.generation_flags,
            horizontal_alignment: t.horizontal_alignment as i16,
            vertical_alignment: t.vertical_alignment as i16,
        },
        EntityType::MText(t) => Presentation::Mtext {
            style: &t.style,
            rectangle_width: number(Length, t.rectangle_width),
            attachment_point: t.attachment_point as i16,
            drawing_direction: t.drawing_direction as i16,
            line_spacing_factor: number(Ratio, t.line_spacing_factor),
            line_spacing_style: t.line_spacing_style as i16,
        },
        EntityType::Dimension(d) => {
            let b = d.base();
            let (subtype, extension) = match d.as_ref() {
                Dimension::Linear(x) => ("linear", Some(x.ext_line_rotation)),
                Dimension::Aligned(x) => ("aligned", Some(x.ext_line_rotation)),
                Dimension::Angular2Ln(_) => ("angular_2ln", None),
                Dimension::Angular3Pt(_) => ("angular_3pt", None),
                Dimension::Ordinate(_) => ("ordinate", None),
                Dimension::Radius(_) => ("radius", None),
                Dimension::Diameter(_) => ("diameter", None),
                Dimension::Arc(_) => ("arc", None),
                Dimension::LargeRadial(_) => ("large_radial", None),
            };
            Presentation::Dimension {
                subtype,
                style: &b.style_name,
                text_rotation_rad: number(Angle, b.text_rotation),
                insertion_rotation_rad: number(Angle, b.insertion_rotation),
                extension_rotation_rad: extension.map(|v| number(Angle, v)),
                attachment_point: b.attachment_point as i16,
                line_spacing_factor: number(Ratio, b.line_spacing_factor),
                line_spacing_style: b.line_spacing_style,
            }
        }
        EntityType::Hatch(h) => Presentation::Hatch {
            pattern_name: &h.pattern.name,
            solid: h.is_solid,
            island_style: h.style as i16,
            double: h.is_double,
            pattern_angle_rad: number(Angle, h.pattern_angle),
            pattern_scale: number(Length, h.pattern_scale),
        },
        _ => return None,
    })
}

#[derive(Serialize, Hash)]
pub struct TextStyle<'a, N> {
    font_file: &'a str,
    big_font_file: &'a str,
    true_type_font: &'a str,
    fixed_height: N,
    width_factor: N,
    oblique_angle_rad: N,
    vertical: bool,
}

pub fn text_style<'a, N>(
    doc: &'a CadDocument,
    entity: &EntityType,
    number: impl Fn(Unit, f64) -> N,
) -> Option<TextStyle<'a, N>> {
    let name = match entity {
        EntityType::Text(t) => &t.style,
        EntityType::MText(t) => &t.style,
        _ => return None,
    };
    let s = doc.text_styles.get(name)?;
    Some(TextStyle {
        font_file: &s.font_file,
        big_font_file: &s.big_font_file,
        true_type_font: &s.true_type_font,
        fixed_height: number(Unit::Length, s.height),
        width_factor: number(Unit::Ratio, s.width_factor),
        oblique_angle_rad: number(Unit::Angle, s.oblique_angle),
        vertical: s.is_vertical,
    })
}

pub fn digest(doc: &CadDocument, entity: &EntityType, scale: f64, grid: f64) -> Option<u64> {
    let number = |unit, v: f64| {
        let quantize = |x: f64| (x * 1e9).round() as i64;
        match unit {
            Unit::Angle => [quantize(v.sin()), quantize(v.cos())],
            Unit::Ratio => [quantize(v), 0],
            // A large sheet must not hide a small wrap-width or pattern
            // change. Keep at least the former pattern resolution.
            Unit::Length => [(v * scale * grid.max(100.)).round() as i64, 0],
        }
    };
    let key = read(entity, number)?;
    let mut hash = xxhash_rust::xxh3::Xxh3::new();
    key.hash(&mut hash);
    if let Some(style) = text_style(doc, entity, number) {
        style.hash(&mut hash);
    }
    if let EntityType::MText(m) = entity {
        // Stripped display text cannot distinguish inline formatting.
        m.value.hash(&mut hash);
    }
    if let EntityType::Hatch(h) = entity {
        hatch_sets(h, number).hash(&mut hash);
    }
    Some(hash.finish())
}

/// Pattern families and boundary-loop flags as order-free multisets.
/// The fill is the union of the families, and a loop's role follows from
/// geometric nesting (as in the order-free geometry hash), so the order in
/// which DXF/DWG stores either list is not presentation. Repeats still count.
fn hatch_sets(
    h: &Hatch,
    number: impl Fn(Unit, f64) -> [i64; 2] + Copy,
) -> (Vec<u64>, Vec<u32>) {
    let mut lines: Vec<u64> = pattern_lines(h)
        .iter()
        .map(|line| {
            let mut item = xxhash_rust::xxh3::Xxh3::new();
            pattern_line(line, number).hash(&mut item);
            item.finish()
        })
        .collect();
    lines.sort_unstable();
    let mut flags: Vec<u32> = h.paths.iter().map(|path| path.flags.bits()).collect();
    flags.sort_unstable();
    (lines, flags)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::hatch::{BoundaryPath, BoundaryPathFlags};
    use acadrust::Vector2;

    fn hatch(flags: &[u32], families: &[(f64, &[f64])]) -> EntityType {
        let mut h = Hatch::new();
        for &bits in flags {
            h.paths.push(BoundaryPath::with_flags(BoundaryPathFlags::from_bits(bits)));
        }
        for &(angle, d) in families {
            h.pattern.lines.push(HatchPatternLine {
                angle,
                base_point: Vector2::new(0.0, 0.0),
                offset: Vector2::new(0.0, 3.175),
                dash_lengths: d.to_vec(),
            });
        }
        EntityType::Hatch(Box::new(h))
    }

    fn key(e: &EntityType, scale: f64) -> u64 {
        digest(&CadDocument::new(), e, scale, 1.0).expect("hatch digest")
    }

    #[test]
    fn hatch_digest_ignores_loop_and_family_storage_order() {
        let outer = 1 | 2;
        let hole = 16 | 2;
        for scale in [1e-6, 1.0, 1e6] {
            let first: (f64, &[f64]) = (0.0, &[1.0, -0.5]);
            let second: (f64, &[f64]) = (0.75, &[2.0]);
            let a = key(&hatch(&[outer, hole, hole], &[first, second]), scale);
            let b = key(&hatch(&[hole, outer, hole], &[second, first]), scale);
            let c = key(&hatch(&[hole, hole, outer], &[first, second]), scale);
            assert_eq!(a, b, "scale {scale}");
            assert_eq!(a, c, "scale {scale}");
            // A real flag change, a lost loop, a changed repeat count and a lost
            // family still differ.
            assert_ne!(a, key(&hatch(&[outer, hole | 4, hole], &[first, second]), scale));
            assert_ne!(a, key(&hatch(&[outer, hole], &[first, second]), scale));
            assert_ne!(a, key(&hatch(&[outer, outer, hole], &[first, second]), scale));
            assert_ne!(a, key(&hatch(&[outer, hole, hole], &[first]), scale));
        }
    }
}
