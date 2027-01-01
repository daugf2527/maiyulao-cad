//! Rebuild the observed placement hierarchy, without guessing shared templates
//! or undoing the transforms already applied to the PDF's visible geometry.
use super::{blockify::allocate_named_block, Recovery};
use acadrust::{entities::Insert, CadDocument, EntityType, Handle, Vector3};
use cad_kernel::origin::{saved, APP};
use std::collections::{BTreeMap, HashMap, HashSet};

type Leaf<'a> = (Handle, &'a [u128]);

fn movable(entity: &EntityType) -> bool {
    entity.common().reactors.is_empty()
        && match entity {
            EntityType::Line(_)
            | EntityType::LwPolyline(_)
            | EntityType::Circle(_)
            | EntityType::Arc(_)
            | EntityType::Ellipse(_)
            | EntityType::Spline(_)
            | EntityType::Solid(_)
            | EntityType::Text(_)
            | EntityType::MText(_) => true,
            EntityType::Hatch(h) => !h.is_associative,
            _ => false,
        }
}

fn complete_groups<'a>(
    doc: &CadDocument,
    paths: &'a HashMap<u128, Vec<u128>>,
) -> BTreeMap<u128, Vec<Leaf<'a>>> {
    let mut groups = BTreeMap::<_, Vec<Leaf<'_>>>::new();
    let mut seen = HashSet::new();
    let mut rejected = HashSet::new();
    for entity in doc.model_space_entities() {
        let Some(mark) = saved(entity.common()) else {
            continue;
        };
        let Some(path) = paths.get(&mark.instance) else {
            continue;
        };
        let Some(&root) = path.first() else { continue };
        if !movable(entity) {
            rejected.insert(root);
            continue;
        }
        seen.insert(mark.instance);
        // Different handles can carry the very same paint mark after clipping.
        groups
            .entry(root)
            .or_default()
            .push((entity.common().handle, path));
    }
    for (instance, path) in paths {
        if let Some(&root) = path.first() {
            if !seen.contains(instance) || path.len() > crate::MAX_BLOCK_DEPTH || path.contains(&0)
            {
                rejected.insert(root);
            }
        }
    }
    groups.retain(|root, _| !rejected.contains(root));
    groups
}

/// A parent record uniquely identifies its entire prefix. Two siblings may
/// reference the same source block but their placed IDs must remain distinct.
#[derive(Default)]
struct PlacementTree {
    blocks: HashMap<(Handle, u128), (Handle, String)>,
    inserts: Vec<Handle>,
    moves: Vec<(Handle, Handle)>,
}

/// The layer each staged INSERT goes on, keyed by its path prefix: the one layer
/// every leaf below that prefix is drawn on, the same common-layer rule
/// `blockify` applies to the INSERTs it infers. The placement record keeps no
/// INSERT layer, and a source block drawn on layer `"0"` paints its members on
/// the INSERT's layer, so the leaves carry it. A prefix whose leaves disagree
/// maps to `None` and its INSERT keeps the default layer `"0"`.
fn prefix_layers<'a>(
    doc: &CadDocument,
    leaves: &[Leaf<'a>],
) -> HashMap<&'a [u128], Option<String>> {
    let mut layers = HashMap::<&'a [u128], Option<String>>::new();
    for &(leaf, path) in leaves {
        let layer = doc.get_entity(leaf).map(|e| e.common().layer.as_str());
        for end in 1..=path.len() {
            layers
                .entry(&path[..end])
                .and_modify(|common| {
                    if common.as_deref() != layer {
                        *common = None;
                    }
                })
                .or_insert_with(|| layer.map(str::to_owned));
        }
    }
    layers
}

