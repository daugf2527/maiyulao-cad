//! Bounds of PDF, DWF and DGN underlays.
use super::*;
use acadrust::entities::{Underlay, UnderlayDisplayFlags};
use acadrust::types::{Vector2, Vector3};
use std::borrow::Cow;

const EXTENT_UNKNOWN: &str = "underlay_extent_unknown";

/// Separate the regions without an area and the number of underlays without a stored extent from
/// the reasons that shorten wire lengths. A missing extent concerns only bounds.
pub(in crate::scene_ir) fn split_reasons(
    mut errors: BTreeMap<&'static str, usize>,
) -> (region_area::OmittedRegions, usize, Vec<String>) {
    let unknown_extents = errors.remove(EXTENT_UNKNOWN).unwrap_or_default();
    let (regions, lengths) = region_area::OmittedRegions::split_off(errors);
    (regions, unknown_extents, lengths)
}

pub(in crate::scene_ir) fn unknown_extents_reason(count: usize) -> Option<String> {
    (count > 0).then(|| format!("{EXTENT_UNKNOWN}({count})"))
}

/// An inverted clip shows the page outside its boundary, out to the edges of the page.
fn clip_is_inverted(underlay: &Underlay) -> bool {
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

/// The clip boundary in the coordinates of the owner. Without an active, outward and regular
/// one the visible part of the page reaches its edges, and the drawing does not store its size.
fn clip_outline(underlay: &Underlay) -> Option<Vec<Vector3>> {
    if !underlay.flags.contains(UnderlayDisplayFlags::CLIPPING) || clip_is_inverted(underlay) {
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

impl BuildCtx<'_> {
    /// One row per underlay: its clip boundary, or the insertion point alone. An underlay counts
    /// as one of unknown size only when it has a row, so the count matches the rows reported.
    pub(super) fn visit_underlay(
        &mut self,
        underlay: &Underlay,
        leaf: LeafVisitCtx<'_>,
    ) -> Option<[f64; 4]> {
        let clipped = clip_outline(underlay);
        let known = clipped.is_some();
        let points: Vec<[f64; 2]> = clipped
            .unwrap_or_else(|| vec![underlay.insertion_point])
            .into_iter()
            .map(|p| leaf.world.apply_xyz_xy(p.x, p.y, p.z).into())
            .collect();
        let Some(bbox) = bbox_from_points(&points) else {
            self.invalid_entities_skipped += 1;
            self.skipped(leaf.handle, &leaf.etype, leaf.space, "invalid_geometry_or_metric");
            return None;
        };
        if !known {
            *self.projection_errors.entry(EXTENT_UNKNOWN).or_default() += 1;
        }
        self.push_entity(
            SceneEntity {
                representation: Representation::BoundingBox,
                handle: leaf.handle,
                handle_hex: leaf.handle_hex,
                etype: leaf.etype,
                layer: leaf.layer,
                space: leaf.space.to_string(),
                block_path: Arc::clone(leaf.block_path),
                bbox,
                points,
                ..Default::default()
            },
            leaf.clips,
        );
        Some(bbox)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Insert, Line, UnderlayType};
    use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, SQRT_2};

    const UNKNOWN_ONE: [&str; 1] = ["underlay_extent_unknown(1)"];

    fn underlay(x: f64, y: f64) -> Underlay {
        Underlay::at_point(UnderlayType::Pdf, Vector3::new(x, y, 0.0))
    }

    fn scene(doc: &CadDocument) -> NormalizedScene {
        build_normalized_scene_with_opts(doc, None, "Model", false, &[]).unwrap()
    }

    fn scene_of(page: Underlay) -> NormalizedScene {
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Underlay(page)).unwrap();
        scene(&doc)
    }

    fn boxes(scene: &NormalizedScene) -> Vec<[f64; 4]> {
        let mut boxes: Vec<_> =
            scene.entities.iter().filter(|e| e.etype == "UNDERLAY").map(|e| e.bbox).collect();
        boxes.sort_by(|a, b| a.partial_cmp(b).unwrap());
        boxes
    }

    /// Equal up to a few rounding steps of the larger magnitude, so it holds at every scale.
    fn assert_box(got: [f64; 4], want: [f64; 4]) {
        let close = |a: f64, b: f64| (a - b).abs() <= 8.0 * f64::EPSILON * a.abs().max(b.abs()).max(1.0);
        assert!(got.iter().zip(&want).all(|(&a, &b)| close(a, b)), "{got:?} != {want:?}");
    }

    fn assert_unknown_at_insertion(page: Underlay) {
        let (x, y) = (page.insertion_point.x, page.insertion_point.y);
        let scene = scene_of(page);
        assert_eq!(boxes(&scene), [[x, y, x, y]]);
        assert_eq!(scene.degraded_reasons(), UNKNOWN_ONE);
    }

    fn assert_bounded(page: Underlay, want: [f64; 4]) {
        let scene = scene_of(page);
        let [bbox] = boxes(&scene)[..] else { panic!("one underlay row") };
        assert_box(bbox, want);
        assert!(scene.degraded_reasons().is_empty(), "{:?}", scene.degraded_reasons());
    }

    fn clipped(x: f64, y: f64, vertices: &[Vector2]) -> Underlay {
        let mut page = underlay(x, y);
        page.clip_boundary_vertices = vertices.to_vec();
        page.flags |= UnderlayDisplayFlags::CLIPPING;
        page
    }

    #[test]
    fn underlay_without_a_clip_boundary_reports_its_unknown_extent() {
        // The origin is where a page is attached by default.
        for (x, y) in [(0.0, 0.0), (16.0, 15.0)] {
            let scene = scene_of(underlay(x, y));
            assert_eq!(boxes(&scene), [[x, y, x, y]]);
            assert_eq!(scene.degraded_reasons(), UNKNOWN_ONE);
            assert!(scene.quantity_degradations().is_empty());
        }
    }

    #[test]
    fn stored_vertices_bound_the_underlay_only_while_clipping_is_on() {
        let mut page = underlay(10.0, 20.0);
        page.set_rectangular_clip(Vector2::new(1.0, 0.0), Vector2::new(3.0, 1.0));
        page.set_scale(2.0);
        page.rotation = FRAC_PI_4;
        let corners = page.clip_boundary_vertices.clone();
        for (vertices, clipping) in [(corners.clone(), true), (vec![corners[0], corners[2]], true), (corners, false)] {
            page.clip_boundary_vertices = vertices;
            page.flags.set(UnderlayDisplayFlags::CLIPPING, clipping);
            if clipping {
                // Corners 2,0 6,0 6,2 2,2 turned by 45 degrees.
                let s = SQRT_2;
                assert_bounded(page.clone(), [10.0, 20.0 + s, 10.0 + 3.0 * s, 20.0 + 4.0 * s]);
            } else {
                assert_unknown_at_insertion(page.clone());
            }
        }
    }

    #[test]
    fn an_inverted_clip_shows_the_page_out_to_its_unknown_edges() {
        let mut page = underlay(4.0, 5.0);
        page.set_rectangular_clip(Vector2::new(1.0, 1.0), Vector2::new(2.0, 2.0));
        assert_bounded(page.clone(), [5.0, 6.0, 6.0, 7.0]);
        let mut by_field = page.clone();
        by_field.clip_inverted = true;
        assert_unknown_at_insertion(by_field);
        let mut by_flag = page;
        by_flag.flags |= UnderlayDisplayFlags::CLIP_INSIDE;
        assert_unknown_at_insertion(by_flag);
    }

    #[test]
    fn a_boundary_without_an_area_does_not_bound_the_page() {
        let v = Vector2::new;
        for vertices in [
            vec![v(1.0, 1.0)],
            // Two equal corners, and two corners on one horizontal line.
            vec![v(1.0, 1.0), v(1.0, 1.0)],
            vec![v(1.0, 1.0), v(4.0, 1.0)],
            // Every vertex on one slanted line, and every vertex at one point.
            vec![v(1.0, 2.0), v(2.0, 4.0), v(3.0, 6.0), v(1.5, 3.0)],
            vec![v(2.0, 2.0), v(2.0, 2.0), v(2.0, 2.0)],
            vec![v(0.0, 0.0), v(f64::NAN, 1.0), v(1.0, 1.0)],
            vec![v(0.0, 0.0), v(f64::INFINITY, 0.0), v(1.0, 1.0)],
        ] {
            assert_unknown_at_insertion(clipped(7.0, 8.0, &vertices));
        }
    }

    #[test]
    fn a_placement_that_flattens_the_page_does_not_bound_it() {
        let rectangle = [Vector2::new(0.0, 0.0), Vector2::new(2.0, 1.0)];
        for (x_scale, y_scale, rotation) in
            [(0.0, 1.0, 0.0), (1.0, 0.0, 0.0), (f64::NAN, 1.0, 0.0), (1.0, f64::INFINITY, 0.0), (1.0, 1.0, f64::NAN)]
        {
            let mut page = clipped(3.0, 4.0, &rectangle);
            (page.x_scale, page.y_scale, page.rotation) = (x_scale, y_scale, rotation);
            assert_unknown_at_insertion(page);
        }
        // A mirrored page keeps its area.
        let mut mirrored = clipped(3.0, 4.0, &rectangle);
        mirrored.x_scale = -1.0;
        assert_bounded(mirrored, [1.0, 4.0, 3.0, 5.0]);
    }

    #[test]
    fn boundaries_bound_the_page_at_tiny_and_huge_scales() {
        let v = Vector2::new;
        // Products of these coordinates underflow to zero without the exact rescaling.
        let tiny = [v(1e-200, 1e-200), v(3e-200, 1e-200), v(2e-200, 2e-200)];
        assert_bounded(clipped(0.0, 0.0, &tiny), [1e-200, 1e-200, 3e-200, 2e-200]);
        let tiny_line = [v(1e-200, 1e-200), v(2e-200, 2e-200), v(3e-200, 3e-200)];
        assert_unknown_at_insertion(clipped(0.0, 0.0, &tiny_line));
        let subnormal = clipped(0.0, 0.0, &[v(0.0, 0.0), v(f64::MIN_POSITIVE / 4.0, f64::MIN_POSITIVE / 8.0)]);
        assert_bounded(subnormal, [0.0, 0.0, f64::MIN_POSITIVE / 4.0, f64::MIN_POSITIVE / 8.0]);

        let mut huge = clipped(1e14, -1e14, &[v(0.0, 0.0), v(1e3, 5e2)]);
        huge.set_scale(1e9);
        assert_bounded(huge, [1e14, -1e14, 1e14 + 1e12, -1e14 + 5e11]);
        let huge_line = [v(1e150, 1e150), v(2e150, 2e150), v(3e150, 3e150)];
        let mut flat = clipped(0.0, 0.0, &huge_line);
        flat.set_scale(1e-140);
        assert_unknown_at_insertion(flat);
    }

    #[test]
    fn an_underlay_outside_the_safe_coordinates_degrades_the_scene() {
        for page in [underlay(1e16, 0.0), underlay(f64::NAN, 0.0), {
            let mut far = clipped(0.0, 0.0, &[Vector2::new(0.0, 0.0), Vector2::new(1.0, 1.0)]);
            far.set_scale(1e16);
            far
        }] {
            let scene = scene_of(page);
            assert!(boxes(&scene).is_empty());
            assert_eq!(scene.invalid_entities_skipped, 1);
            let expected = ["skipped_scene_inputs(1)"];
            assert_eq!(scene.degraded_reasons(), expected);
            assert_eq!(scene.quantity_degradations(), expected);
            assert_eq!(scene.canonical_scene().diagnostics.degraded_reasons, expected);
        }
    }

    #[test]
    fn the_canonical_view_carries_the_unknown_extent() {
        let unknown = scene_of(underlay(1.0, 1.0));
        assert_eq!(unknown.canonical_scene().diagnostics.degraded_reasons, UNKNOWN_ONE);
        let mut page = underlay(1.0, 1.0);
        page.set_rectangular_clip(Vector2::new(0.0, 0.0), Vector2::new(1.0, 1.0));
        let known = scene_of(page);
        assert!(known.canonical_scene().diagnostics.degraded_reasons.is_empty());
    }

    fn block(doc: &mut CadDocument, name: &str) -> Handle {
        let mut record = acadrust::tables::BlockRecord::new(name);
        record.handle = doc.allocate_handle();
        let owner = record.handle;
        doc.block_records.add(record).unwrap();
        owner
    }

    fn add_owned(doc: &mut CadDocument, owner: Handle, mut entity: EntityType) {
        entity.common_mut().owner_handle = owner;
        doc.add_entity(entity).unwrap();
    }

    #[test]
    fn every_placed_underlay_counts() {
        let mut doc = CadDocument::new();
        let owner = block(&mut doc, "SHEET");
        add_owned(&mut doc, owner, EntityType::Underlay(underlay(1.0, 2.0)));
        for x in [100.0, 200.0] {
            let mut insert = Insert::new("SHEET", Vector3::new(x, 0.0, 0.0));
            insert.set_x_scale(3.0);
            doc.add_entity(EntityType::Insert(insert)).unwrap();
        }
        doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 5.0, 0.0, 0.0))).unwrap();
        let scene = scene(&doc);
        assert_eq!(boxes(&scene), [[103.0, 2.0, 103.0, 2.0], [203.0, 2.0, 203.0, 2.0]]);
        assert_eq!(scene.placement_reasons(), ["underlay_extent_unknown(2)"]);
    }

    #[test]
    fn nested_placements_carry_the_boundary_and_the_count() {
        let mut doc = CadDocument::new();
        let inner = block(&mut doc, "INNER");
        let mut page = underlay(1.0, 2.0);
        page.set_rectangular_clip(Vector2::new(0.0, 0.0), Vector2::new(2.0, 1.0));
        add_owned(&mut doc, inner, EntityType::Underlay(page));
        add_owned(&mut doc, inner, EntityType::Underlay(underlay(0.0, 0.0)));
        let outer = block(&mut doc, "OUTER");
        let mut turned = Insert::new("INNER", Vector3::new(10.0, 0.0, 0.0));
        turned.set_x_scale(2.0);
        turned.set_y_scale(2.0);
        turned.rotation = FRAC_PI_2;
        add_owned(&mut doc, outer, EntityType::Insert(turned));
        for (x, y) in [(100.0, 0.0), (0.0, 1000.0)] {
            doc.add_entity(EntityType::Insert(Insert::new("OUTER", Vector3::new(x, y, 0.0)))).unwrap();
        }
        let scene = scene(&doc);
        let got = boxes(&scene);
        // The clipped page spans 4,2 to 6,6 in OUTER; the unclipped one sits at 10,0.
        let want = [[4.0, 1002.0, 6.0, 1006.0], [10.0, 1000.0, 10.0, 1000.0], [104.0, 2.0, 106.0, 6.0], [110.0, 0.0, 110.0, 0.0]];
        assert_eq!(got.len(), want.len(), "{got:?}");
        for (g, w) in got.into_iter().zip(want) {
            assert_box(g, w);
        }
        assert_eq!(scene.degraded_reasons(), ["underlay_extent_unknown(2)"]);
        assert!(scene.quantity_degradations().is_empty());
    }
}
