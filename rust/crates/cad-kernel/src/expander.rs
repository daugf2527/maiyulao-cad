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
//! [`effective_child_layer`], and [`walk_entity_dag_with_mat4`] from this single source of truth.

use crate::transform::Mat4;
use acadrust::entities::{EntityType, Insert};
use acadrust::tables::BlockRecord;
use acadrust::types::Vector3;
use acadrust::CadDocument;
use std::collections::{HashMap, HashSet};

/// Unified maximum nested `INSERT` recursion depth across every pipeline.
pub const MAX_BLOCK_DEPTH: usize = 64;

/// Unified maximum `MINSERT` row or column dimension across every pipeline.
pub const MAX_MINSERT_DIM: u16 = 200;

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
        let lw = ly.line_weight.millimeters().filter(|&v| v > 0.0);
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

/// Unified AutoCAD Layer `"0"` inheritance rule for entities inside blocks (`depth > 0`).
#[inline]
pub fn effective_child_layer<'a>(raw_layer: &'a str, parent_layer: &'a str, depth: usize) -> &'a str {
    if depth > 0 && (raw_layer.is_empty() || raw_layer == "0") && !parent_layer.is_empty() {
        parent_layer
    } else {
        raw_layer
    }
}

/// Single workspace accessor extracting `&Insert` from an `EntityType`.
#[inline]
pub fn as_insert(entity: &EntityType) -> Option<&Insert> {
    match entity {
        EntityType::Insert(ins) => Some(ins),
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

/// Canonical block-record lookup for an `INSERT` entity.
#[inline]
pub fn resolve_insert_block<'a>(doc: &'a CadDocument, ins: &Insert) -> Option<&'a BlockRecord> {
    resolve_block_record(doc, &ins.block_name)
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
            let mat4 = Mat4::from_insert_cell(ins, base_pt, r, c, xref_insbase);
            let (ox, oy) = mat4.apply_xy(base_pt.x, base_pt.y);
            out.push(InsertCellSe3 {
                row: r,
                col: c,
                mat4,
                cell_origin: [ox, oy],
            });
        }
    }
    (out, truncated)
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
    /// Extract the projected 2D affine `[a, b, c, d, tx, ty]` from `mat4`.
    #[inline]
    pub fn mat2d(&self) -> [f64; 6] {
        self.mat4.to_affine2d()
    }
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
    let (rows, cols, truncated) = minsert_grid_dims(ins, max_dim);
    let cap = (rows as usize).saturating_mul(cols as usize);
    let mut out = Vec::with_capacity(cap);
    for r in 0..rows {
        for c in 0..cols {
            let mat4 = Mat4::from_insert_cell(ins, base_pt, r, c, xref_insbase);
            let (ox, oy) = mat4.apply_xy(base_pt.x, base_pt.y);
            out.push(InsertCellSe3 {
                row: r,
                col: c,
                mat4,
                cell_origin: [ox, oy],
            });
        }
    }
    (out, truncated)
}

/// Single expanded 2D cell of an `INSERT` / `MINSERT` grid (projected from [`InsertCellSe3`]).
#[derive(Debug, Clone, Copy)]
pub struct InsertCellTransform {
    pub row: usize,
    pub col: usize,
    /// 2D affine matrix `[a, b, c, d, tx, ty]` mapping block-local `(x, y)` to parent space.
    pub mat2d: [f64; 6],
    /// Cell insertion origin in parent space (including MINSERT row/col spacing).
    pub cell_origin: [f64; 2],
}

