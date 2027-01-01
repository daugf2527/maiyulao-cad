//! Single authoritative `EntityType::Insert` / `MINSERT` SE(3) expander & block-DAG walker.
//!
//! Enforces the architectural invariant: across the entire Rust workspace,
//! `expander.rs` is the ONLY production module that matches `EntityType::Insert(`,
//! iterates `MINSERT` grids (`row_count` x `column_count`), or resolves block definitions
//! for `INSERT` expansion.
//!
//! All scene builders (`scene_ir`, `rich_ir`), inspectors (`inspect_engine`, `geometry_core`,
//! `titleblock_tables`), auditors, domain packs, enablers, and sidecars consume
//! [`as_insert`], [`is_insert`], [`expand_insert_cells_se3`], [`resolve_insert_block`],
//! [`effective_child_layer`], and [`SceneWalker`]/[`SceneSink`] from this single source of truth.

use crate::mat2d::KernelMat2D;
use crate::transform::Mat4;
use acadrust::entities::{EntityType, Insert};
use acadrust::objects::{DynamicBlockData, DynamicBlockObject, ObjectType};
use acadrust::tables::BlockRecord;
use acadrust::types::Vector3;
use acadrust::xdata::XDataValue;
use acadrust::CadDocument;
use std::collections::{HashMap, HashSet};

/// Unified maximum nested `INSERT` recursion depth across every pipeline.
pub const MAX_BLOCK_DEPTH: usize = 64;

/// Unified maximum `MINSERT` row or column dimension across every pipeline.
pub const MAX_MINSERT_DIM: u16 = 200;

/// Default ceiling on total entities visited across `INSERT`/`MINSERT` expansion for a single
/// drawing (single source of truth shared by `cad-scene-ir`, `inspect_engine`, `rich_ir`, and
/// `titleblock_tables`). Multi-system MEP drawings can exceed 2M expanded entities at low
/// entities-per-byte density (~0.18/B), while the 1.0 entity/byte amplification gate and 2 GiB
/// working-set budget guard actual bombs; callers may override via `MAIYULAO_CAD_MAX_EXPANDED`.
pub const DEFAULT_MAX_EXPANDED_ENTITIES: usize = 4_000_000;

/// Unified layer visibility, plotability, and style state resolved from `doc.layers`.
#[derive(Clone, Debug)]
pub struct LayerState {
    pub visible: bool,
    pub frozen: bool,
    pub off: bool,
    pub plottable: bool,
    pub aci: u16,
    pub true_color: Option<(u8, u8, u8)>,
    pub linetype: String,
    pub lineweight_mm: Option<f64>,
    pub transparency_alpha: u8,
    pub handle: acadrust::Handle,
    pub canonical_name: String,
}

/// AutoCAD DXF layer container predicate: only `FROZEN` blocks expansion of an `INSERT` subtree.
/// An `OFF` (but unfrozen) layer MUST still expand so non-`"0"` layer children on `ON` layers draw.
#[inline]
pub fn layer_blocks_container(ls: &LayerState) -> bool {
    ls.frozen
}

/// AutoCAD DXF layer leaf predicate: both `FROZEN` and `OFF` hide leaf entities and `ATTRIB`s
/// after resolving Layer `"0"` inheritance onto the effective layer.
#[inline]
pub fn layer_hides_leaf(ls: &LayerState) -> bool {
    ls.frozen || ls.off
}

/// Build a single authoritative case-insensitive layer-state lookup map from `doc.layers`.
pub fn build_layer_states(doc: &CadDocument) -> HashMap<String, LayerState> {
    let mut map = HashMap::with_capacity(doc.layers.len() + 2);
    for ly in doc.layers.iter() {
        let key = ly.name.to_ascii_lowercase();
        let frozen = ly.is_frozen();
        let off = ly.is_off();
        let vis = ly.is_visible() && !frozen && !off;
        let plottable = ly.is_plottable && !key.eq_ignore_ascii_case("defpoints");
        let (aci, true_color) = match ly.color {
            acadrust::Color::Rgb { r, g, b } => (7u16, Some((r, g, b))),
            _ => (ly.color.index().unwrap_or(7), None),
        };
        let lt = if ly.line_type.is_empty() {
            "Continuous".to_string()
        } else {
            ly.line_type.clone()
        };
        let lw = ly.line_weight.millimeters().filter(|&v| v >= 0.0);
        let transparency_alpha = match ly.transparency {
            acadrust::types::Transparency::Explicit(val) => 255u8.saturating_sub(val).max(16),
            _ => 255,
        };
        map.insert(
            key,
            LayerState {
                visible: vis,
                frozen,
                off,
                plottable,
                aci,
                true_color,
                linetype: lt,
                lineweight_mm: lw,
                transparency_alpha,
                handle: ly.handle,
                canonical_name: ly.name.clone(),
            },
        );
    }
    map.entry("0".to_string()).or_insert(LayerState {
        visible: true,
        frozen: false,
        off: false,
        plottable: true,
        aci: 7,
        true_color: None,
        linetype: "Continuous".to_string(),
        lineweight_mm: None,
        transparency_alpha: 255,
        handle: acadrust::Handle::NULL,
        canonical_name: "0".to_string(),
    });
    map
}

/// Result of checking block recursion depth & cycle guards before descending into an `INSERT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockExpandGuard {
    Allow,
    EmptyName,
    DepthExceeded,
    CycleDetected,
}

/// Unified depth & case-insensitive cycle check before descending into a block definition.
///
/// Convention: `depth` is the number of INSERT levels already entered (Model/PaperSpace = 0).
/// Expanding levels `0..MAX_BLOCK_DEPTH` allows exactly `MAX_BLOCK_DEPTH` (64) nested INSERTs
/// across every pipeline (`inspect`, `query`, `measure`, `render`, `audit`, domain packs).
#[inline]
pub fn check_block_expand(
    depth: usize,
    block_name: &str,
    stack: &[String],
) -> BlockExpandGuard {
    if block_name.is_empty() {
        return BlockExpandGuard::EmptyName;
    }
    if depth >= MAX_BLOCK_DEPTH {
        return BlockExpandGuard::DepthExceeded;
    }
    if stack.iter().any(|s| s.eq_ignore_ascii_case(block_name)) {
        return BlockExpandGuard::CycleDetected;
    }
    BlockExpandGuard::Allow
}

/// $ATTMODE overrides the ATTRIB flag (group 70 bit 0), not entity suppression
/// (group 60). Layer and viewport visibility are checked separately by the caller.
#[inline]
pub fn attrib_display_visible(att: &acadrust::entities::AttributeEntity, mode: i16) -> bool {
    if att.common.invisible {
        return false;
    }
    match mode {
        0 => false,
        2 => true,
        _ => !att.flags.invisible,
    }
}

/// Unified AutoCAD Layer `"0"` inheritance rule for entities inside blocks (`depth > 0`).
#[inline]
pub fn effective_child_layer<'a>(raw_layer: &'a str, parent_layer: &'a str, depth: usize) -> &'a str {
    if depth > 0 && (raw_layer.is_empty() || raw_layer == "0") && !parent_layer.is_empty() {
        parent_layer
    } else {
        raw_layer
    }
}

/// Wrap a new block reference for insertion into the document.
pub fn insert_entity(reference: Insert) -> EntityType {
    EntityType::Insert(reference)
}

/// Single workspace accessor extracting `&Insert` from an `EntityType`.
#[inline]
pub fn as_insert(entity: &EntityType) -> Option<&Insert> {
    match entity {
        EntityType::Insert(ins) => Some(ins),
        _ => None,
    }
}

/// Access a native placement in an isolated document transaction.
pub fn as_insert_mut(entity: &mut EntityType) -> Option<&mut Insert> {
    match entity {
        EntityType::Insert(reference) => Some(reference),
        _ => None,
    }
}

/// Single workspace predicate checking whether an `EntityType` is an `INSERT`/`MINSERT`.
#[inline]
pub fn is_insert(entity: &EntityType) -> bool {
    as_insert(entity).is_some()
}

/// Canonical block-record lookup by name.
#[inline]
pub fn resolve_block_record<'a>(doc: &'a CadDocument, block_name: &str) -> Option<&'a BlockRecord> {
    if block_name.is_empty() {
        return None;
    }
    doc.block_records.get(block_name)
}

/// Whether `name` is an anonymous dynamic-block instance name (`*U...`). DWG/DXF block names
/// are case-insensitive, so `*u1` and `*U1` name the same record; this is the single prefix
/// test shared by scene IR and the dynamic-block enablers (#1614).
#[inline]
pub fn is_anonymous_block_name(name: &str) -> bool {
    name.as_bytes()
        .get(..2)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"*U"))
}

/// Canonical block-record lookup for an `INSERT` entity.
#[inline]
pub fn resolve_insert_block<'a>(doc: &'a CadDocument, ins: &Insert) -> Option<&'a BlockRecord> {
    resolve_block_record(doc, &ins.block_name)
}

// With no representation records, dynamic_definition_for_insert can only return the
// referenced block itself. acadrust's final DXF entity walk discards exactly that result.
// Keep native handling of DWG and both BTag sources: registered EED (even for a newly
// evaluated, unsaved block) and object XDATA (which need not have a registered APPID).
fn needs_native_block_lookup(doc: &CadDocument, block: acadrust::Handle) -> bool {
    const TAG: &str = "AcDbBlockRepBTag";
    doc.dwg_source_version.is_some()
        || !doc.block_representations.is_empty()
        || doc.app_ids.iter().any(|app| app.name == TAG)
        || doc
            .object_xdata(block)
            .is_some_and(|data| data.get_record(TAG).is_some())
}

/// Resolve like [`CadDocument::dynamic_block_definition`] without scanning all entities
/// on each lookup of an ordinary static DXF block.
pub fn resolve_dynamic_block_definition(
    doc: &CadDocument,
    block: acadrust::Handle,
) -> Option<acadrust::Handle> {
    if needs_native_block_lookup(doc, block) {
        doc.dynamic_block_definition(block)
    } else {
        doc.is_dynamic_block(block).then_some(block)
    }
}

/// Canonical block-definition handle for an `INSERT`: the single authority used by both the
/// scene IR name resolution and the dynamic-block enablers.
///
/// Recovers the parent definition of an anonymous `*U...` instance from every source
/// `acadrust` recognises: (1) `CadDocument::dynamic_definition_for_insert` (walks
/// `AcDbBlockRepresentationData`); (2) a `DynamicBlockData::Representation` entry inside the
/// INSERT's own extension dictionary; (3) the INSERT's `AcDbBlockRepBTag` XData.
///
/// Only an INSERT of an anonymous record (or one whose record cannot be found) can have a
/// parent other than its own record: evaluated variants are written as anonymous records,
/// usually `*U...` but also other `*`-prefixed spellings such as `*B9` in older drawings, so
/// the gate is the record's own anonymity ([`BlockRecord::is_anonymous`]: flag or `*` prefix),
/// not the `*U` prefix. An INSERT of a named record is its own definition, so a representation
/// or `AcDbBlockRepBTag` left stale on it never renames it or marks it dynamic (#1614).
pub fn resolve_canonical_definition_handle(
    doc: &CadDocument,
    insert: &Insert,
) -> Option<acadrust::Handle> {
    if let Some(raw) = resolve_insert_block(doc, insert) {
        if !raw.is_anonymous() {
            return Some(raw.handle);
        }
    }
    // 1. Native `CadDocument::dynamic_definition_for_insert` (walks AcDbBlockRepresentationData)
    let native = doc.dynamic_definition_for_insert(insert.common.handle);
    if let Some(def_h) = native {
        if let Some(resolved) = resolve_dynamic_block_definition(doc, def_h) {
            return Some(resolved);
        }
        // Check if insert's own block record differs from def_h (anonymous *U -> parent)
        let raw_h = resolve_insert_block(doc, insert).map(|r| r.handle);
        if raw_h != Some(def_h) {
            return Some(def_h);
        }
    }

    // 2. Check `DynamicBlockData::Representation` explicitly inside INSERT extension dictionary
    if let Some(xdict) = insert
        .common
        .xdictionary_handle
        .or_else(|| doc.extension_dictionary_handle(insert.common.handle))
    {
        if let Some(rep_block) = find_representation_block_in_tree(doc, xdict, 0) {
            return Some(rep_block);
        }
    }

    // 3. Native `doc.dynamic_block_definition` (since acadrust #1153, reads BOTH DWG
    //    `eed_by_handle` and in-memory `object_xdata` `AcDbBlockRepBTag`) + INSERT XData fallback.
    if let Some(h) = extract_block_rep_btag_handle(&insert.common.extended_data) {
        if doc.block_records.iter().any(|r| r.handle == h) {
            return Some(h);
        }
    }
    // If step 1 reached here with a handle, it was the raw block and already missed.
    if native.is_some() {
        return native;
    }
    let raw = resolve_insert_block(doc, insert)?.handle;
    Some(resolve_dynamic_block_definition(doc, raw).unwrap_or(raw))
}

fn find_representation_block_in_tree(
    doc: &CadDocument,
    dict_handle: acadrust::Handle,
    depth: usize,
) -> Option<acadrust::Handle> {
    if depth > 8 {
        return None;
    }
    match doc.objects.get(&dict_handle)? {
        ObjectType::DynamicBlock(DynamicBlockObject {
            data: DynamicBlockData::Representation(rep),
            ..
        }) if !rep.block.is_null() => Some(rep.block),
        ObjectType::Dictionary(d) => d
            .entries
            .iter()
            .find_map(|(_, h)| find_representation_block_in_tree(doc, *h, depth + 1)),
        ObjectType::DictionaryWithDefault(d) => d
            .entries
            .iter()
            .find_map(|(_, h)| find_representation_block_in_tree(doc, *h, depth + 1)),
        _ => None,
    }
}

fn extract_block_rep_btag_handle(
    xdata: &acadrust::xdata::ExtendedData,
) -> Option<acadrust::Handle> {
    let record = xdata.get_record("AcDbBlockRepBTag")?;
    record.values.iter().find_map(|v| match v {
        XDataValue::Handle(h) if !h.is_null() => Some(*h),
        _ => None,
    })
}

/// Canonical block `base_point` lookup (`Vector3::ZERO` when block is missing).
///
/// Mirrors `acadrust/src/document/explode.rs`: prefers `EntityType::Block::base_point`
/// referenced by `br.block_entity_handle` over `br.base_point` when present.
#[inline]
pub fn block_base_point(doc: &CadDocument, block_name: &str) -> Vector3 {
    let Some(br) = resolve_block_record(doc, block_name) else {
        return Vector3::ZERO;
    };
    if !br.block_entity_handle.is_null() {
        if let Some(EntityType::Block(b)) = doc.get_entity(br.block_entity_handle) {
            return b.base_point;
        }
    }
    br.base_point
}

/// Clamped `(rows, cols, truncated)` dimensions for an `INSERT` / `MINSERT` grid.
#[inline]
pub fn minsert_grid_dims(ins: &Insert, max_dim: u16) -> (u16, u16, bool) {
    let cap = max_dim.max(1);
    let raw_rows = ins.row_count.max(1);
    let raw_cols = ins.column_count.max(1);
    let truncated = raw_rows > cap || raw_cols > cap;
    (raw_rows.min(cap), raw_cols.min(cap), truncated)
}

/// Unclamped saturating cell count `row_count * column_count` for OOM preflight estimation.
#[inline]
pub fn minsert_raw_cell_count(ins: &Insert) -> u64 {
    (ins.column_count.max(1) as u64).saturating_mul(ins.row_count.max(1) as u64)
}

/// O(1) corner cells (`{0, rows-1} x {0, cols-1}`) of an `INSERT` / `MINSERT` grid for exact
/// convex bounding-box projection without enumerating interior grid cells.
pub fn expand_insert_corner_cells_se3(
    ins: &Insert,
    base_pt: Vector3,
    xref_insbase: Option<Vector3>,
    max_dim: u16,
) -> (Vec<InsertCellSe3>, bool) {
    let (rows, cols, truncated) = minsert_grid_dims(ins, max_dim);
    let row_idxs: &[u16] = if rows > 1 { &[0, rows - 1] } else { &[0] };
    let col_idxs: &[u16] = if cols > 1 { &[0, cols - 1] } else { &[0] };
    let mut out = Vec::with_capacity(row_idxs.len() * col_idxs.len());
    for &r in row_idxs {
        for &c in col_idxs {
            out.push(InsertCellSe3::new(ins, base_pt, xref_insbase, r, c));
        }
    }
    (out, truncated)
}

/// Parent-space XY offsets at which the given cells show the attached `ATTRIB`s that the DXF
/// stores once for cell `(0, 0)` (see [`Mat4::minsert_cell_offset`]). Bounds of attached
/// attributes must add every offset; the corner cells of [`expand_insert_corner_cells_se3`]
/// bound all cells because the offset is affine in `(row, col)`.
pub fn minsert_attrib_offsets_xy(ins: &Insert, cells: &[InsertCellSe3]) -> Vec<(f64, f64)> {
    cells
        .iter()
        .map(|cell| {
            let t = Mat4::minsert_cell_offset(ins, cell.row, cell.col);
            (t.0[3], t.0[7])
        })
        .collect()
}

/// Single expanded SE(3) cell of an `INSERT` / `MINSERT` grid (`row_count x column_count`).
#[derive(Debug, Clone, Copy)]
pub struct InsertCellSe3 {
    pub row: u16,
    pub col: u16,
    /// Full SE(3) homogeneous matrix mapping block-definition local `(x, y, z)` to parent space,
    /// honoring 3D OCS `normal` (Arbitrary Axis Algorithm), elevation, negative mirror scales,
    /// rotation, `BlockRecord.base_point`, XREF `$INSBASE`, and MINSERT row/column spacing.
    pub mat4: Mat4,
    /// Transformed cell origin `(base_point)` in parent 2D space.
    pub cell_origin: [f64; 2],
}

impl InsertCellSe3 {
    pub fn new(ins: &Insert, base: Vector3, xref: Option<Vector3>, row: u16, col: u16) -> Self {
        let mat4 = Mat4::from_insert_cell(ins, base, row, col, xref);
        let (x, y) = mat4.apply_xy(base.x, base.y);
        Self { row, col, mat4, cell_origin: [x, y] }
    }

