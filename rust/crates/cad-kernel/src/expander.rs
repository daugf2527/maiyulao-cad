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

use crate::mat2d::KernelMat2D;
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
            out.push(InsertCellSe3::new(ins, base_pt, xref_insbase, r, c));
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
    let (rows, cols, truncated) = minsert_grid_dims(ins, MAX_MINSERT_DIM);
    if truncated || !crate::transform::is_ocs_normal_standard_z(ins.normal) || points.is_empty()
        || parent.0[2] != 0. || parent.0[6] != 0. || !parent.0.iter().all(|v| v.is_finite()) {
        return None;
    }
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
            for p in points.iter().chain([&base]) {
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
        if (end_r - r).max(end_c - c) <= 3
            || (0..2).all(|k| window[k] <= lo[k] && hi[k] <= window[k + 2])
        {
            for row in r..=end_r {
                for col in c..=end_c {
                    out.push(InsertCellSe3::new(ins, base, None, row, col));
                }
            }
        } else if end_r - r > end_c - c {
            let mid = r + (end_r - r) / 2;
            pending.extend([(r, mid, c, end_c), (mid + 1, end_r, c, end_c)]);
        } else {
            let mid = c + (end_c - c) / 2;
            pending.extend([(r, end_r, c, mid), (r, end_r, mid + 1, end_c)]);
        }
    }
    out.sort_unstable_by_key(|cell| (cell.row, cell.col));
    Some(out)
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

/// Options controlling the single canonical DAG block traversal.
#[derive(Clone, Copy, Debug)]
pub struct DagWalkOpts {
    pub max_depth: usize,
    pub max_entities: usize,
    pub max_minsert_dim: u16,
    /// Maximum expanded MINSERT cells visited per `INSERT` (`usize::MAX` = all clamped cells).
    pub max_minsert_cells: usize,
    /// Skip descending into blocks with `entity_handles.len() > max_block_entities`
    /// (`usize::MAX` = no per-block handle cap).
    pub max_block_entities: usize,
}

impl Default for DagWalkOpts {
    fn default() -> Self {
        Self {
            max_depth: MAX_BLOCK_DEPTH,
            max_entities: 200_000,
            max_minsert_dim: MAX_MINSERT_DIM,
            max_minsert_cells: usize::MAX,
            max_block_entities: usize::MAX,
        }
    }
}

/// Flow-control action returned by a [`walk_entity_dag_with_ctx`] visitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkControl {
    /// Continue normal traversal (descend into `INSERT` block children if applicable).
    Continue,
    /// Skip descending into this `INSERT`'s block children, continuing with sibling entities.
    SkipChildren,
    /// Terminate the entire DAG traversal immediately.
    Stop,
}

