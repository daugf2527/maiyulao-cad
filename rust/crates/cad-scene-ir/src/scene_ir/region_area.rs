//! Area of planar REGION entities, and the reason reported when it cannot be computed.
use super::*;

const REGION_AREA_OMITTED: &str = "acis_region_geometry_omitted";
const REGION_NOT_DRAWN: &str = "acis_region_not_drawn";

fn omission_reason(count: usize) -> Option<String> {
    (count > 0).then(|| format!("{REGION_AREA_OMITTED}({count})"))
}

/// Placed REGION instances whose area could not be computed.
#[derive(Clone, Copy, Debug, Default)]
pub struct OmittedRegions {
    total: usize,
    /// Those without any drawn geometry, so no selection can rule them out.
    not_drawn: usize,
}

impl OmittedRegions {
    pub(super) fn count(errors: &mut BTreeMap<&'static str, usize>, drawn: bool) {
        *errors.entry(REGION_AREA_OMITTED).or_default() += 1;
        if !drawn {
            *errors.entry(REGION_NOT_DRAWN).or_default() += 1;
        }
    }

    /// Separate them from the reasons that only shorten wire lengths.
    pub(super) fn split_off(mut errors: BTreeMap<&'static str, usize>) -> (Self, Vec<String>) {
        let mut take = |reason| errors.remove(reason).unwrap_or_default();
        let omitted = Self { total: take(REGION_AREA_OMITTED), not_drawn: take(REGION_NOT_DRAWN) };
        (omitted, errors.into_iter().map(|(reason, count)| format!("{reason}({count})")).collect())
    }

    /// The reason for a request on the whole scene.
    pub(super) fn reason(self) -> Option<String> {
        omission_reason(self.total)
    }
}

/// One box per REGION instance with a missing area among the selected `rows`. An instance that
/// drew nothing could be anywhere, so its box is the whole plane.
pub(super) fn omitted_boxes(scene: &NormalizedScene, rows: &[usize]) -> Vec<[f64; 4]> {
    let mut boxes = BTreeMap::new();
    for ent in rows.iter().map(|&row| &scene.entities[row]) {
        boxes.entry((ent.source_document_id, ent.handle, &ent.insert_handle_path, &ent.space))
            .and_modify(|b| *b = union_box(*b, ent.bbox))
            .or_insert(ent.bbox);
    }
    let anywhere = [f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY];
    boxes.into_values()
        .chain(std::iter::repeat_n(anywhere, scene.omitted_regions.not_drawn))
        .collect()
}

/// The reason for a selection with these [`omitted_boxes`].
pub(super) fn selection_reason(omitted: &[[f64; 4]]) -> Option<String> {
    omission_reason(omitted.len())
}

