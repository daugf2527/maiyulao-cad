//! R13/R14 DWG viewport IDs for the layouts other than the active paper space (#1837).
use acadrust::entities::Viewport;
use acadrust::objects::{Layout, ObjectType};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};

/// An R13/R14 DWG keeps no VIEWPORT ID. acadrust gives a viewport with a VX
/// record the record's position in the VX table, and numbers the viewports of
/// a paper space per layout (1 for the overall viewport) only when they have
/// none. The VX table describes the active `*Paper_Space` alone; a DWG that
/// also carries VX records for the viewports of the other layouts — the R14
/// writer adds one for every VIEWPORT that lacks it — reads those viewports
/// back with the global VX order (3, 4, …), so a layout's overall viewport
/// passes for a model viewport and its paper is projected as model space.
///
/// Number such a layout's viewports again from 1: the overall viewport first
/// (see [`overall_viewport`]), then entity order. A layout whose viewports
/// have no VX record keeps the IDs it read.
///
/// Compatibility layer for files already written. The root cause is upstream
/// in acadrust: `dwg_writer.rs` `prepare_legacy_document` gives every VIEWPORT
/// a VX record instead of the active `*Paper_Space` ones alone, and the DWG
/// builder's `legacy_viewports` applies the VX order to every paper space
/// instead of the active one. The numbering follows acadrust's
/// `number_paper_space_viewports` so both agree on which viewport is 1; its
/// `never_activated` branch is R2004+ only and does not apply to AC1012/AC1014.
/// Keep the two in step until the fix lands upstream and this layer can go.
pub(super) fn restore_inactive_layout_viewport_ids(doc: &mut CadDocument) {
    if !matches!(doc.version, DxfVersion::AC1012 | DxfVersion::AC1014) || doc.vx_table.is_empty() {
        return;
    }
    let blocks: Vec<(Handle, Vec<Handle>)> = doc
        .block_records
        .iter()
        .filter(|block| block.is_paper_space() && !block.name.eq_ignore_ascii_case("*Paper_Space"))
        .map(|block| (block.handle, block.entity_handles.clone()))
        .collect();
    for (block, handles) in blocks {
        let viewports: Vec<Handle> = handles
            .into_iter()
            .filter(|handle| matches!(doc.get_entity(*handle), Some(EntityType::Viewport(_))))
            .collect();
        if !viewports
            .iter()
            .any(|handle| doc.vx_table.iter().any(|record| record.viewport == *handle))
        {
            continue;
        }
        let overall = overall_viewport(doc, block, &viewports);
        let order = overall
            .into_iter()
            .chain(viewports.iter().copied().filter(|handle| Some(*handle) != overall));
        for (index, handle) in order.enumerate() {
            let id = i16::try_from(index.saturating_add(1)).unwrap_or(i16::MAX);
            if let Some(EntityType::Viewport(viewport)) = doc.get_entity_mut(handle) {
                viewport.id = id;
            }
        }
    }
}

/// The overall viewport of the paper space `block` among its `viewports`.
///
/// Before R2004 acadrust reads no viewport list for a layout, so its link is
/// all there is, and the link names the LAST ACTIVE viewport: a model viewport
/// when the layout was saved with one entered (MSPACE). The overall viewport
/// shows the whole sheet, so the link stands only when it covers the layout's
/// paper limits or when no viewport of the layout does (a layout without
/// limits, or a sheet saved zoomed in). Otherwise the viewport that covers the
/// paper and comes first in VX order — the ID it read — is the overall one.
fn overall_viewport(doc: &CadDocument, block: Handle, viewports: &[Handle]) -> Option<Handle> {
    let layout = doc.objects.values().find_map(|object| match object {
        ObjectType::Layout(layout) if layout.block_record == block => Some(&**layout),
        _ => None,
    });
    let limits = layout.and_then(paper_limits);
    let geometry = |handle: &Handle| match doc.get_entity(*handle) {
        Some(EntityType::Viewport(viewport)) => Some(&**viewport),
        _ => None,
    };
    let covers = |handle: &Handle| -> bool {
        limits.is_some_and(|limits| geometry(handle).is_some_and(|vp| covers_paper(vp, limits)))
    };
    let linked = layout.and_then(|layout| {
        layout
            .viewports
            .first()
            .copied()
            .into_iter()
            .chain(std::iter::once(layout.viewport))
            .find(|handle| viewports.contains(handle))
    });
    let vx_first = |only_covering: bool| {
        viewports
            .iter()
            .filter(|handle| !only_covering || covers(*handle))
            .min_by_key(|handle| {
                let has_vx = doc.vx_table.iter().any(|record| record.viewport == **handle);
                // Entity order breaks ties and ranks viewports without a VX record last.
                (!has_vx, if has_vx { geometry(*handle).map_or(i16::MAX, |vp| vp.id) } else { 0 })
            })
            .copied()
    };
    match (linked, vx_first(true)) {
        (Some(link), Some(_)) if covers(&link) => Some(link),
        (_, Some(covering)) => Some(covering),
        (Some(link), None) => Some(link),
        (None, None) => vx_first(false),
    }
}

