//! The strokes of a `SHAPE` object, for drawing as well as for bounds (#803).

use crate::geometry_core::point_bounds;
use acadrust::{entities::Shape, types::Vector3, CadDocument};
use cad_shx::{shape_refs::ShapeRef, ShxFontRegistry, ShxStroke};

/// From the units of a glyph to the coordinates of the layout or block that holds the shape.
///
/// The insertion point, the rotation and the glyph offsets are all in the OCS of the shape
/// (DXF group codes 10/50 with extrusion 210), so the offsets are placed in that plane first and
/// only then taken to WCS by the arbitrary axis algorithm. Under a mirroring or oblique normal
/// the glyph therefore turns with its plane, like every other OCS entity.
pub struct ShapePlacement {
    pub size: f64,
    x_scale: f64,
    rotation: (f64, f64),
    origin: Vector3,
    normal: Vector3,
}

impl ShapePlacement {
    pub fn of(shape: &Shape) -> Self {
        let x_scale = shape.relative_x_scale;
        Self {
            size: shape.size.abs().max(1e-4),
            x_scale: if x_scale.is_finite() && x_scale > 0.05 { x_scale } else { 1.0 },
            rotation: shape.rotation.sin_cos(),
            origin: shape.insertion_point,
            normal: shape.normal,
        }
    }

    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let (x, y) = (x * self.size * self.x_scale, y * self.size);
        let (sin, cos) = self.rotation;
        let at = self.origin;
        cad_kernel::transform::ocs_to_wcs_2d(self.normal, at.x + x * cos - y * sin, at.y + x * sin + y * cos, at.z)
    }
}

/// The placed strokes, or `None` for a shape that is drawn as a placeholder.
pub fn shape_strokes(
    doc: &CadDocument,
    shape: &Shape,
    registry: Option<&ShxFontRegistry>,
) -> Option<Vec<ShxStroke>> {
    let placement = ShapePlacement::of(shape);
    let mut strokes = ShapeRef::of_entity(doc, shape).strokes(registry, 1.0)?;
    strokes.retain(|stroke| stroke.len() >= 2);
    for point in strokes.iter_mut().flatten() {
        *point = placement.apply(point.0, point.1);
    }
    Some(strokes)
}

/// The bounds of the drawn strokes, or `None` for a placeholder. A glyph without strokes is
/// bounded by its insertion point.
pub fn shape_bounds(
    doc: &CadDocument,
    shape: &Shape,
    registry: &ShxFontRegistry,
    project: impl Fn(f64, f64) -> (f64, f64),
) -> Option<(f64, f64, f64, f64)> {
    let mut points = shape_strokes(doc, shape, Some(registry))?.concat();
    if points.is_empty() {
        points.push(ShapePlacement::of(shape).apply(0.0, 0.0));
    }
    point_bounds(points.into_iter().map(|(x, y)| project(x, y)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::tables::TextStyle;
    use cad_kernel::transform::Mat4;

    /// `number` of `font_file`, inserted at (3, -2, 5) in the OCS of `normal`, 4 units high.
    fn shape(font_file: &str, number: i32, normal: Vector3, rotation: f64) -> (CadDocument, Shape) {
        let mut doc = CadDocument::new();
        let mut style = TextStyle::new("MARKS");
        style.handle = doc.allocate_handle();
        style.font_file = font_file.into();
        style.is_shape_file = true;
        let mut shape = Shape::new();
        shape.insertion_point = Vector3::new(3.0, -2.0, 5.0);
        shape.size = 4.0;
        shape.relative_x_scale = 1.0;
        shape.rotation = rotation;
        shape.shape_number = number;
        shape.style_name = "MARKS".into();
        shape.style_handle = Some(style.handle);
        shape.normal = normal;
        doc.text_styles.add(style).unwrap();
        (doc, shape)
    }

    fn bounds(font_file: &str, number: i32, normal: Vector3, rotation: f64) -> Option<(f64, f64, f64, f64)> {
        let (doc, shape) = shape(font_file, number, normal, rotation);
        shape_bounds(&doc, &shape, &ShxFontRegistry::default(), |x, y| (x, y))
    }

    fn assert_box(got: Option<(f64, f64, f64, f64)>, want: (f64, f64, f64, f64)) {
        let got = got.expect("the built-in outline is drawn");
        let close = |a: f64, b: f64| (a - b).abs() < 1e-12;
        assert!(
            close(got.0, want.0) && close(got.1, want.1) && close(got.2, want.2) && close(got.3, want.3),
            "{got:?} != {want:?}"
        );
    }

    // `BOX` (ltypeshp 132) spans x 0..2 and y -1..1 in glyph units, so it lies right of its
    // insertion point in its own plane.
    #[test]
    fn glyph_offsets_turn_with_the_plane_of_the_shape() {
        let up = Vector3::new(0.0, 0.0, 1.0);
        let down = Vector3::new(0.0, 0.0, -1.0);
        assert_box(bounds("ltypeshp.shx", 132, up, 0.0), (3.0, -6.0, 11.0, 2.0));
        // Under -Z the OCS X axis is WCS -X: the box mirrors to the left of the mirrored
        // insertion point (-3, -2), instead of staying right of it.
        assert_box(bounds("ltypeshp.shx", 132, down, 0.0), (-11.0, -6.0, -3.0, 2.0));
        // The rotation is measured in the OCS too: a quarter turn there points the box up, and
        // under -Z it stays mirrored about the WCS Y axis.
        let quarter = std::f64::consts::FRAC_PI_2;
        assert_box(bounds("ltypeshp.shx", 132, up, quarter), (-1.0, -2.0, 7.0, 6.0));
        assert_box(bounds("ltypeshp.shx", 132, down, quarter), (-7.0, -2.0, 1.0, 6.0));
    }

    #[test]
    fn oblique_strokes_land_on_the_arbitrary_axis_projection() {
        let normal = Vector3::new(0.6, 0.0, 0.8);
        let (doc, shape) = shape("ltypeshp.shx", 132, normal, 0.0);
        let strokes = shape_strokes(&doc, &shape, None).expect("built-in outline");
        let ocs = Mat4::from_ocs_arbitrary_axis(normal);
        let glyph = [(0.0, 0.0), (0.0, 1.0), (2.0, 1.0), (2.0, -1.0), (0.0, -1.0), (0.0, 0.0)];
        let want: Vec<(f64, f64)> = glyph
            .iter()
            .map(|&(x, y)| {
                let p = ocs.transform_point(Vector3::new(3.0 + x * 4.0, -2.0 + y * 4.0, 5.0));
                (p.x, p.y)
            })
            .collect();
        assert_eq!(strokes, vec![want]);
        let drawn = point_bounds(strokes.concat().into_iter());
        assert_eq!(shape_bounds(&doc, &shape, &ShxFontRegistry::default(), |x, y| (x, y)), drawn);
    }

    #[test]
    fn a_shape_without_its_outline_stays_a_placeholder() {
        let up = Vector3::new(0.0, 0.0, 1.0);
        // Not one of the five built-in outlines.
        assert_eq!(bounds("ltypeshp.shx", 135, up, 0.0), None);
        // The same number in another, missing file is not drawn as the ltypeshp symbol.
        assert_eq!(bounds("other.shx", 132, up, 0.0), None);
    }
}
