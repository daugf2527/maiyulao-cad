//! AC1009 stores table indices. The importer assigns table and layout
//! handles from HANDSEED, which advances when a stored entity is added.
//! Never translate a stored entity handle.
use acadrust::{objects::ObjectType, CadDocument, DxfVersion, Handle};
use std::collections::HashMap;

pub(crate) fn native(a: &CadDocument, b: &CadDocument) -> bool {
    [a, b]
        .iter()
        .all(|d| d.version == DxfVersion::AC1009 && d.dwg_source_version == Some(d.version))
}

#[derive(Default)]
pub(crate) struct Identities {
    blocks: HashMap<Handle, Handle>,
    layouts: HashMap<Handle, Handle>,
}

impl Identities {
    pub(crate) fn new(a: &CadDocument, b: &CadDocument) -> Self {
        let mut ids = Self::default();
        if !native(a, b) {
            return ids;
        }
        for block in a.block_records.iter() {
            if let Some(saved) = b
                .block_records
                .get(&block.name)
                .filter(|s| s.name == block.name)
            {
                ids.blocks.insert(block.handle, saved.handle);
            }
        }
        for (key, obj) in &a.objects {
            if let ObjectType::Layout(layout) = obj {
                let mut matches = b.objects.iter().filter_map(|(id, o)| match o {
                    ObjectType::Layout(out)
                        if out.name == layout.name
                            && out.owner == layout.owner
                            && ids.block(layout.block_record) == out.block_record =>
                    {
                        Some(*id)
                    }
                    _ => None,
                });
                if let Some(id) = matches.next().filter(|_| matches.next().is_none()) {
                    ids.layouts.insert(*key, id);
                }
            }
        }
        ids
    }

    pub(crate) fn block(&self, h: Handle) -> Handle {
        self.blocks.get(&h).copied().unwrap_or(h)
    }

    pub(super) fn object(&self, h: Handle) -> Handle {
        self.layouts.get(&h).copied().unwrap_or(h)
    }

    pub(super) fn same_object(&self, a: &ObjectType, b: &ObjectType) -> bool {
        if let (ObjectType::Dictionary(x), ObjectType::Dictionary(y)) = (a, b) {
            if !self.layouts.is_empty() {
                return x.owner == y.owner
                    && x.hard_owner == y.hard_owner
                    && x.entries
                        .iter()
                        .all(|(key, h)| y.get(key) == Some(self.object(*h)));
            }
        }
        super::references::same_object(a, b)
    }
}

pub(super) fn same_style_reference(a: &CadDocument, b: &CadDocument, h: Handle) -> bool {
    let (left, right) = (a.objects.get(&h), b.objects.get(&h));
    if native(a, b) {
        if let (Some(ObjectType::MultiLeaderStyle(x)), Some(ObjectType::MultiLeaderStyle(y))) =
            (left, right)
        {
            let mut expected = x.clone();
            if let Some(id) = x.text_style_handle {
                let Some((_, saved)) = a
                    .text_styles
                    .iter()
                    .zip(b.text_styles.iter())
                    .find(|(old, new)| old.handle == id && old.name == new.name)
                else {
                    return false;
                };
                expected.text_style_handle = Some(saved.handle);
            }
            return &expected == y;
        }
    }
    super::dwg::same_style(left, right, b.version)
        || super::dwg::materialized_table_style(a, b, h)
}
