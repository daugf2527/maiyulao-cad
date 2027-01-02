//! IMAGE placement and IMAGECLIP geometry shared by scene bounds and raster drawing.
//! Resolving the image file or decoding pixels is not required to position a clip.
use acadrust::entities::{ClipMode, ClipType, ImageDisplayFlags, RasterImage};
use acadrust::objects::ObjectType;
use acadrust::CadDocument;
use cad_kernel::geom2d::{bbox_from_points, contour_signed_area};
use cad_kernel::KernelMat2D;

/// Projected bottom-left corner, pixel steps and original pixel dimensions.
pub struct ImagePlane {
    pub origin: [f64; 2],
    pub u_vec: [f64; 2],
    pub v_vec: [f64; 2],
    pub size: [f64; 2],
}

#[derive(Default)]
pub struct ImageClip {
    pub polygon: Option<Vec<[f64; 2]>>,
    pub inverted: bool,
}

impl ImagePlane {
    pub fn new(doc: &CadDocument, img: &RasterImage, mat: KernelMat2D) -> Option<Self> {
        let size = [img.size.x, img.size.y];
        let size = if size.iter().all(|&v| v.is_finite() && v > 0.0) {
            size
        } else {
            let ObjectType::ImageDefinition(def) = doc.objects.get(&img.definition_handle?)? else {
                return None;
            };
            let (w, h) = def.size_in_pixels;
            if w == 0 || h == 0 {
                return None;
            }
            [w as f64, h as f64]
        };
        Some(Self {
            origin: mat
                .apply(img.insertion_point.x, img.insertion_point.y)
                .into(),
            u_vec: mat.apply_vec(img.u_vector.x, img.u_vector.y).into(),
            v_vec: mat.apply_vec(img.v_vector.x, img.v_vector.y).into(),
            size,
        })
    }

    /// IMAGECLIP vertices count pixel centres downwards from the top left.
    fn project(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let sx = x + 0.5;
        let sy = self.size[1] - 0.5 - y;
        let [ox, oy] = self.origin;
        [
            ox + self.u_vec[0] * sx + self.v_vec[0] * sy,
            oy + self.u_vec[1] * sx + self.v_vec[1] * sy,
        ]
    }

    /// The drawn pixels in IMAGECLIP coordinates: pixel centres `0..w-1`, `0..h-1`,
    /// each pixel reaching half a step either side.
    fn pixel_extent(&self) -> [f64; 4] {
        let [w, h] = self.size;
        [-0.5, -0.5, w - 0.5, h - 0.5]
    }

    /// A disabled clip has no polygon. A non-finite rectangle cannot be drawn.
    pub fn clip(&self, img: &RasterImage) -> Option<ImageClip> {
        let Some(ring) = pixel_ring(img)? else {
            return Some(ImageClip::default());
        };
        Some(ImageClip {
            polygon: Some(ring.into_iter().map(|p| self.project(p)).collect()),
            inverted: img.clip_boundary.clip_mode == ClipMode::Inside,
        })
    }
}

/// The IMAGECLIP ring in pixel coordinates, before any placement.
/// `Some(None)` is no usable clip; `None` is a non-finite rectangle.
fn pixel_ring(img: &RasterImage) -> Option<Option<Vec<[f64; 2]>>> {
    let boundary = &img.clip_boundary;
    let vertices = &boundary.vertices;
    if !img.clipping_enabled
        || !img.flags.contains(ImageDisplayFlags::USE_CLIPPING_BOUNDARY)
        || vertices.len() < 2
    {
        return Some(None);
    }
    let ring = if boundary.clip_type == ClipType::Rectangular || vertices.len() == 2 {
        let (a, b) = (vertices[0], vertices[1]);
        if ![a.x, a.y, b.x, b.y].iter().all(|v| v.is_finite()) {
            return None;
        }
        let (l, r) = (a.x.min(b.x), a.x.max(b.x));
        let (t, b) = (a.y.min(b.y), a.y.max(b.y));
        vec![[l, t], [r, t], [r, b], [l, b]]
    } else {
        let mut points: Vec<_> = vertices
            .iter()
            .filter(|p| p.x.is_finite() && p.y.is_finite())
            .map(|p| [p.x, p.y])
            .collect();
        if points.len() >= 4 {
            let (a, b) = (points[0], points[points.len() - 1]);
            // Preserve the renderer's pixel-space closure test before projection.
            const CLOSURE_PIXELS: f64 = 1e-9;
            if (a[0] - b[0]).hypot(a[1] - b[1]) < CLOSURE_PIXELS {
                points.pop();
            }
        }
        points
    };
    Some((ring.len() >= 3).then_some(ring))
}

/// Sutherland–Hodgman against an axis-aligned box `[l, b, r, t]`. The box is convex,
/// so every vertex left is on the clip ∩ box boundary and the bbox of the result is
/// the bbox of the intersection, even for a concave clip.
fn clip_ring_to_box(ring: &[[f64; 2]], [l, b, r, t]: [f64; 4]) -> Vec<[f64; 2]> {
    // (axis, bound, keep the side >= bound)
    let edges = [(0, l, true), (0, r, false), (1, b, true), (1, t, false)];
    let mut out = ring.to_vec();
    for (axis, bound, keep_above) in edges {
        if out.is_empty() {
            break;
        }
        let inside = |p: &[f64; 2]| if keep_above { p[axis] >= bound } else { p[axis] <= bound };
        let cross = |p: [f64; 2], q: [f64; 2]| {
            let s = (bound - p[axis]) / (q[axis] - p[axis]);
            let mut x = [p[0] + s * (q[0] - p[0]), p[1] + s * (q[1] - p[1])];
            x[axis] = bound;
            x
        };
        let input = std::mem::take(&mut out);
        let mut prev = input[input.len() - 1];
        for &cur in &input {
            match (inside(&prev), inside(&cur)) {
                (true, true) => out.push(cur),
                (true, false) => out.push(cross(prev, cur)),
                (false, true) => {
                    out.push(cross(prev, cur));
                    out.push(cur);
                }
                (false, false) => {}
            }
            prev = cur;
        }
    }
    out
}

