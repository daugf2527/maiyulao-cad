//! Geometry shared by frame, table and symbol de-duplication.
use rstar::{Envelope, AABB};

pub(crate) fn envelope(bounds: impl Into<[f64; 4]>) -> AABB<[f64; 2]> {
    let [x0, y0, x1, y1] = bounds.into();
    // Input is ordered bounds. from_corners would turn inverted boxes into hits.
    if x0 <= x1 && y0 <= y1 {
        AABB::from_bounds([x0, y0], [x1, y1])
    } else {
        AABB::new_empty()
    }
}

pub(crate) fn intersection_union(a: [f64; 4], b: [f64; 4], area_floor: f64) -> (f64, f64) {
    let (a, b) = (envelope(a), envelope(b));
    let intersection = a.intersection_area(&b);
    let union = a.area().max(area_floor) + b.area().max(area_floor) - intersection;
    (intersection, union)
}
