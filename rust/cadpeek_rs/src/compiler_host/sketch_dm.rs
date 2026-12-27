//! Structural Dulmage–Mendelsohn (DM) decomposition for `ezpz` constraint systems.
//!
//! Partitions the scalar Jacobian sparsity graph `(equations × variables)` into:
//! - **Overconstrained** (`R+, C+`): reachable from unmatched equations via alternating paths.
//! - **Underconstrained** (`R-, C-`): reachable from unmatched variables via reverse alternating paths.
//! - **Well-constrained** (`R0, C0`): remaining matched pairs decomposed into irreducible
//!   Block-Lower-Triangular (BLT) components via `petgraph::algo::tarjan_scc`.

use ezpz::datatypes::inputs::{
    DatumCircle, DatumCircularArc, DatumLineSegment, DatumPoint,
};
use ezpz::{Constraint, ConstraintRequest, Id};

fn pt_vars(p: &DatumPoint) -> [Id; 2] {
    [p.id_x(), p.id_y()]
}

fn line_vars(l: &DatumLineSegment) -> [Id; 4] {
    [l.p0.id_x(), l.p0.id_y(), l.p1.id_x(), l.p1.id_y()]
}

fn circle_vars(c: &DatumCircle) -> [Id; 3] {
    [c.center.id_x(), c.center.id_y(), c.radius.id]
}

fn arc_vars(a: &DatumCircularArc) -> [Id; 6] {
    [
        a.start.id_x(),
        a.start.id_y(),
        a.end.id_x(),
        a.end.id_y(),
        a.center.id_x(),
        a.center.id_y(),
    ]
}
use petgraph::algo::tarjan_scc;
use petgraph::graph::{DiGraph, NodeIndex};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, VecDeque};

/// One irreducible Block-Lower-Triangular (BLT) solve stage in topological dependency order.
pub(super) struct BltStage {
    pub(super) constraint_indices: Vec<usize>,
    pub(super) var_ids: Vec<Id>,
}

/// Result of structural Dulmage–Mendelsohn decomposition on a sketch constraint system.
pub(super) struct DmDecomposition {
    pub(super) rows: usize,
    pub(super) vars: usize,
    pub(super) matched: usize,
    pub(super) overconstrained_rows: usize,
    pub(super) overconstrained_vars: usize,
    pub(super) overconstrained_constraint_indices: Vec<usize>,
    pub(super) underconstrained_rows: usize,
    pub(super) underconstrained_vars: usize,
    pub(super) underconstrained_var_ids: Vec<Id>,
    pub(super) well_constrained_size: usize,
    pub(super) well_constrained_blocks: usize,
    pub(super) max_blt_block: usize,
    pub(super) blt_stages: Vec<BltStage>,
}

impl DmDecomposition {
    /// True when the system contains a structurally overconstrained subsystem
    /// (`|R+| > |C+|`), even if an unrelated free component makes total `m <= n`.
    pub(super) fn has_structural_overconstraint(&self) -> bool {
        self.overconstrained_rows > self.overconstrained_vars
    }

    /// Serialize decomposition diagnostics with caller-supplied constraint metadata.
    pub(super) fn to_json(
        &self,
        constraint_labels: impl Fn(usize) -> Value,
        var_names: &HashMap<Id, String>,
    ) -> Value {
        let over_constraints: Vec<Value> = self
            .overconstrained_constraint_indices
            .iter()
            .map(|&idx| constraint_labels(idx))
            .collect();
        let under_vars: Vec<String> = self
            .underconstrained_var_ids
            .iter()
            .map(|id| {
                var_names
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| format!("var_{id}"))
            })
            .collect();
        json!({
            "rows": self.rows,
            "vars": self.vars,
            "matched": self.matched,
            "overconstrained_rows": self.overconstrained_rows,
            "overconstrained_vars": self.overconstrained_vars,
            "overconstrained_constraints": over_constraints,
            "underconstrained_rows": self.underconstrained_rows,
            "underconstrained_vars": self.underconstrained_vars,
            "underconstrained_var_names": under_vars,
            "well_constrained_size": self.well_constrained_size,
            "well_constrained_blocks": self.well_constrained_blocks,
            "max_blt_block": self.max_blt_block,
        })
    }
}