fn has_area(ring: &[[f64; 2]]) -> bool {
    ring.len() >= 3 && contour_signed_area(ring).abs() > 0.0
}

/// Only an ordinary clip bounds the image: the clip ∩ image the renderer draws.
/// Keep the full-image fallback for inverse, inactive or degenerate clips, and for a
/// clip that misses the image. Degeneracy and the intersection are decided in exact
/// pixel space (an affine placement cannot make a zero area non-zero, but its rounding
/// can); only the clipped ring is projected, so a rotated INSERT is bounded by its
/// projected vertices rather than the corners of an unrotated box.
pub(crate) fn clip_bounds(
    doc: &CadDocument,
    img: &RasterImage,
    mat: KernelMat2D,
) -> Option<[f64; 4]> {
    if img.clip_boundary.clip_mode == ClipMode::Inside {
        return None;
    }
    let plane = ImagePlane::new(doc, img, mat)?;
    let ring = pixel_ring(img)??;
    if !has_area(&ring) {
        return None;
    }
    let visible = clip_ring_to_box(&ring, plane.pixel_extent());
    if !has_area(&visible) {
        return None;
    }
    let projected: Vec<_> = visible.into_iter().map(|p| plane.project(p)).collect();
    bbox_from_points(&projected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::types::{Vector2, Vector3};

    fn image() -> (CadDocument, RasterImage) {
        // 100 x 80 pixels, one drawing unit per pixel, bottom-left at the origin.
        let img = RasterImage::new("", Vector3::new(0.0, 0.0, 0.0), 100.0, 80.0);
        (CadDocument::new(), img)
    }

    /// Test-only absolute tolerance. Every fixture lives within a 100 x 80 pixel image
    /// at one drawing unit per pixel, and the placements use exact 0/±1 entries, so the
    /// expected bounds are exact half-pixel values; this only absorbs rounding and never
    /// stands in for a scale-aware tolerance in production code.
    const EXACT: f64 = 1e-9;

    fn close(got: Option<[f64; 4]>, want: [f64; 4]) {
        let got = got.expect("clip bounds");
        assert!(
            got.iter().zip(want).all(|(g, w)| (g - w).abs() < EXACT),
            "{got:?} != {want:?}"
        );
    }

    #[test]
    fn clip_bounds_are_intersected_with_the_image() {
        let (doc, mut img) = image();
        // Columns -10..20 and rows 70..100 of a 100 x 80 image: only -0.5..20, 70..79.5 draw.
        img.set_clip_rect(Vector2::new(-10.0, 70.0), Vector2::new(20.0, 100.0));
        close(clip_bounds(&doc, &img, KernelMat2D::identity()), [0.0, 0.0, 20.5, 9.5]);
        // The same clip under a 90° INSERT: (x, y) -> (-y, x) plus (5, 7).
        let quarter = KernelMat2D::from_array([0.0, -1.0, 1.0, 0.0, 5.0, 7.0]);
        close(clip_bounds(&doc, &img, quarter), [-4.5, 7.0, 5.0, 27.5]);
        // A polygon with a vertex past the image edge is cut at that edge too.
        img.set_clip_polygon(vec![
            Vector2::new(9.5, 39.5), Vector2::new(150.0, 39.5), Vector2::new(9.5, 69.5),
        ]);
        let got = clip_bounds(&doc, &img, KernelMat2D::identity()).expect("clip bounds");
        assert!((got[2] - 100.0).abs() < EXACT, "{got:?}");
    }

    #[test]
    fn a_clip_that_misses_the_image_keeps_the_full_image_fallback() {
        let (doc, mut img) = image();
        img.set_clip_rect(Vector2::new(200.0, 200.0), Vector2::new(300.0, 300.0));
        assert_eq!(clip_bounds(&doc, &img, KernelMat2D::identity()), None);
        // Touching the image along one edge only leaves no drawn area either.
        img.set_clip_rect(Vector2::new(99.5, 10.0), Vector2::new(120.0, 20.0));
        assert_eq!(clip_bounds(&doc, &img, KernelMat2D::identity()), None);
    }

    #[test]
    fn collinear_clips_fall_back_under_a_rotated_insert() {
        let (doc, mut img) = image();
        img.set_clip_polygon(vec![
            Vector2::new(0.0, 0.0), Vector2::new(1.0, 1.0), Vector2::new(2.0, 2.0),
        ]);
        for deg in [0.0_f64, 30.0, 45.0, 137.0] {
            let (s, c) = deg.to_radians().sin_cos();
            let mat = KernelMat2D::from_array([0.7 * c, -0.7 * s, 0.7 * s, 0.7 * c, 123.4, -56.7]);
            assert_eq!(clip_bounds(&doc, &img, mat), None, "rotation {deg}°");
        }
    }
}