/// Convenience 2D projection of [`expand_insert_cells_se3`] capped to `max_cells` total cells.
pub fn expand_insert_cells(
    doc: &CadDocument,
    ins: &Insert,
    max_cells: usize,
) -> Vec<InsertCellTransform> {
    let base_pt = block_base_point(doc, &ins.block_name);
    let dim_cap = (max_cells.max(1).min(MAX_MINSERT_DIM as usize)) as u16;
    let (se3_cells, _) = expand_insert_cells_se3(ins, base_pt, None, dim_cap);
    se3_cells
        .into_iter()
        .take(max_cells.max(1))
        .map(|cell| InsertCellTransform {
            row: cell.row as usize,
            col: cell.col as usize,
            mat2d: cell.mat2d(),
            cell_origin: cell.cell_origin,
        })
        .collect()
}

/// Compose two 2D affine matrices `[a, b, c, d, tx, ty]`: `parent * child`.
#[inline]
pub fn compose_mat2d(parent: [f64; 6], child: [f64; 6]) -> [f64; 6] {
    [
        parent[0] * child[0] + parent[1] * child[2],
        parent[0] * child[1] + parent[1] * child[3],
        parent[2] * child[0] + parent[3] * child[2],
        parent[2] * child[1] + parent[3] * child[3],
        parent[0] * child[4] + parent[1] * child[5] + parent[4],
        parent[2] * child[4] + parent[3] * child[5] + parent[5],
    ]
}

/// Options controlling the single canonical DAG block traversal.
#[derive(Clone, Copy, Debug)]
pub struct DagWalkOpts {
    pub max_depth: usize,
    pub max_entities: usize,
    pub max_minsert_dim: u16,
}

impl Default for DagWalkOpts {
    fn default() -> Self {
        Self {
            max_depth: MAX_BLOCK_DEPTH,
            max_entities: 200_000,
            max_minsert_dim: MAX_MINSERT_DIM,
        }
    }
}

/// Single authoritative SE(3) DAG walker over entities and nested `INSERT` / `MINSERT` blocks.
///
/// Handles layer `"0"` inheritance, visibility filtering, block cycle & depth guards,
/// `BlockRecord.base_point`, 3D OCS normals via Arbitrary Axis Algorithm, and `MINSERT` grids
/// in one single place.
pub fn walk_entity_dag_with_mat4<'a, F>(
    doc: &'a CadDocument,
    ents: &[&'a EntityType],
    layer_states: &HashMap<String, LayerState>,
    root_mat: Mat4,
    opts: DagWalkOpts,
    visitor: &mut F,
) where
    F: FnMut(&'a CadDocument, &'a EntityType, &Mat4, &str, usize),
{
    fn rec<'a, F>(
        doc: &'a CadDocument,
        e: &'a EntityType,
        layer_states: &HashMap<String, LayerState>,
        mat: Mat4,
        parent_layer: &str,
        depth: usize,
        opts: DagWalkOpts,
        stack: &mut Vec<String>,
        seen: &mut usize,
        visitor: &mut F,
    ) where
        F: FnMut(&'a CadDocument, &'a EntityType, &Mat4, &str, usize),
    {
        if depth > opts.max_depth || *seen >= opts.max_entities {
            return;
        }
        let eff_ly = effective_child_layer(e.common().layer.as_str(), parent_layer, depth);
        if e.common().invisible
            || !layer_states
                .get(&eff_ly.to_ascii_lowercase())
                .map(|ls| ls.visible)
                .unwrap_or(true)
        {
            return;
        }
        *seen += 1;
        visitor(doc, e, &mat, eff_ly, depth);

        if let Some(ins) = as_insert(e) {
            if depth < opts.max_depth
                && check_block_expand(depth, &ins.block_name, stack) == BlockExpandGuard::Allow
            {
                if let Some(br) = resolve_insert_block(doc, ins) {
                    let (cells, _) =
                        expand_insert_cells_se3(ins, br.base_point, None, opts.max_minsert_dim);
                    stack.push(ins.block_name.clone());
                    for cell in cells {
                        if *seen >= opts.max_entities {
                            break;
                        }
                        let child_mat = mat.mul(&cell.mat4);
                        for &bh in &br.entity_handles {
                            if *seen >= opts.max_entities {
                                break;
                            }
                            if let Some(be) = doc.get_entity(bh) {
                                rec(
                                    doc,
                                    be,
                                    layer_states,
                                    child_mat,
                                    eff_ly,
                                    depth + 1,
                                    opts,
                                    stack,
                                    seen,
                                    visitor,
                                );
                            }
                        }
                    }
                    stack.pop();
                }
            }
        }
    }

    let mut stack: Vec<String> = Vec::with_capacity(opts.max_depth + 2);
    let mut seen = 0usize;
    for &e in ents {
        if seen >= opts.max_entities {
            break;
        }
        rec(
            doc,
            e,
            layer_states,
            root_mat,
            "",
            0,
            opts,
            &mut stack,
            &mut seen,
            visitor,
        );
    }
}