    /// Stable path component shared by the measurement and display traversals.
    pub fn instance_key(&self, ins: &Insert) -> String {
        instance_key(ins, self.row, self.col)
    }

    /// Extract the projected 2D affine [`KernelMat2D`] from `mat4`.
    #[inline]
    pub fn mat2d(&self) -> KernelMat2D {
        KernelMat2D::projected(self.mat4)
    }
}

pub fn instance_key(ins: &Insert, row: u16, col: u16) -> String {
    let h = ins.common.handle.value();
    if ins.row_count > 1 || ins.column_count > 1 {
        format!("{h:X}[{row},{col}]")
    } else {
        format!("{h:X}")
    }
}

/// Addressable row-major stream for paging. Refuse clipped dimensions:
/// a page total must not refer to just the prefix of an oversized array.
pub fn grid_cells(
    ins: &Insert, base: Vector3,
) -> Option<impl ExactSizeIterator<Item = InsertCellSe3> + '_> {
    let (rows, cols, truncated) = minsert_grid_dims(ins, MAX_MINSERT_DIM);
    if truncated {
        return None;
    }
    let cols = usize::from(cols);
    Some((0..usize::from(rows) * cols).map(move |index| {
        InsertCellSe3::new(ins, base, None, (index / cols) as u16, (index % cols) as u16)
    }))
}

/// Single authoritative SE(3) `INSERT` / `MINSERT` grid expansion.
///
/// Returns `(cells, truncated)` where `truncated == true` iff `row_count > max_dim` or
/// `column_count > max_dim`. Every pipeline (`scene_ir`, `rich_ir`, `inspect_engine`,
/// `geometry_core`, `titleblock_tables`, domain analyzers) MUST call this function rather than
/// hand-rolling `row_count`/`column_count` loops or 2D `sin/cos` formulas.
pub fn expand_insert_cells_se3(
    ins: &Insert,
    base_pt: Vector3,
    xref_insbase: Option<Vector3>,
    max_dim: u16,
) -> (Vec<InsertCellSe3>, bool) {
    expand_insert_cells_se3_capped(ins, base_pt, xref_insbase, max_dim, usize::MAX)
}

/// Row-major candidates for a top-level planar grid. The caller supplies
/// points whose placed envelope encloses every child and the instance origin.
/// With no second rotation after placement, each coordinate is monotone in
/// each grid index (also for negative spacing); the four corners bound a
/// whole index rectangle without inverting a possibly singular transform.
pub fn window_cells(
    ins: &Insert,
    base: Vector3,
    points: &[Vector3],
    window: [f64; 4],
    max_coord: f64,
) -> Option<Vec<InsertCellSe3>> {
    placed_window_cells(ins, base, points, window, max_coord, Mat4::IDENTITY)
}

/// For a nested grid, first bound the cell rectangle in parent space.
/// Rotating those bounds is conservative even if row/column contributions
/// cancel in world space. No inverse or division by grid spacing is needed.
pub fn placed_window_cells(
    ins: &Insert,
    base: Vector3,
    points: &[Vector3],
    window: [f64; 4],
    max_coord: f64,
    parent: Mat4,
) -> Option<Vec<InsertCellSe3>> {
    placed_window_cells_with_attribs(ins, base, points, &[], window, max_coord, parent)
}

/// [`placed_window_cells`] for an `INSERT` whose attached `ATTRIB`s every cell shows at its
/// MINSERT offset (#1371). `attrib_points` are those attributes in the block frame of cell
/// `(0, 0)` (so any cell matrix places them where that cell shows them). They get their own
/// envelope instead of joining `points`: one box spanning both the block content and a far
/// attribute would admit almost every cell into any window. A cell is a candidate when either
/// envelope reaches the window; the result is row-major without duplicates.
pub fn placed_window_cells_with_attribs(
    ins: &Insert,
    base: Vector3,
    points: &[Vector3],
    attrib_points: &[Vector3],
    window: [f64; 4],
    max_coord: f64,
    parent: Mat4,
) -> Option<Vec<InsertCellSe3>> {
    let (rows, cols, truncated) = minsert_grid_dims(ins, MAX_MINSERT_DIM);
    if truncated || !crate::transform::is_ocs_normal_standard_z(ins.normal) || points.is_empty()
        || parent.0[2] != 0. || parent.0[6] != 0. || !parent.0.iter().all(|v| v.is_finite()) {
        return None;
    }
    let search = GridWindowSearch { ins, base, rows, cols, window, max_coord, parent };
    let mut out = search.cells(points, Some(&base))?;
    if !attrib_points.is_empty() {
        out.extend(search.cells(attrib_points, None)?);
        out.sort_unstable();
        out.dedup();
    }
    Some(out.into_iter().map(|(row, col)| InsertCellSe3::new(ins, base, None, row, col)).collect())
}

/// One windowed cell search over a planar `rows x cols` grid placed below `parent`.
struct GridWindowSearch<'a> {
    ins: &'a Insert,
    base: Vector3,
    rows: u16,
    cols: u16,
    window: [f64; 4],
    max_coord: f64,
    parent: Mat4,
}

impl GridWindowSearch<'_> {
    /// Row-major `(row, col)` of the cells whose placed `points` (plus `anchor`) may reach the
    /// window.
    fn cells(&self, points: &[Vector3], anchor: Option<&Vector3>) -> Option<Vec<(u16, u16)>> {
        let &Self { ins, base, rows, cols, window, max_coord, parent } = self;
        let mut pending = vec![(0, rows - 1, 0, cols - 1)];
        let mut out = Vec::new();
        while let Some((r, end_r, c, end_c)) = pending.pop() {
            let mut lo = [f64::INFINITY; 2];
            let mut hi = [f64::NEG_INFINITY; 2];
            let mut magnitude = 0.0_f64;
            for (i, j) in [(r, c), (end_r, c), (r, end_c), (end_r, end_c)] {
                let m = Mat4::from_insert_cell(ins, base, i, j, None);
                if !m.0.iter().all(|v| v.is_finite()) {
                    return None;
                }
                for p in points.iter().chain(anchor) {
                    let q = m.transform_point(*p);
                    if parent != Mat4::IDENTITY {
                        for j in [0, 4] {
                            magnitude = magnitude.max((m.0[j]*p.x).abs() + (m.0[j+1]*p.y).abs()
                                + m.0[j+3].abs());
                        }
                    }
                    for (axis, v) in [q.x, q.y].into_iter().enumerate() {
                        if !v.is_finite() || v.abs() > max_coord {
                            return None;
                        }
                        lo[axis] = lo[axis].min(v);
                        hi[axis] = hi[axis].max(v);
                    }
                }
            }
            if parent != Mat4::IDENTITY {
                let (x, y) = ([lo[0], hi[0]], [lo[1], hi[1]]);
                for (axis, j) in [0,4].into_iter().enumerate() {
                    let (a,b,t) = (parent.0[j], parent.0[j+1], parent.0[j+3]);
                    let pad = 128. * f64::EPSILON * ((a.abs()+b.abs())*magnitude + t.abs());
                    lo[axis] = a*x[usize::from(a < 0.)] + b*y[usize::from(b < 0.)] + t - pad;
                    hi[axis] = a*x[usize::from(a >= 0.)] + b*y[usize::from(b >= 0.)] + t + pad;
                    if !(lo[axis] >= -max_coord && hi[axis] <= max_coord) { return None; }
                }
            }
            if (0..2).any(|k| hi[k] < window[k] || lo[k] > window[k + 2]) {
                continue;
            }
            // Split down to single cells: a leaf block admitted whole would let one long
            // envelope (a cell plus its far ATTRIB copy, #1371) pull in its unrelated neighbours.
            if (r == end_r && c == end_c)
                || (0..2).all(|k| window[k] <= lo[k] && hi[k] <= window[k + 2])
            {
                for row in r..=end_r {
                    out.extend((c..=end_c).map(|col| (row, col)));
                }
            } else if end_r - r > end_c - c {
                let mid = r + (end_r - r) / 2;
                pending.extend([(r, mid, c, end_c), (mid + 1, end_r, c, end_c)]);
            } else {
                let mid = c + (end_c - c) / 2;
                pending.extend([(r, end_r, c, mid), (r, end_r, mid + 1, end_c)]);
            }
        }
        out.sort_unstable();
        Some(out)
    }
}

/// Single expanded 2D cell of an `INSERT` / `MINSERT` grid (projected from [`InsertCellSe3`]).
#[derive(Debug, Clone, Copy)]
pub struct InsertCellTransform {
    pub row: usize,
    pub col: usize,
    /// 2D affine matrix mapping block-local `(x, y)` to parent space.
    pub mat2d: KernelMat2D,
    /// Cell insertion origin in parent space (including MINSERT row/col spacing).
    pub cell_origin: [f64; 2],
}

/// Single authoritative SE(3) `INSERT` / `MINSERT` grid expansion capped to `max_cells`.
///
/// Generates at most `max_cells` cells on demand (never materializing a full `dim_cap^2` grid
/// only to slice it afterwards) and returns `(cells, truncated)`.
pub fn expand_insert_cells_se3_capped(
    ins: &Insert,
    base_pt: Vector3,
    xref_insbase: Option<Vector3>,
    max_dim: u16,
    max_cells: usize,
) -> (Vec<InsertCellSe3>, bool) {
    let (rows, cols, dims_truncated) = minsert_grid_dims(ins, max_dim);
    let total = (rows as usize).saturating_mul(cols as usize);
    let limit = max_cells.max(1);
    let cap = total.min(limit);
    let truncated = dims_truncated || total > limit;
    let mut out = Vec::with_capacity(cap);
    'outer: for r in 0..rows {
        for c in 0..cols {
            if out.len() >= limit {
                break 'outer;
            }
            out.push(InsertCellSe3::new(ins, base_pt, xref_insbase, r, c));
        }
    }
    (out, truncated)
}

/// Convenience 2D projection of [`expand_insert_cells_se3_capped`] returning `(cells, truncated)`.
pub fn expand_insert_cells_checked(
    doc: &CadDocument,
    ins: &Insert,
    max_cells: usize,
) -> (Vec<InsertCellTransform>, bool) {
    let base_pt = block_base_point(doc, &ins.block_name);
    let limit = max_cells.max(1);
    let dim_cap = limit.min(MAX_MINSERT_DIM as usize) as u16;
    let (se3_cells, truncated) = expand_insert_cells_se3_capped(ins, base_pt, None, dim_cap, limit);
    let out = se3_cells
        .into_iter()
        .map(|cell| InsertCellTransform {
            row: cell.row as usize,
            col: cell.col as usize,
            mat2d: cell.mat2d(),
            cell_origin: cell.cell_origin,
        })
        .collect();
    (out, truncated)
}

/// Convenience 2D projection of [`expand_insert_cells_se3`] capped to `max_cells` total cells.
pub fn expand_insert_cells(
    doc: &CadDocument,
    ins: &Insert,
    max_cells: usize,
) -> Vec<InsertCellTransform> {
    expand_insert_cells_checked(doc, ins, max_cells).0
}

/// Flow-control action returned by a [`SceneSink`] visitor driven by [`SceneWalker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkControl {
    /// Continue normal traversal (descend into `INSERT` block children if applicable).
    Continue,
    /// Skip descending into this `INSERT`'s block children, continuing with sibling entities.
    SkipChildren,
    /// Terminate the entire DAG traversal immediately.
    Stop,
}

// ===========================================================================
// Single Authoritative Push-Based Scene Expansion State Machine (Wave 3)
// ===========================================================================

/// Resolved effective CAD entity color `(aci, optional_rgb)` after applying
/// AutoCAD `ByLayer` / `ByBlock` inheritance.
pub type ResolvedEntityColor = (u16, Option<[u8; 3]>);

/// World- or paper-space polygonal clip boundary pushed and popped by [`SceneWalker`].
#[derive(Debug, Clone, PartialEq)]
pub struct WalkXClip {
    /// Clip polygon vertices in the walker's current target 2D coordinate space.
    pub polygon: Vec<[f64; 2]>,
    /// True for inverted (`ACAD_XREC_ROUNDTRIP`) clips that retain geometry outside `polygon`.
    pub inverted: bool,
}

/// Reason why [`SceneWalker`] skipped an entity or declined to descend into a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkSkipReason {
    Cancelled,
    EntityHidden,
    AttributeHidden,
    LayerHidden,
    ViewportFrozen,
    SpatialCulled,
    AnnotationScale,
    BlockDepthExceeded,
    BlockCycleDetected,
    EmptyBlockName,
    UnresolvedBlock,
    BlockEntityCapExceeded,
    VisitBudgetExhausted,
    EntityBudgetExhausted,
}

/// Configuration controlling [`SceneWalker`] recursion limits, grid caps, and path tracking.
#[derive(Clone, Copy, Debug)]
pub struct WalkOptions {
    pub max_depth: usize,
    pub max_entities: usize,
    pub max_minsert_dim: u16,
    pub max_minsert_cells: usize,
    pub max_block_entities: usize,
    /// Maintain `block_path` and `insert_handle_path` slices across nested `INSERT`s.
    pub track_paths: bool,
    /// Emit `INSERT.attributes` even when `on_insert_enter` returns `WalkControl::SkipChildren`.
    pub emit_attribs_on_skip_children: bool,
    /// When `true`, emit each cell's `INSERT.attributes` (moved by the MINSERT cell offset, see
    /// [`Mat4::minsert_cell_offset`]) after that cell's block children and after popping the
    /// cell's own `XCLIP`, preserving AutoCAD painter's order & wipeout non-occlusion for
    /// `scene_ir` and `rich_ir`. Defaults to `false` (every cell's attributes before the cells).
    pub attribs_after_children: bool,
    /// When `true`, include entities and `ATTRIB`s on frozen, turned-off, or viewport-frozen
    /// layers instead of skipping them (#288). Defaults to `false` (AutoCAD visibility rules).
    pub include_hidden_layers: bool,
}

impl Default for WalkOptions {
    fn default() -> Self {
        Self {
            max_depth: MAX_BLOCK_DEPTH,
            max_entities: DEFAULT_MAX_EXPANDED_ENTITIES,
            max_minsert_dim: MAX_MINSERT_DIM,
            max_minsert_cells: (MAX_MINSERT_DIM as usize) * (MAX_MINSERT_DIM as usize),
            max_block_entities: usize::MAX,
            track_paths: true,
            emit_attribs_on_skip_children: true,
            attribs_after_children: false,
            include_hidden_layers: false,
        }
    }
}

/// Which cells of an `INSERT` / `MINSERT` show its attached `ATTRIB`s in one emission, each
/// placed by the parent matrix moved by the cell offset ([`Mat4::minsert_cell_attrib_matrix`]).
#[derive(Clone, Copy, Debug)]
enum AttribCells {
    /// Every displayed cell, row-major within `max_minsert_dim` / `max_minsert_cells`.
    All(Mat4),
    /// The single cell `(row, col)` of the cell loop.
    One(Mat4, u16, u16),
}

/// Missing definitions encountered during expansion. Keep a bounded sample
/// even if a drawing contains millions of distinct dangling references.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnresolvedBlocks {
    pub count: usize,
    pub names: Vec<String>,
    /// References per gate set: the sorted, deduplicated lowercase effective layers of the
    /// dangling INSERT and of every enclosing INSERT on its path. A viewport's `VPLAYER` freeze
    /// of any one of them makes the walker skip that INSERT (and with it the whole subtree)
    /// before the definition is looked up, so a view freezing a gate never reaches the reference
    /// (see [`Self::hidden_by`]). Layers inside an external XREF carry the `xref|` prefixes the
    /// host viewport's freeze list names them by. At most [`Self::MAX_GATE_SETS`] sets are kept;
    /// references with further sets stay in `count` only and are never treated as hidden.
    pub gate_layers: std::collections::BTreeMap<Vec<String>, usize>,
}

impl UnresolvedBlocks {
    /// Bound on [`Self::gate_layers`]; distinct layer paths to dangling references rarely reach it.
    pub const MAX_GATE_SETS: usize = 4096;

    /// Count one dangling reference to `name` reached through INSERTs on the effective layers
    /// `gates` (its own and every enclosing INSERT's; order, case and repeats do not matter).
    pub fn record<'s>(&mut self, name: &str, gates: impl IntoIterator<Item = &'s str>) {
        self.count = self.count.saturating_add(1);
        self.sample(name);
        let mut key: Vec<String> = gates.into_iter().map(str::to_ascii_lowercase).collect();
        key.sort_unstable();
        key.dedup();
        self.add_gates(key, 1);
    }

    fn add_gates(&mut self, key: Vec<String>, refs: usize) {
        if let Some(n) = self.gate_layers.get_mut(&key) {
            *n = n.saturating_add(refs);
        } else if self.gate_layers.len() < Self::MAX_GATE_SETS {
            self.gate_layers.insert(key, refs);
        }
    }

    /// References a view freezing the lowercase layer names in `frozen` does not reach: the
    /// walker skips an INSERT on a viewport-frozen layer, with everything below it, before it
    /// resolves any definition, so a reference with any frozen gate layer can neither be drawn
    /// nor counted there. Layers are matched like the walker's `VPLAYER` test (ASCII
    /// case-insensitive), and the result never exceeds `count`.
    pub fn hidden_by(&self, frozen: &HashSet<String>) -> usize {
        if frozen.is_empty() {
            return 0;
        }
        self.gate_layers
            .iter()
            .filter(|(gates, _)| gates.iter().any(|g| frozen.contains(g.as_str())))
            .fold(0usize, |acc, (_, n)| acc.saturating_add(*n))
            .min(self.count)
    }

    fn sample(&mut self, name: &str) {
        const MAX_SAMPLES: usize = 8;
        const MAX_CHARS: usize = 255;
        if self.names.len() >= MAX_SAMPLES {
            return;
        }
        let end = name.char_indices().nth(MAX_CHARS).map_or(name.len(), |(i, _)| i);
        let name = &name[..end];
        if !self.names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            self.names.push(name.to_owned());
        }
    }

    pub fn extend(&mut self, other: Self) {
        self.count = self.count.saturating_add(other.count);
        for name in other.names {
            self.sample(&name);
        }
        for (gates, refs) in other.gate_layers {
            self.add_gates(gates, refs);
        }
    }
}