/// Single authoritative SE(3) DAG walker with visitor-propagated context & flow control.
///
/// Handles layer `"0"` inheritance, visibility filtering, block cycle & depth guards,
/// `block_base_point`, 3D OCS normals via Arbitrary Axis Algorithm, per-block size caps,
/// and on-demand `MINSERT` grid expansion in one single place.
///
/// The visitor receives `(doc, entity, &mat4, effective_layer, depth, ctx)` and returns
/// `(WalkControl, child_ctx)` where `child_ctx` is propagated to nested children when
/// `entity` is an `INSERT`. Returns `true` if traversal was truncated by entity budget,
/// block depth/cycle guard, or MINSERT grid clamp.
pub fn walk_entity_dag_with_ctx<'a, Ctx, F>(
    doc: &'a CadDocument,
    ents: &[&'a EntityType],
    layer_states: &HashMap<String, LayerState>,
    root_mat: Mat4,
    root_ctx: Ctx,
    opts: DagWalkOpts,
    visitor: &mut F,
) -> bool
where
    Ctx: Copy,
    F: FnMut(&'a CadDocument, &'a EntityType, &Mat4, &str, usize, Ctx) -> (WalkControl, Ctx),
{
    #[allow(clippy::too_many_arguments)]
    fn rec<'a, Ctx, F>(
        doc: &'a CadDocument,
        e: &'a EntityType,
        layer_states: &HashMap<String, LayerState>,
        mat: Mat4,
        parent_layer: &str,
        depth: usize,
        ctx: Ctx,
        opts: DagWalkOpts,
        stack: &mut Vec<String>,
        seen: &mut usize,
        truncated: &mut bool,
        stopped: &mut bool,
        visitor: &mut F,
    ) where
        Ctx: Copy,
        F: FnMut(&'a CadDocument, &'a EntityType, &Mat4, &str, usize, Ctx) -> (WalkControl, Ctx),
    {
        if *stopped {
            return;
        }
        if depth > opts.max_depth || *seen >= opts.max_entities {
            *truncated = true;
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
        let (ctrl, child_ctx) = visitor(doc, e, &mat, eff_ly, depth, ctx);
        match ctrl {
            WalkControl::Stop => {
                *stopped = true;
                return;
            }
            WalkControl::SkipChildren => return,
            WalkControl::Continue => {}
        }

        if let Some(ins) = as_insert(e) {
            if depth >= opts.max_depth {
                *truncated = true;
                return;
            }
            match check_block_expand(depth, &ins.block_name, stack) {
                BlockExpandGuard::Allow => {}
                BlockExpandGuard::DepthExceeded | BlockExpandGuard::CycleDetected => {
                    *truncated = true;
                    return;
                }
                BlockExpandGuard::EmptyName => return,
            }
            if let Some(br) = resolve_insert_block(doc, ins) {
                if br.entity_handles.len() > opts.max_block_entities {
                    return;
                }
                let base_pt = block_base_point(doc, &ins.block_name);
                let (cells, cells_trunc) = expand_insert_cells_se3_capped(
                    ins,
                    base_pt,
                    None,
                    opts.max_minsert_dim,
                    opts.max_minsert_cells,
                );
                if cells_trunc {
                    *truncated = true;
                }
                stack.push(ins.block_name.clone());
                for cell in cells {
                    if *stopped {
                        break;
                    }
                    if *seen >= opts.max_entities {
                        *truncated = true;
                        break;
                    }
                    let child_mat = mat.mul(&cell.mat4);
                    for &bh in &br.entity_handles {
                        if *stopped {
                            break;
                        }
                        if *seen >= opts.max_entities {
                            *truncated = true;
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
                                child_ctx,
                                opts,
                                stack,
                                seen,
                                truncated,
                                stopped,
                                visitor,
                            );
                        }
                    }
                }
                stack.pop();
            }
        }
    }

    let mut stack: Vec<String> = Vec::with_capacity(opts.max_depth.min(MAX_BLOCK_DEPTH) + 2);
    let mut seen = 0usize;
    let mut truncated = false;
    let mut stopped = false;
    for &e in ents {
        if stopped {
            break;
        }
        if seen >= opts.max_entities {
            truncated = true;
            break;
        }
        rec(
            doc,
            e,
            layer_states,
            root_mat,
            "",
            0,
            root_ctx,
            opts,
            &mut stack,
            &mut seen,
            &mut truncated,
            &mut stopped,
            visitor,
        );
    }
    truncated
}

/// Single authoritative SE(3) DAG walker over entities and nested `INSERT` / `MINSERT` blocks.
///
/// Thin stateless wrapper over [`walk_entity_dag_with_ctx`].
pub fn walk_entity_dag_with_mat4<'a, F>(
    doc: &'a CadDocument,
    ents: &[&'a EntityType],
    layer_states: &HashMap<String, LayerState>,
    root_mat: Mat4,
    opts: DagWalkOpts,
    visitor: &mut F,
) -> bool
where
    F: FnMut(&'a CadDocument, &'a EntityType, &Mat4, &str, usize),
{
    walk_entity_dag_with_ctx(
        doc,
        ents,
        layer_states,
        root_mat,
        (),
        opts,
        &mut |d, e, m, ly, depth, ()| {
            visitor(d, e, m, ly, depth);
            (WalkControl::Continue, ())
        },
    )
}

