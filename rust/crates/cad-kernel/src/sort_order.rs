//! `SORTENTSTABLE` (`DRAWORDER`) index preserving exact AutoCAD draw order.
//!
//! O(N) lookup table mapping `BlockRecord` handles (`*Model_Space`, `*Paper_Space`, or
//! named blocks) to their `SORTENTSTABLE` draw-order table with deterministic tie-breaking.

use acadrust::objects::{ObjectType, SortEntitiesTable};
use acadrust::{CadDocument, EntityType, Handle};
use std::borrow::Cow;
use std::collections::HashMap;

/// O(N) lookup table mapping `BlockRecord` handles (e.g. `*Model_Space`, `*Paper_Space`,
/// or named blocks) to their `SORTENTSTABLE` draw-order table.
#[derive(Default)]
pub struct SortOrderIndex<'a> {
    by_block_handle: HashMap<u64, &'a SortEntitiesTable>,
}

impl<'a> SortOrderIndex<'a> {
    /// Construct directly from a pre-populated map of `block_handle -> SortEntitiesTable`.
    pub fn from_tables(by_block_handle: HashMap<u64, &'a SortEntitiesTable>) -> Self {
        Self { by_block_handle }
    }

    /// Build a `SortOrderIndex` in a single O(N) pass over `doc.objects`.
    /// Checks both `st.block_owner_handle` (DXF 330) and extension dictionary `"ACAD_SORTENTS"`.
    pub fn build(doc: &'a CadDocument) -> Self {
        let mut by_block_handle: HashMap<u64, &'a SortEntitiesTable> = HashMap::new();
        let mut tables_by_handle: HashMap<u64, &'a SortEntitiesTable> = HashMap::new();

        // Collect and sort deterministically by handle so duplicate SORTENTSTABLE objects
        // always resolve identically across runs (zero HashMap iteration-order jitter).
        let mut sort_tables: Vec<&'a SortEntitiesTable> = doc
            .objects
            .values()
            .filter_map(|obj| match obj {
                ObjectType::SortEntitiesTable(st) => Some(st),
                _ => None,
            })
            .collect();
        sort_tables.sort_by_key(|st| (st.block_owner_handle.value(), st.handle.value()));

        for st in sort_tables {
            if !st.handle.is_null() {
                tables_by_handle.insert(st.handle.value(), st);
            }
            if !st.block_owner_handle.is_null() {
                // Later handles override earlier ones per AutoCAD DRAWORDER protocol.
                by_block_handle.insert(st.block_owner_handle.value(), st);
            }
        }

        // Secondary resolution via Dictionary("ACAD_SORTENTS") -> SortEntitiesTable
        if !tables_by_handle.is_empty() {
            let mut sort_dics: Vec<(u64, u64, u64)> = doc
                .objects
                .values()
                .filter_map(|obj| match obj {
                    ObjectType::Dictionary(dic) if !dic.owner.is_null() => dic
                        .get(SortEntitiesTable::DICTIONARY_KEY)
                        .map(|h| (dic.owner.value(), dic.handle.value(), h.value())),
                    _ => None,
                })
                .collect();
            sort_dics.sort_unstable();
            for (owner_h, _dic_h, st_h) in sort_dics {
                if let Some(&st) = tables_by_handle.get(&st_h) {
                    by_block_handle.entry(owner_h).or_insert(st);
                }
            }
        }

        Self { by_block_handle }
    }

    #[inline]
    pub fn get(&self, block_record_handle: Handle) -> Option<&'a SortEntitiesTable> {
        self.by_block_handle
            .get(&block_record_handle.value())
            .copied()
    }

    // Preserve creation order for ties. Borrow unsorted input, and reuse an
    // owned layout's allocation when the caller no longer needs creation order.
    fn ordered<'b, T: Clone>(
        &self,
        block: Handle,
        mut rows: Cow<'b, [T]>,
        handle: impl Fn(&T) -> Handle,
    ) -> Cow<'b, [T]> {
        if let Some(table) = self.get(block).filter(|t| !t.is_empty() && rows.len() > 1) {
            rows.to_mut()
                .sort_by_cached_key(|row| table.effective_sort_handle(handle(row)).value());
        }
        rows
    }

    /// Borrow unsorted handle slices zero-copy, or sort into an owned vector when `DRAWORDER` applies.
    pub fn handle_view<'b>(&self, block: Handle, handles: &'b [Handle]) -> Cow<'b, [Handle]> {
        self.ordered(block, handles.into(), |h| *h)
    }

    /// Borrow unsorted entity slices zero-copy, or sort in place when owned.
    pub fn entity_view<'b, 'doc>(
        &self,
        block: Handle,
        entities: Cow<'b, [&'doc EntityType]>,
    ) -> Cow<'b, [&'doc EntityType]> {
        self.ordered(block, entities, |e| e.common().handle)
    }

    /// Owned draw-order handles for callers that retain or modify the list.
    pub fn ordered_handles(&self, block: Handle, handles: &[Handle]) -> Vec<Handle> {
        self.handle_view(block, handles).into_owned()
    }

    /// Owned entity references in draw order.
    pub fn ordered_entities<'b>(
        &self,
        block: Handle,
        ents: &[&'b EntityType],
    ) -> Vec<&'b EntityType> {
        self.entity_view(block, ents.into()).into_owned()
    }
}

