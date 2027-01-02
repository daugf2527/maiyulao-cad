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

    /// A disabled clip has no polygon. A non-finite rectangle cannot be drawn.
    pub fn clip(&self, img: &RasterImage) -> Option<ImageClip> {
        let boundary = &img.clip_boundary;
        let vertices = &boundary.vertices;
        if !img.clipping_enabled
            || !img.flags.contains(ImageDisplayFlags::USE_CLIPPING_BOUNDARY)
            || vertices.len() < 2
        {
            return Some(ImageClip::default());
        }
        let mut ring = if boundary.clip_type == ClipType::Rectangular || vertices.len() == 2 {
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
        if ring.len() < 3 {
            return Some(ImageClip::default());
        }
        for p in &mut ring {
            *p = self.project(*p);
        }
        Some(ImageClip {
            polygon: Some(ring),
            inverted: boundary.clip_mode == ClipMode::Inside,
        })
    }
}

/// Only an ordinary clip bounds the image. Keep the full-image fallback for
/// inverse, inactive or degenerate clips. Project before bounding a rotated INSERT.
pub(crate) fn clip_bounds(
    doc: &CadDocument,
    img: &RasterImage,
    mat: KernelMat2D,
) -> Option<[f64; 4]> {
    if img.clip_boundary.clip_mode == ClipMode::Inside {
        return None;
    }
    let polygon = ImagePlane::new(doc, img, mat)?.clip(img)?.polygon?;
    let bounds = bbox_from_points(&polygon)?;
    (contour_signed_area(&polygon) != 0.0).then_some(bounds)
}