/// Deterministically walk direct child entities of one `Insert` (expanding MINSERT grids via
/// [`expand_insert_cells_se3`], applying `base_point`, enforcing `max_depth` and cycle detection),
/// passing the active `visited_blocks` cycle-detection set through to the visitor callback so
/// recursive callers never allocate a fresh empty `HashSet`.
///
/// MINSERT cells beyond `max_cells` are skipped silently; use
/// [`walk_insert_entities_rec_checked`] to learn whether that happened.
#[allow(clippy::too_many_arguments)]
pub fn walk_insert_entities_rec<'a, F>(
    doc: &'a CadDocument,
    ins: &'a Insert,
    parent_mat: KernelMat2D,
    parent_layer: &str,
    depth: usize,
    max_depth: usize,
    max_cells: usize,
    visited_blocks: &mut HashSet<String>,
    visitor: &mut F,
) where
    F: FnMut(&'a EntityType, KernelMat2D, &str, usize, &mut HashSet<String>),
{
    walk_insert_entities_rec_checked(
        doc,
        ins,
        parent_mat,
        parent_layer,
        depth,
        max_depth,
        max_cells,
        visited_blocks,
        visitor,
    );
}

/// Same as [`walk_insert_entities_rec`], but returns `true` when this `Insert`'s MINSERT
/// grid was truncated (dimension clamp or `max_cells`) so callers can report the degradation.
/// Nested inserts are reported by the caller's own recursive calls through `visitor`.
#[allow(clippy::too_many_arguments)]
pub fn walk_insert_entities_rec_checked<'a, F>(
    doc: &'a CadDocument,
    ins: &'a Insert,
    parent_mat: KernelMat2D,
    parent_layer: &str,
    depth: usize,
    max_depth: usize,
    max_cells: usize,
    visited_blocks: &mut HashSet<String>,
    visitor: &mut F,
) -> bool
where
    F: FnMut(&'a EntityType, KernelMat2D, &str, usize, &mut HashSet<String>),
{
    if depth >= max_depth || ins.block_name.is_empty() {
        return false;
    }
    let key_up = ins.block_name.to_ascii_uppercase();
    if !visited_blocks.insert(key_up.clone()) {
        return false;
    }
    let mut truncated = false;
    if let Some(blk) = resolve_insert_block(doc, ins) {
        let (cells, cells_truncated) = expand_insert_cells_checked(doc, ins, max_cells);
        truncated = cells_truncated;
        let eff_parent_layer = effective_child_layer(ins.common.layer.as_str(), parent_layer, depth + 1);
        for cell in cells {
            let child_mat = parent_mat.mul(&cell.mat2d);
            for &eh in &blk.entity_handles {
                if let Some(sub) = doc.get_entity(eh) {
                    visitor(sub, child_mat, eff_parent_layer, depth + 1, visited_blocks);
                }
            }
        }
    }
    visited_blocks.remove(&key_up);
    truncated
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
    /// When `true`, emit `INSERT.attributes` after cell `(0, 0)`'s block children (and after
    /// popping cell `(0, 0)`'s own `XCLIP`), preserving AutoCAD painter's order & wipeout
    /// non-occlusion for `scene_ir` and `rich_ir`. Defaults to `false` (pre-cell emission).
    pub attribs_after_children: bool,
}

impl Default for WalkOptions {
    fn default() -> Self {
        Self {
            max_depth: MAX_BLOCK_DEPTH,
            max_entities: usize::MAX,
            max_minsert_dim: MAX_MINSERT_DIM,
            max_minsert_cells: (MAX_MINSERT_DIM as usize) * (MAX_MINSERT_DIM as usize),
            max_block_entities: usize::MAX,
            track_paths: true,
            emit_attribs_on_skip_children: true,
            attribs_after_children: false,
        }
    }
}

/// Summary counters produced by a [`SceneWalker`] pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalkOutcome {
    pub cancelled: bool,
    pub truncated: bool,
    pub entities_visited: usize,
    pub block_visits: usize,
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    pub minsert_cells_truncated: usize,
    pub budget_exhausted: bool,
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
    viewport_depth: usize,
    stopped: bool,
    outcome: WalkOutcome,
}