impl PlacementTree {
    fn stage(&mut self, doc: &mut CadDocument, leaves: &[Leaf<'_>]) -> Option<Handle> {
        let layers = prefix_layers(doc, leaves);
        for &(leaf, path) in leaves {
            let mut parent = doc.header.model_space_block_handle;
            for (depth, &id) in path.iter().enumerate() {
                let key = (parent, id);
                if let std::collections::hash_map::Entry::Vacant(slot) = self.blocks.entry(key) {
                    let name = (doc.block_records.len()..)
                        .map(|n| format!("PDF_PLACED_{n}"))
                        .find(|n| !doc.block_records.contains(n))?;
                    let block = allocate_named_block(doc, &name)?;
                    let mut insert = Insert::new(&name, Vector3::ZERO);
                    insert.common.owner_handle = parent;
                    if let Some(Some(layer)) = layers.get(&path[..=depth]) {
                        insert.common.layer = layer.clone();
                    }
                    slot.insert((block, name));
                    self.inserts.push(
                        doc.add_entity(crate::expander::insert_entity(insert))
                            .ok()?,
                    );
                }
                let (block, name) = self.blocks.get(&key)?;
                parent = *block;
                if depth + 1 == path.len() {
                    doc.block_records.get_mut(name)?.entity_handles.push(leaf);
                }
            }
            self.moves.push((leaf, parent));
        }
        self.inserts.first().copied()
    }

    fn discard(self, doc: &mut CadDocument) {
        doc.remove_entities(self.inserts);
        for (_, name) in self.blocks.into_values() {
            doc.block_records.remove(&name);
        }
    }
}

pub(super) fn restore(
    doc: &mut CadDocument,
    paths: &HashMap<u128, Vec<u128>>,
    recovery: &mut Recovery,
) -> (usize, usize) {
    if paths.is_empty() || !doc.app_ids.contains(APP) {
        return (0, 0);
    }
    let mut replacements = HashMap::new();
    let (mut definitions, mut roots) = (0, 0);
    for leaves in complete_groups(doc, paths).into_values() {
        let mut tree = PlacementTree::default();
        let Some(top) = tree.stage(doc, &leaves) else {
            tree.discard(doc);
            crate::cad_trace!("cad_recover.placement_rejected", "fragments" => leaves.len());
            continue;
        };
        recovery.derive(doc, top, leaves.iter().map(|&(h, _)| h));
        // Transfer the existing entities, preserving their handles and XData.
        // Until staging succeeded no original owner or membership was changed.
        let mut replacement = Some(top);
        for (leaf, owner) in tree.moves {
            if let Some(entity) = doc.get_entity_mut(leaf) {
                entity.common_mut().owner_handle = owner;
                entity.common_mut().entity_mode = None;
                replacements.insert(leaf, replacement.take());
            }
        }
        replacements.insert(top, None);
        definitions += tree.blocks.len();
        roots += 1;
    }
    // Keep the root at its first painted fragment, remove the appended INSERT
    // and the remaining former members in one pass through model space.
    if let Some(model) = doc.block_records.get_mut("*Model_Space") {
        model
            .entity_handles
            .retain_mut(|h| match replacements.get(h) {
                Some(Some(top)) => {
                    *h = *top;
                    true
                }
                Some(None) => false,
                None => true,
            });
    }
    (definitions, roots)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drawing::lineage::{self, Index};
    use acadrust::{entities::Line, DwgReader, DwgWriter, DxfVersion};
    use cad_kernel::origin::{attach, register, PaintOrigin};

    fn add(doc: &mut CadDocument, instance: u128) -> Handle {
        let mut line = Line::from_coords(17., 2., 0., 19., 4., 0.);
        attach(
            &mut line.common,
            PaintOrigin {
                instance,
                kind: "LINE",
                part: 0,
            },
        );
        doc.add_entity(EntityType::Line(line)).unwrap()
    }

    fn members<'a>(doc: &'a CadDocument, e: &EntityType) -> Vec<&'a EntityType> {
        let insert = cad_kernel::as_insert(e).unwrap();
        assert_eq!(insert.insert_point, Vector3::ZERO);
        assert_eq!(
            (
                insert.x_scale(),
                insert.y_scale(),
                insert.z_scale(),
                insert.rotation
            ),
            (1., 1., 1., 0.)
        );
        let owner = doc.block_records.get(&insert.block_name).unwrap().handle;
        let children: Vec<_> = doc.entities_in_block(&insert.block_name).collect();
        assert!(children.iter().all(|e| e.common().owner_handle == owner));
        children
    }

    #[test]
    fn nested_placements_preserve_paint_and_all_parents_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        for version in [DxfVersion::AC1021, DxfVersion::AC1032] {
            let mut doc = CadDocument::with_version(version);
            register(&mut doc).unwrap();
            let direct = add(&mut doc, 1);
            let fragments = [add(&mut doc, 2), add(&mut doc, 2)];
            let sibling = add(&mut doc, 3);
            let paths = HashMap::from([(1, vec![10]), (2, vec![10, 20, 7]), (3, vec![10, 30, 7])]);
            let mut recovery = Recovery::default();
            assert_eq!(restore(&mut doc, &paths, &mut recovery), (5, 1));
            lineage::initialize(&mut doc).unwrap();
            recovery.persist(&mut doc).unwrap();
            let path = dir.path().join("placed.dwg");
            DwgWriter::write_to_file(&path, &doc).unwrap();
            let reopened = DwgReader::from_file(&path).unwrap().read().unwrap();
            let roots: Vec<_> = reopened.model_space_entities().collect();
            assert_eq!(roots.len(), 1);
            let index = Index::persisted(&reopened).unwrap().unwrap();
            let ids: Vec<_> = index
                .pdf_origins(roots[0].common())
                .map(|o| o.instance)
                .collect();
            assert_eq!(ids, [1, 2, 2, 3]);
            let top = members(&reopened, roots[0]);
            assert_eq!(top.len(), 3);
            assert_eq!(top[0].common().handle, direct);
            let inner = members(&reopened, members(&reopened, top[1])[0]);
            assert_eq!(
                inner.iter().map(|e| e.common().handle).collect::<Vec<_>>(),
                fragments
            );
            for e in inner {
                assert_eq!(saved(e.common()).unwrap().instance, 2);
                let EntityType::Line(line) = e else {
                    panic!("expected visible line")
                };
                assert_eq!(line.start, Vector3::new(17., 2., 0.));
                assert_eq!(line.end, Vector3::new(19., 4., 0.));
            }
            let other = members(&reopened, members(&reopened, top[2])[0]);
            assert_eq!(other.len(), 1);
            assert_eq!(other[0].common().handle, sibling);
        }
    }

    fn on_layer(doc: &mut CadDocument, instance: u128, layer: &str) {
        let leaf = add(doc, instance);
        doc.get_entity_mut(leaf).unwrap().common_mut().layer = layer.to_owned();
    }

    /// Every leaf under `e` with the layers of the INSERTs above it, top first.
    fn chains(
        doc: &CadDocument,
        e: &EntityType,
        above: &mut Vec<String>,
        out: &mut Vec<(u128, Vec<String>)>,
    ) {
        match cad_kernel::as_insert(e) {
            Some(insert) => {
                above.push(e.common().layer.clone());
                for child in doc.entities_in_block(&insert.block_name) {
                    chains(doc, child, above, out);
                }
                above.pop();
            }
            None => out.push((saved(e.common()).unwrap().instance, above.clone())),
        }
    }

    #[test]
    fn staged_inserts_take_the_layer_shared_by_every_leaf_below_them() {
        let dir = tempfile::tempdir().unwrap();
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        register(&mut doc).unwrap();
        for name in ["A-DOOR", "A-WIN"] {
            let mut layer = acadrust::tables::Layer::new(name);
            layer.handle = doc.allocate_handle();
            doc.layers.add(layer).unwrap();
        }
        // Uniform group: both levels inherit the members' layer.
        on_layer(&mut doc, 1, "A-DOOR");
        on_layer(&mut doc, 2, "A-DOOR");
        on_layer(&mut doc, 2, "A-DOOR");
        // Mixed group: the root keeps "0", each nested INSERT takes its own leaves' layer.
        on_layer(&mut doc, 3, "A-DOOR");
        on_layer(&mut doc, 4, "A-WIN");
        // Leaves on "0" never invent another layer.
        add(&mut doc, 5);
        let paths = HashMap::from([
            (1, vec![10]),
            (2, vec![10, 20]),
            (3, vec![40, 50]),
            (4, vec![40, 60]),
            (5, vec![70]),
        ]);
        let mut recovery = Recovery::default();
        assert_eq!(restore(&mut doc, &paths, &mut recovery), (6, 3));
        lineage::initialize(&mut doc).unwrap();
        recovery.persist(&mut doc).unwrap();
        let path = dir.path().join("layers.dwg");
        DwgWriter::write_to_file(&path, &doc).unwrap();
        let reopened = DwgReader::from_file(&path).unwrap().read().unwrap();
        let l = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let expected = [
            (1, l(&["A-DOOR"])),
            (2, l(&["A-DOOR", "A-DOOR"])),
            (2, l(&["A-DOOR", "A-DOOR"])),
            (3, l(&["0", "A-DOOR"])),
            (4, l(&["0", "A-WIN"])),
            (5, l(&["0"])),
        ];
        for doc in [&doc, &reopened] {
            let mut out = Vec::new();
            for root in doc.model_space_entities() {
                assert!(cad_kernel::as_insert(root).is_some());
                chains(doc, root, &mut Vec::new(), &mut out);
            }
            out.sort();
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn incomplete_unsupported_or_unexpandable_groups_remain_flat() {
        let mut doc = CadDocument::new();
        register(&mut doc).unwrap();
        let flat = [
            add(&mut doc, 1),
            add(&mut doc, 2),
            add(&mut doc, 3),
            add(&mut doc, 4),
        ];
        let mut nested = Insert::new("unresolved", Vector3::ZERO);
        attach(
            &mut nested.common,
            PaintOrigin {
                instance: 5,
                kind: "INSERT",
                part: 0,
            },
        );
        doc.add_entity(crate::expander::insert_entity(nested))
            .unwrap();
        let paths = HashMap::from([
            (1, vec![10]),
            (9, vec![10, 1]),
            (2, vec![20]),
            (5, vec![20, 2]),
            (3, vec![30; crate::MAX_BLOCK_DEPTH + 1]),
            (4, vec![40, 0]),
        ]);
        let before = doc.clone();
        assert_eq!(restore(&mut doc, &paths, &mut Recovery::default()), (0, 0));
        assert_eq!(doc, before);
        assert_eq!(doc.model_space_entities().count(), flat.len() + 1);
    }
}
