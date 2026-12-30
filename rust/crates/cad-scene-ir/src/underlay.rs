//! Where an attached PDF, DWF or DGN page lies in the drawing that attaches it.
use acadrust::entities::{Underlay, UnderlayDisplayFlags};
use acadrust::types::{Vector2, Vector3};
use cad_kernel::transform::Mat4;
use std::borrow::Cow;

/// From the page, one unit per inch with the origin in its lower left corner, to the coordinates
/// of the owner.
pub fn page_to_owner(underlay: &Underlay) -> Mat4 {
    let at = underlay.insertion_point;
    Mat4::translation(at.x, at.y, at.z)
        .mul(&Mat4::from_ocs_arbitrary_axis(underlay.normal))
        .mul(&Mat4::rotation_z(underlay.rotation))
        .mul(&Mat4::scale(underlay.x_scale, underlay.y_scale, underlay.z_scale))
}

/// The whole page of `size` inches, in the coordinates of the owner.
pub fn page_outline(underlay: &Underlay, [width, height]: [f64; 2]) -> Vec<Vector3> {
    let place = page_to_owner(underlay);
    [(0.0, 0.0), (width, 0.0), (width, height), (0.0, height)]
        .map(|(x, y)| place.transform_point(Vector3::new(x, y, 0.0)))
        .to_vec()
}

/// An inverted clip shows the page outside its boundary, out to the edges of the page.
pub fn clip_is_inverted(underlay: &Underlay) -> bool {
    underlay.clip_inverted || underlay.flags.contains(UnderlayDisplayFlags::CLIP_INSIDE)
}

/// The same points multiplied by one power of two that brings the largest magnitude near one.
/// Multiplying by a power of two is exact, so the orientation of the result is the orientation
/// of the stored points at any scale, and products of tiny coordinates no longer underflow.
fn unit_scaled(points: &[Vector2]) -> Option<Vec<[f64; 2]>> {
    if !points.iter().all(|p| p.x.is_finite() && p.y.is_finite()) {
        return None;
    }
    let largest = points.iter().flat_map(|p| [p.x.abs(), p.y.abs()]).fold(0.0, f64::max);
    if largest == 0.0 {
        return None;
    }
    // Two factors, so neither leaves the finite range for any exponent of a finite double.
    let exponent = largest.log2().floor() as i32;
    let (first, second) = (2f64.powi(-exponent / 2), 2f64.powi(exponent / 2 - exponent));
    Some(points.iter().map(|p| [p.x * first * second, p.y * first * second]).collect())
}

/// True when the vertices enclose an area: finite, and not all on one line.
fn spans_area(vertices: &[Vector2]) -> bool {
    let Some(points) = unit_scaled(vertices) else { return false };
    let first = points[0];
    let Some(&second) = points.iter().find(|&&p| p != first) else { return false };
    points.iter().any(|&p| cad_kernel::orient2d(first, second, p) != 0.0)
}

/// True when the placement maps an area of the page to an area of the owner.
fn placement_is_regular(underlay: &Underlay) -> bool {
    [underlay.x_scale, underlay.y_scale].iter().all(|s| s.is_finite() && *s != 0.0)
        && underlay.rotation.is_finite()
}

/// The active clip boundary in the coordinates of the owner, inverted or not. `None` for one
/// that does not enclose an area, which clips nothing.
pub fn clip_boundary(underlay: &Underlay) -> Option<Vec<Vector3>> {
    if !underlay.flags.contains(UnderlayDisplayFlags::CLIPPING) {
        return None;
    }
    let vertices: Cow<[Vector2]> = match underlay.clip_boundary_vertices.as_slice() {
        [] | [_] => return None,
        // Opposite corners of a rectangle along the axes of the page.
        &[a, b] => Cow::Owned(vec![a, Vector2::new(b.x, a.y), b, Vector2::new(a.x, b.y)]),
        all => Cow::Borrowed(all),
    };
    if !spans_area(&vertices) || !placement_is_regular(underlay) {
        return None;
    }
    Some(match vertices {
        Cow::Borrowed(_) => underlay.world_clip_boundary(),
        Cow::Owned(rectangle) => {
            let mut page = underlay.clone();
            page.clip_boundary_vertices = rectangle;
            page.world_clip_boundary()
        }
    })
}

/// The clip boundary where it is the edge of what is shown. Otherwise the visible part of the
/// page reaches the edges of the page, and the drawing does not store its size.
pub fn clip_outline(underlay: &Underlay) -> Option<Vec<Vector3>> {
    clip_boundary(underlay).filter(|_| !clip_is_inverted(underlay))
}