/// Summary counters produced by a [`SceneWalker`] pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalkOutcome {
    pub cancelled: bool,
    /// The walk stopped early on a traversal limit: entity/block-visit budget, block entity cap,
    /// nesting depth, block cycle or MINSERT grid cap. Missing block definitions are not limits
    /// and are counted in [`Self::unresolved_blocks`] instead.
    pub truncated: bool,
    pub entities_visited: usize,
    pub block_visits: usize,
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    pub unresolved_blocks: UnresolvedBlocks,
    pub minsert_cells_truncated: usize,
    pub budget_exhausted: bool,
    pub hidden_layer_skipped: usize,
    pub viewport_frozen_skipped: usize,
}

/// External XREF sub-document context returned by [`WalkHooks::resolve_xref`].
pub struct XrefSubDoc<'a> {
    pub doc: &'a CadDocument,
    pub layer_states: &'a HashMap<String, LayerState>,
    pub sort_index: Option<&'a crate::sort_order::SortOrderIndex<'a>>,
    pub insbase: Vector3,
    pub block_name: &'a str,
    pub source_id: usize,
}

/// PaperSpace `VIEWPORT` projection specification for [`SceneWalker::walk_viewport`]
/// and [`WalkHooks::resolve_viewport`].
#[derive(Clone, Debug)]
pub struct ViewportWalkSpec {
    pub vp_id: i16,
    pub space_tag: String,
    pub model_block_name: String,
    pub vp_mat: Mat4,
    pub layer_states: Option<HashMap<String, LayerState>>,
    pub vp_frozen: Option<HashSet<String>>,
    pub clips: Vec<WalkXClip>,
}

/// Context delivered to [`SceneSink::on_entity`] for every visible non-`INSERT` entity.
pub struct EntityVisit<'a, 'b> {
    pub doc: &'a CadDocument,
    pub entity: &'a EntityType,
    pub world_mat: Mat4,
    pub mat2d: crate::mat2d::KernelMat2D,
    /// Per-entity annotative override matrix returned by [`WalkHooks::eval_annotative`].
    pub anno_mat: crate::mat2d::KernelMat2D,
    pub effective_layer: &'b str,
    pub inherited_parent_layer: bool,
    pub color: ResolvedEntityColor,
    pub nonplot_in_source: bool,
    pub depth: usize,
    pub space: &'b str,
    pub block_path: &'b [String],
    pub insert_handle_path: &'b [String],
}

/// Context delivered to [`SceneSink::on_insert_enter`] before attribute emission and expansion.
pub struct InsertVisit<'a, 'b> {
    pub doc: &'a CadDocument,
    pub entity: &'a EntityType,
    pub insert: &'a Insert,
    pub world_mat: Mat4,
    pub mat2d: crate::mat2d::KernelMat2D,
    pub anno_mat: crate::mat2d::KernelMat2D,
    pub effective_layer: &'b str,
    pub inherited_parent_layer: bool,
    pub color: ResolvedEntityColor,
    pub nonplot_in_source: bool,
    /// `true` when the `INSERT` itself resides on an `OFF` (unfrozen) layer and is entered solely
    /// so explicit non-`"0"` layer children on visible layers can still be visited per AutoCAD rules.
    pub layer_hidden: bool,
    pub depth: usize,
    pub space: &'b str,
    pub block_path: &'b [String],
    pub insert_handle_path: &'b [String],
}

/// Context delivered to [`SceneSink::on_insert_attrib`] for each visible `INSERT.attributes` entry.
///
/// Always invoked in the parent coordinate frame **before** pushing the `INSERT`'s own `XCLIP`,
/// faithfully honoring AutoCAD's protocol that attached `ATTRIB` entities are not clipped by
/// their owning block reference's spatial filter.
pub struct AttribVisit<'a, 'b> {
    pub doc: &'a CadDocument,
    pub insert_entity: &'a EntityType,
    pub insert: &'a Insert,
    pub attrib: &'a acadrust::entities::AttributeEntity,
    pub world_mat: Mat4,
    pub mat2d: crate::mat2d::KernelMat2D,
    pub effective_layer: &'b str,
    pub color: ResolvedEntityColor,
    pub nonplot_in_source: bool,
    pub depth: usize,
    pub space: &'b str,
    pub block_path: &'b [String],
    pub insert_handle_path: &'b [String],
}

/// Query context delivered to [`WalkHooks::resolve_xclip`] for each expanded `INSERT` / `MINSERT` cell.
pub struct XClipQuery<'a, 'b> {
    pub doc: &'a CadDocument,
    pub insert: &'a Insert,
    pub cell: &'b InsertCellSe3,
    pub parent_mat: Mat4,
    pub next_mat: Mat4,
    pub anno_mat: crate::mat2d::KernelMat2D,
    pub depth: usize,
    pub space: &'b str,
}

/// Context delivered to [`SceneSink::on_insert_cell_enter`] and [`SceneSink::on_insert_cell_leave`]
/// around each expanded `INSERT` / `MINSERT` grid cell.
pub struct InsertCellVisit<'a, 'b> {
    pub doc: &'a CadDocument,
    pub insert: &'a Insert,
    pub cell: &'b InsertCellSe3,
    pub base_point: Vector3,
    pub parent_mat: Mat4,
    pub child_world: Mat4,
    pub effective_layer: &'b str,
    pub color: ResolvedEntityColor,
    pub depth: usize,
    pub space: &'b str,
    pub block_path: &'b [String],
    pub insert_handle_path: &'b [String],
}

/// Context delivered to [`SceneSink::on_viewport_pre_visibility`] before checking the viewport
/// entity's own layer visibility (AutoCAD `V6-06`).
pub struct ViewportPreVisit<'a, 'b> {
    pub doc: &'a CadDocument,
    pub entity: &'a EntityType,
    pub viewport: &'a acadrust::entities::Viewport,
    pub world_mat: Mat4,
    pub depth: usize,
    pub space: &'b str,
}

/// Object-safe policy & external-capability bridge trait used by [`SceneWalker`].
///
/// Decouples `cad-kernel` from downstream crates (`cad-enablers` Annotative, cooperative
/// cancellation, `XClipIndex`, XREF loaders, MINSERT window pruning) while keeping all
/// traversal mechanics in one single dynamically dispatched state machine.
pub trait WalkHooks<'a> {
    /// Cooperative cancellation probe checked before visiting entities and MINSERT cells.
    fn is_cancelled(&mut self) -> bool {
        false
    }

    /// Optional spatial pre-filter checked after visibility and before annotative/block descent.
    /// Returning `false` skips the entity with [`WalkSkipReason::SpatialCulled`].
    fn should_visit_entity(
        &mut self,
        _doc: &'a CadDocument,
        _entity: &'a EntityType,
        _mat: &Mat4,
        _depth: usize,
        _space: &str,
    ) -> bool {
        true
    }

    /// Optional spatial pre-filter for the attached `ATTRIB`s one `INSERT` / `MINSERT` cell
    /// shows, placed by `cell_mat` (the parent matrix moved by the cell offset, #1371).
    /// Returning `false` skips that cell's visible attributes with
    /// [`WalkSkipReason::SpatialCulled`], the same pruning [`Self::should_visit_entity`] gives
    /// the cell's block children.
    fn should_visit_insert_attribs(
        &mut self,
        _doc: &'a CadDocument,
        _ins: &'a Insert,
        _cell_mat: &Mat4,
        _depth: usize,
        _space: &str,
    ) -> bool {
        true
    }

    /// Evaluate annotative visibility and full 2D affine placement override for `entity`.
    /// Return `None` to hide the entity at the active annotation scale.
    fn eval_annotative(
        &mut self,
        _doc: &'a CadDocument,
        _entity: &'a EntityType,
        _depth: usize,
        _space: &str,
    ) -> Option<crate::mat2d::KernelMat2D> {
        Some(crate::mat2d::KernelMat2D::identity())
    }

    /// Optional custom `DRAWORDER` handle ordering override for a block record.
    /// Returning `None` delegates to the walker's [`crate::sort_order::SortOrderIndex`].
    fn ordered_handles<'b>(
        &mut self,
        _doc: &'a CadDocument,
        _block_handle: acadrust::Handle,
        _handles: &'b [acadrust::Handle],
    ) -> Option<std::borrow::Cow<'b, [acadrust::Handle]>> {
        None
    }

    /// Optional cell selection/window pruning hook for `MINSERT` grids.
    /// Returning `None` falls back to [`expand_insert_cells_se3_capped`].
    fn select_insert_cells(
        &mut self,
        _doc: &'a CadDocument,
        _ins: &'a Insert,
        _br: &'a BlockRecord,
        _parent_mat: Mat4,
        _depth: usize,
    ) -> Option<Vec<InsertCellSe3>> {
        None
    }

    /// Resolve an `INSERT` cell's `XCLIP` polygon in the current world/paper coordinate frame.
    fn resolve_xclip(&mut self, _query: &XClipQuery<'a, '_>) -> Option<WalkXClip> {
        None
    }

    /// Resolve an XREF `INSERT` into an external [`XrefSubDoc`] traversal context.
    fn resolve_xref(
        &mut self,
        _doc: &'a CadDocument,
        _ins: &'a Insert,
        _br: &'a BlockRecord,
    ) -> Option<XrefSubDoc<'a>> {
        None
    }

    /// Resolve a PaperSpace `VIEWPORT` entity into an inline ModelSpace projection walk
    /// (invoked pre-visibility per AutoCAD `V6-06`).
    fn resolve_viewport(
        &mut self,
        _doc: &'a CadDocument,
        _vp: &'a acadrust::entities::Viewport,
        _space: &str,
    ) -> Option<ViewportWalkSpec> {
        None
    }
}

/// Default no-op [`WalkHooks`] implementation for pure-kernel walks and tests.
#[derive(Default)]
pub struct DefaultWalkHooks;

impl<'a> WalkHooks<'a> for DefaultWalkHooks {}

