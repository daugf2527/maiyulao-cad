//! AC1009 (R12) DWG stores no handles for block records, text styles or layouts. acadrust
//! synthesizes them on every read from the file's handle seed, so they move whenever an edit
//! consumes a handle. Entities keep their stored handles.
use super::fidelity::collect_known_handles;
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, DxfVersion, Handle};
use std::collections::{HashMap, HashSet};

type Remap = HashMap<Handle, Handle>;

/// Give synthesized records in `actual` the handles they have in `expected`, matched by name, so
/// that every readback check can keep comparing handles exactly. An entity that moved to another
/// block still ends up with a different owner. Ambiguous names or handle collisions leave the
/// readback untouched, which the checks then refuse as before.
pub(super) fn restore_synthesized_handles(expected: &CadDocument, actual: &mut CadDocument) {
    if expected.version != DxfVersion::AC1009 || actual.version != DxfVersion::AC1009 {
        return;
    }
    let mut remap = Remap::new();
    pair_by_name(block_names(expected), block_names(actual), &mut remap);
    pair_by_name(style_names(expected), style_names(actual), &mut remap);
    pair_by_name(layout_names(expected), layout_names(actual), &mut remap);
    let restored: HashSet<Handle> = remap.values().copied().collect();
    let collides = collect_known_handles(actual)
        .iter()
        .any(|h| !remap.contains_key(h) && restored.contains(h));
    if !collides {
        apply(actual, &remap);
    }
}

fn block_names(doc: &CadDocument) -> impl Iterator<Item = (&str, Handle)> {
    doc.block_records.iter().map(|b| (b.name.as_str(), b.handle))
}

fn style_names(doc: &CadDocument) -> impl Iterator<Item = (&str, Handle)> {
    doc.text_styles.iter().map(|s| (s.name.as_str(), s.handle))
}

fn layout_names(doc: &CadDocument) -> impl Iterator<Item = (&str, Handle)> {
    doc.objects.values().filter_map(|o| match o {
        ObjectType::Layout(l) => Some((l.name.as_str(), l.handle)),
        _ => None,
    })
}

/// Pair records whose name occurs exactly once on both sides.
fn pair_by_name<'a>(
    expected: impl Iterator<Item = (&'a str, Handle)>,
    actual: impl Iterator<Item = (&'a str, Handle)>,
    remap: &mut Remap,
) {
    let expected = unique_names(expected);
    for (name, from) in unique_names(actual) {
        if let (Some(from), Some(Some(to))) = (from, expected.get(&name)) {
            remap.insert(from, *to);
        }
    }
}

fn unique_names<'a>(
    records: impl Iterator<Item = (&'a str, Handle)>,
) -> HashMap<String, Option<Handle>> {
    let mut names = HashMap::new();
    for (name, handle) in records {
        names
            .entry(name.to_uppercase())
            .and_modify(|h| *h = None)
            .or_insert(Some(handle));
    }
    names
}

fn apply(doc: &mut CadDocument, remap: &Remap) {
    let restore = |h: &mut Handle| {
        if let Some(to) = remap.get(h) {
            *h = *to;
        }
    };
    for block in doc.block_records.iter_mut() {
        restore(&mut block.handle);
        restore(&mut block.layout);
    }
    for style in doc.text_styles.iter_mut() {
        restore(&mut style.handle);
    }
    for entity in doc.entities_mut() {
        restore(&mut entity.common_mut().owner_handle);
    }
    for (mut key, mut object) in std::mem::take(&mut doc.objects) {
        match &mut object {
            ObjectType::Layout(layout) => {
                restore(&mut layout.handle);
                restore(&mut layout.block_record);
            }
            ObjectType::MultiLeaderStyle(style) => {
                if let Some(text_style) = &mut style.text_style_handle {
                    restore(text_style);
                }
            }
            ObjectType::Dictionary(dict) => {
                for (_, target) in &mut dict.entries {
                    restore(target);
                }
            }
            _ => {}
        }
        restore(&mut key);
        doc.objects.insert(key, object);
    }
    restore(&mut doc.header.model_space_block_handle);
    restore(&mut doc.header.paper_space_block_handle);
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::{tables::BlockRecord, DwgWriter, EntityType, Line};

    fn add_block(doc: &mut CadDocument, name: &str) -> Handle {
        let mut block = BlockRecord::new(name);
        block.handle = doc.allocate_handle();
        let handle = block.handle;
        doc.block_records.add(block).unwrap();
        handle
    }

    fn add_line(doc: &mut CadDocument, owner: Handle) -> Handle {
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 9.0, 0.0, 0.0);
        line.common.owner_handle = owner;
        doc.add_entity(EntityType::Line(line)).unwrap()
    }

    /// AC1009 document with two blocks and its own readback, whose block records are renumbered.
    fn renumbered() -> (CadDocument, CadDocument, [Handle; 2]) {
        let mut doc = CadDocument::with_version(DxfVersion::AC1009);
        let door = add_block(&mut doc, "DOOR");
        let window = add_block(&mut doc, "WINDOW");
        let line = add_line(&mut doc, door);
        add_line(&mut doc, window);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r12.dwg");
        DwgWriter::write_to_file(&path, &doc).unwrap();
        let (read, _) = crate::load_cad_doc(&path).unwrap();
        assert_ne!(read.block_records.get("DOOR").unwrap().handle, door);
        (doc, read, [door, line])
    }

    #[test]
    fn restores_owner_but_keeps_a_real_owner_change() {
        let (doc, mut read, [door, line]) = renumbered();
        let mut moved = read.clone();
        let other = moved.block_records.get("WINDOW").unwrap().handle;
        moved.get_entity_mut(line).unwrap().common_mut().owner_handle = other;

        restore_synthesized_handles(&doc, &mut read);
        assert_eq!(read.get_entity(line).unwrap().common().owner_handle, door);

        restore_synthesized_handles(&doc, &mut moved);
        assert_ne!(moved.get_entity(line).unwrap().common().owner_handle, door);
    }

    #[test]
    fn colliding_or_ambiguous_records_stay_renumbered() {
        let (doc, read, [door, line]) = renumbered();

        // An unrelated record already uses the handle DOOR would get back.
        let mut collided = read.clone();
        collided.layers.iter_mut().next().unwrap().handle = door;
        restore_synthesized_handles(&doc, &mut collided);
        assert_ne!(collided.get_entity(line).unwrap().common().owner_handle, door);

        let mut duplicated = read;
        let mut twin = BlockRecord::new("door");
        twin.handle = duplicated.allocate_handle();
        duplicated.block_records.add_allow_duplicate(twin);
        restore_synthesized_handles(&doc, &mut duplicated);
        assert_ne!(duplicated.get_entity(line).unwrap().common().owner_handle, door);
    }
}