/// The reason for the part of them that `clip` shows. A missing curve may enclose any point of
/// its box, so a window inside the box counts as well.
pub(super) fn clipped_reason(
    omitted: &[[f64; 4]],
    clip: &[Vec<Vec<[f64; 2]>>],
    [dx, dy]: [f64; 2],
) -> Option<String> {
    use geo::Intersects;
    let ring = |points: &Vec<[f64; 2]>| -> geo::LineString<f64> {
        points.iter().map(|&[x, y]| [x + dx, y + dy]).collect()
    };
    let windows: Vec<_> = clip.iter().filter_map(|shape| {
        let window = geo::Polygon::new(ring(shape.first()?), shape[1..].iter().map(ring).collect());
        Some((bbox_from_points(shape.first()?)?, window))
    }).collect();
    omission_reason(omitted.iter().filter(|&&[x0, y0, x1, y1]| windows.iter().any(|(b, window)| {
        // An unbounded box is compared within the bounds of the window.
        let (lo, hi) = ([x0.max(b[0] + dx), y0.max(b[1] + dy)], [x1.min(b[2] + dx), y1.min(b[3] + dy)]);
        lo[0] <= hi[0] && lo[1] <= hi[1] && geo::Rect::new(lo, hi).intersects(window)
    })).count())
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::explode::region::fixture::{body, rect, Curve};
    use acadrust::entities::{Insert, LwPolyline, LwVertex, Region};
    use acadrust::tables::BlockRecord;
    use acadrust::types::{Vector2, Vector3};

    fn scene(doc: &CadDocument) -> NormalizedScene {
        build_normalized_scene_with_opts(doc, None, "Model", false, &[]).unwrap()
    }

    fn add_square(doc: &mut CadDocument, x0: f64, y0: f64, size: f64) {
        let mut square = LwPolyline::new();
        square.is_closed = true;
        square.vertices = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]
            .map(|[x, y]| LwVertex::new(Vector2::new(x0 + size * x, y0 + size * y)))
            .to_vec();
        doc.add_entity(EntityType::LwPolyline(square)).unwrap();
    }

    fn add_block(doc: &mut CadDocument, name: &str, mut child: EntityType) {
        let mut block = BlockRecord::new(name);
        block.handle = doc.allocate_handle();
        child.common_mut().owner_handle = block.handle;
        doc.block_records.add(block).unwrap();
        doc.add_entity(child).unwrap();
    }

    fn undecodable_region() -> EntityType {
        let mut sides = rect(0.0, 0.0, 4.0, 4.0);
        sides[1].curve = Curve::Unknown;
        EntityType::Region(Region::from_sat(&body(&[vec![sides]]).to_sat_string()))
    }

    fn on_layer(doc: &mut CadDocument, mut ent: EntityType, name: &str, plottable: bool) -> Handle {
        let mut layer = acadrust::tables::Layer::new(name);
        layer.handle = doc.allocate_handle();
        layer.is_plottable = plottable;
        let handle = layer.handle;
        doc.layers.add(layer).unwrap();
        ent.common_mut().layer = name.into();
        doc.add_entity(ent).unwrap();
        handle
    }

    /// A 1:2 viewport on x = `left` .. `left + width`.
    fn add_viewport(doc: &mut CadDocument, left: f64, width: f64, frozen: Option<Handle>) {
        let mut vp = acadrust::entities::Viewport::new();
        (vp.id, vp.width, vp.height, vp.view_height) = (2, width / 2.0, 20.0, 40.0);
        vp.center = Vector3::new(50.0 + width / 4.0, 50.0, 0.0);
        vp.view_center = Vector3::new(left + width / 2.0, 5.0, 0.0);
        vp.frozen_layers.extend(frozen);
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1").unwrap();
    }

    fn layout_measure(doc: &CadDocument) -> PaperSpaceMeasureBreakdown {
        let paper = build_normalized_scene_with_opts(doc, None, "Layout1", false, &[]).unwrap();
        let opts = PaperSpaceMeasureOpts {
            layers_filter: &[], bbox_filter: None, include_nonplot_layers: false,
            include_occluded: false, unit_arg: None, scale_arg: None, gap_tol: None,
        };
        paperspace_measure_with_opts(doc, "Layout1", &paper, &opts).unwrap().0
    }

    #[test]
    fn omitted_region_withholds_area_totals_and_names_the_reason() {
        let mut doc = CadDocument::new();
        add_square(&mut doc, 0.0, 0.0, 20.0);
        let exact = scene(&doc);
        let sum = compute_closed_loops_with_all_opts(&exact, &[], None, None, false, false);
        assert_eq!((sum.total_net_area, sum.area_certainty), (Some(400.0), AreaCertainty::Exact));
        assert!(exact.degraded_reasons().is_empty());

        // One region without ACIS data, and one that cannot be decoded inserted three times.
        doc.add_entity(EntityType::Region(Region::new())).unwrap();
        add_block(&mut doc, "PART", undecodable_region());
        for x in [100.0, 200.0, 300.0] {
            doc.add_entity(EntityType::Insert(Insert::new("PART", Vector3::new(x, 0.0, 0.0)))).unwrap();
        }
        let reason = "acis_region_geometry_omitted(4)".to_string();
        let omitted = scene(&doc);
        assert!(omitted.degraded_reasons().contains(&reason), "{:?}", omitted.degraded_reasons());
        // Requests without areas only learn that one entity has no outline.
        let other = ["acis_projection_incomplete(1)"];
        assert_eq!(omitted.quantity_degradations(), other);
        assert_eq!(omitted.placement_reasons(), other);
        // The three placed ones are outside the box; the one without geometry could be anywhere.
        for (bbox, count) in [(None, 4), (Some([-1.0, -1.0, 21.0, 21.0]), 1)] {
            let sum = compute_closed_loops_with_all_opts(&omitted, &[], bbox, None, false, false);
            assert_eq!(sum.total_net_area, None);
            assert_eq!(sum.total_gross_area_lower_bound, Some(400.0));
            assert_eq!(sum.area_certainty, AreaCertainty::Partial);
            assert_eq!(sum.degraded_reasons[0], format!("acis_region_geometry_omitted({count})"));
        }
    }

    /// Net area and reasons of a drawing with a 20 x 20 square far from its omitted region.
    fn selected(
        doc: &CadDocument, layers: &[&str], bbox: Option<[f64; 4]>, hidden: bool,
    ) -> (Option<f64>, Vec<String>) {
        let layers: Vec<String> = layers.iter().map(|&l| l.into()).collect();
        let scene = scene(doc);
        let sum = compute_closed_loops_with_all_opts(&scene, &layers, bbox, None, hidden, hidden);
        assert_eq!(sum.degraded_reasons.is_empty(), sum.area_certainty == AreaCertainty::Exact);
        (sum.total_net_area, sum.degraded_reasons.clone())
    }

    #[test]
    fn only_omitted_regions_in_the_selection_withhold_totals() {
        let exact = (Some(400.0), Vec::new());
        let withheld = (None, vec!["acis_region_geometry_omitted(1)".to_string()]);
        let base = || {
            let mut doc = CadDocument::new();
            add_square(&mut doc, 100.0, 0.0, 20.0);
            doc
        };
        let mut doc = base();
        on_layer(&mut doc, undecodable_region(), "PART", true);
        for (layers, bbox, expected) in [
            (&[][..], None, &withheld),
            (&["0"], None, &exact),
            (&["0", "PART"], None, &withheld),
            (&[], Some([99.0, -1.0, 121.0, 21.0]), &exact),
            (&[], Some([3.0, -1.0, 121.0, 21.0]), &withheld),
        ] {
            assert_eq!(&selected(&doc, layers, bbox, false), expected, "{layers:?} {bbox:?}");
        }
        // A box selects boundaries inside it, which this one is not.
        assert_eq!(selected(&doc, &[], Some([1.0, 1.0, 2.0, 2.0]), false), (Some(0.0), Vec::new()));

        let mut doc = base();
        on_layer(&mut doc, undecodable_region(), "PART", false);
        assert_eq!(selected(&doc, &[], None, false), exact);
        assert_eq!(selected(&doc, &[], None, true), withheld);

        let mut doc = base();
        doc.add_entity(undecodable_region()).unwrap();
        let cover = [[-5.0, -5.0], [9.0, -5.0], [9.0, 9.0], [-5.0, 9.0]].map(|[x, y]| Vector2::new(x, y));
        doc.add_entity(EntityType::Wipeout(acadrust::entities::Wipeout::polygonal(&cover, 0.0))).unwrap();
        assert_eq!(selected(&doc, &[], None, false), exact);
        assert_eq!(selected(&doc, &[], None, true), withheld);

        for (corner, expected) in [(-0.5, &exact), (2.0, &withheld)] {
            let mut doc = base();
            add_block(&mut doc, "PART", undecodable_region());
            let part = Insert::new("PART", Vector3::new(0.0, 0.0, 0.0));
            let handle = doc.add_entity(EntityType::Insert(part)).unwrap();
            let window = vec![Vector2::new(-1.0, -1.0), Vector2::new(corner, 20.0)];
            super::super::tests::add_xclip_to_insert(&mut doc, handle, window, false);
            assert_eq!(&selected(&doc, &[], None, false), expected, "clip corner {corner}");
        }
    }

    #[test]
    fn viewports_withhold_only_the_regions_they_show() {
        let reason = "acis_region_geometry_omitted(1)".to_string();
        // The window shows a square and, 100 before it, the region.
        let shown = |mut region: EntityType, left: f64, offset: f64, freeze: bool| {
            region.translate(Vector3::new(offset, 0.0, 0.0));
            let mut doc = CadDocument::new();
            add_square(&mut doc, left + 100.0, 0.0, 20.0);
            let layer = on_layer(&mut doc, region, "PART", true);
            add_viewport(&mut doc, left, 130.0, freeze.then_some(layer));
            let sheet = layout_measure(&doc);
            assert_eq!(sheet.model_visible_union.total_net_area, sheet.viewports[0].model.total_net_area);
            (sheet.viewports[0].model.total_net_area, sheet.viewports[0].degraded_reasons.clone())
        };
        let (exact, withheld) = ((Some(400.0), Vec::new()), (None, vec![reason]));
        for left in [0.0, 1000.0] {
            assert_eq!(shown(undecodable_region(), left, left, false), withheld);
            assert_eq!(shown(undecodable_region(), left, left, true), exact);
            assert_eq!(shown(undecodable_region(), left, left + 500.0, false), exact);
            // Without any geometry the region could be in the window.
            assert_eq!(shown(EntityType::Region(Region::new()), left, 0.0, false), withheld);
        }
    }

    #[test]
    fn face_partition_refuses_a_scene_with_an_omitted_region() {
        use acadrust::entities::Line;
        let mut doc = CadDocument::new();
        for (x0, y0, x1, y1) in [(0.0, 0.0, 9.0, 0.0), (9.0, 0.0, 4.0, 7.0), (4.0, 7.0, 0.0, 0.0)] {
            doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0))).unwrap();
        }
        assert_eq!(mixed_faces::compare(&scene(&doc)).err(), None);
        doc.add_entity(EntityType::Region(Region::new())).unwrap();
        assert_eq!(mixed_faces::compare(&scene(&doc)).unwrap_err(), "partition_inputs");
    }
}