/// Deterministically walk direct child entities of one `Insert` (expanding MINSERT grids via
/// [`expand_insert_cells_se3`], applying `base_point`, enforcing `max_depth` and cycle detection).
#[allow(clippy::too_many_arguments)]
pub fn walk_insert_entities<'a, F>(
    doc: &'a CadDocument,
    ins: &'a Insert,
    parent_mat: [f64; 6],
    parent_layer: &str,
    depth: usize,
    max_depth: usize,
    max_cells: usize,
    visited_blocks: &mut HashSet<String>,
    visitor: &mut F,
) where
    F: FnMut(&'a EntityType, [f64; 6], &str, usize),
{
    if depth >= max_depth || ins.block_name.is_empty() {
        return;
    }
    let key_up = ins.block_name.to_ascii_uppercase();
    if !visited_blocks.insert(key_up.clone()) {
        return;
    }
    if let Some(blk) = resolve_insert_block(doc, ins) {
        let cells = expand_insert_cells(doc, ins, max_cells);
        let eff_parent_layer = effective_child_layer(ins.common.layer.as_str(), parent_layer, depth + 1);
        for cell in cells {
            let child_mat = compose_mat2d(parent_mat, cell.mat2d);
            for &eh in &blk.entity_handles {
                if let Some(sub) = doc.get_entity(eh) {
                    visitor(sub, child_mat, eff_parent_layer, depth + 1);
                }
            }
        }
    }
    visited_blocks.remove(&key_up);
}

/// Same as [`walk_insert_entities`], but passes the active `visited_blocks` cycle-detection set
/// through to the visitor callback so recursive callers never have to allocate a fresh empty
/// `HashSet` (which would disable cycle protection across nested blocks).
#[allow(clippy::too_many_arguments)]
pub fn walk_insert_entities_rec<'a, F>(
    doc: &'a CadDocument,
    ins: &'a Insert,
    parent_mat: [f64; 6],
    parent_layer: &str,
    depth: usize,
    max_depth: usize,
    max_cells: usize,
    visited_blocks: &mut HashSet<String>,
    visitor: &mut F,
) where
    F: FnMut(&'a EntityType, [f64; 6], &str, usize, &mut HashSet<String>),
{
    if depth >= max_depth || ins.block_name.is_empty() {
        return;
    }
    let key_up = ins.block_name.to_ascii_uppercase();
    if !visited_blocks.insert(key_up.clone()) {
        return;
    }
    if let Some(blk) = resolve_insert_block(doc, ins) {
        let cells = expand_insert_cells(doc, ins, max_cells);
        let eff_parent_layer = effective_child_layer(ins.common.layer.as_str(), parent_layer, depth + 1);
        for cell in cells {
            let child_mat = compose_mat2d(parent_mat, cell.mat2d);
            for &eh in &blk.entity_handles {
                if let Some(sub) = doc.get_entity(eh) {
                    visitor(sub, child_mat, eff_parent_layer, depth + 1, visited_blocks);
                }
            }
        }
    }
    visited_blocks.remove(&key_up);
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::Line;
    use acadrust::types::Vector3;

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
}
