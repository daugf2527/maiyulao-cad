//! Single authoritative `EntityType::Insert` / `MINSERT` expander & protocol accessor.
//!
//! Enforces the P2 architectural invariant: across the entire Rust workspace,
//! `expander.rs` is the ONLY production module that matches `EntityType::Insert(`.
//! All scene builders, renderers, auditors, diff engines, domain packs, enablers,
//! and sidecars consume [`as_insert`], [`is_insert`], [`expand_insert_cells`], and
//! [`walk_insert_entities`] from this single source of truth.

use acadrust::entities::{EntityType, Insert};
use acadrust::CadDocument;
use std::collections::{HashMap, HashSet};

/// Unified maximum nested `INSERT` recursion depth across every pipeline.
pub const MAX_BLOCK_DEPTH: usize = 64;

/// Layer visibility and style state resolved from `doc.layers`.
#[derive(Clone, Debug)]
pub struct LayerState {
    pub visible: bool,
    pub aci: u16,
    pub linetype: String,
    pub lineweight_mm: Option<f64>,
}

/// Build a case-insensitive layer-state lookup map from `doc.layers`.
pub fn build_layer_states(doc: &CadDocument) -> HashMap<String, LayerState> {
    let mut map = HashMap::with_capacity(doc.layers.len() + 2);
    for ly in doc.layers.iter() {
        let aci = ly.color.index().unwrap_or(7);
        let vis = ly.is_visible() && !ly.is_frozen() && !ly.is_off();
        let lt = if ly.line_type.is_empty() {
            "Continuous".to_string()
        } else {
            ly.line_type.clone()
        };
        let lw = ly.line_weight.millimeters().filter(|&v| v > 0.0);
        map.insert(
            ly.name.to_ascii_lowercase(),
            LayerState {
                visible: vis,
                aci,
                linetype: lt,
                lineweight_mm: lw,
            },
        );
    }
    map.entry("0".to_string()).or_insert(LayerState {
        visible: true,
        aci: 7,
        linetype: "Continuous".to_string(),
        lineweight_mm: None,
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

/// Single expanded cell of an `INSERT` / `MINSERT` grid (`row_count x column_count`).
#[derive(Debug, Clone, Copy)]
pub struct InsertCellTransform {
    pub row: usize,
    pub col: usize,
    /// 2D affine matrix `[a, b, c, d, tx, ty]` mapping block-local `(x, y)` to parent space.
    pub mat2d: [f64; 6],
    /// Cell insertion origin in parent space (including MINSERT row/col spacing).
    pub cell_origin: [f64; 2],
}

/// Compute all deterministic `MINSERT` / `INSERT` local-to-parent 2D affine transforms,
/// honoring `BlockRecord.base_point`, `x_scale`/`y_scale`, `rotation`, and `row/column` spacing.
pub fn expand_insert_cells(
    doc: &CadDocument,
    ins: &Insert,
    max_cells: usize,
) -> Vec<InsertCellTransform> {
    let base_pt = doc
        .block_records
        .get(&ins.block_name)
        .map(|br| (br.base_point.x, br.base_point.y))
        .unwrap_or((0.0, 0.0));
    let rows = (ins.row_count.max(1) as usize).min(max_cells.max(1));
    let cols = (ins.column_count.max(1) as usize).min(max_cells.max(1));
    let cap = rows.saturating_mul(cols).min(max_cells.max(1));
    let mut out = Vec::with_capacity(cap);

    let (sr, cr) = ins.rotation.sin_cos();
    let sx = ins.x_scale();
    let sy = ins.y_scale();
    let a = cr * sx;
    let b = -sr * sy;
    let c = sr * sx;
    let d = cr * sy;

    'outer: for r in 0..rows {
        for col in 0..cols {
            if out.len() >= cap {
                break 'outer;
            }
            let ox_local = (col as f64) * ins.column_spacing;
            let oy_local = (r as f64) * ins.row_spacing;
            let cell_x = ins.insert_point.x + cr * ox_local - sr * oy_local;
            let cell_y = ins.insert_point.y + sr * ox_local + cr * oy_local;
            let tx = cell_x - (a * base_pt.0 + b * base_pt.1);
            let ty = cell_y - (c * base_pt.0 + d * base_pt.1);
            out.push(InsertCellTransform {
                row: r,
                col,
                mat2d: [a, b, c, d, tx, ty],
                cell_origin: [cell_x, cell_y],
            });
        }
    }
    out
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

/// Deterministically walk child entities of an `Insert` (expanding MINSERT grids, applying
/// block `base_point`, enforcing `max_depth` and case-insensitive cycle detection).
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
    if let Some(blk) = doc.block_records.get(&ins.block_name) {
        let cells = expand_insert_cells(doc, ins, max_cells);
        let eff_parent_layer = if ins.common.layer.is_empty() || ins.common.layer == "0" {
            parent_layer
        } else {
            ins.common.layer.as_str()
        };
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
        let cells = expand_insert_cells(&doc, ins_ref, 64);
        assert_eq!(cells.len(), 6);
        assert!((cells[5].cell_origin[0] - 180.0).abs() < 1e-6);
        assert!((cells[5].cell_origin[1] - 250.0).abs() < 1e-6);
        let _ = doc.add_entity(ent);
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
