//! R13/R14 DWG viewport IDs for the layouts other than the active paper space (#1837).
use acadrust::objects::ObjectType;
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
/// (the layout's viewport list, else its viewport link), then entity order.
/// A layout whose viewports have no VX record keeps the IDs it read.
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
        let overall = doc
            .objects
            .values()
            .find_map(|object| match object {
                ObjectType::Layout(layout) if layout.block_record == block => layout
                    .viewports
                    .first()
                    .copied()
                    .into_iter()
                    .chain(std::iter::once(layout.viewport))
                    .find(|handle| viewports.contains(handle)),
                _ => None,
            })
            .or_else(|| viewports.first().copied());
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

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::Viewport;
    use acadrust::objects::Layout;
    use acadrust::tables::{BlockRecord, VxTableRecord};

    fn viewport(doc: &mut CadDocument, owner: Handle, id: i16) -> Handle {
        let mut vp = Viewport::new();
        vp.common.owner_handle = owner;
        vp.id = id;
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

    /// The R14 writeback shape: the active paper space holds VX 1 and 2, the
    /// other layout's viewports took VX 3 and 4; its overall viewport is the
    /// layout link even though it comes second in entity order.
    fn r14_writeback_doc(version: DxfVersion) -> (CadDocument, [Handle; 4]) {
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
        let active_overall = viewport(&mut doc, active, 1);
        let active_model = viewport(&mut doc, active, 2);
        let model = viewport(&mut doc, other, 4);
        let overall = viewport(&mut doc, other, 3);
        let mut layout = Layout::new("Layout9");
        layout.handle = doc.allocate_handle();
        layout.block_record = other;
        layout.viewport = overall;
        doc.objects.insert(layout.handle, ObjectType::Layout(Box::new(layout)));
        for (name, handle) in [("1", active_overall), ("", active_model), ("", model), ("", overall)] {
            vx(&mut doc, name, handle);
        }
        (doc, [active_overall, active_model, overall, model])
    }

    #[test]
    fn inactive_layout_viewports_with_vx_records_are_numbered_per_layout() {
        let (mut doc, [active_overall, active_model, overall, model]) =
            r14_writeback_doc(DxfVersion::AC1014);
        restore_inactive_layout_viewport_ids(&mut doc);
        assert_eq!(id(&doc, active_overall), 1);
        assert_eq!(id(&doc, active_model), 2);
        assert_eq!(id(&doc, overall), 1, "the layout link names the overall viewport");
        assert_eq!(id(&doc, model), 2);
    }

    #[test]
    fn later_versions_and_layouts_without_vx_records_keep_their_ids() {
        let (mut doc, [_, _, overall, model]) = r14_writeback_doc(DxfVersion::AC1015);
        restore_inactive_layout_viewport_ids(&mut doc);
        assert_eq!((id(&doc, overall), id(&doc, model)), (3, 4));

        let (mut doc, [_, _, overall, model]) = r14_writeback_doc(DxfVersion::AC1014);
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