impl WalkRuntime {
    fn new(max_depth: usize, track_paths: bool) -> Self {
        let cap = max_depth.min(MAX_BLOCK_DEPTH) + 2;
        Self {
            stack: Vec::with_capacity(cap),
            block_path: Vec::with_capacity(if track_paths { cap } else { 0 }),
            insert_handle_path: Vec::with_capacity(if track_paths { cap } else { 0 }),
            viewport_depth: 0,
            stopped: false,
            outcome: WalkOutcome::default(),
        }
    }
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
        if !inherited_parent {
            if env
                .vp_frozen
                .is_some_and(|vf| set_contains_ascii_ci(vf, eff_layer))
            {
                sink.on_skip(e, inherit.depth, env.space, WalkSkipReason::ViewportFrozen);
                return;
            }
            if crate::layer_table::get_ascii_ci(env.layer_states, eff_layer)
                .is_some_and(|ls| !ls.visible)
            {
                sink.on_skip(e, inherit.depth, env.space, WalkSkipReason::LayerHidden);
                return;
            }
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

        if let Some(ins) = as_insert(e) {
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
        // clipped by this INSERT's own XCLIP (outer enclosing clips still apply).
        if !self.opts.attribs_after_children
            && (enter_ctrl == WalkControl::Continue || self.opts.emit_attribs_on_skip_children)
        {
            self.emit_insert_attribs(
                env,
                insert_entity,
                ins,
                eff_mat,
                eff_layer,
                ins_color,
                ins_layer_color,
                ins_nonplot,
                depth,
                rt,
                sink,
            );
        }

        if enter_ctrl == WalkControl::SkipChildren {
            if self.opts.attribs_after_children && self.opts.emit_attribs_on_skip_children {
                self.emit_insert_attribs(
                    env,
                    insert_entity,
                    ins,
                    eff_mat,
                    eff_layer,
                    ins_color,
                    ins_layer_color,
                    ins_nonplot,
                    depth,
                    rt,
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

        let child_xref_vp_frozen: Option<HashSet<String>> = if xref_target.is_some() {
            env.vp_frozen.and_then(|vf| {
                if vf.is_empty() {
                    None
                } else {
                    let prefix = format!("{}|", ins.block_name.to_ascii_lowercase());
                    Some(
                        vf.iter()
                            .filter_map(|s| s.strip_prefix(&prefix).map(str::to_owned))
                            .collect(),
                    )
                }
            })
        } else {
            None
        };

        if self.opts.track_paths {
            rt.block_path.push(ins.block_name.clone());
        }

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
                    self.walk_block_body(&xref_env, xref.block_name, child_inherit, rt, hooks, sink);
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

            if self.opts.attribs_after_children && !rt.stopped && cell.row == 0 && cell.col == 0 {
                self.emit_insert_attribs(
                    env,
                    insert_entity,
                    ins,
                    eff_mat,
                    eff_layer,
                    ins_color,
                    ins_layer_color,
                    ins_nonplot,
                    depth,
                    rt,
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

        if self.opts.track_paths {
            rt.block_path.pop();
        }
        sink.on_insert_leave(ins, depth);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_insert_attribs(
        &self,
        env: &WalkDocEnv<'a, '_>,
        insert_entity: &'a EntityType,
        ins: &'a Insert,
        eff_mat: Mat4,
        eff_ins_layer: &str,
        ins_color: ResolvedEntityColor,
        ins_layer_color: ResolvedEntityColor,
        ins_nonplot: bool,
        depth: usize,
        rt: &WalkRuntime,
        sink: &mut dyn SceneSink<'a>,
    ) {
        if ins.attributes.is_empty() {
            return;
        }
        let mat2d = crate::mat2d::KernelMat2D::projected(eff_mat);
        for att in &ins.attributes {
            if att.flags.invisible || att.common.invisible {
                sink.on_insert_attrib_skip(att, depth, env.space, WalkSkipReason::AttributeHidden);
                continue;
            }
            let att_layer =
                effective_child_layer(att.common.layer.as_str(), eff_ins_layer, depth + 1);
            let att_inherited =
                (att.common.layer.is_empty() || att.common.layer == "0") && !eff_ins_layer.is_empty();
            if !att_inherited {
                if env
                    .vp_frozen
                    .is_some_and(|vf| set_contains_ascii_ci(vf, att_layer))
                {
                    sink.on_insert_attrib_skip(att, depth, env.space, WalkSkipReason::ViewportFrozen);
                    continue;
                }
                if crate::layer_table::get_ascii_ci(env.layer_states, att_layer)
                    .is_some_and(|ls| !ls.visible)
                {
                    sink.on_insert_attrib_skip(att, depth, env.space, WalkSkipReason::LayerHidden);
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
    fn test_walk_insert_entities_rec_checked_reports_minsert_truncation() {
        use acadrust::tables::BlockRecord;
        let mut doc = CadDocument::new();
        let mut br = BlockRecord::new("GRID_BLK");
        let h = doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0)))
            .unwrap();
        br.entity_handles.push(h);
        doc.block_records.add(br).unwrap();

        let mut ins = Insert::new("GRID_BLK", Vector3::ZERO);
        ins.row_count = 10;
        ins.column_count = 10;
        ins.row_spacing = 5.0;
        ins.column_spacing = 5.0;

        let (cells, trunc) = expand_insert_cells_checked(&doc, &ins, 64);
        assert_eq!(cells.len(), 64);
        assert!(trunc);
        // Legacy API keeps its signature and cell list.
        assert_eq!(expand_insert_cells(&doc, &ins, 64).len(), 64);

        let walk = |max_cells: usize| {
            let mut visited = HashSet::new();
            let mut visits = 0usize;
            let trunc = walk_insert_entities_rec_checked(
                &doc,
                &ins,
                KernelMat2D::identity(),
                "0",
                0,
                MAX_BLOCK_DEPTH,
                max_cells,
                &mut visited,
                &mut |_e, _m, _ly, _depth, _vb| visits += 1,
            );
            assert!(visited.is_empty());
            (visits, trunc)
        };
        assert_eq!(walk(64), (64, true));
        assert_eq!(walk(100), (100, false));

        // Legacy walker visits the same capped cells without reporting.
        let mut visited = HashSet::new();
        let mut visits = 0usize;
        walk_insert_entities_rec(
            &doc,
            &ins,
            KernelMat2D::identity(),
            "0",
            0,
            MAX_BLOCK_DEPTH,
            64,
            &mut visited,
            &mut |_e, _m, _ly, _depth, _vb| visits += 1,
        );
        assert_eq!(visits, 64);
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

    #[test]
    fn test_walk_entity_dag_with_ctx_propagation_caps_and_stop() {
        use acadrust::tables::BlockRecord;
        let mut doc = CadDocument::new();
        let mut child_br = BlockRecord::new("CHILD_BLK");
        let h1 = doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 5.0, 0.0, 0.0)))
            .unwrap();
        let h2 = doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, 1.0, 0.0, 5.0, 1.0, 0.0)))
            .unwrap();
        child_br.entity_handles.push(h1);
        child_br.entity_handles.push(h2);
        doc.block_records.add(child_br).unwrap();

        let mut ins = Insert::new("CHILD_BLK", Vector3::new(10.0, 20.0, 0.0));
        ins.row_count = 3;
        ins.column_count = 3;
        ins.row_spacing = 10.0;
        ins.column_spacing = 10.0;
        let root_h = doc.add_entity(EntityType::Insert(ins)).unwrap();
        let root_ent = doc.get_entity(root_h).unwrap();
        let layer_states = build_layer_states(&doc);

        // 1. Context propagation + max_minsert_cells = 2 -> visits 1 INSERT + 2*2 = 4 child lines
        let mut seen_ctx: Vec<(usize, u32)> = Vec::new();
        let trunc = walk_entity_dag_with_ctx(
            &doc,
            &[root_ent],
            &layer_states,
            Mat4::IDENTITY,
            0u32,
            DagWalkOpts {
                max_minsert_cells: 2,
                ..Default::default()
            },
            &mut |_d, e, _m, _ly, depth, ctx| {
                seen_ctx.push((depth, ctx));
                if is_insert(e) {
                    (WalkControl::Continue, ctx + 10)
                } else {
                    (WalkControl::Continue, ctx)
                }
            },
        );
        assert!(trunc, "9-cell MINSERT capped at 2 cells must report truncation");
        assert_eq!(seen_ctx, vec![(0, 0), (1, 10), (1, 10), (1, 10), (1, 10)]);

        // 2. max_block_entities = 1 skips 2-entity block cleanly
        let mut visited_capped = 0usize;
        walk_entity_dag_with_ctx(
            &doc,
            &[root_ent],
            &layer_states,
            Mat4::IDENTITY,
            (),
            DagWalkOpts {
                max_block_entities: 1,
                ..Default::default()
            },
            &mut |_d, _e, _m, _ly, _depth, ()| {
                visited_capped += 1;
                (WalkControl::Continue, ())
            },
        );
        assert_eq!(visited_capped, 1);

        // 3. WalkControl::Stop terminates immediately after 2 visits
        let mut visited_stop = 0usize;
        walk_entity_dag_with_ctx(
            &doc,
            &[root_ent],
            &layer_states,
            Mat4::IDENTITY,
            (),
            DagWalkOpts::default(),
            &mut |_d, _e, _m, _ly, _depth, ()| {
                visited_stop += 1;
                if visited_stop >= 2 {
                    (WalkControl::Stop, ())
                } else {
                    (WalkControl::Continue, ())
                }
            },
        );
        assert_eq!(visited_stop, 2);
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
}