/// The layout's paper limits as `[min_x, min_y, max_x, max_y]`, when it has any.
fn paper_limits(layout: &Layout) -> Option<[f64; 4]> {
    let [x0, y0, x1, y1] =
        [layout.min_limits.0, layout.min_limits.1, layout.max_limits.0, layout.max_limits.1];
    ([x0, y0, x1, y1].iter().all(|v| v.is_finite()) && x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

/// Whether `viewport`'s paper rectangle contains the paper `limits`, up to the
/// rounding of the coordinates (a relative 1e-9 of the sheet's size).
fn covers_paper(viewport: &Viewport, [x0, y0, x1, y1]: [f64; 4]) -> bool {
    let (half_w, half_h) = (viewport.width.abs() / 2.0, viewport.height.abs() / 2.0);
    let (cx, cy) = (viewport.center.x, viewport.center.y);
    let eps = 1e-9 * (x1 - x0).max(y1 - y0).max(cx.abs()).max(cy.abs());
    [cx, cy, half_w, half_h].iter().all(|v| v.is_finite())
        && cx - half_w <= x0 + eps
        && cy - half_h <= y0 + eps
        && cx + half_w >= x1 - eps
        && cy + half_h >= y1 - eps
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::tables::{BlockRecord, VxTableRecord};

    /// A viewport on the sheet `owner`: `rect` is its paper rectangle `[center_x, center_y, width, height]`.
    fn viewport(doc: &mut CadDocument, owner: Handle, id: i16, rect: [f64; 4]) -> Handle {
        let mut vp = Viewport::new();
        vp.common.owner_handle = owner;
        vp.id = id;
        vp.center.x = rect[0];
        vp.center.y = rect[1];
        vp.width = rect[2];
        vp.height = rect[3];
        doc.add_entity(EntityType::Viewport(Box::new(vp))).expect("viewport")
    }

    fn vx(doc: &mut CadDocument, name: &str, viewport: Handle) {
        let mut record = VxTableRecord::new(name);
        record.handle = doc.allocate_handle();
        record.viewport = viewport;
        doc.vx_table.add_allow_duplicate(record);
    }

    fn id(doc: &CadDocument, handle: Handle) -> i16 {
        match doc.get_entity(handle) {
            Some(EntityType::Viewport(vp)) => vp.id,
            _ => panic!("no viewport"),
        }
    }

    fn layout_mut(doc: &mut CadDocument, block: Handle) -> &mut Layout {
        doc.objects
            .values_mut()
            .find_map(|object| match object {
                ObjectType::Layout(layout) if layout.block_record == block => Some(&mut **layout),
                _ => None,
            })
            .expect("layout")
    }

    /// Sheet limits (0,0)-(10,8); the overall viewport shows (-1,-0.5)-(11,8.5), the model viewport
    /// sits on the sheet at (2,2)-(8,6).
    const OVERALL: [f64; 4] = [5.0, 4.0, 12.0, 9.0];
    const MODEL: [f64; 4] = [5.0, 4.0, 6.0, 4.0];

    /// The R14 writeback shape: the active paper space holds VX 1 and 2, the
    /// other layout's viewports took VX 3 and 4; its overall viewport is the
    /// layout link even though it comes second in entity order.
    fn r14_writeback_doc(version: DxfVersion) -> (CadDocument, Handle, [Handle; 4]) {
        let mut doc = CadDocument::with_version(version);
        let active = doc
            .block_records
            .iter()
            .find(|block| block.name.eq_ignore_ascii_case("*Paper_Space"))
            .map(|block| block.handle)
            .expect("active paper space");
        let mut record = BlockRecord::new("*Paper_Space0");
        let other = doc.allocate_handle();
        record.handle = other;
        doc.block_records.add(record).expect("paper space block");
        let active_overall = viewport(&mut doc, active, 1, OVERALL);
        let active_model = viewport(&mut doc, active, 2, MODEL);
        let model = viewport(&mut doc, other, 4, MODEL);
        let overall = viewport(&mut doc, other, 3, OVERALL);
        let mut layout = Layout::new("Layout9");
        layout.handle = doc.allocate_handle();
        layout.block_record = other;
        layout.viewport = overall;
        layout.min_limits = (0.0, 0.0);
        layout.max_limits = (10.0, 8.0);
        doc.objects.insert(layout.handle, ObjectType::Layout(Box::new(layout)));
        for (name, handle) in [("1", active_overall), ("", active_model), ("", model), ("", overall)] {
            vx(&mut doc, name, handle);
        }
        (doc, other, [active_overall, active_model, overall, model])
    }

    #[test]
    fn inactive_layout_viewports_with_vx_records_are_numbered_per_layout() {
        // AC1012 (R13) reads VIEWPORT IDs from the VX table the same way as AC1014 (R14).
        for version in [DxfVersion::AC1012, DxfVersion::AC1014] {
            let (mut doc, _, [active_overall, active_model, overall, model]) = r14_writeback_doc(version);
            restore_inactive_layout_viewport_ids(&mut doc);
            assert_eq!(id(&doc, active_overall), 1, "{version:?}");
            assert_eq!(id(&doc, active_model), 2, "{version:?}");
            assert_eq!(id(&doc, overall), 1, "{version:?}: the layout link names the overall viewport");
            assert_eq!(id(&doc, model), 2, "{version:?}");
        }
    }

    /// A layout saved with its model viewport entered links that viewport: the one that covers
    /// the sheet is the overall viewport, even when it comes later in VX and entity order.
    #[test]
    fn a_link_to_a_model_viewport_yields_to_the_viewport_covering_the_paper() {
        for version in [DxfVersion::AC1012, DxfVersion::AC1014] {
            let (mut doc, other, [_, _, overall, model]) = r14_writeback_doc(version);
            layout_mut(&mut doc, other).viewport = model;
            restore_inactive_layout_viewport_ids(&mut doc);
            assert_eq!((id(&doc, overall), id(&doc, model)), (1, 2), "{version:?}");
        }
    }

    /// With nothing to check the link against it stands: a layout without limits, or a sheet
    /// saved zoomed in so that no viewport covers the paper.
    #[test]
    fn the_link_stands_when_no_viewport_covers_the_paper() {
        let (mut doc, other, [_, _, overall, model]) = r14_writeback_doc(DxfVersion::AC1014);
        layout_mut(&mut doc, other).max_limits = (0.0, 0.0);
        restore_inactive_layout_viewport_ids(&mut doc);
        assert_eq!((id(&doc, overall), id(&doc, model)), (1, 2));

        let (mut doc, other, [_, _, overall, model]) = r14_writeback_doc(DxfVersion::AC1014);
        layout_mut(&mut doc, other).max_limits = (40.0, 30.0);
        restore_inactive_layout_viewport_ids(&mut doc);
        assert_eq!((id(&doc, overall), id(&doc, model)), (1, 2));
    }

    /// No link at all: the first viewport in VX order that covers the paper.
    #[test]
    fn without_a_link_the_covering_viewport_first_in_vx_order_is_the_overall_one() {
        let (mut doc, other, [_, _, overall, model]) = r14_writeback_doc(DxfVersion::AC1014);
        layout_mut(&mut doc, other).viewport = Handle::NULL;
        restore_inactive_layout_viewport_ids(&mut doc);
        assert_eq!((id(&doc, overall), id(&doc, model)), (1, 2));
    }

    #[test]
    fn later_versions_and_layouts_without_vx_records_keep_their_ids() {
        let (mut doc, _, [_, _, overall, model]) = r14_writeback_doc(DxfVersion::AC1015);
        restore_inactive_layout_viewport_ids(&mut doc);
        assert_eq!((id(&doc, overall), id(&doc, model)), (3, 4));

        let (mut doc, _, [_, _, overall, model]) = r14_writeback_doc(DxfVersion::AC1014);
        let inactive: Vec<Handle> = vec![overall, model];
        let kept: Vec<VxTableRecord> = doc
            .vx_table
            .iter()
            .filter(|record| !inactive.contains(&record.viewport))
            .cloned()
            .collect();
        doc.vx_table.clear();
        for record in kept {
            doc.vx_table.add_allow_duplicate(record);
        }
        restore_inactive_layout_viewport_ids(&mut doc);
        assert_eq!((id(&doc, overall), id(&doc, model)), (3, 4));
    }
}