/// Object-safe push-based event consumer driven by [`SceneWalker`].
pub trait SceneSink<'a> {
    /// Invoked for `EntityType::Viewport` **before** checking the viewport's own layer visibility
    /// (AutoCAD `V6-06`: hiding a viewport border layer never hides its projected model contents).
    fn on_viewport_pre_visibility(&mut self, _visit: &ViewportPreVisit<'a, '_>) {}

    /// Invoked right before descending into a PaperSpace `VIEWPORT`'s projected `*Model_Space`.
    fn on_viewport_enter(&mut self, _vp: &'a acadrust::entities::Viewport, _space_tag: &str) {}

    /// Invoked right after finishing a PaperSpace `VIEWPORT` projection (paired with `on_viewport_enter`).
    fn on_viewport_leave(&mut self, _vp: &'a acadrust::entities::Viewport) {}

    /// Invoked for every visible non-`INSERT` entity after layer, visibility, color, and
    /// annotative 2D affine resolution.
    fn on_entity(&mut self, visit: &EntityVisit<'a, '_>) -> WalkControl;

    /// Invoked when a visible `INSERT` / `MINSERT` is encountered, before attribute emission
    /// and block-definition expansion.
    fn on_insert_enter(&mut self, _visit: &InsertVisit<'a, '_>) -> WalkControl {
        WalkControl::Continue
    }

    /// Invoked immediately before descending into one expanded `INSERT` / `MINSERT` cell.
    fn on_insert_cell_enter(&mut self, _visit: &InsertCellVisit<'a, '_>) -> WalkControl {
        WalkControl::Continue
    }

    /// Invoked immediately after finishing one expanded `INSERT` / `MINSERT` cell (paired with
    /// [`Self::on_insert_cell_enter`], after popping the cell's own `XCLIP`).
    fn on_insert_cell_leave(&mut self, _visit: &InsertCellVisit<'a, '_>) {}

    /// Invoked for each visible `ATTRIB` attached to an `INSERT`, in the parent coordinate frame
    /// and outside the `INSERT`'s own `XCLIP`.
    fn on_insert_attrib(&mut self, _visit: &AttribVisit<'a, '_>) {}

    /// Invoked when an attached `ATTRIB` on an `INSERT` is skipped (hidden flag, off/frozen layer,
    /// or `VPFROZEN`), preserving trace parity for both `scene.skip` and `render.skip`.
    fn on_insert_attrib_skip(
        &mut self,
        _attrib: &'a acadrust::entities::AttributeEntity,
        _depth: usize,
        _space: &str,
        _reason: WalkSkipReason,
    ) {
    }

    /// Invoked after `INSERT` expansion finishes (balanced with `on_insert_enter`).
    fn on_insert_leave(&mut self, _insert: &'a Insert, _depth: usize) {}

    /// Push a world/paper-space clip boundary (`XCLIP` or `VIEWPORT` / `VPCLIP`).
    fn on_push_xclip(&mut self, _clip: WalkXClip) {}

    /// Pop the most recently pushed clip boundary (strictly balanced with `on_push_xclip`).
    fn on_pop_xclip(&mut self) {}

    /// Invoked when entering an XREF sub-document resolved via [`WalkHooks::resolve_xref`].
    fn on_xref_enter(&mut self, _source_id: usize, _block_name: &str) {}

    /// Invoked when leaving an XREF sub-document (balanced with `on_xref_enter`).
    fn on_xref_leave(&mut self, _source_id: usize) {}

    /// Invoked when an `INSERT` / `MINSERT` grid is clamped by `max_minsert_dim` / `max_minsert_cells`.
    fn on_minsert_truncated(&mut self, _insert: &'a Insert, _depth: usize) {}

    /// Invoked when an entity or block descent is skipped.
    fn on_skip(
        &mut self,
        _entity: &'a EntityType,
        _depth: usize,
        _space: &str,
        _reason: WalkSkipReason,
    ) {
    }
}

/// Resolve an entity's effective color `(aci, rgb)` and effective layer color following
/// AutoCAD `ByLayer`, `ByBlock`, explicit ACI, and RGB rules.
#[inline]
pub fn resolve_entity_color(
    color: acadrust::Color,
    eff_layer: &str,
    layer_states: &HashMap<String, LayerState>,
    parent_color: ResolvedEntityColor,
    inherited_parent: bool,
    parent_layer_color: ResolvedEntityColor,
) -> (ResolvedEntityColor, ResolvedEntityColor) {
    let eff_layer_color = crate::layer_table::get_ascii_ci(layer_states, eff_layer)
        .map(|ls| (ls.aci, ls.true_color.map(|(r, g, b)| [r, g, b])))
        .unwrap_or(if inherited_parent {
            parent_layer_color
        } else {
            (7, None)
        });
    let resolved = match color {
        acadrust::Color::Rgb { r, g, b } => (7, Some([r, g, b])),
        acadrust::Color::ByBlock | acadrust::Color::Index(0) => parent_color,
        acadrust::Color::ByLayer | acadrust::Color::None => eff_layer_color,
        acadrust::Color::Index(idx) => (u16::from(idx), None),
    };
    (resolved, eff_layer_color)
}

#[inline]
fn set_contains_ascii_ci(set: &HashSet<String>, key: &str) -> bool {
    if set.is_empty() {
        return false;
    }
    if key.len() <= 128 && key.is_ascii() {
        let mut buf = [0u8; 128];
        for (dst, &src) in buf.iter_mut().zip(key.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Ok(low) = std::str::from_utf8(&buf[..key.len()]) {
            return set.contains(low);
        }
    }
    if !key.bytes().any(|b| b.is_ascii_uppercase()) {
        set.contains(key)
    } else {
        set.contains(&key.to_ascii_lowercase())
    }
}

#[inline]
fn layer_is_plottable(layer_states: &HashMap<String, LayerState>, eff_layer: &str) -> bool {
    if eff_layer.eq_ignore_ascii_case("defpoints") {
        return false;
    }
    crate::layer_table::get_ascii_ci(layer_states, eff_layer)
        .map(|ls| ls.plottable)
        .unwrap_or(true)
}

struct WalkDocEnv<'a, 'b> {
    doc: &'a CadDocument,
    layer_states: &'b HashMap<String, LayerState>,
    vp_frozen: Option<&'b HashSet<String>>,
    sort_index: Option<&'b crate::sort_order::SortOrderIndex<'a>>,
    space: &'b str,
}

#[derive(Clone, Copy)]
struct WalkInheritCtx<'b> {
    mat: Mat4,
    parent_layer: &'b str,
    parent_color: ResolvedEntityColor,
    parent_layer_color: ResolvedEntityColor,
    parent_nonplot: bool,
    depth: usize,
}

struct WalkRuntime {
    stack: Vec<String>,
    block_path: Vec<String>,
    insert_handle_path: Vec<String>,
    explicit_layer_cache: HashMap<String, bool>,
    /// Lowercase effective layers of the INSERTs enclosing the entity being visited, each with
    /// the `xref|` prefixes of the XREFs above it: the `VPLAYER` gates a viewport tests on the
    /// way down, recorded with every dangling reference (see [`UnresolvedBlocks::gate_layers`]).
    gate_layers: Vec<String>,
    /// Concatenated lowercase `xref|` prefixes of the external XREFs being walked.
    xref_layer_prefix: String,
    viewport_depth: usize,
    stopped: bool,
    outcome: WalkOutcome,
}

impl WalkRuntime {
    /// `layer` as the host viewport's `VPLAYER` list names it: lowercase, under the current
    /// XREF prefixes.
    fn gate_for(&self, layer: &str) -> String {
        let mut gate = String::with_capacity(self.xref_layer_prefix.len() + layer.len());
        gate.push_str(&self.xref_layer_prefix);
        gate.push_str(&layer.to_ascii_lowercase());
        gate
    }

    /// Descend below an INSERT on effective layer `layer`: everything under it is reached only
    /// while a viewport leaves that layer thawed. Balanced by popping [`Self::gate_layers`].
    fn enter_gate(&mut self, layer: &str) {
        let gate = self.gate_for(layer);
        self.gate_layers.push(gate);
    }

    /// Descend into external XREF `xref_name`, whose layers a host viewport freezes through
    /// `name|layer` entries (see [`xref_child_vp_frozen`]). Returns the prefix length to
    /// truncate [`Self::xref_layer_prefix`] back to on the way out.
    fn enter_xref_layers(&mut self, xref_name: &str) -> usize {
        let len = self.xref_layer_prefix.len();
        self.xref_layer_prefix.push_str(&xref_name.to_ascii_lowercase());
        self.xref_layer_prefix.push('|');
        len
    }

    /// Count a dangling reference to `name` on effective layer `layer` with every gate above it.
    fn record_unresolved(&mut self, name: &str, layer: &str) {
        let own = self.gate_for(layer);
        let gates = self.gate_layers.iter().map(String::as_str).chain([own.as_str()]);
        self.outcome.unresolved_blocks.record(name, gates);
    }

    fn new(max_depth: usize, track_paths: bool) -> Self {
        let cap = max_depth.min(MAX_BLOCK_DEPTH) + 2;
        Self {
            stack: Vec::with_capacity(cap),
            block_path: Vec::with_capacity(if track_paths { cap } else { 0 }),
            insert_handle_path: Vec::with_capacity(if track_paths { cap } else { 0 }),
            explicit_layer_cache: HashMap::new(),
            gate_layers: Vec::with_capacity(cap),
            xref_layer_prefix: String::new(),
            viewport_depth: 0,
            stopped: false,
            outcome: WalkOutcome::default(),
        }
    }
}

/// The `VPLAYER` set a viewport freezing the lowercase names in `vp_frozen` applies inside
/// external XREF `xref_name`: its `name|layer` entries with the prefix stripped. `None` when the
/// viewport freezes nothing.
fn xref_child_vp_frozen(
    vp_frozen: Option<&HashSet<String>>,
    xref_name: &str,
) -> Option<HashSet<String>> {
    let vf = vp_frozen.filter(|vf| !vf.is_empty())?;
    let prefix = format!("{}|", xref_name.to_ascii_lowercase());
    Some(vf.iter().filter_map(|s| s.strip_prefix(&prefix).map(str::to_owned)).collect())
}

/// Memoized check for whether a block (or any nested block it inserts) contains an entity on an
/// explicit non-`"0"` layer. Enables O(1) skipping of `OFF`-layer `INSERT`s whose blocks contain
/// strictly Layer `"0"` entities (e.g. hundreds of hidden terrain point blocks).
pub fn block_may_have_explicit_layer(
    doc: &CadDocument,
    block_name: &str,
    cache: &mut HashMap<String, bool>,
    stack: &mut Vec<String>,
) -> bool {
    block_may_have_explicit_layer_inner(doc, block_name, cache, stack).0
}

fn block_may_have_explicit_layer_inner(
    doc: &CadDocument,
    block_name: &str,
    cache: &mut HashMap<String, bool>,
    stack: &mut Vec<String>,
) -> (bool, bool) {
    if block_name.is_empty() {
        return (false, false);
    }
    let key = block_name.to_ascii_lowercase();
    if let Some(&cached) = cache.get(&key) {
        return (cached, false);
    }
    if stack.iter().any(|s| s == &key) {
        return (false, true);
    }
    let Some(br) = resolve_block_record(doc, block_name) else {
        cache.insert(key, false);
        return (false, false);
    };
    // External references appear as empty stubs in the host document; their real entities
    // live in the child document and may reside on ON layers even when the host INSERT layer is OFF.
    if br.flags.is_xref || br.flags.is_xref_overlay {
        cache.insert(key, true);
        return (true, false);
    }
    stack.push(key.clone());
    let mut found = false;
    let mut hit_cycle = false;
    for &h in &br.entity_handles {
        let Some(be) = doc.get_entity(h) else {
            continue;
        };
        let ly = be.common().layer.as_str();
        if !ly.is_empty() && ly != "0" {
            found = true;
            break;
        }
        if let Some(ins) = as_insert(be) {
            if ins
                .attributes
                .iter()
                .any(|a| !a.common.layer.is_empty() && a.common.layer != "0")
            {
                found = true;
                break;
            }
            let (child_found, child_cycle) =
                block_may_have_explicit_layer_inner(doc, &ins.block_name, cache, stack);
            hit_cycle |= child_cycle;
            if child_found {
                found = true;
                break;
            }
        }
    }
    stack.pop();
    // Never poison the memo cache with `false` when a cycle back-edge truncated traversal.
    if found || !hit_cycle {
        cache.insert(key, found);
    }
    (found, hit_cycle)
}

/// Single authoritative push-based CAD scene expansion state machine.
///
/// All pipeline traversal (`inspect_engine`, and Wave 3 PR-3B-3 `scene_ir` / `rich_ir`)
/// drives through [`SceneWalker`] via `&mut dyn WalkHooks` and `&mut dyn SceneSink` dynamic
/// dispatch so one compiled state machine enforces:
/// 1. `SORTENTSTABLE` (`DRAWORDER`) traversal order;
/// 2. Layer visibility, `VPFROZEN`, Layer `"0"` inheritance, `ByLayer`/`ByBlock` color & nonplot propagation;
/// 3. Full 2D affine Annotative evaluation across top-level, nested blocks, PaperSpace & Viewports;
/// 4. Unified `INSERT` / `MINSERT` SE(3) `base_pt` expansion, cycle/depth guards, and path tracking;
/// 5. Balanced per-cell `XCLIP` & `VPCLIP` push/pop events with optional window pruning;
/// 6. AutoCAD-faithful parent-frame `INSERT.attributes` (`ATTRIB`) emission outside block `XCLIP`;
/// 7. Cooperative cancellation, XREF sub-document context switching, and PaperSpace `VIEWPORT` walks.
pub struct SceneWalker<'a> {
    opts: WalkOptions,
    sort_index: Option<&'a crate::sort_order::SortOrderIndex<'a>>,
    block_visit_budget: usize,
}

impl<'a> SceneWalker<'a> {
    /// Create a new [`SceneWalker`] with the given recursion and truncation options.
    pub fn new(opts: WalkOptions) -> Self {
        Self {
            opts,
            sort_index: None,
            block_visit_budget: usize::MAX,
        }
    }

    /// Attach a [`crate::sort_order::SortOrderIndex`] for `DRAWORDER`-faithful traversal.
    pub fn with_sort_index(mut self, sort_index: &'a crate::sort_order::SortOrderIndex<'a>) -> Self {
        self.sort_index = Some(sort_index);
        self
    }

    /// Set a block-definition visit budget (decremented once per entered block expansion).
    pub fn with_block_visit_budget(mut self, budget: usize) -> Self {
        self.block_visit_budget = budget;
        self
    }

    /// Return the remaining block visit budget after one or more walk calls.
    #[inline]
    pub fn remaining_block_visit_budget(&self) -> usize {
        self.block_visit_budget
    }

    /// Walk a slice of top-level layout entities (ModelSpace or PaperSpace) in `DRAWORDER`.
    #[allow(clippy::too_many_arguments)]
    pub fn walk_entities(
        &mut self,
        doc: &'a CadDocument,
        block_handle: acadrust::Handle,
        ents: &[&'a EntityType],
        layer_states: &HashMap<String, LayerState>,
        root_mat: Mat4,
        space: &str,
        hooks: &mut dyn WalkHooks<'a>,
        sink: &mut dyn SceneSink<'a>,
    ) -> WalkOutcome {
        let mut rt = WalkRuntime::new(self.opts.max_depth, self.opts.track_paths);
        let env = WalkDocEnv {
            doc,
            layer_states,
            vp_frozen: None,
            sort_index: self.sort_index,
            space,
        };
        let inherit = WalkInheritCtx {
            mat: root_mat,
            parent_layer: "",
            parent_color: (7, None),
            parent_layer_color: (7, None),
            parent_nonplot: false,
            depth: 0,
        };
        let ordered = match self.sort_index {
            Some(idx) => idx.entity_view(block_handle, ents.into()),
            None => std::borrow::Cow::Borrowed(ents),
        };
        for &e in ordered.iter() {
            if rt.stopped {
                break;
            }
            if hooks.is_cancelled() {
                rt.outcome.cancelled = true;
                rt.stopped = true;
                sink.on_skip(e, 0, space, WalkSkipReason::Cancelled);
                break;
            }
            self.visit_entity_rec(&env, e, inherit, &mut rt, hooks, sink);
        }
        rt.outcome
    }

    /// Walk a named block definition directly under `root_mat` and explicit inheritance context.
    #[allow(clippy::too_many_arguments)]
    pub fn walk_block(
        &mut self,
        doc: &'a CadDocument,
        block_name: &str,
        layer_states: &HashMap<String, LayerState>,
        vp_frozen: Option<&HashSet<String>>,
        root_mat: Mat4,
        parent_layer: &str,
        parent_color: ResolvedEntityColor,
        depth: usize,
        space: &str,
        hooks: &mut dyn WalkHooks<'a>,
        sink: &mut dyn SceneSink<'a>,
    ) -> WalkOutcome {
        let mut rt = WalkRuntime::new(self.opts.max_depth, self.opts.track_paths);
        let env = WalkDocEnv {
            doc,
            layer_states,
            vp_frozen,
            sort_index: self.sort_index,
            space,
        };
        let inherit = WalkInheritCtx {
            mat: root_mat,
            parent_layer,
            parent_color,
            parent_layer_color: parent_color,
            parent_nonplot: !parent_layer.is_empty() && !layer_is_plottable(layer_states, parent_layer),
            depth,
        };
        // The INSERT this body is walked for gates everything in it, as in a full walk.
        if !parent_layer.is_empty() {
            rt.enter_gate(parent_layer);
        }
        self.walk_block_body(&env, block_name, inherit, &mut rt, hooks, sink);
        rt.outcome
    }

    /// Project a ModelSpace block through a PaperSpace `VIEWPORT` with balanced clip push/pop
    /// and `VPFROZEN` layer overrides.
    pub fn walk_viewport(
        &mut self,
        doc: &'a CadDocument,
        vp: &'a acadrust::entities::Viewport,
        spec: ViewportWalkSpec,
        base_layer_states: &HashMap<String, LayerState>,
        hooks: &mut dyn WalkHooks<'a>,
        sink: &mut dyn SceneSink<'a>,
    ) -> WalkOutcome {
        let mut rt = WalkRuntime::new(self.opts.max_depth, self.opts.track_paths);
        self.walk_viewport_inner(doc, vp, spec, base_layer_states, &mut rt, hooks, sink);
        rt.outcome
    }

    fn walk_viewport_inner(
        &mut self,
        doc: &'a CadDocument,
        vp: &'a acadrust::entities::Viewport,
        spec: ViewportWalkSpec,
        base_layer_states: &HashMap<String, LayerState>,
        rt: &mut WalkRuntime,
        hooks: &mut dyn WalkHooks<'a>,
        sink: &mut dyn SceneSink<'a>,
    ) {
        let pushed_clips = spec.clips.len();
        for clip in spec.clips {
            sink.on_push_xclip(clip);
        }
        sink.on_viewport_enter(vp, &spec.space_tag);
        rt.viewport_depth += 1;

        let eff_layers = spec.layer_states.as_ref().unwrap_or(base_layer_states);
        let env = WalkDocEnv {
            doc,
            layer_states: eff_layers,
            vp_frozen: spec.vp_frozen.as_ref(),
            sort_index: self.sort_index,
            space: &spec.space_tag,
        };
        let inherit = WalkInheritCtx {
            mat: spec.vp_mat,
            parent_layer: "",
            parent_color: (7, None),
            parent_layer_color: (7, None),
            parent_nonplot: false,
            depth: 0,
        };
        self.walk_block_body(&env, &spec.model_block_name, inherit, rt, hooks, sink);

        rt.viewport_depth -= 1;
        sink.on_viewport_leave(vp);
        for _ in 0..pushed_clips {
            sink.on_pop_xclip();
        }
    }

    fn walk_block_body(
        &mut self,
        env: &WalkDocEnv<'a, '_>,
        block_name: &str,
        inherit: WalkInheritCtx<'_>,
        rt: &mut WalkRuntime,
        hooks: &mut dyn WalkHooks<'a>,
        sink: &mut dyn SceneSink<'a>,
    ) {
        if rt.stopped || block_name.is_empty() {
            return;
        }
        if self.block_visit_budget == 0 {
            rt.outcome.truncated = true;
            rt.outcome.budget_exhausted = true;
            return;
        }
        let Some(br) = resolve_block_record(env.doc, block_name) else {
            return;
        };
        if br.entity_handles.len() > self.opts.max_block_entities {
            rt.outcome.truncated = true;
            return;
        }
        self.block_visit_budget -= 1;
        rt.outcome.block_visits += 1;

        rt.stack.push(block_name.to_string());
        let ordered = hooks
            .ordered_handles(env.doc, br.handle, &br.entity_handles)
            .unwrap_or_else(|| match env.sort_index {
                Some(idx) => idx.handle_view(br.handle, &br.entity_handles),
                None => std::borrow::Cow::Borrowed(br.entity_handles.as_slice()),
            });

        for &h in ordered.iter() {
            if rt.stopped {
                break;
            }
            if hooks.is_cancelled() {
                rt.outcome.cancelled = true;
                rt.stopped = true;
                break;
            }
            let Some(be) = env.doc.get_entity(h) else {
                continue;
            };
            self.visit_entity_rec(env, be, inherit, rt, hooks, sink);
        }
        rt.stack.pop();
    }

    fn evaluate_entity_layer_visibility(
        &self,
        env: &WalkDocEnv<'a, '_>,
        eff_layer: &str,
        ins_opt: Option<&'a Insert>,
        rt: &mut WalkRuntime,
    ) -> (Option<WalkSkipReason>, bool) {
        if self.opts.include_hidden_layers {
            return (None, false);
        }
        if env
            .vp_frozen
            .is_some_and(|vf| set_contains_ascii_ci(vf, eff_layer))
        {
            rt.outcome.viewport_frozen_skipped += 1;
            return (Some(WalkSkipReason::ViewportFrozen), false);
        }
        let Some(ls) = crate::layer_table::get_ascii_ci(env.layer_states, eff_layer) else {
            return (None, false);
        };
        let Some(ins) = ins_opt else {
            if layer_hides_leaf(ls) {
                rt.outcome.hidden_layer_skipped += 1;
                return (Some(WalkSkipReason::LayerHidden), false);
            }
            return (None, false);
        };
        if layer_blocks_container(ls) {
            rt.outcome.hidden_layer_skipped += 1;
            return (Some(WalkSkipReason::LayerHidden), false);
        }
        if !layer_hides_leaf(ls) {
            return (None, false);
        }
        let has_explicit_attrib = ins
            .attributes
            .iter()
            .any(|a| !a.common.layer.is_empty() && a.common.layer != "0");
        let mut chk_stack = Vec::new();
        if !has_explicit_attrib
            && !block_may_have_explicit_layer(
                env.doc,
                &ins.block_name,
                &mut rt.explicit_layer_cache,
                &mut chk_stack,
            )
        {
            rt.outcome.hidden_layer_skipped += 1;
            return (Some(WalkSkipReason::LayerHidden), false);
        }
        (None, true)
    }

    fn visit_entity_rec(
        &mut self,
        env: &WalkDocEnv<'a, '_>,
        e: &'a EntityType,
        inherit: WalkInheritCtx<'_>,
        rt: &mut WalkRuntime,
        hooks: &mut dyn WalkHooks<'a>,
        sink: &mut dyn SceneSink<'a>,
    ) {
        if rt.stopped {
            return;
        }
        if hooks.is_cancelled() {
            rt.outcome.cancelled = true;
            rt.stopped = true;
            sink.on_skip(e, inherit.depth, env.space, WalkSkipReason::Cancelled);
            return;
        }
        if rt.outcome.entities_visited >= self.opts.max_entities {
            rt.outcome.truncated = true;
            rt.outcome.budget_exhausted = true;
            rt.stopped = true;
            sink.on_skip(
                e,
                inherit.depth,
                env.space,
                WalkSkipReason::EntityBudgetExhausted,
            );
            return;
        }

        // AutoCAD V6-06: PaperSpace VIEWPORT projection survives even when the viewport border
        // layer itself is OFF or frozen. Fire pre-visibility hook & optional inline projection
        // only at top-level PaperSpace (never recursively inside an active viewport projection).
        if inherit.depth == 0 && rt.viewport_depth == 0 {
            if let EntityType::Viewport(vp) = e {
                sink.on_viewport_pre_visibility(&ViewportPreVisit {
                    doc: env.doc,
                    entity: e,
                    viewport: vp,
                    world_mat: inherit.mat,
                    depth: inherit.depth,
                    space: env.space,
                });
                if let Some(vp_spec) = hooks.resolve_viewport(env.doc, vp, env.space) {
                    self.walk_viewport_inner(
                        env.doc,
                        vp,
                        vp_spec,
                        env.layer_states,
                        rt,
                        hooks,
                        sink,
                    );
                    if rt.stopped {
                        return;
                    }
                }
            }
        }

        let c = e.common();
        if c.invisible {
            sink.on_skip(e, inherit.depth, env.space, WalkSkipReason::EntityHidden);
            return;
        }

        let eff_layer = effective_child_layer(c.layer.as_str(), inherit.parent_layer, inherit.depth);
        let inherited_parent = inherit.depth > 0
            && (c.layer.is_empty() || c.layer == "0")
            && !inherit.parent_layer.is_empty();
        let ins_opt = as_insert(e);
        let (skip_reason, ins_layer_hidden) =
            self.evaluate_entity_layer_visibility(env, eff_layer, ins_opt, rt);
        if let Some(reason) = skip_reason {
            sink.on_skip(e, inherit.depth, env.space, reason);
            return;
        }

        if !hooks.should_visit_entity(env.doc, e, &inherit.mat, inherit.depth, env.space) {
            sink.on_skip(e, inherit.depth, env.space, WalkSkipReason::SpatialCulled);
            return;
        }

        // Annotative visibility & full 2D affine matrix evaluation (top-level, blocks, PaperSpace, VP).
        let Some(anno_mat) = hooks.eval_annotative(env.doc, e, inherit.depth, env.space) else {
            sink.on_skip(e, inherit.depth, env.space, WalkSkipReason::AnnotationScale);
            return;
        };
        let eff_mat = if !anno_mat.is_identity() {
            inherit.mat.mul(&anno_mat.embedded())
        } else {
            inherit.mat
        };

        let nonplot_in_source = if inherited_parent {
            inherit.parent_nonplot
        } else {
            inherit.parent_nonplot || !layer_is_plottable(env.layer_states, eff_layer)
        };
        let (color, eff_layer_color) = resolve_entity_color(
            c.color,
            eff_layer,
            env.layer_states,
            inherit.parent_color,
            inherited_parent,
            inherit.parent_layer_color,
        );

        rt.outcome.entities_visited += 1;

        if let Some(ins) = ins_opt {
            self.visit_insert_rec(
                env,
                e,
                ins,
                eff_mat,
                anno_mat,
                eff_layer,
                inherited_parent,
                color,
                eff_layer_color,
                nonplot_in_source,
                ins_layer_hidden,
                inherit.depth,
                rt,
                hooks,
                sink,
            );
            return;
        }

        let ctrl = sink.on_entity(&EntityVisit {
            doc: env.doc,
            entity: e,
            world_mat: eff_mat,
            mat2d: crate::mat2d::KernelMat2D::projected(eff_mat),
            anno_mat,
            effective_layer: eff_layer,
            inherited_parent_layer: inherited_parent,
            color,
            nonplot_in_source,
            depth: inherit.depth,
            space: env.space,
            block_path: &rt.block_path,
            insert_handle_path: &rt.insert_handle_path,
        });
        if ctrl == WalkControl::Stop {
            rt.stopped = true;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_insert_rec(
        &mut self,
        env: &WalkDocEnv<'a, '_>,
        insert_entity: &'a EntityType,
        ins: &'a Insert,
        eff_mat: Mat4,
        anno_mat: crate::mat2d::KernelMat2D,
        eff_layer: &str,
        inherited_parent: bool,
        ins_color: ResolvedEntityColor,
        ins_layer_color: ResolvedEntityColor,
        ins_nonplot: bool,
        ins_layer_hidden: bool,
        depth: usize,
        rt: &mut WalkRuntime,
        hooks: &mut dyn WalkHooks<'a>,
        sink: &mut dyn SceneSink<'a>,
    ) {
        let enter_ctrl = sink.on_insert_enter(&InsertVisit {
            doc: env.doc,
            entity: insert_entity,
            insert: ins,
            world_mat: eff_mat,
            mat2d: crate::mat2d::KernelMat2D::projected(eff_mat),
            anno_mat,
            effective_layer: eff_layer,
            inherited_parent_layer: inherited_parent,
            color: ins_color,
            nonplot_in_source: ins_nonplot,
            layer_hidden: ins_layer_hidden,
            depth,
            space: env.space,
            block_path: &rt.block_path,
            insert_handle_path: &rt.insert_handle_path,
        });
        if enter_ctrl == WalkControl::Stop {
            rt.stopped = true;
            sink.on_insert_leave(ins, depth);
            return;
        }

        // AutoCAD protocol: attached ATTRIBs live in the parent coordinate frame and are NEVER
        // clipped by this INSERT's own XCLIP (outer enclosing clips still apply). A MINSERT
        // shows them once per grid cell, moved by the cell's row/column offset (#1371).
        if !self.opts.attribs_after_children
            && (enter_ctrl == WalkControl::Continue || self.opts.emit_attribs_on_skip_children)
        {
            self.emit_insert_attribs(
                env,
                insert_entity,
                ins,
                AttribCells::All(eff_mat),
                eff_layer,
                ins_color,
                ins_layer_color,
                ins_nonplot,
                depth,
                rt,
                hooks,
                sink,
            );
        }

        if enter_ctrl == WalkControl::SkipChildren {
            if self.opts.attribs_after_children && self.opts.emit_attribs_on_skip_children {
                self.emit_insert_attribs(
                    env,
                    insert_entity,
                    ins,
                    AttribCells::All(eff_mat),
                    eff_layer,
                    ins_color,
                    ins_layer_color,
                    ins_nonplot,
                    depth,
                    rt,
                    hooks,
                    sink,
                );
            }
            sink.on_insert_leave(ins, depth);
            return;
        }

        if depth >= self.opts.max_depth {
            rt.outcome.truncated = true;
            rt.outcome.depth_truncated_count += 1;
            sink.on_skip(
                insert_entity,
                depth,
                env.space,
                WalkSkipReason::BlockDepthExceeded,
            );
            sink.on_insert_leave(ins, depth);
            return;
        }

        match check_block_expand(depth, &ins.block_name, &rt.stack) {
            BlockExpandGuard::Allow => {}
            BlockExpandGuard::EmptyName => {
                sink.on_skip(insert_entity, depth, env.space, WalkSkipReason::EmptyBlockName);
                sink.on_insert_leave(ins, depth);
                return;
            }
            BlockExpandGuard::DepthExceeded => {
                rt.outcome.truncated = true;
                rt.outcome.depth_truncated_count += 1;
                sink.on_skip(
                    insert_entity,
                    depth,
                    env.space,
                    WalkSkipReason::BlockDepthExceeded,
                );
                sink.on_insert_leave(ins, depth);
                return;
            }
            BlockExpandGuard::CycleDetected => {
                rt.outcome.truncated = true;
                rt.outcome.cycle_refs_count += 1;
                sink.on_skip(
                    insert_entity,
                    depth,
                    env.space,
                    WalkSkipReason::BlockCycleDetected,
                );
                sink.on_insert_leave(ins, depth);
                return;
            }
        }

        let Some(br) = resolve_insert_block(env.doc, ins) else {
            // A dangling reference is incomplete source data, not a walk limit: it is reported
            // only through `unresolved_blocks` so budget consumers never see it as truncation
            // (the scene sink maps `WalkSkipReason::UnresolvedBlock` the same way).
            rt.record_unresolved(&ins.block_name, eff_layer);
            sink.on_skip(
                insert_entity,
                depth,
                env.space,
                WalkSkipReason::UnresolvedBlock,
            );
            sink.on_insert_leave(ins, depth);
            return;
        };

        let xref_target = hooks.resolve_xref(env.doc, ins, br);
        let base_pt = block_base_point(env.doc, &ins.block_name);

        let (cells, grid_truncated) =
            if let Some(selected) = hooks.select_insert_cells(env.doc, ins, br, eff_mat, depth) {
                (selected, false)
            } else {
                expand_insert_cells_se3_capped(
                    ins,
                    base_pt,
                    None,
                    self.opts.max_minsert_dim,
                    self.opts.max_minsert_cells,
                )
            };

        if grid_truncated {
            rt.outcome.truncated = true;
            rt.outcome.minsert_cells_truncated += 1;
            sink.on_minsert_truncated(ins, depth);
        }

        let child_xref_vp_frozen = xref_target
            .as_ref()
            .and_then(|_| xref_child_vp_frozen(env.vp_frozen, &ins.block_name));

        if self.opts.track_paths {
            rt.block_path.push(ins.block_name.clone());
        }
        rt.enter_gate(eff_layer);

        for cell in cells {
            if rt.stopped {
                break;
            }
            if hooks.is_cancelled() {
                rt.outcome.cancelled = true;
                rt.stopped = true;
                break;
            }

            let child_mat = eff_mat.mul(&cell.mat4);
            if self.opts.track_paths {
                rt.insert_handle_path.push(cell.instance_key(ins));
            }

            let cell_visit = InsertCellVisit {
                doc: env.doc,
                insert: ins,
                cell: &cell,
                base_point: base_pt,
                parent_mat: eff_mat,
                child_world: child_mat,
                effective_layer: eff_layer,
                color: ins_color,
                depth,
                space: env.space,
                block_path: &rt.block_path,
                insert_handle_path: &rt.insert_handle_path,
            };
            let cell_ctrl = sink.on_insert_cell_enter(&cell_visit);
            if cell_ctrl == WalkControl::Stop {
                rt.stopped = true;
                sink.on_insert_cell_leave(&cell_visit);
                if self.opts.track_paths {
                    rt.insert_handle_path.pop();
                }
                break;
            }

            if cell_ctrl == WalkControl::Continue {
                let xclip_pushed = if let Some(xclip) = hooks.resolve_xclip(&XClipQuery {
                    doc: env.doc,
                    insert: ins,
                    cell: &cell,
                    parent_mat: eff_mat,
                    next_mat: child_mat,
                    anno_mat,
                    depth,
                    space: env.space,
                }) {
                    sink.on_push_xclip(xclip);
                    true
                } else {
                    false
                };

                if let Some(ref xref) = xref_target {
                    let ib = xref.insbase;
                    let xref_mat = if ib.x != 0.0 || ib.y != 0.0 || ib.z != 0.0 {
                        child_mat.mul(&Mat4::translation(-ib.x, -ib.y, -ib.z))
                    } else {
                        child_mat
                    };
                    let child_inherit = WalkInheritCtx {
                        mat: xref_mat,
                        parent_layer: eff_layer,
                        parent_color: ins_color,
                        parent_layer_color: ins_layer_color,
                        parent_nonplot: ins_nonplot,
                        depth: depth + 1,
                    };
                    sink.on_xref_enter(xref.source_id, &ins.block_name);
                    let xref_env = WalkDocEnv {
                        doc: xref.doc,
                        layer_states: xref.layer_states,
                        vp_frozen: child_xref_vp_frozen.as_ref(),
                        sort_index: xref.sort_index,
                        space: env.space,
                    };
                    // External XREF owns its own block namespace for cycle detection.
                    let saved_stack = std::mem::take(&mut rt.stack);
                    let prefix_len = rt.enter_xref_layers(&ins.block_name);
                    self.walk_block_body(&xref_env, xref.block_name, child_inherit, rt, hooks, sink);
                    rt.xref_layer_prefix.truncate(prefix_len);
                    rt.stack = saved_stack;
                    sink.on_xref_leave(xref.source_id);
                } else {
                    let child_inherit = WalkInheritCtx {
                        mat: child_mat,
                        parent_layer: eff_layer,
                        parent_color: ins_color,
                        parent_layer_color: ins_layer_color,
                        parent_nonplot: ins_nonplot,
                        depth: depth + 1,
                    };
                    self.walk_block_body(env, &ins.block_name, child_inherit, rt, hooks, sink);
                }

                if xclip_pushed {
                    sink.on_pop_xclip();
                }
            }

            if self.opts.attribs_after_children && !rt.stopped {
                self.emit_insert_attribs(
                    env,
                    insert_entity,
                    ins,
                    AttribCells::One(eff_mat, cell.row, cell.col),
                    eff_layer,
                    ins_color,
                    ins_layer_color,
                    ins_nonplot,
                    depth,
                    rt,
                    hooks,
                    sink,
                );
            }

            sink.on_insert_cell_leave(&InsertCellVisit {
                doc: env.doc,
                insert: ins,
                cell: &cell,
                base_point: base_pt,
                parent_mat: eff_mat,
                child_world: child_mat,
                effective_layer: eff_layer,
                color: ins_color,
                depth,
                space: env.space,
                block_path: &rt.block_path,
                insert_handle_path: &rt.insert_handle_path,
            });
            if self.opts.track_paths {
                rt.insert_handle_path.pop();
            }
        }

        rt.gate_layers.pop();
        if self.opts.track_paths {
            rt.block_path.pop();
        }
        sink.on_insert_leave(ins, depth);
    }

    /// Emit the visible attached `ATTRIB`s of the INSERT cells `cells` selects (#1371).
    #[allow(clippy::too_many_arguments)]
    fn emit_insert_attribs(
        &self,
        env: &WalkDocEnv<'a, '_>,
        insert_entity: &'a EntityType,
        ins: &'a Insert,
        cells: AttribCells,
        eff_ins_layer: &str,
        ins_color: ResolvedEntityColor,
        ins_layer_color: ResolvedEntityColor,
        ins_nonplot: bool,
        depth: usize,
        rt: &mut WalkRuntime,
        hooks: &mut dyn WalkHooks<'a>,
        sink: &mut dyn SceneSink<'a>,
    ) {
        if ins.attributes.is_empty() {
            return;
        }
        // A MINSERT shows the ATTRIBs stored once for cell (0, 0) in every displayed cell,
        // moved by the cell offset, honoring the cell caps exactly like the block children.
        let cell_mats: Vec<Mat4> = match cells {
            AttribCells::One(mat, row, col) => vec![mat.minsert_cell_attrib_matrix(ins, row, col)],
            AttribCells::All(mat) => expand_insert_cells_se3_capped(
                ins,
                Vector3::ZERO,
                None,
                self.opts.max_minsert_dim,
                self.opts.max_minsert_cells,
            )
            .0
            .iter()
            .map(|cell| mat.minsert_cell_attrib_matrix(ins, cell.row, cell.col))
            .collect(),
        };
        for eff_mat in cell_mats {
            let mat2d = crate::mat2d::KernelMat2D::projected(eff_mat);
            // Each cell's copy is pruned on its own, like that cell's block children.
            let culled = !hooks.should_visit_insert_attribs(env.doc, ins, &eff_mat, depth, env.space);
            for att in &ins.attributes {
                if !attrib_display_visible(att, env.doc.header.attribute_visibility) {
                    let reason = WalkSkipReason::AttributeHidden;
                    sink.on_insert_attrib_skip(att, depth, env.space, reason);
                    continue;
                }
                if culled {
                    sink.on_insert_attrib_skip(att, depth, env.space, WalkSkipReason::SpatialCulled);
                    continue;
                }
                let att_layer =
                    effective_child_layer(att.common.layer.as_str(), eff_ins_layer, depth + 1);
                let att_inherited =
                    (att.common.layer.is_empty() || att.common.layer == "0")
                        && !eff_ins_layer.is_empty();
                if !self.opts.include_hidden_layers {
                    if env
                        .vp_frozen
                        .is_some_and(|vf| set_contains_ascii_ci(vf, att_layer))
                    {
                        rt.outcome.viewport_frozen_skipped += 1;
                        let reason = WalkSkipReason::ViewportFrozen;
                        sink.on_insert_attrib_skip(att, depth, env.space, reason);
                        continue;
                    }
                    if crate::layer_table::get_ascii_ci(env.layer_states, att_layer)
                        .is_some_and(layer_hides_leaf)
                    {
                        rt.outcome.hidden_layer_skipped += 1;
                        let reason = WalkSkipReason::LayerHidden;
                        sink.on_insert_attrib_skip(att, depth, env.space, reason);
                        continue;
                    }
                }
                let att_nonplot = if att_inherited {
                    ins_nonplot
                } else {
                    ins_nonplot || !layer_is_plottable(env.layer_states, att_layer)
                };
                let (att_color, _) = resolve_entity_color(
                    att.common.color,
                    att_layer,
                    env.layer_states,
                    ins_color,
                    att_inherited,
                    ins_layer_color,
                );
                sink.on_insert_attrib(&AttribVisit {
                    doc: env.doc,
                    insert_entity,
                    insert: ins,
                    attrib: att,
                    world_mat: eff_mat,
                    mat2d,
                    effective_layer: att_layer,
                    color: att_color,
                    nonplot_in_source: att_nonplot,
                    depth,
                    space: env.space,
                    block_path: &rt.block_path,
                    insert_handle_path: &rt.insert_handle_path,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::Line;
    use acadrust::types::Vector3;

    fn add_block(doc: &mut CadDocument, name: &str) -> acadrust::Handle {
        let handle = doc.allocate_handle();
        let mut record = BlockRecord::new(name);
        record.handle = handle;
        doc.block_records.add(record).unwrap();
        handle
    }

    #[test]
    fn static_insert_first_lookups_skip_the_native_entity_walk() {
        let mut doc = CadDocument::new();
        for i in 0..64 {
            let name = format!("B{i}");
            let block = add_block(&mut doc, &name);
            doc.add_entity(insert_entity(Insert::new(name, Vector3::ZERO))).unwrap();
            assert!(!needs_native_block_lookup(&doc, block));
            assert_eq!(resolve_dynamic_block_definition(&doc, block), None);
        }
    }

    #[test]
    fn static_insert_fast_path_preserves_graphs_xdata_and_unsaved_eed() {
        use acadrust::objects::{Dictionary, DynamicBlockData, DynamicBlockObject, ObjectType};
        use acadrust::xdata::{ExtendedDataRecord, XDataValue};

        let mut doc = CadDocument::new();
        let parent = add_block(&mut doc, "Parent");
        let graph = doc.allocate_handle();
        let mut dict = Dictionary::new();
        dict.handle = doc.allocate_handle();
        dict.owner = parent;
        dict.add_entry("ACAD_ENHANCEDBLOCK", graph);
        doc.objects.insert(
            graph,
            ObjectType::DynamicBlock(DynamicBlockObject {
                handle: graph,
                owner: dict.handle,
                data: DynamicBlockData::EvaluationGraph(Default::default()),
                ..Default::default()
            }),
        );
        doc.objects.insert(dict.handle, ObjectType::Dictionary(dict));
        assert_eq!(resolve_dynamic_block_definition(&doc, parent), Some(parent));

        let tagged = add_block(&mut doc, "*U1");
        doc.set_object_xdata_record(
            tagged,
            ExtendedDataRecord {
                application_name: "AcDbBlockRepBTag".into(),
                values: vec![XDataValue::Handle(parent)],
            },
        );
        assert!(!doc.app_ids.contains("AcDbBlockRepBTag"));
        assert_eq!(resolve_dynamic_block_definition(&doc, tagged), Some(parent));

        let evaluated = doc.create_evaluated_block(parent).unwrap();
        assert!(doc.object_xdata(evaluated).is_none());
        assert_eq!(resolve_dynamic_block_definition(&doc, evaluated), Some(parent));
    }

    #[test]
    fn static_insert_fast_path_preserves_a_sibling_representation() {
        use acadrust::objects::{Dictionary, ObjectType};

        let mut doc = CadDocument::new();
        let parent = add_block(&mut doc, "Parent");
        let raw = add_block(&mut doc, "*U1");
        doc.add_entity(insert_entity(Insert::new("*U1", Vector3::ZERO))).unwrap();
        assert_eq!(resolve_dynamic_block_definition(&doc, raw), None);

        let mut sibling = Insert::new("*U1", Vector3::ZERO);
        let mut dict = Dictionary::new();
        dict.handle = doc.allocate_handle();
        sibling.common.xdictionary_handle = Some(dict.handle);
        dict.owner = doc.add_entity(insert_entity(sibling)).unwrap();
        doc.block_representations.insert(dict.handle, parent);
        doc.objects.insert(dict.handle, ObjectType::Dictionary(dict));
        assert_eq!(doc.dynamic_block_definition(raw), Some(parent));
        assert_eq!(resolve_dynamic_block_definition(&doc, raw), Some(parent));
    }

    /// #1614: a representation or `AcDbBlockRepBTag` left stale on an INSERT of a named record
    /// never replaces that record (whatever the INSERT's spelling), while the same tag on an
    /// INSERT of an anonymous record (`*U...`, or another `*` spelling such as `*B9`) is its
    /// recovered parent.
    #[test]
    fn canonical_definition_ignores_stale_tags_on_named_inserts() {
        use acadrust::objects::{
            BlockRepresentationData, Dictionary, DynamicBlockData, DynamicBlockObject, ObjectType,
        };
        use acadrust::tables::AppId;
        use acadrust::xdata::{ExtendedDataRecord, XDataValue};

        let mut doc = CadDocument::new();
        let other = add_block(&mut doc, "OTHER");
        let named = add_block(&mut doc, "STATIC_BLK");
        add_block(&mut doc, "*U1");
        // Anonymous variant spelled without the `*U` prefix (the real annotation sheet places
        // `*B8`..`*B11` variants of its dynamic `Drawing Title`): still an anonymous instance.
        add_block(&mut doc, "*B9");
        let mut app = AppId::new("AcDbBlockRepBTag");
        app.handle = doc.allocate_handle();
        doc.app_ids.add(app).unwrap();

        let add_tagged = |doc: &mut CadDocument, name: &str| {
            let mut ins = Insert::new(name, Vector3::ZERO);
            ins.common.extended_data.add_record(ExtendedDataRecord {
                application_name: "AcDbBlockRepBTag".into(),
                values: vec![XDataValue::Handle(other)],
            });
            doc.add_entity(insert_entity(ins)).unwrap()
        };
        let add_represented = |doc: &mut CadDocument, name: &str| {
            let xdict_h = doc.allocate_handle();
            let rep_h = doc.allocate_handle();
            let mut ins = Insert::new(name, Vector3::ZERO);
            ins.common.xdictionary_handle = Some(xdict_h);
            let ins_h = doc.add_entity(insert_entity(ins)).unwrap();
            let mut xdict = Dictionary::new();
            xdict.handle = xdict_h;
            xdict.owner = ins_h;
            xdict.add_entry("AcDbBlockRepresentation", rep_h);
            doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));
            doc.objects.insert(
                rep_h,
                ObjectType::DynamicBlock(DynamicBlockObject {
                    handle: rep_h,
                    owner: xdict_h,
                    data: DynamicBlockData::Representation(BlockRepresentationData {
                        flags: 0,
                        block: other,
                    }),
                    ..Default::default()
                }),
            );
            ins_h
        };
        let cases = [
            ("STATIC_BLK", add_tagged(&mut doc, "STATIC_BLK"), named),
            ("static_blk", add_tagged(&mut doc, "static_blk"), named),
            ("STATIC_BLK rep", add_represented(&mut doc, "STATIC_BLK"), named),
            ("*U1", add_tagged(&mut doc, "*U1"), other),
            ("*u1", add_tagged(&mut doc, "*u1"), other),
            ("*U1 rep", add_represented(&mut doc, "*U1"), other),
            ("*B9", add_tagged(&mut doc, "*B9"), other),
            ("*B9 rep", add_represented(&mut doc, "*B9"), other),
        ];
        for (label, ins_h, expected) in cases {
            let Some(EntityType::Insert(ins)) = doc.get_entity(ins_h) else {
                panic!("{label}: insert missing");
            };
            assert_eq!(
                resolve_canonical_definition_handle(&doc, ins),
                Some(expected),
                "{label}"
            );
        }
    }

    #[test]
    fn test_as_insert_and_minsert_cell_expansion() {
        let mut doc = CadDocument::new();
        let line = EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0));
        assert!(!is_insert(&line));
        assert!(as_insert(&line).is_none());

        let mut ins = Insert::new("MY_BLK", Vector3::new(100.0, 200.0, 0.0));
        ins.row_count = 2;
        ins.column_count = 3;
        ins.row_spacing = 50.0;
        ins.column_spacing = 40.0;
        let ent = EntityType::Insert(ins);
        assert!(is_insert(&ent));
        let ins_ref = as_insert(&ent).unwrap();
        let (se3, trunc) = expand_insert_cells_se3(ins_ref, Vector3::ZERO, None, MAX_MINSERT_DIM);
        assert!(!trunc);
        assert_eq!(se3.len(), 6);
        assert!((se3[5].cell_origin[0] - 180.0).abs() < 1e-6);
        assert!((se3[5].cell_origin[1] - 250.0).abs() < 1e-6);

        let cells = expand_insert_cells(&doc, ins_ref, 64);
        assert_eq!(cells.len(), 6);
        assert!((cells[5].cell_origin[0] - 180.0).abs() < 1e-6);
        assert!((cells[5].cell_origin[1] - 250.0).abs() < 1e-6);
        let _ = doc.add_entity(ent);
    }

    #[test]
    fn test_se3_flipped_ocs_normal_minsert_cell() {
        let mut ins = Insert::new("MIRROR_BLK", Vector3::new(10.0, 20.0, 0.0));
        ins.normal = Vector3::new(0.0, 0.0, -1.0);
        let (cells, _) = expand_insert_cells_se3(&ins, Vector3::ZERO, None, MAX_MINSERT_DIM);
        assert_eq!(cells.len(), 1);
        // Under OCS normal (0,0,-1), local (+5, +3) maps to (-15, +23) in WCS
        let p = cells[0].mat4.apply_xy(5.0, 3.0);
        assert!((p.0 - (-15.0)).abs() < 1e-9);
        assert!((p.1 - 23.0).abs() < 1e-9);
    }

    /// #1371: attached ATTRIBs get their own window envelope. A window on any cell's ATTRIB copy
    /// still finds that cell and every cell either envelope places in it, while a far ATTRIB no
    /// longer stretches one merged envelope over most of the grid, also below a mirrored parent.
    #[test]
    fn window_cells_bound_attached_attribs_in_their_own_envelope() {
        let mut ins = Insert::new("GRID", Vector3::new(11.0, 23.0, 0.0));
        ins.row_count = 10;
        ins.column_count = 10;
        ins.row_spacing = 20.0;
        ins.column_spacing = 30.0;
        ins.rotation = 0.3;
        let base = Vector3::ZERO;
        let content = [Vector3::new(-1.0, -1.0, 0.0), Vector3::new(1.0, 1.0, 0.0)];
        let attrib = [Vector3::new(500.0, 0.0, 0.0), Vector3::new(507.0, 2.5, 0.0)];
        let mut outer = Insert::new("OUTER", Vector3::new(-900.0, 700.0, 0.0));
        outer.rotation = 1.0;
        outer.set_x_scale(-1.25);
        outer.set_y_scale(1.25);
        let nested = Mat4::from_insert_cell(&outer, Vector3::ZERO, 0, 0, None);
        let placed_box = |m: &Mat4, pts: &[Vector3]| {
            let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
            for p in pts {
                let (x, y) = m.apply_xy(p.x, p.y);
                b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
            }
            b
        };
        let hits = |b: [f64; 4], w: [f64; 4]| b[0] <= w[2] && b[2] >= w[0] && b[1] <= w[3] && b[3] >= w[1];
        let mut with_base = content.to_vec();
        with_base.push(base);
        let merged_points: Vec<Vector3> = content.iter().chain(&attrib).copied().collect();
        for parent in [Mat4::IDENTITY, nested] {
            for (r, c) in [(9u16, 9u16), (4, 7), (0, 0)] {
                let at = parent.mul(&Mat4::from_insert_cell(&ins, base, r, c, None));
                let window = placed_box(&at, &attrib);
                let got: Vec<(u16, u16)> = placed_window_cells_with_attribs(
                    &ins, base, &content, &attrib, window, 1e12, parent,
                )
                .expect("planar grid")
                .iter()
                .map(|cell| (cell.row, cell.col))
                .collect();
                let label = format!("parent={:?} cell=({r},{c})", parent != Mat4::IDENTITY);
                assert!(got.windows(2).all(|w| w[0] < w[1]), "{label}: row-major, no duplicates");
                assert!(got.contains(&(r, c)), "{label}: the cell whose ATTRIB is in the window");
                for row in 0..10u16 {
                    for col in 0..10u16 {
                        let m = parent.mul(&Mat4::from_insert_cell(&ins, base, row, col, None));
                        if hits(placed_box(&m, &with_base), window) || hits(placed_box(&m, &attrib), window) {
                            assert!(got.contains(&(row, col)), "{label}: lost ({row},{col})");
                        }
                    }
                }
                assert!(got.len() <= 16, "{label}: {} candidates", got.len());
                let merged = placed_window_cells(&ins, base, &merged_points, window, 1e12, parent)
                    .expect("planar grid");
                if (r, c) != (9, 9) {
                    assert!(got.len() < merged.len(), "{label}: {} vs merged {}", got.len(), merged.len());
                }
            }
            // Joint envelope (#1371 instance rows): a window in the gap between cell (5, 5)'s
            // content and its ATTRIB copy still finds that cell, and single-cell leaves keep the
            // search exact below an identity parent (conservative below a placed one).
            let mut joint_points = merged_points.clone();
            joint_points.push(base);
            let at = parent.mul(&Mat4::from_insert_cell(&ins, base, 5, 5, None));
            let (gx, gy) = at.apply_xy(250.0, 0.5);
            let gap = [gx - 0.5, gy - 0.5, gx + 0.5, gy + 0.5];
            let joint: Vec<(u16, u16)> = placed_window_cells(&ins, base, &merged_points, gap, 1e12, parent)
                .expect("planar grid")
                .iter()
                .map(|cell| (cell.row, cell.col))
                .collect();
            assert!(joint.contains(&(5, 5)), "gap window lost its cell: {joint:?}");
            for row in 0..10u16 {
                for col in 0..10u16 {
                    let m = parent.mul(&Mat4::from_insert_cell(&ins, base, row, col, None));
                    let b = placed_box(&m, &joint_points);
                    if hits(b, gap) {
                        assert!(joint.contains(&(row, col)), "joint search lost ({row},{col})");
                    } else if parent == Mat4::IDENTITY {
                        let grown = [b[0] - 1e-6, b[1] - 1e-6, b[2] + 1e-6, b[3] + 1e-6];
                        if !hits(grown, gap) {
                            assert!(!joint.contains(&(row, col)), "joint search kept ({row},{col})");
                        }
                    }
                }
            }
            // No ATTRIBs: identical to the plain content-only search.
            let window = [0.0, 0.0, 60.0, 60.0];
            let plain: Vec<(u16, u16)> = placed_window_cells(&ins, base, &content, window, 1e12, parent)
                .expect("planar grid")
                .iter()
                .map(|cell| (cell.row, cell.col))
                .collect();
            let none: Vec<(u16, u16)> =
                placed_window_cells_with_attribs(&ins, base, &content, &[], window, 1e12, parent)
                    .expect("planar grid")
                    .iter()
                    .map(|cell| (cell.row, cell.col))
                    .collect();
            assert_eq!(plain, none);
        }
    }

    #[test]
    fn test_check_block_expand_cycle_and_depth_guards() {
        let stack = vec!["A".to_string(), "B".to_string()];
        assert_eq!(check_block_expand(0, "", &stack), BlockExpandGuard::EmptyName);
        assert_eq!(
            check_block_expand(MAX_BLOCK_DEPTH, "C", &stack),
            BlockExpandGuard::DepthExceeded
        );
        assert_eq!(
            check_block_expand(2, "a", &stack),
            BlockExpandGuard::CycleDetected
        );
        assert_eq!(check_block_expand(2, "C", &stack), BlockExpandGuard::Allow);
    }

    #[test]
    fn test_scene_walker_sort_order_layer_color_nonplot_and_annotative() {
        use acadrust::entities::Text;
        use acadrust::objects::{ObjectType, SortEntitiesTable};
        use acadrust::tables::{BlockRecord, Layer};
        use acadrust::{Color, Handle};

        let mut doc = CadDocument::new();
        let mut l_noplot = Layer::new("NOPLOT_LY");
        l_noplot.is_plottable = false;
        l_noplot.color = Color::Index(3);
        doc.layers.add(l_noplot).unwrap();

        let mut l_hid = Layer::new("FROZEN_LY");
        l_hid.flags.frozen = true;
        doc.layers.add(l_hid).unwrap();

        let make_text = |val: &str, x: f64, y: f64, h: f64| {
            let mut t = Text::new();
            t.value = val.to_string();
            t.insertion_point = Vector3::new(x, y, 0.0);
            t.height = h;
            t
        };

        let mut br = BlockRecord::new("ANNO_BLK");
        let br_h = doc.allocate_handle();
        br.handle = br_h;
        let mut t1 = make_text("FIRST", 10.0, 0.0, 2.5);
        t1.common.layer = "0".to_string();
        t1.common.color = Color::ByBlock;
        let h_t1 = doc.add_entity(EntityType::Text(t1)).unwrap();

        let mut t2 = make_text("SECOND", 20.0, 0.0, 2.5);
        t2.common.layer = "0".to_string();
        t2.common.color = Color::ByLayer;
        let h_t2 = doc.add_entity(EntityType::Text(t2)).unwrap();

        let mut t_hid = make_text("HIDDEN", 30.0, 0.0, 2.5);
        t_hid.common.layer = "FROZEN_LY".to_string();
        let h_hid = doc.add_entity(EntityType::Text(t_hid)).unwrap();

        br.entity_handles.extend([h_t1, h_t2, h_hid]);
        doc.block_records.add(br).unwrap();

        // Reverse draw order inside block: h_t2 before h_t1
        let st_h = doc.allocate_handle();
        let mut st = SortEntitiesTable::for_block(br_h);
        st.handle = st_h;
        st.add_entry(h_t2, Handle::new(1));
        st.add_entry(h_t1, Handle::new(2));
        doc.objects.insert(st_h, ObjectType::SortEntitiesTable(st));

        let mut ins = Insert::new("ANNO_BLK", Vector3::new(100.0, 200.0, 0.0));
        ins.common.layer = "NOPLOT_LY".to_string();
        ins.common.color = Color::Index(5);
        let h_ins = doc.add_entity(EntityType::Insert(ins)).unwrap();
        let root_ents = vec![doc.get_entity(h_ins).unwrap()];
        let layer_states = build_layer_states(&doc);
        let sort_index = crate::sort_order::SortOrderIndex::build(&doc);

        struct AnnoHook {
            rot_handle: Handle,
        }
        impl<'a> WalkHooks<'a> for AnnoHook {
            fn eval_annotative(
                &mut self,
                _doc: &'a CadDocument,
                entity: &'a EntityType,
                _depth: usize,
                _space: &str,
            ) -> Option<crate::mat2d::KernelMat2D> {
                if entity.common().handle == self.rot_handle {
                    // 90 deg rotation + 2x scale + translation
                    Some(crate::mat2d::KernelMat2D {
                        a: 0.0,
                        b: -2.0,
                        c: 2.0,
                        d: 0.0,
                        tx: 5.0,
                        ty: 10.0,
                    })
                } else {
                    Some(crate::mat2d::KernelMat2D::identity())
                }
            }
        }

        struct RecSink {
            visited: Vec<(String, String, u16, bool, f64, f64, Vec<String>)>,
        }
        impl<'a> SceneSink<'a> for RecSink {
            fn on_entity(&mut self, v: &EntityVisit<'a, '_>) -> WalkControl {
                if let EntityType::Text(t) = v.entity {
                    let (wx, wy) = v.mat2d.apply(t.insertion_point.x, t.insertion_point.y);
                    self.visited.push((
                        t.value.clone(),
                        v.effective_layer.to_string(),
                        v.color.0,
                        v.nonplot_in_source,
                        wx,
                        wy,
                        v.block_path.to_vec(),
                    ));
                }
                WalkControl::Continue
            }
        }

        let mut walker = SceneWalker::new(WalkOptions::default()).with_sort_index(&sort_index);
        let mut hooks = AnnoHook { rot_handle: h_t1 };
        let mut sink = RecSink {
            visited: Vec::new(),
        };
        let ms_h = doc.block_records.get("*Model_Space").unwrap().handle;
        let outcome = walker.walk_entities(
            &doc,
            ms_h,
            &root_ents,
            &layer_states,
            Mat4::IDENTITY,
            "Model",
            &mut hooks,
            &mut sink,
        );
        assert!(!outcome.cancelled);
        assert_eq!(sink.visited.len(), 2);
        // Draw order puts SECOND before FIRST
        assert_eq!(sink.visited[0].0, "SECOND");
        assert_eq!(sink.visited[0].1, "NOPLOT_LY"); // layer 0 inherits parent
        assert_eq!(sink.visited[0].2, 3); // ByLayer -> NOPLOT_LY aci 3
        assert!(sink.visited[0].3); // nonplot inherited
        assert!((sink.visited[0].4 - 120.0).abs() < 1e-9);
        assert!((sink.visited[0].5 - 200.0).abs() < 1e-9);
        assert_eq!(sink.visited[0].6, vec!["ANNO_BLK".to_string()]);

        assert_eq!(sink.visited[1].0, "FIRST");
        assert_eq!(sink.visited[1].2, 5); // ByBlock -> parent insert aci 5
        // (10, 0) under [[0,-2],[2,0]]+(5,10) -> (5, 30), then +(100,200) -> (105, 230)
        assert!((sink.visited[1].4 - 105.0).abs() < 1e-9);
        assert!((sink.visited[1].5 - 230.0).abs() < 1e-9);
    }

    #[test]
    fn test_scene_walker_xclip_attribs_cancel_xref_and_viewport() {
        use acadrust::entities::{AttributeEntity, Text, Viewport};
        use acadrust::tables::{BlockRecord, Layer};

        let mut doc = CadDocument::new();
        let mut vp_layer = Layer::new("VP_FRAME");
        vp_layer.flags.frozen = true; // Hidden viewport border must still project ModelSpace
        doc.layers.add(vp_layer).unwrap();

        let mut br = BlockRecord::new("CLIPPED_BLK");
        let mut inner_t = Text::new();
        inner_t.value = "INNER".to_string();
        inner_t.height = 2.0;
        let h_child = doc.add_entity(EntityType::Text(inner_t)).unwrap();
        // Remove block-local entity from *Model_Space (add_entity appends to *Model_Space)
        doc.block_records
            .get_mut("*Model_Space")
            .unwrap()
            .entity_handles
            .retain(|&h| h != h_child);
        br.entity_handles.push(h_child);
        doc.block_records.add(br).unwrap();

        let mut ins = Insert::new("CLIPPED_BLK", Vector3::new(50.0, 50.0, 0.0));
        let mut att = AttributeEntity::new("TAG".to_string(), "TAG_A".to_string());
        att.insertion_point = Vector3::new(500.0, 500.0, 0.0);
        ins.attributes.push(att);
        // h_ins lives in *Model_Space (automatically registered by add_entity)
        let _h_ins = doc.add_entity(EntityType::Insert(ins)).unwrap();

        let mut vp = Viewport::new();
        vp.id = 2;
        vp.common.layer = "VP_FRAME".to_string();
        let h_vp = doc.add_entity(EntityType::Viewport(Box::new(vp))).unwrap();
        doc.block_records
            .get_mut("*Model_Space")
            .unwrap()
            .entity_handles
            .retain(|&h| h != h_vp);

        // XREF child document (add_entity registers h_xr_txt into xref *Model_Space)
        let mut xref_doc = CadDocument::new();
        let mut xr_t = Text::new();
        xr_t.value = "FROM_XREF".to_string();
        xr_t.insertion_point = Vector3::new(3.0, 4.0, 0.0);
        xr_t.height = 1.0;
        let _h_xr_txt = xref_doc.add_entity(EntityType::Text(xr_t)).unwrap();
        let xref_layers = build_layer_states(&xref_doc);

        let mut xr_br = BlockRecord::new("EXT_REF");
        xr_br.flags.is_xref = true;
        doc.block_records.add(xr_br).unwrap();
        let h_xr_ins = doc
            .add_entity(EntityType::Insert(Insert::new(
                "EXT_REF",
                Vector3::new(10.0, 20.0, 0.0),
            )))
            .unwrap();
        // Place XREF insert only in PaperSpace list, not in *Model_Space
        doc.block_records
            .get_mut("*Model_Space")
            .unwrap()
            .entity_handles
            .retain(|&h| h != h_xr_ins);

        let layer_states = build_layer_states(&doc);
        let ents = vec![
            doc.get_entity(h_vp).unwrap(),
            doc.get_entity(h_xr_ins).unwrap(),
        ];

        struct FullHooks<'a> {
            xref_doc: &'a CadDocument,
            xref_layers: &'a HashMap<String, LayerState>,
            cancel_after: usize,
            polls: usize,
        }
        impl<'a> WalkHooks<'a> for FullHooks<'a> {
            fn is_cancelled(&mut self) -> bool {
                self.polls += 1;
                self.polls > self.cancel_after
            }
            fn resolve_xclip(&mut self, q: &XClipQuery<'a, '_>) -> Option<WalkXClip> {
                if q.insert.block_name == "CLIPPED_BLK" {
                    Some(WalkXClip {
                        polygon: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]],
                        inverted: false,
                    })
                } else {
                    None
                }
            }
            fn resolve_xref(
                &mut self,
                _doc: &'a CadDocument,
                ins: &'a Insert,
                _br: &'a BlockRecord,
            ) -> Option<XrefSubDoc<'a>> {
                if ins.block_name == "EXT_REF" {
                    Some(XrefSubDoc {
                        doc: self.xref_doc,
                        layer_states: self.xref_layers,
                        sort_index: None,
                        insbase: Vector3::ZERO,
                        block_name: "*Model_Space",
                        source_id: 42,
                    })
                } else {
                    None
                }
            }
            fn resolve_viewport(
                &mut self,
                _doc: &'a CadDocument,
                vp: &'a Viewport,
                _space: &str,
            ) -> Option<ViewportWalkSpec> {
                Some(ViewportWalkSpec {
                    vp_id: vp.id,
                    space_tag: format!("Layout1:VP{}", vp.id),
                    model_block_name: "*Model_Space".to_string(),
                    vp_mat: Mat4::IDENTITY,
                    layer_states: None,
                    vp_frozen: None,
                    clips: vec![WalkXClip {
                        polygon: vec![[0.0, 0.0], [1000.0, 0.0], [1000.0, 1000.0], [0.0, 1000.0]],
                        inverted: false,
                    }],
                })
            }
        }

        struct AuditSink {
            clip_depth: usize,
            max_clip_depth: usize,
            attrib_clip_depth: Option<usize>,
            inner_clip_depth: Option<usize>,
            xref_texts: Vec<String>,
            vp_entered: bool,
            vp_left: bool,
        }
        impl<'a> SceneSink<'a> for AuditSink {
            fn on_viewport_enter(&mut self, _vp: &'a Viewport, _space_tag: &str) {
                self.vp_entered = true;
            }
            fn on_viewport_leave(&mut self, _vp: &'a Viewport) {
                self.vp_left = true;
            }
            fn on_push_xclip(&mut self, _clip: WalkXClip) {
                self.clip_depth += 1;
                self.max_clip_depth = self.max_clip_depth.max(self.clip_depth);
            }
            fn on_pop_xclip(&mut self) {
                self.clip_depth -= 1;
            }
            fn on_insert_attrib(&mut self, _v: &AttribVisit<'a, '_>) {
                // Must be delivered with ONLY outer viewport clip active (depth 1), NOT block XCLIP (depth 2)
                self.attrib_clip_depth = Some(self.clip_depth);
            }
            fn on_entity(&mut self, v: &EntityVisit<'a, '_>) -> WalkControl {
                if let EntityType::Text(t) = v.entity {
                    if t.value == "INNER" {
                        self.inner_clip_depth = Some(self.clip_depth);
                    } else if t.value == "FROM_XREF" {
                        self.xref_texts.push(t.value.clone());
                    }
                }
                WalkControl::Continue
            }
        }

        let mut walker = SceneWalker::new(WalkOptions::default());
        let mut hooks = FullHooks {
            xref_doc: &xref_doc,
            xref_layers: &xref_layers,
            cancel_after: 10_000,
            polls: 0,
        };
        let mut sink = AuditSink {
            clip_depth: 0,
            max_clip_depth: 0,
            attrib_clip_depth: None,
            inner_clip_depth: None,
            xref_texts: Vec::new(),
            vp_entered: false,
            vp_left: false,
        };
        let ps_h = doc.block_records.get("*Paper_Space").unwrap().handle;
        let out = walker.walk_entities(
            &doc,
            ps_h,
            &ents,
            &layer_states,
            Mat4::IDENTITY,
            "Layout1",
            &mut hooks,
            &mut sink,
        );
        assert!(!out.cancelled);
        assert!(sink.vp_entered && sink.vp_left);
        assert_eq!(sink.clip_depth, 0, "XCLIP stack must remain strictly balanced");
        assert_eq!(sink.attrib_clip_depth, Some(1), "ATTRIB must NOT see own block XCLIP");
        assert_eq!(sink.inner_clip_depth, Some(2), "Block child must see VP clip + own block XCLIP");
        assert_eq!(sink.xref_texts, vec!["FROM_XREF".to_string()]);

        // Cooperative cancellation must leave clip stack balanced
        let mut cancel_hooks = FullHooks {
            xref_doc: &xref_doc,
            xref_layers: &xref_layers,
            cancel_after: 2,
            polls: 0,
        };
        let mut cancel_sink = AuditSink {
            clip_depth: 0,
            max_clip_depth: 0,
            attrib_clip_depth: None,
            inner_clip_depth: None,
            xref_texts: Vec::new(),
            vp_entered: false,
            vp_left: false,
        };
        let cancel_out = walker.walk_entities(
            &doc,
            ps_h,
            &ents,
            &layer_states,
            Mat4::IDENTITY,
            "Layout1",
            &mut cancel_hooks,
            &mut cancel_sink,
        );
        assert!(cancel_out.cancelled);
        assert_eq!(cancel_sink.clip_depth, 0, "Cancelled walk must keep clip stack balanced");
    }

    #[test]
    fn walk_options_default_caps_expanded_entities_and_stops_binary_tree_walk() {
        assert_eq!(WalkOptions::default().max_entities, DEFAULT_MAX_EXPANDED_ENTITIES);

        let mut doc = CadDocument::new();
        let mut prev = "B0".to_string();
        let mut b0 = acadrust::tables::BlockRecord::new("B0");
        let line = acadrust::entities::Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        let lh = doc.add_entity(EntityType::Line(line)).expect("add leaf line");
        b0.entity_handles.push(lh);
        doc.block_records.add(b0).expect("add B0");
        for i in 1..=20usize {
            let name = format!("B{i}");
            let mut br = acadrust::tables::BlockRecord::new(&name);
            for dx in [0.0, 1.0] {
                let mut ins = acadrust::entities::Insert::new(
                    &prev,
                    acadrust::types::Vector3::new(dx, 0.0, 0.0),
                );
                ins.common.handle = acadrust::Handle::NULL;
                let ih = doc.add_entity(EntityType::Insert(ins)).expect("add insert");
                br.entity_handles.push(ih);
            }
            doc.block_records.add(br).expect("add block");
            prev = name;
        }
        let root_ins = acadrust::entities::Insert::new(
            &prev,
            acadrust::types::Vector3::new(0.0, 0.0, 0.0),
        );
        let rh = doc
            .add_entity(EntityType::Insert(root_ins))
            .expect("add root insert");
        let root = doc.get_entity(rh).expect("root entity");
        let ents = [root];
        let layer_states = build_layer_states(&doc);
        let mut walker = SceneWalker::new(WalkOptions {
            max_entities: 1_024,
            ..WalkOptions::default()
        });
        struct NoopSink;
        impl<'a> SceneSink<'a> for NoopSink {
            fn on_entity(&mut self, _: &EntityVisit<'a, '_>) -> WalkControl {
                WalkControl::Continue
            }
        }
        let mut hooks = DefaultWalkHooks;
        let mut sink = NoopSink;
        let out = walker.walk_entities(
            &doc,
            acadrust::Handle::NULL,
            &ents,
            &layer_states,
            Mat4::IDENTITY,
            "Model",
            &mut hooks,
            &mut sink,
        );
        assert!(out.truncated);
        assert!(out.budget_exhausted);
        assert!(out.entities_visited <= 1_024);
    }

    #[test]
    fn unresolved_inserts_are_counted_without_marking_the_walk_truncated() {
        let mut doc = CadDocument::new();
        let mut leaf = acadrust::tables::BlockRecord::new("LEAF");
        leaf.entity_handles.push(
            doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0)))
                .expect("leaf line"),
        );
        doc.block_records.add(leaf).expect("add LEAF");
        let mut outer = acadrust::tables::BlockRecord::new("OUTER");
        for name in ["LEAF", "MISSING_NESTED"] {
            let mut ins = Insert::new(name, Vector3::ZERO);
            ins.common.handle = acadrust::Handle::NULL;
            outer
                .entity_handles
                .push(doc.add_entity(EntityType::Insert(ins)).expect("nested insert"));
        }
        doc.block_records.add(outer).expect("add OUTER");
        let roots: Vec<_> = ["OUTER", "OUTER", "MISSING_TOP", "missing_top", "LEAF"]
            .into_iter()
            .map(|name| {
                doc.add_entity(EntityType::Insert(Insert::new(name, Vector3::ZERO)))
                    .expect("root insert")
            })
            .collect();
        let ents: Vec<_> = roots
            .iter()
            .map(|h| doc.get_entity(*h).expect("root entity"))
            .collect();

        #[derive(Default)]
        struct CountSink {
            lines: usize,
            unresolved_skips: usize,
            other_skips: usize,
        }
        impl<'a> SceneSink<'a> for CountSink {
            fn on_entity(&mut self, v: &EntityVisit<'a, '_>) -> WalkControl {
                if matches!(v.entity, EntityType::Line(_)) {
                    self.lines += 1;
                }
                WalkControl::Continue
            }
            fn on_skip(&mut self, _: &'a EntityType, _: usize, _: &str, reason: WalkSkipReason) {
                if reason == WalkSkipReason::UnresolvedBlock {
                    self.unresolved_skips += 1;
                } else {
                    self.other_skips += 1;
                }
            }
        }
        let layer_states = build_layer_states(&doc);
        let mut walker = SceneWalker::new(WalkOptions::default());
        let mut sink = CountSink::default();
        let out = walker.walk_entities(
            &doc,
            acadrust::Handle::NULL,
            &ents,
            &layer_states,
            Mat4::IDENTITY,
            "Model",
            &mut DefaultWalkHooks,
            &mut sink,
        );
        // Every resolvable reference still expands: OUTER x2 -> LEAF, plus the root LEAF.
        assert_eq!(sink.lines, 3);
        assert_eq!((sink.unresolved_skips, sink.other_skips), (4, 0));
        assert_eq!(out.unresolved_blocks.count, 4);
        assert_eq!(out.unresolved_blocks.names, ["MISSING_NESTED", "MISSING_TOP"]);
        assert!(!out.truncated, "dangling references are not a traversal limit");
        assert!(!out.budget_exhausted && !out.cancelled);
        assert_eq!((out.depth_truncated_count, out.cycle_refs_count), (0, 0));

        // A real limit hit alongside a dangling reference keeps both signals independent.
        let mut capped = SceneWalker::new(WalkOptions {
            max_depth: 1,
            ..WalkOptions::default()
        });
        let out = capped.walk_entities(
            &doc,
            acadrust::Handle::NULL,
            &ents,
            &layer_states,
            Mat4::IDENTITY,
            "Model",
            &mut DefaultWalkHooks,
            &mut CountSink::default(),
        );
        assert!(out.truncated && out.depth_truncated_count > 0);
        assert_eq!(out.unresolved_blocks.count, 2, "nested refs sit below the depth cap");
    }

    #[test]
    fn unresolved_inserts_are_keyed_by_every_layer_on_their_path() {
        let mut doc = CadDocument::new();
        let mut outer = acadrust::tables::BlockRecord::new("OUTER");
        for (name, layer) in [("MISSING_INHERIT", "0"), ("MISSING_EXPLICIT", "Doors")] {
            let mut ins = Insert::new(name, Vector3::ZERO);
            ins.common.handle = acadrust::Handle::NULL;
            ins.common.layer = layer.into();
            outer
                .entity_handles
                .push(doc.add_entity(EntityType::Insert(ins)).expect("nested insert"));
        }
        doc.block_records.add(outer).expect("add OUTER");
        let roots: Vec<_> = [("OUTER", "Walls"), ("MISSING_TOP", "WALLS"), ("MISSING_ZERO", "0")]
            .into_iter()
            .map(|(name, layer)| {
                let mut ins = Insert::new(name, Vector3::ZERO);
                ins.common.layer = layer.into();
                doc.add_entity(EntityType::Insert(ins)).expect("root insert")
            })
            .collect();
        let ents: Vec<_> = roots
            .iter()
            .map(|h| doc.get_entity(*h).expect("root entity"))
            .collect();
        struct NoSink;
        impl<'a> SceneSink<'a> for NoSink {
            fn on_entity(&mut self, _: &EntityVisit<'a, '_>) -> WalkControl {
                WalkControl::Continue
            }
        }
        let layer_states = build_layer_states(&doc);
        let mut walker = SceneWalker::new(WalkOptions::default());
        let out = walker.walk_entities(
            &doc,
            acadrust::Handle::NULL,
            &ents,
            &layer_states,
            Mat4::IDENTITY,
            "Model",
            &mut DefaultWalkHooks,
            &mut NoSink,
        );
        let refs = out.unresolved_blocks;
        assert_eq!(refs.count, 4);
        // A nested reference is gated by OUTER's layer as well as its own: a layer-0 child
        // inherits OUTER's layer (one gate), an explicit-layer child keeps both. Case variants
        // share one key.
        let key = |gates: &[&str]| gates.iter().map(|g| g.to_string()).collect::<Vec<_>>();
        let expected: std::collections::BTreeMap<Vec<String>, usize> = [
            (key(&["0"]), 1),
            (key(&["doors", "walls"]), 1),
            (key(&["walls"]), 2),
        ]
        .into();
        assert_eq!(refs.gate_layers, expected);
        let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<HashSet<_>>();
        assert_eq!(refs.hidden_by(&HashSet::new()), 0);
        // Freezing Walls skips OUTER and MISSING_TOP, so MISSING_INHERIT, MISSING_EXPLICIT and
        // MISSING_TOP are all out of reach; only MISSING_ZERO on layer 0 remains.
        assert_eq!(refs.hidden_by(&set(&["walls"])), 3);
        // Freezing Doors hides only the explicit child; OUTER and its layer-0 child still walk.
        assert_eq!(refs.hidden_by(&set(&["doors"])), 1);
        assert_eq!(refs.hidden_by(&set(&["walls", "doors"])), 3);
        assert_eq!(refs.hidden_by(&set(&["0", "doors", "walls"])), 4);
        assert_eq!(refs.hidden_by(&set(&["0"])), 1);
        assert_eq!(refs.hidden_by(&set(&["other"])), 0);

        // The walker agrees: a viewport walk freezing the same layers reaches exactly the rest.
        let cases: [&[&str]; 5] = [&["walls"], &["doors"], &["walls", "doors"], &["0"], &["other"]];
        for frozen in cases {
            let vp_frozen = set(frozen);
            let mut vp_walker = SceneWalker::new(WalkOptions::default());
            let mut rt = WalkRuntime::new(vp_walker.opts.max_depth, vp_walker.opts.track_paths);
            let env = WalkDocEnv {
                doc: &doc,
                layer_states: &layer_states,
                vp_frozen: Some(&vp_frozen),
                sort_index: None,
                space: "Model",
            };
            let inherit = WalkInheritCtx {
                mat: Mat4::IDENTITY,
                parent_layer: "",
                parent_color: (7, None),
                parent_layer_color: (7, None),
                parent_nonplot: false,
                depth: 0,
            };
            for &e in &ents {
                let (hooks, sink) = (&mut DefaultWalkHooks, &mut NoSink);
                vp_walker.visit_entity_rec(&env, e, inherit, &mut rt, hooks, sink);
            }
            assert_eq!(
                rt.outcome.unresolved_blocks.count,
                refs.count - refs.hidden_by(&vp_frozen),
                "frozen={frozen:?}"
            );
        }
    }

    #[test]
    fn unresolved_refs_inside_an_xref_are_gated_by_prefixed_layers() {
        let mut refs = UnresolvedBlocks::default();
        // What the walker records for a dangling INSERT on layer Doors inside XREF `Site`, whose
        // INSERT sits on layer Walls in the host.
        refs.record("GONE", ["walls", "site|Doors"]);
        let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<HashSet<_>>();
        assert_eq!(refs.hidden_by(&set(&["site|doors"])), 1);
        assert_eq!(refs.hidden_by(&set(&["walls"])), 1);
        // The host's own Doors layer is a different layer than the XREF's.
        assert_eq!(refs.hidden_by(&set(&["doors"])), 0);
    }

    #[test]
    fn unresolved_block_layers_merge_and_stay_bounded() {
        let mut a = UnresolvedBlocks::default();
        a.record("A", ["L1"]);
        let mut b = UnresolvedBlocks::default();
        b.record("B", ["l1"]);
        b.record("B", ["L2"]);
        // Order, case and repeats of the gates collapse into one sorted key.
        b.record("C", ["L2", "l1", "L1"]);
        a.extend(b);
        assert_eq!(a.count, 4);
        let key = |gates: &[&str]| gates.iter().map(|g| g.to_string()).collect::<Vec<_>>();
        assert_eq!(a.gate_layers.get(&key(&["l1"])), Some(&2));
        assert_eq!(a.gate_layers.get(&key(&["l2"])), Some(&1));
        assert_eq!(a.gate_layers.get(&key(&["l1", "l2"])), Some(&1));
        // A reference behind two gates counts once when both are frozen.
        let both: HashSet<String> = ["l1".to_string(), "l2".to_string()].into_iter().collect();
        assert_eq!(a.hidden_by(&both), 4);

        // Gate sets past the cap stay counted but are never treated as hidden.
        let mut many = UnresolvedBlocks::default();
        for i in 0..=UnresolvedBlocks::MAX_GATE_SETS {
            many.record("X", [format!("L{i}").as_str()]);
        }
        assert_eq!(many.count, UnresolvedBlocks::MAX_GATE_SETS + 1);
        assert_eq!(many.gate_layers.len(), UnresolvedBlocks::MAX_GATE_SETS);
        let overflow: HashSet<String> =
            [format!("l{}", UnresolvedBlocks::MAX_GATE_SETS)].into_iter().collect();
        assert_eq!(many.hidden_by(&overflow), 0);
        let all: HashSet<String> =
            (0..=UnresolvedBlocks::MAX_GATE_SETS).map(|i| format!("l{i}")).collect();
        assert_eq!(many.hidden_by(&all), UnresolvedBlocks::MAX_GATE_SETS);

        // The hidden share never exceeds the total, even at saturation.
        let mut sat = UnresolvedBlocks {
            count: usize::MAX,
            ..Default::default()
        };
        sat.gate_layers.insert(key(&["a"]), usize::MAX);
        sat.gate_layers.insert(key(&["b"]), usize::MAX);
        sat.record("S", ["A"]);
        assert_eq!(sat.count, usize::MAX);
        let ab: HashSet<String> = ["a".to_string(), "b".to_string()].into_iter().collect();
        assert_eq!(sat.hidden_by(&ab), usize::MAX);
    }

    #[test]
    fn off_layer_insert_expands_explicit_layer_children_while_frozen_blocks_all() {
        let mut doc = CadDocument::new();
        let mut off_ly = acadrust::tables::Layer::new("OFF_CONT");
        off_ly.flags.off = true;
        doc.layers.add(off_ly).expect("add OFF_CONT");
        let mut frz_ly = acadrust::tables::Layer::new("FRZ_CONT");
        frz_ly.flags.frozen = true;
        doc.layers.add(frz_ly).expect("add FRZ_CONT");
        let on_ly = acadrust::tables::Layer::new("ON_CHILD");
        doc.layers.add(on_ly).expect("add ON_CHILD");

        let mut br = acadrust::tables::BlockRecord::new("MIXED");
        let mut l_zero = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        l_zero.common.layer = "0".to_string();
        br.entity_handles
            .push(doc.add_entity(EntityType::Line(l_zero)).expect("add l_zero"));
        let mut l_on = Line::from_coords(0.0, 1.0, 0.0, 1.0, 1.0, 0.0);
        l_on.common.layer = "ON_CHILD".to_string();
        br.entity_handles
            .push(doc.add_entity(EntityType::Line(l_on)).expect("add l_on"));
        doc.block_records.add(br).expect("add MIXED");

        let mut ins_off = acadrust::entities::Insert::new("MIXED", Vector3::new(0.0, 0.0, 0.0));
        ins_off.common.layer = "OFF_CONT".to_string();
        let h_off = doc.add_entity(EntityType::Insert(ins_off)).expect("add ins_off");
        let mut ins_frz = acadrust::entities::Insert::new("MIXED", Vector3::new(5.0, 0.0, 0.0));
        ins_frz.common.layer = "FRZ_CONT".to_string();
        let h_frz = doc.add_entity(EntityType::Insert(ins_frz)).expect("add ins_frz");

        struct CollectSink {
            insert_hidden: Vec<(String, bool)>,
            leaves: Vec<(String, f64)>,
        }
        impl<'a> SceneSink<'a> for CollectSink {
            fn on_insert_enter(&mut self, v: &InsertVisit<'a, '_>) -> WalkControl {
                self.insert_hidden
                    .push((v.effective_layer.to_string(), v.layer_hidden));
                WalkControl::Continue
            }
            fn on_entity(&mut self, v: &EntityVisit<'a, '_>) -> WalkControl {
                if let EntityType::Line(l) = v.entity {
                    self.leaves.push((v.effective_layer.to_string(), l.start.y));
                }
                WalkControl::Continue
            }
        }
        let ents = [
            doc.get_entity(h_off).expect("ins_off"),
            doc.get_entity(h_frz).expect("ins_frz"),
        ];
        let ls = build_layer_states(&doc);
        let mut walker = SceneWalker::new(WalkOptions::default());
        let mut hooks = DefaultWalkHooks;
        let mut sink = CollectSink {
            insert_hidden: Vec::new(),
            leaves: Vec::new(),
        };
        walker.walk_entities(&doc, acadrust::Handle::NULL, &ents, &ls, Mat4::IDENTITY, "Model", &mut hooks, &mut sink);
        assert_eq!(sink.insert_hidden, vec![("OFF_CONT".to_string(), true)]);
        assert_eq!(sink.leaves, vec![("ON_CHILD".to_string(), 1.0)]);
    }

    #[test]
    fn block_may_have_explicit_layer_keeps_xref_stubs_and_does_not_poison_cycles() {
        let mut doc = CadDocument::new();
        // Empty XREF stub must return true so OFF-layer XREF INSERTs still expand child docs.
        let mut xref = acadrust::tables::BlockRecord::new("XREF_CHILD");
        xref.flags.is_xref = true;
        doc.block_records.add(xref).expect("add xref");
        let mut cache = HashMap::new();
        let mut stack = Vec::new();
        assert!(block_may_have_explicit_layer(&doc, "XREF_CHILD", &mut cache, &mut stack));

        // Mutual cycle A -> B -> A where A has an explicit-layer entity after INSERT B:
        // checking A must NOT permanently cache `false` for B.
        let mut br_a = acadrust::tables::BlockRecord::new("CYC_A");
        let ins_b = acadrust::entities::Insert::new("CYC_B", acadrust::types::Vector3::ZERO);
        br_a.entity_handles.push(doc.add_entity(EntityType::Insert(ins_b)).expect("ins_b"));
        let mut line_on = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        line_on.common.layer = "EXPLICIT".to_string();
        br_a.entity_handles.push(doc.add_entity(EntityType::Line(line_on)).expect("line_on"));
        doc.block_records.add(br_a).expect("add A");

        let mut br_b = acadrust::tables::BlockRecord::new("CYC_B");
        let ins_a = acadrust::entities::Insert::new("CYC_A", acadrust::types::Vector3::ZERO);
        br_b.entity_handles.push(doc.add_entity(EntityType::Insert(ins_a)).expect("ins_a"));
        doc.block_records.add(br_b).expect("add B");

        cache.clear();
        stack.clear();
        assert!(block_may_have_explicit_layer(&doc, "CYC_A", &mut cache, &mut stack));
        assert!(block_may_have_explicit_layer(&doc, "CYC_B", &mut cache, &mut stack));
    }

    /// #1371: a MINSERT shows its attached ATTRIBs in every cell, moved by the rotated but
    /// unscaled row/column offset, in every emission mode and within the walker's cell caps.
    #[test]
    fn minsert_attribs_are_emitted_per_cell_at_the_rotated_unscaled_offset() {
        let mut doc = CadDocument::new();
        let mut br = acadrust::tables::BlockRecord::new("CELL");
        let leaf = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        br.entity_handles.push(doc.add_entity(EntityType::Line(leaf)).expect("leaf"));
        doc.block_records.add(br).expect("add CELL");
        let mut ins = Insert::new("CELL", Vector3::new(100.0, 50.0, 0.0));
        ins.row_count = 2;
        ins.column_count = 3;
        ins.row_spacing = 20.0;
        ins.column_spacing = 30.0;
        ins.rotation = std::f64::consts::FRAC_PI_2;
        ins.set_x_scale(2.0);
        ins.set_y_scale(2.0);
        let mut att = acadrust::entities::AttributeEntity::new("NO".to_string(), "L-01".to_string());
        att.insertion_point = Vector3::new(105.0, 50.0, 0.0);
        ins.attributes.push(att);
        let mut hidden = acadrust::entities::AttributeEntity::new("H".to_string(), "HIDE".to_string());
        hidden.flags.invisible = true;
        ins.attributes.push(hidden);
        let mut single = Insert::new("CELL", Vector3::new(0.0, 0.0, 0.0));
        let mut lone = acadrust::entities::AttributeEntity::new("NO".to_string(), "S-01".to_string());
        lone.insertion_point = Vector3::new(7.0, 8.0, 0.0);
        single.attributes.push(lone);
        let h_grid = doc.add_entity(EntityType::Insert(ins)).expect("minsert");
        let h_single = doc.add_entity(EntityType::Insert(single)).expect("single insert");
        let ls = build_layer_states(&doc);

        struct AttSink {
            skip_children: bool,
            shown: Vec<(String, f64, f64, String)>,
            mats: Vec<Mat4>,
            hidden: usize,
            culled: usize,
        }
        impl<'a> SceneSink<'a> for AttSink {
            fn on_insert_enter(&mut self, _v: &InsertVisit<'a, '_>) -> WalkControl {
                if self.skip_children {
                    WalkControl::SkipChildren
                } else {
                    WalkControl::Continue
                }
            }
            fn on_insert_attrib(&mut self, v: &AttribVisit<'a, '_>) {
                let p = v.attrib.insertion_point;
                let (x, y) = v.world_mat.apply_xy(p.x, p.y);
                let cell = v.insert_handle_path.last().cloned().unwrap_or_default();
                self.shown.push((v.attrib.value.clone(), x, y, cell));
                self.mats.push(v.world_mat);
            }
            fn on_insert_attrib_skip(
                &mut self,
                _a: &'a acadrust::entities::AttributeEntity,
                _depth: usize,
                _space: &str,
                reason: WalkSkipReason,
            ) {
                match reason {
                    WalkSkipReason::AttributeHidden => self.hidden += 1,
                    WalkSkipReason::SpatialCulled => self.culled += 1,
                    other => panic!("unexpected ATTRIB skip {other:?}"),
                }
            }
            fn on_entity(&mut self, _v: &EntityVisit<'a, '_>) -> WalkControl {
                WalkControl::Continue
            }
        }
        // Each cell's copy is pruned on its own by `should_visit_insert_attribs`.
        struct CullBelowX(f64, Vec<Mat4>);
        impl<'a> WalkHooks<'a> for CullBelowX {
            fn should_visit_insert_attribs(
                &mut self,
                _doc: &'a CadDocument,
                _ins: &'a Insert,
                cell_mat: &Mat4,
                _depth: usize,
                _space: &str,
            ) -> bool {
                self.1.push(*cell_mat);
                cell_mat.apply_xy(105.0, 50.0).0 >= self.0
            }
        }
        let run_with = |opts: WalkOptions, skip_children: bool, h: acadrust::Handle, cull: Option<&mut CullBelowX>| {
            let ents = [doc.get_entity(h).expect("insert entity")];
            let mut sink =
                AttSink { skip_children, shown: Vec::new(), mats: Vec::new(), hidden: 0, culled: 0 };
            let mut walker = SceneWalker::new(opts);
            let mut default_hooks = DefaultWalkHooks;
            let hooks: &mut dyn WalkHooks<'_> = match cull {
                Some(c) => c,
                None => &mut default_hooks,
            };
            walker.walk_entities(
                &doc,
                acadrust::Handle::NULL,
                &ents,
                &ls,
                Mat4::IDENTITY,
                "Model",
                hooks,
                &mut sink,
            );
            sink
        };
        let run = |opts: WalkOptions, skip_children: bool, h: acadrust::Handle| run_with(opts, skip_children, h, None);
        // R_z(90 deg) * (30 c, 20 r) = (-20 r, 30 c); the X/Y scale of 2 must not stretch it.
        let mut expected: Vec<(f64, f64)> = (0..2u16)
            .flat_map(|r| (0..3u16).map(move |c| (105.0 - 20.0 * f64::from(r), 50.0 + 30.0 * f64::from(c))))
            .collect();
        expected.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let modes = [
            (false, true, false),
            (true, false, false),
            (true, true, true),
            (false, true, true),
        ];
        for (after, on_skip, skip_children) in modes {
            let opts = WalkOptions {
                attribs_after_children: after,
                emit_attribs_on_skip_children: on_skip,
                ..WalkOptions::default()
            };
            let sink = run(opts, skip_children, h_grid);
            let label = format!("after={after} skip_children={skip_children}");
            assert_eq!(sink.shown.len(), 6, "{label}: one ATTRIB per cell");
            assert_eq!(sink.hidden, 6, "{label}: hidden ATTRIB skipped in every cell");
            let mut got: Vec<(f64, f64)> = sink.shown.iter().map(|s| (s.1, s.2)).collect();
            got.sort_by(|a, b| a.partial_cmp(b).unwrap());
            for (g, e) in got.iter().zip(&expected) {
                assert!((g.0 - e.0).abs() < 1e-9 && (g.1 - e.1).abs() < 1e-9, "{label}: {g:?} != {e:?}");
            }
            assert!(sink.shown.iter().all(|s| s.0 == "L-01"));
            assert_eq!(sink.mats[0], Mat4::IDENTITY, "{label}: cell (0, 0) keeps the parent matrix");
            if after && !skip_children {
                let cells: HashSet<&str> = sink.shown.iter().map(|s| s.3.as_str()).collect();
                assert_eq!(cells.len(), 6, "{label}: each ATTRIB carries its own cell path");
                assert!(cells.contains(format!("{:X}[1,2]", h_grid.value()).as_str()));
            }
        }
        // Cell caps bound the ATTRIBs exactly like the block children.
        for after in [false, true] {
            let capped = run(
                WalkOptions { attribs_after_children: after, max_minsert_cells: 1, ..WalkOptions::default() },
                false,
                h_grid,
            );
            assert_eq!(capped.shown.len(), 1, "after={after}: capped grid shows one cell");
            assert!((capped.shown[0].1 - 105.0).abs() < 1e-12 && (capped.shown[0].2 - 50.0).abs() < 1e-12);
        }
        // A plain INSERT still emits its ATTRIBs exactly once, in the unchanged parent frame.
        for after in [false, true] {
            let one = run(WalkOptions { attribs_after_children: after, ..WalkOptions::default() }, false, h_single);
            assert_eq!(one.shown.len(), 1);
            assert_eq!((one.shown[0].1, one.shown[0].2), (7.0, 8.0));
            assert_eq!(one.mats, vec![Mat4::IDENTITY]);
        }
        // In every mode row 1 (x = 85) is culled, row 0 (x = 105) stays, and hidden ATTRIBs
        // stay `AttributeHidden`.
        for (after, on_skip, skip_children) in modes {
            let opts = WalkOptions {
                attribs_after_children: after,
                emit_attribs_on_skip_children: on_skip,
                ..WalkOptions::default()
            };
            let mut hooks = CullBelowX(100.0, Vec::new());
            let sink = run_with(opts, skip_children, h_grid, Some(&mut hooks));
            let label = format!("cull after={after} skip_children={skip_children}");
            assert_eq!(hooks.1.len(), 6, "{label}: asked once per cell");
            assert_eq!(sink.shown.len(), 3, "{label}: only row 0 survives");
            assert!(sink.shown.iter().all(|s| (s.1 - 105.0).abs() < 1e-9), "{label}: {:?}", sink.shown);
            assert_eq!(sink.culled, 3, "{label}: row 1 copies reported SpatialCulled");
            assert_eq!(sink.hidden, 6, "{label}: hidden ATTRIB never reported as culled");
        }
        let mut keep_all = CullBelowX(f64::NEG_INFINITY, Vec::new());
        let all = run_with(WalkOptions::default(), false, h_grid, Some(&mut keep_all));
        assert_eq!((all.shown.len(), all.culled), (6, 0), "a hook that keeps every cell prunes nothing");
    }
}
