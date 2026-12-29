//! The strokes of a `SHAPE` object, for drawing as well as for bounds (#803).

use crate::geometry_core::point_bounds;
use acadrust::{entities::Shape, CadDocument};
use cad_shx::{shape_refs::ShapeRef, ShxFontRegistry, ShxStroke};

/// From the units of a glyph to the coordinates of the layout or block that holds the shape.
pub struct ShapePlacement {
    pub size: f64,
    x_scale: f64,
    rotation: (f64, f64),
    origin: (f64, f64),
}

impl ShapePlacement {
    pub fn of(shape: &Shape) -> Self {
        let x_scale = shape.relative_x_scale;
        let at = shape.insertion_point;
        Self {
            size: shape.size.abs().max(1e-4),
            x_scale: if x_scale.is_finite() && x_scale > 0.05 { x_scale } else { 1.0 },
            rotation: shape.rotation.sin_cos(),
            origin: cad_kernel::transform::ocs_to_wcs_2d(shape.normal, at.x, at.y, at.z),
        }
    }

    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let (x, y) = (x * self.size * self.x_scale, y * self.size);
        let (sin, cos) = self.rotation;
        (self.origin.0 + x * cos - y * sin, self.origin.1 + x * sin + y * cos)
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