/// Extract per-scalar-equation variable dependencies matching `ezpz`'s Jacobian rows.
fn constraint_scalar_rows(constraint: &Constraint) -> Vec<Vec<Id>> {
    match constraint {
        Constraint::LineTangentToCircle(line, circle, _) => {
            let mut r = Vec::new();
            r.extend(line_vars(line));
            r.extend(circle_vars(circle));
            vec![r]
        }
        Constraint::CircleTangentToCircle(c0, c1, _) => {
            let mut r = Vec::new();
            r.extend(circle_vars(c0));
            r.extend(circle_vars(c1));
            vec![r]
        }
        Constraint::Distance(p0, p1, _) => {
            let mut r = Vec::new();
            r.extend(pt_vars(p0));
            r.extend(pt_vars(p1));
            vec![r]
        }
        Constraint::DistanceVar(p0, p1, d) => {
            let mut r = Vec::new();
            r.extend(pt_vars(p0));
            r.extend(pt_vars(p1));
            r.push(d.id);
            vec![r]
        }
        Constraint::VerticalDistance(p0, p1, _) => vec![vec![p0.id_y(), p1.id_y()]],
        Constraint::HorizontalDistance(p0, p1, _) => vec![vec![p0.id_x(), p1.id_x()]],
        Constraint::Vertical(line) => vec![vec![line.p0.id_x(), line.p1.id_x()]],
        Constraint::Horizontal(line) => vec![vec![line.p0.id_y(), line.p1.id_y()]],
        Constraint::LinesAtAngle(l0, l1, _) | Constraint::LinesEqualLength(l0, l1) => {
            let mut r = Vec::new();
            r.extend(line_vars(l0));
            r.extend(line_vars(l1));
            vec![r]
        }
        Constraint::Fixed(id, _) => vec![vec![*id]],
        Constraint::ScalarEqual(x, y) => vec![vec![*x, *y]],
        Constraint::PointsCoincident(p0, p1) => {
            vec![vec![p0.id_x(), p1.id_x()], vec![p0.id_y(), p1.id_y()]]
        }
        Constraint::CircleRadius(circle, _) => vec![vec![circle.radius.id]],
        Constraint::ArcRadius(arc, _) => {
            let mut r0 = Vec::new();
            r0.extend(pt_vars(&arc.center));
            r0.extend(pt_vars(&arc.start));
            let mut r1 = Vec::new();
            r1.extend(pt_vars(&arc.center));
            r1.extend(pt_vars(&arc.end));
            vec![r0, r1]
        }
        Constraint::Arc(arc) => vec![arc_vars(arc).to_vec()],
        Constraint::Midpoint(line, point) => vec![
            vec![line.p0.id_x(), line.p1.id_x(), point.id_x()],
            vec![line.p0.id_y(), line.p1.id_y(), point.id_y()],
        ],
        Constraint::PointLineDistance(point, line, _)
        | Constraint::VerticalPointLineDistance(point, line, _)
        | Constraint::HorizontalPointLineDistance(point, line, _) => {
            let mut r = Vec::new();
            r.extend(pt_vars(point));
            r.extend(line_vars(line));
            vec![r]
        }
        Constraint::Symmetric(line, a, b) => {
            let mut r = Vec::new();
            r.extend(line_vars(line));
            r.extend(pt_vars(a));
            r.extend(pt_vars(b));
            vec![r.clone(), r]
        }
        Constraint::PointArcCoincident(arc, point) => {
            let mut r = Vec::new();
            r.extend(arc_vars(arc));
            r.extend(pt_vars(point));
            vec![r.clone(), r]
        }
        Constraint::ArcLength(arc, _) => {
            let r = arc_vars(arc).to_vec();
            vec![r.clone(), r]
        }
        Constraint::ArcAngle(arc, _) => {
            let mut r = Vec::new();
            r.extend(pt_vars(&arc.center));
            r.extend(pt_vars(&arc.start));
            r.extend(pt_vars(&arc.end));
            vec![r]
        }
        Constraint::PointsAtAngle(p0, p1, p2, _) => {
            let mut r = Vec::new();
            r.extend(pt_vars(p0));
            r.extend(pt_vars(p1));
            r.extend(pt_vars(p2));
            vec![r]
        }
        other => {
            let mut r = Vec::new();
            other.extend_dependent_variable_ids(&mut r);
            if r.is_empty() { Vec::new() } else { vec![r] }
        }
    }
}

struct MatchingState {
    row_match: Vec<Option<usize>>,
    col_match: Vec<Option<usize>>,
    dist: Vec<Option<usize>>,
}

fn hk_bfs(adj: &[Vec<usize>], state: &mut MatchingState) -> bool {
    let mut queue = VecDeque::new();
    let mut found = false;
    for r in 0..adj.len() {
        if state.row_match[r].is_none() {
            state.dist[r] = Some(0);
            queue.push_back(r);
        } else {
            state.dist[r] = None;
        }
    }
    while let Some(r) = queue.pop_front() {
        let Some(dr) = state.dist[r] else {
            continue;
        };
        for &c in &adj[r] {
            match state.col_match[c] {
                None => found = true,
                Some(next_r) => {
                    if state.dist[next_r].is_none() {
                        state.dist[next_r] = Some(dr + 1);
                        queue.push_back(next_r);
                    }
                }
            }
        }
    }
    found
}