/// Booth's O(n) lexicographically minimal cyclic rotation index for a sequence.
fn booth_min_rotation<T: Ord>(n: usize, at: &impl Fn(usize) -> T, f: &mut [isize]) -> usize {
    if n <= 1 {
        return 0;
    }
    f[0] = -1;
    let mut k = 0usize;
    for j in 1..(2 * n) {
        let sj = at(j % n);
        let mut i = f[j - k - 1];
        while i != -1 && sj != at((k + (i as usize) + 1) % n) {
            if sj < at((k + (i as usize) + 1) % n) {
                k = j - (i as usize) - 1;
            }
            i = f[i as usize];
        }
        if sj != at((k + ((i + 1) as usize)) % n) {
            if sj < at(k % n) {
                k = j;
            }
            f[j - k] = -1;
        } else {
            f[j - k] = i + 1;
        }
    }
    k % n
}

/// Read the canonical dihedral/cyclic traversal without materializing either direction.
/// The caller maps directed edge data (e.g. bulges) when reversing.
pub fn canonical_traversal<T: Ord>(
    n: usize,
    closed: bool,
    forward: impl Fn(usize) -> T,
    reverse: impl Fn(usize) -> T,
) -> impl Iterator<Item = T> {
    let (offset, reversed) = canonical_start(n, closed, &forward, &reverse);
    (0..n).map(move |i| {
        let j = (offset + i) % n;
        if reversed { reverse(j) } else { forward(j) }
    })
}

/// Offset within the winning traversal and whether the reverse direction won.
/// Also used when rotating per-edge provenance alongside ring coordinates.
pub fn canonical_start<T: Ord>(
    n: usize,
    closed: bool,
    forward: impl Fn(usize) -> T,
    reverse: impl Fn(usize) -> T,
) -> (usize, bool) {
    let (start, back) = if closed && n > 1 {
        let mut scratch = vec![-1; 2 * n];
        (
            booth_min_rotation(n, &forward, &mut scratch),
            booth_min_rotation(n, &reverse, &mut scratch),
        )
    } else {
        (0, 0)
    };
    let use_rev = (0..n)
        .map(|i| reverse((back + i) % n))
        .cmp((0..n).map(|i| forward((start + i) % n)))
        .is_lt();
    (if use_rev { back } else { start }, use_rev)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::Line;
    use acadrust::objects::Dictionary;

    #[test]
    fn draw_order_borrows_unsorted_rows_and_reuses_owned_layouts() {
        let block = Handle::new(21);
        let handles = [8, 3, 6, 2].map(Handle::new);
        let empty = SortOrderIndex::default();
        let view = empty.handle_view(block, &handles);
        assert!(matches!(view, Cow::Borrowed(_)));
        assert_eq!(view.as_ptr(), handles.as_ptr());

        let mut table = SortEntitiesTable::for_block(block);
        table.add_entry(handles[0], Handle::new(3));
        table.add_entry(handles[2], Handle::new(1));
        let index = SortOrderIndex::from_tables(HashMap::from([(block.value(), &table)]));
        let expected = [6, 2, 8, 3].map(Handle::new);
        assert_eq!(index.handle_view(block, &handles).as_ref(), &expected);
        assert_eq!(index.ordered_handles(block, &handles), expected);
        assert_eq!(handles, [8, 3, 6, 2].map(Handle::new));
        assert!(matches!(
            index.handle_view(block, &handles[..1]),
            Cow::Borrowed(_)
        ));

        let lines = handles.map(|h| {
            let mut line = Line::from_coords(0.0, 0.0, 0.0, 1.0, 1.0, 0.0);
            line.common.handle = h;
            EntityType::Line(line)
        });
        let refs: Vec<_> = lines.iter().collect();
        let ptr = refs.as_ptr();
        assert_eq!(
            empty.entity_view(block, refs.as_slice().into()).as_ptr(),
            ptr
        );
        let sorted = index.entity_view(block, refs.into()).into_owned();
        assert_eq!(sorted.as_ptr(), ptr);
        assert_eq!(
            sorted.iter().map(|e| e.common().handle).collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn build_resolves_dictionary_and_direct_owner() {
        let mut doc = CadDocument::new();
        let ms_handle = doc.block_records.get("*Model_Space").expect("ms").handle;
        let h1 = Handle::new(100);
        let h2 = Handle::new(200);

        let st_h = doc.allocate_handle();
        let mut st = SortEntitiesTable::for_block(Handle::NULL);
        st.handle = st_h;
        st.add_entry(h2, Handle::new(1));
        st.add_entry(h1, Handle::new(50));
        doc.objects.insert(st_h, ObjectType::SortEntitiesTable(st));

        let dic_h = doc.allocate_handle();
        let mut dic = Dictionary::new();
        dic.handle = dic_h;
        dic.owner = ms_handle;
        dic.add_entry("ACAD_SORTENTS", st_h);
        doc.objects.insert(dic_h, ObjectType::Dictionary(dic));

        let idx = SortOrderIndex::build(&doc);
        assert!(idx.get(ms_handle).is_some());
        assert_eq!(idx.ordered_handles(ms_handle, &[h1, h2]), vec![h2, h1]);
    }
}