fn hk_dfs(adj: &[Vec<usize>], r: usize, state: &mut MatchingState) -> bool {
    let Some(dr) = state.dist[r] else {
        return false;
    };
    for &c in &adj[r] {
        let can_augment = match state.col_match[c] {
            None => true,
            Some(next_r) => {
                state.dist[next_r] == Some(dr + 1) && hk_dfs(adj, next_r, state)
            }
        };
        if can_augment {
            state.row_match[r] = Some(c);
            state.col_match[c] = Some(r);
            return true;
        }
    }
    state.dist[r] = None;
    false
}

fn hopcroft_karp(adj: &[Vec<usize>], num_cols: usize) -> (Vec<Option<usize>>, Vec<Option<usize>>) {
    let num_rows = adj.len();
    let mut state = MatchingState {
        row_match: vec![None; num_rows],
        col_match: vec![None; num_cols],
        dist: vec![None; num_rows],
    };
    while hk_bfs(adj, &mut state) {
        for r in 0..num_rows {
            if state.row_match[r].is_none() {
                hk_dfs(adj, r, &mut state);
            }
        }
    }
    (state.row_match, state.col_match)
}

fn alternating_from_unmatched_rows(
    adj: &[Vec<usize>],
    row_match: &[Option<usize>],
    col_match: &[Option<usize>],
) -> (Vec<bool>, Vec<bool>) {
    let mut r_plus = vec![false; adj.len()];
    let mut c_plus = vec![false; col_match.len()];
    let mut queue = VecDeque::new();
    for (r, m) in row_match.iter().enumerate() {
        if m.is_none() {
            r_plus[r] = true;
            queue.push_back(r);
        }
    }
    while let Some(r) = queue.pop_front() {
        for &c in &adj[r] {
            if row_match[r] == Some(c) || c_plus[c] {
                continue;
            }
            c_plus[c] = true;
            if let Some(mr) = col_match[c] {
                if !r_plus[mr] {
                    r_plus[mr] = true;
                    queue.push_back(mr);
                }
            }
        }
    }
    (r_plus, c_plus)
}

fn alternating_from_unmatched_cols(
    col_adj: &[Vec<usize>],
    row_match: &[Option<usize>],
    col_match: &[Option<usize>],
) -> (Vec<bool>, Vec<bool>) {
    let mut r_minus = vec![false; row_match.len()];
    let mut c_minus = vec![false; col_adj.len()];
    let mut queue = VecDeque::new();
    for (c, m) in col_match.iter().enumerate() {
        if m.is_none() {
            c_minus[c] = true;
            queue.push_back(c);
        }
    }
    while let Some(c) = queue.pop_front() {
        for &r in &col_adj[c] {
            if col_match[c] == Some(r) || r_minus[r] {
                continue;
            }
            r_minus[r] = true;
            if let Some(mc) = row_match[r] {
                if !c_minus[mc] {
                    c_minus[mc] = true;
                    queue.push_back(mc);
                }
            }
        }
    }
    (r_minus, c_minus)
}

fn blt_scc_summary(
    adj: &[Vec<usize>],
    row_match: &[Option<usize>],
    r_excl: (&[bool], &[bool]),
    maps: (&[usize], &[Id]),
) -> (usize, usize, usize, Vec<BltStage>) {
    let (r_plus, r_minus) = r_excl;
    let (row_constraint_idx, id_of_col) = maps;
    let mut col_to_node: HashMap<usize, NodeIndex> = HashMap::new();
    let mut well_rows: Vec<(usize, usize, NodeIndex)> = Vec::new();
    let mut node_info: HashMap<NodeIndex, (usize, usize)> = HashMap::new();
    let mut graph: DiGraph<(), ()> = DiGraph::new();
    for (r, &mc) in row_match.iter().enumerate() {
        if r_plus[r] || r_minus[r] {
            continue;
        }
        if let Some(c) = mc {
            let idx = graph.add_node(());
            col_to_node.insert(c, idx);
            node_info.insert(idx, (r, c));
            well_rows.push((r, c, idx));
        }
    }
    for &(r, matched_c, src) in &well_rows {
        for &c in &adj[r] {
            if c == matched_c {
                continue;
            }
            if let Some(&dst) = col_to_node.get(&c) {
                graph.add_edge(src, dst, ());
            }
        }
    }
    // `petgraph::algo::tarjan_scc` yields SCCs in reverse topological (sink-first) order.
    let sccs = tarjan_scc(&graph);
    let max_block = sccs.iter().map(Vec::len).max().unwrap_or(0);
    let mut solved_cols: BTreeSet<usize> = BTreeSet::new();
    let mut emitted_reqs: BTreeSet<usize> = BTreeSet::new();
    let mut stages = Vec::with_capacity(sccs.len());
    for scc in &sccs {
        let mut stage_cols: BTreeSet<usize> = BTreeSet::new();
        let mut stage_reqs: BTreeSet<usize> = BTreeSet::new();
        for &node in scc {
            if let Some(&(r, c)) = node_info.get(&node) {
                stage_cols.insert(c);
                if let Some(&req_idx) = row_constraint_idx.get(r) {
                    stage_reqs.insert(req_idx);
                }
            }
        }
        let mut allowed_cols = solved_cols.clone();
        allowed_cols.extend(&stage_cols);
        let ready_reqs: Vec<usize> = stage_reqs
            .into_iter()
            .filter(|&req_idx| {
                !emitted_reqs.contains(&req_idx)
                    && row_constraint_idx
                        .iter()
                        .enumerate()
                        .filter(|&(_, &ri)| ri == req_idx)
                        .all(|(r, _)| adj[r].iter().all(|c| allowed_cols.contains(c)))
            })
            .collect();
        for &req_idx in &ready_reqs {
            emitted_reqs.insert(req_idx);
        }
        let var_ids: Vec<Id> = stage_cols
            .iter()
            .filter_map(|&c| id_of_col.get(c).copied())
            .collect();
        solved_cols.extend(stage_cols);
        if !ready_reqs.is_empty() && !var_ids.is_empty() {
            stages.push(BltStage {
                constraint_indices: ready_reqs,
                var_ids,
            });
        }
    }
    (well_rows.len(), sccs.len(), max_block, stages)
}

/// Compute the structural Dulmage–Mendelsohn decomposition of `(requests, initial_guesses)`.
pub(super) fn compute_dm_decomposition(
    requests: &[ConstraintRequest],
    initial_guesses: &[(Id, f64)],
) -> DmDecomposition {
    let num_vars = initial_guesses.len();
    let mut id_of_col: Vec<Id> = Vec::with_capacity(num_vars);
    let mut col_of_id: HashMap<Id, usize> = HashMap::with_capacity(num_vars);
    for (col, &(id, _)) in initial_guesses.iter().enumerate() {
        id_of_col.push(id);
        col_of_id.insert(id, col);
    }

    let mut adj: Vec<Vec<usize>> = Vec::new();
    let mut row_constraint_idx: Vec<usize> = Vec::new();
    let mut col_adj: Vec<Vec<usize>> = vec![Vec::new(); num_vars];
    for (req_idx, req) in requests.iter().enumerate() {
        for raw_row in constraint_scalar_rows(req.constraint()) {
            let mut cols: Vec<usize> = raw_row
                .into_iter()
                .filter_map(|id| col_of_id.get(&id).copied())
                .collect();
            cols.sort_unstable();
            cols.dedup();
            let row_idx = adj.len();
            for &c in &cols {
                col_adj[c].push(row_idx);
            }
            adj.push(cols);
            row_constraint_idx.push(req_idx);
        }
    }

    let (row_match, col_match) = hopcroft_karp(&adj, num_vars);
    let matched = row_match.iter().filter(|m| m.is_some()).count();
    let (r_plus, c_plus) = alternating_from_unmatched_rows(&adj, &row_match, &col_match);
    let (r_minus, c_minus) = alternating_from_unmatched_cols(&col_adj, &row_match, &col_match);
    let (well_size, well_blocks, max_blt_block, blt_stages) = blt_scc_summary(
        &adj,
        &row_match,
        (&r_plus, &r_minus),
        (&row_constraint_idx, &id_of_col),
    );

    let over_indices: BTreeSet<usize> = r_plus
        .iter()
        .enumerate()
        .filter(|&(_, &flag)| flag)
        .filter_map(|(r, _)| row_constraint_idx.get(r).copied())
        .collect();
    let under_var_ids: Vec<Id> = c_minus
        .iter()
        .enumerate()
        .filter(|&(_, &flag)| flag)
        .filter_map(|(c, _)| id_of_col.get(c).copied())
        .collect();

    DmDecomposition {
        rows: adj.len(),
        vars: num_vars,
        matched,
        overconstrained_rows: r_plus.iter().filter(|&&f| f).count(),
        overconstrained_vars: c_plus.iter().filter(|&&f| f).count(),
        overconstrained_constraint_indices: over_indices.into_iter().collect(),
        underconstrained_rows: r_minus.iter().filter(|&&f| f).count(),
        underconstrained_vars: under_var_ids.len(),
        underconstrained_var_ids: under_var_ids,
        well_constrained_size: well_size,
        well_constrained_blocks: well_blocks,
        max_blt_block,
        blt_stages,
    }
}
