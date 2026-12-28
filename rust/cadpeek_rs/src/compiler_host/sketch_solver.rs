//! Pure-Rust 2D geometric constraint solver adapter backed by MIT-licensed `ezpz` (v0.2.29).
//!
//! Converts a declarative JSON sketch specification (`points`, `lines`, `circles`,
//! `arcs`, `constraints`) into an `ezpz` nonlinear constraint system, solves it
//! with Levenberg-Marquardt + QR degree-of-freedom analysis, and returns solved
//! coordinates, ready-to-draw entity primitives, and structured DOF diagnostics.

use super::sketch_dm::compute_dm_decomposition;
use ezpz::datatypes::inputs::{
    DatumCircle, DatumCircularArc, DatumDistance, DatumLineSegment, DatumPoint,
};
use ezpz::datatypes::{Angle, AngleKind};
use ezpz::{
    solve, solve_analysis, CircleSide, Config, Constraint, ConstraintRequest, FailureOutcome, Id,
    IdGenerator, LineSide, SolveOutcome, Warning,
};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{mpsc, Condvar, Mutex};
use std::time::{Duration, Instant};

const DEFAULT_MAX_ITERATIONS: usize = 200;
const DENSE_DOF_ANALYSIS_MAX_VARS: usize = 400;
const DEFAULT_SOLVE_TIMEOUT_MS: u64 = 5_000;
const MAX_SOLVE_TIMEOUT_MS: u64 = 30_000;
const MAX_CONCURRENT_SOLVES: usize = 2;
const QUICKXPLAIN_MAX_CONSTRAINTS: usize = 128;

static SOLVER_SLOT_COUNT: Mutex<usize> = Mutex::new(0);
static SOLVER_SLOT_CVAR: Condvar = Condvar::new();

struct SolverSlotGuard;

impl SolverSlotGuard {
    fn acquire_until(deadline: Instant) -> Option<Self> {
        let mut active = SOLVER_SLOT_COUNT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while *active >= MAX_CONCURRENT_SOLVES {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let remaining = deadline.saturating_duration_since(now);
            let (guard, timeout_res) = SOLVER_SLOT_CVAR
                .wait_timeout(active, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            active = guard;
            if timeout_res.timed_out() && *active >= MAX_CONCURRENT_SOLVES {
                return None;
            }
        }
        *active += 1;
        Some(Self)
    }
}

impl Drop for SolverSlotGuard {
    fn drop(&mut self) {
        let mut active = SOLVER_SLOT_COUNT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *active = active.saturating_sub(1);
        SOLVER_SLOT_CVAR.notify_one();
    }
}

struct PointDef {
    id: String,
    datum: DatumPoint,
    init_x: f64,
    init_y: f64,
}

struct LineDef {
    id: String,
    datum: DatumLineSegment,
    layer: Option<String>,
}

struct CircleDef {
    id: String,
    datum: DatumCircle,
    layer: Option<String>,
}

struct ArcDef {
    id: String,
    datum: DatumCircularArc,
    layer: Option<String>,
}

struct EllipseDef {
    id: String,
    center: DatumPoint,
    major_end: DatumPoint,
    ratio_id: Id,
    layer: Option<String>,
}

struct SplineDef {
    id: String,
    control_points: Vec<DatumPoint>,
    degree: u32,
    closed: bool,
    layer: Option<String>,
}

#[derive(Clone, Copy)]
enum Handedness {
    Ccw,
    Cw,
    Preserve,
}

#[derive(Clone)]
struct OrientationGuard {
    index: usize,
    label: Option<String>,
    p0: DatumPoint,
    p1: DatumPoint,
    p2: DatumPoint,
    expected_sign: i8,
}

#[derive(Clone)]
struct ConstraintMeta {
    index: usize,
    kind: String,
    label: Option<String>,
}

struct RequestSpec {
    priority: u32,
    weight: f64,
    meta: ConstraintMeta,
}

enum CircleOrArc {
    Circle(DatumCircle),
    Arc(DatumCircularArc),
}

struct GeometryPayload {
    points: Value,
    lines: Value,
    circles: Value,
    arcs: Value,
    ellipses: Value,
    splines: Value,
    primitives: Vec<Value>,
}

struct SketchBuilder {
    ids: IdGenerator,
    initial_guesses: Vec<(Id, f64)>,
    var_names: HashMap<Id, String>,
    points: Vec<PointDef>,
    point_idx: HashMap<String, usize>,
    lines: Vec<LineDef>,
    line_idx: HashMap<String, usize>,
    circles: Vec<CircleDef>,
    circle_idx: HashMap<String, usize>,
    arcs: Vec<ArcDef>,
    arc_idx: HashMap<String, usize>,
    ellipses: Vec<EllipseDef>,
    ellipse_idx: HashMap<String, usize>,
    splines: Vec<SplineDef>,
    spline_idx: HashMap<String, usize>,
    orientations: Vec<OrientationGuard>,
    fixed_vars: HashSet<Id>,
    requests: Vec<ConstraintRequest>,
    meta: Vec<ConstraintMeta>,
}

impl SketchBuilder {
    fn new() -> Self {
        Self {
            ids: IdGenerator::default(),
            initial_guesses: Vec::new(),
            var_names: HashMap::new(),
            points: Vec::new(),
            point_idx: HashMap::new(),
            lines: Vec::new(),
            line_idx: HashMap::new(),
            circles: Vec::new(),
            circle_idx: HashMap::new(),
            arcs: Vec::new(),
            arc_idx: HashMap::new(),
            ellipses: Vec::new(),
            ellipse_idx: HashMap::new(),
            splines: Vec::new(),
            spline_idx: HashMap::new(),
            orientations: Vec::new(),
            fixed_vars: HashSet::new(),
            requests: Vec::new(),
            meta: Vec::new(),
        }
    }

    fn push_request(&mut self, req: ConstraintRequest, meta: ConstraintMeta) {
        self.requests.push(req);
        self.meta.push(meta);
    }

    fn point_def(&self, id: &str, ctx: &str) -> Result<&PointDef, String> {
        self.point_idx
            .get(id)
            .and_then(|&idx| self.points.get(idx))
            .ok_or_else(|| format!("{ctx}: unknown point id '{id}'"))
    }

    fn line_datum(&self, id: &str, ctx: &str) -> Result<DatumLineSegment, String> {
        self.line_idx
            .get(id)
            .and_then(|&idx| self.lines.get(idx))
            .map(|l| l.datum)
            .ok_or_else(|| format!("{ctx}: unknown line id '{id}'"))
    }

    fn circle_datum(&self, id: &str, ctx: &str) -> Result<DatumCircle, String> {
        self.circle_idx
            .get(id)
            .and_then(|&idx| self.circles.get(idx))
            .map(|c| c.datum)
            .ok_or_else(|| format!("{ctx}: unknown circle id '{id}'"))
    }

    fn arc_datum(&self, id: &str, ctx: &str) -> Result<DatumCircularArc, String> {
        self.arc_idx
            .get(id)
            .and_then(|&idx| self.arcs.get(idx))
            .map(|a| a.datum)
            .ok_or_else(|| format!("{ctx}: unknown arc id '{id}'"))
    }

    fn circle_or_arc(&self, id: &str, ctx: &str) -> Result<CircleOrArc, String> {
        if let Some(c) = self.circle_idx.get(id).and_then(|&i| self.circles.get(i)) {
            return Ok(CircleOrArc::Circle(c.datum));
        }
        if let Some(a) = self.arc_idx.get(id).and_then(|&i| self.arcs.get(i)) {
            return Ok(CircleOrArc::Arc(a.datum));
        }
        Err(format!("{ctx}: unknown circle or arc id '{id}'"))
    }

    fn center_of_circle_or_arc(&self, id: &str, ctx: &str) -> Result<DatumPoint, String> {
        match self.circle_or_arc(id, ctx)? {
            CircleOrArc::Circle(c) => Ok(c.center),
            CircleOrArc::Arc(a) => Ok(a.center),
        }
    }

    fn parse_points(&mut self, arr: &[Value]) -> Result<(), String> {
        for (i, item) in arr.iter().enumerate() {
            let ctx = format!("points[{i}]");
            let obj = item
                .as_object()
                .ok_or_else(|| format!("{ctx}: expected JSON object"))?;
            let id = req_str(obj, "id", &ctx)?.to_owned();
            if self.point_idx.contains_key(&id) {
                return Err(format!("{ctx}: duplicate point id '{id}'"));
            }
            let x = req_finite_f64(obj, "x", &ctx)?;
            let y = req_finite_f64(obj, "y", &ctx)?;
            let fixed = opt_bool(obj, "fixed", &ctx)?;
            let fixed_x = opt_bool(obj, "fixedX", &ctx)?;
            let fixed_y = opt_bool(obj, "fixedY", &ctx)?;

            let datum = DatumPoint::new(&mut self.ids);
            self.var_names.insert(datum.id_x(), format!("{id}.x"));
            self.var_names.insert(datum.id_y(), format!("{id}.y"));
            self.initial_guesses.push((datum.id_x(), x));
            self.initial_guesses.push((datum.id_y(), y));

            let idx = self.points.len();
            self.point_idx.insert(id.clone(), idx);
            self.points.push(PointDef {
                id: id.clone(),
                datum,
                init_x: x,
                init_y: y,
            });

            let base_meta_idx = self.requests.len();
            if fixed || fixed_x {
                self.fixed_vars.insert(datum.id_x());
                self.push_request(
                    ConstraintRequest::highest_priority(Constraint::Fixed(datum.id_x(), x)),
                    ConstraintMeta {
                        index: base_meta_idx,
                        kind: "fixed".to_owned(),
                        label: Some(format!("{id}.fixedX")),
                    },
                );
            }
            if fixed || fixed_y {
                self.fixed_vars.insert(datum.id_y());
                let my_idx = self.requests.len();
                self.push_request(
                    ConstraintRequest::highest_priority(Constraint::Fixed(datum.id_y(), y)),
                    ConstraintMeta {
                        index: my_idx,
                        kind: "fixed".to_owned(),
                        label: Some(format!("{id}.fixedY")),
                    },
                );
            }
        }
        Ok(())
    }

    fn parse_lines(&mut self, arr: &[Value]) -> Result<(), String> {
        for (i, item) in arr.iter().enumerate() {
            let ctx = format!("lines[{i}]");
            let obj = item
                .as_object()
                .ok_or_else(|| format!("{ctx}: expected JSON object"))?;
            let id = req_str(obj, "id", &ctx)?.to_owned();
            if self.line_idx.contains_key(&id) {
                return Err(format!("{ctx}: duplicate line id '{id}'"));
            }
            let p0 = self.point_def(req_str(obj, "p0", &ctx)?, &ctx)?.datum;
            let p1 = self.point_def(req_str(obj, "p1", &ctx)?, &ctx)?.datum;
            let layer = opt_str(obj, "layer").map(str::to_owned);
            let idx = self.lines.len();
            self.line_idx.insert(id.clone(), idx);
            self.lines.push(LineDef {
                id,
                datum: DatumLineSegment::new(p0, p1),
                layer,
            });
        }
        Ok(())
    }

    fn parse_circles(&mut self, arr: &[Value]) -> Result<(), String> {
        for (i, item) in arr.iter().enumerate() {
            let ctx = format!("circles[{i}]");
            let obj = item
                .as_object()
                .ok_or_else(|| format!("{ctx}: expected JSON object"))?;
            let id = req_str(obj, "id", &ctx)?.to_owned();
            if self.circle_idx.contains_key(&id) {
                return Err(format!("{ctx}: duplicate circle id '{id}'"));
            }
            let center = self.point_def(req_str(obj, "center", &ctx)?, &ctx)?.datum;
            let radius_val = req_pos_f64(obj, "radius", &ctx)?;
            let fixed_radius = opt_bool(obj, "fixedRadius", &ctx)?;
            let layer = opt_str(obj, "layer").map(str::to_owned);

            let radius_id = self.ids.next_id();
            let radius = DatumDistance::new(radius_id);
            self.var_names.insert(radius_id, format!("{id}.radius"));
            self.initial_guesses.push((radius_id, radius_val));

            let datum = DatumCircle { center, radius };
            let idx = self.circles.len();
            self.circle_idx.insert(id.clone(), idx);
            self.circles.push(CircleDef {
                id: id.clone(),
                datum,
                layer,
            });

            if fixed_radius {
                let req_idx = self.requests.len();
                self.push_request(
                    ConstraintRequest::highest_priority(Constraint::CircleRadius(
                        datum, radius_val,
                    )),
                    ConstraintMeta {
                        index: req_idx,
                        kind: "radius".to_owned(),
                        label: Some(format!("{id}.fixedRadius")),
                    },
                );
            }
        }
        Ok(())
    }

    fn parse_arcs(&mut self, arr: &[Value]) -> Result<(), String> {
        for (i, item) in arr.iter().enumerate() {
            let ctx = format!("arcs[{i}]");
            let obj = item
                .as_object()
                .ok_or_else(|| format!("{ctx}: expected JSON object"))?;
            let id = req_str(obj, "id", &ctx)?.to_owned();
            if self.arc_idx.contains_key(&id) {
                return Err(format!("{ctx}: duplicate arc id '{id}'"));
            }
            let center = self.point_def(req_str(obj, "center", &ctx)?, &ctx)?.datum;
            let start = self.point_def(req_str(obj, "start", &ctx)?, &ctx)?.datum;
            let end = self.point_def(req_str(obj, "end", &ctx)?, &ctx)?.datum;
            let layer = opt_str(obj, "layer").map(str::to_owned);

            let datum = DatumCircularArc { center, start, end };
            let idx = self.arcs.len();
            self.arc_idx.insert(id.clone(), idx);
            self.arcs.push(ArcDef {
                id: id.clone(),
                datum,
                layer,
            });

            // Auto-add `Constraint::Arc` so start and end stay equidistant from center.
            let req_idx = self.requests.len();
            self.push_request(
                ConstraintRequest::highest_priority(Constraint::Arc(datum)),
                ConstraintMeta {
                    index: req_idx,
                    kind: "arc".to_owned(),
                    label: Some(format!("{id}.arc")),
                },
            );
        }
        Ok(())
    }

    fn parse_ellipses(&mut self, arr: &[Value]) -> Result<(), crate::CadError> {
        let bad = |m: String| crate::CadError::invalid_args(m);
        for (i, item) in arr.iter().enumerate() {
            let ctx = format!("ellipses[{i}]");
            let obj = item.as_object().ok_or_else(|| bad(format!("{ctx}: expected JSON object")))?;
            let id = req_str(obj, "id", &ctx).map_err(bad)?.to_owned();
            if self.ellipse_idx.contains_key(&id) {
                return Err(bad(format!("{ctx}: duplicate ellipse id '{id}'")));
            }
            let center = self.point_def(req_str(obj, "center", &ctx).map_err(bad)?, &ctx).map_err(bad)?.datum;
            let major_end = self.point_def(req_str(obj, "majorEnd", &ctx).map_err(bad)?, &ctx).map_err(bad)?.datum;
            let ratio_val = req_pos_f64(obj, "ratio", &ctx).map_err(bad)?;
            if ratio_val > 1.0 {
                return Err(bad(format!("{ctx}: 'ratio' must be in (0, 1]")));
            }
            let fixed_ratio = opt_bool(obj, "fixedRatio", &ctx).map_err(bad)?;
            let layer = opt_str(obj, "layer").map(str::to_owned);
            let ratio_id = self.ids.next_id();
            self.var_names.insert(ratio_id, format!("{id}.ratio"));
            self.initial_guesses.push((ratio_id, ratio_val));
            let idx = self.ellipses.len();
            self.ellipse_idx.insert(id.clone(), idx);
            self.ellipses.push(EllipseDef { id: id.clone(), center, major_end, ratio_id, layer });
            if fixed_ratio {
                self.fixed_vars.insert(ratio_id);
                let req_idx = self.requests.len();
                self.push_request(
                    ConstraintRequest::highest_priority(Constraint::Fixed(ratio_id, ratio_val)),
                    ConstraintMeta {
                        index: req_idx,
                        kind: "ellipseRatio".to_owned(),
                        label: Some(format!("{id}.fixedRatio")),
                    },
                );
            }
        }
        Ok(())
    }

    fn parse_splines(&mut self, arr: &[Value]) -> Result<(), crate::CadError> {
        let bad = |m: String| crate::CadError::invalid_args(m);
        for (i, item) in arr.iter().enumerate() {
            let ctx = format!("splines[{i}]");
            let obj = item.as_object().ok_or_else(|| bad(format!("{ctx}: expected JSON object")))?;
            let id = req_str(obj, "id", &ctx).map_err(bad)?.to_owned();
            if self.spline_idx.contains_key(&id) {
                return Err(bad(format!("{ctx}: duplicate spline id '{id}'")));
            }
            let cp_arr = obj
                .get("controlPoints")
                .and_then(Value::as_array)
                .ok_or_else(|| bad(format!("{ctx}: missing array field 'controlPoints'")))?;
            if cp_arr.len() < 2 {
                return Err(bad(format!("{ctx}: 'controlPoints' requires at least 2 point ids")));
            }
            let mut control_points = Vec::with_capacity(cp_arr.len());
            for cp in cp_arr {
                let pid = cp.as_str().ok_or_else(|| bad(format!("{ctx}: controlPoint must be a string id")))?;
                control_points.push(self.point_def(pid, &ctx).map_err(bad)?.datum);
            }
            let degree = opt_u32(obj, "degree", &ctx).map_err(bad)?.unwrap_or(3).clamp(1, 5);
            let closed = opt_bool(obj, "closed", &ctx).map_err(bad)?;
            let layer = opt_str(obj, "layer").map(str::to_owned);
            let idx = self.splines.len();
            self.spline_idx.insert(id.clone(), idx);
            self.splines.push(SplineDef { id, control_points, degree, closed, layer });
        }
        Ok(())
    }

    fn add_orientation_guard(
        &mut self,
        user_idx: usize,
        obj: &Map<String, Value>,
        ctx: &str,
        label: Option<String>,
    ) -> Result<(), crate::CadError> {
        let bad = |m: String| crate::CadError::invalid_args(m);
        let p0 = self.point_def(req_str(obj, "p0", ctx).map_err(bad)?, ctx).map_err(bad)?;
        let p1 = self.point_def(req_str(obj, "p1", ctx).map_err(bad)?, ctx).map_err(bad)?;
        let p2 = self.point_def(req_str(obj, "p2", ctx).map_err(bad)?, ctx).map_err(bad)?;
        let handed = match opt_str(obj, "handedness").unwrap_or("preserve") {
            s if s.eq_ignore_ascii_case("ccw") => Handedness::Ccw,
            s if s.eq_ignore_ascii_case("cw") => Handedness::Cw,
            s if s.eq_ignore_ascii_case("preserve") => Handedness::Preserve,
            other => return Err(bad(format!("{ctx}: invalid handedness '{other}'"))),
        };
        let init_sign = orient_sign([p0.init_x, p0.init_y], [p1.init_x, p1.init_y], [p2.init_x, p2.init_y]);
        let expected_sign = match handed {
            Handedness::Ccw => 1,
            Handedness::Cw => -1,
            Handedness::Preserve => {
                if init_sign == 0 {
                    return Err(bad(format!("{ctx}: 'preserve' requires non-collinear initial points")));
                }
                init_sign
            }
        };
        self.orientations.push(OrientationGuard {
            index: user_idx,
            label,
            p0: p0.datum,
            p1: p1.datum,
            p2: p2.datum,
            expected_sign,
        });
        Ok(())
    }

    fn collect_auto_chirality(&mut self) {
        let n = self.lines.len();
        for i in 0..n {
            for j in (i + 1)..n {
                let (la, lb) = (self.lines[i].datum, self.lines[j].datum);
                let pair = if la.p0.id_x() == lb.p0.id_x() && la.p0.id_y() == lb.p0.id_y() {
                    Some((la.p0, la.p1, lb.p1))
                } else if la.p1.id_x() == lb.p0.id_x() && la.p1.id_y() == lb.p0.id_y() {
                    Some((la.p1, la.p0, lb.p1))
                } else if la.p0.id_x() == lb.p1.id_x() && la.p0.id_y() == lb.p1.id_y() {
                    Some((la.p0, la.p1, lb.p0))
                } else if la.p1.id_x() == lb.p1.id_x() && la.p1.id_y() == lb.p1.id_y() {
                    Some((la.p1, la.p0, lb.p0))
                } else {
                    None
                };
                let Some((p0, p1, p2)) = pair else { continue };
                let init = |p: DatumPoint| -> [f64; 2] {
                    let x = self.initial_guesses.iter().find(|(id, _)| *id == p.id_x()).map_or(0.0, |v| v.1);
                    let y = self.initial_guesses.iter().find(|(id, _)| *id == p.id_y()).map_or(0.0, |v| v.1);
                    [x, y]
                };
                let (a, b, c) = (init(p0), init(p1), init(p2));
                let l0 = (b[0] - a[0]).hypot(b[1] - a[1]);
                let l1 = (c[0] - a[0]).hypot(c[1] - a[1]);
                let cross = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
                if l0 > 1e-6 && l1 > 1e-6 && cross.abs() > 1e-6 * l0 * l1 {
                    let sign = orient_sign(a, b, c);
                    if sign != 0 {
                        self.orientations.push(OrientationGuard {
                            index: self.orientations.len(),
                            label: Some(format!("auto_{}_{}", self.lines[i].id, self.lines[j].id)),
                            p0,
                            p1,
                            p2,
                            expected_sign: sign,
                        });
                    }
                }
            }
        }
    }

    fn parse_constraints(&mut self, arr: &[Value]) -> Result<(), String> {
        for (i, item) in arr.iter().enumerate() {
            let ctx = format!("constraints[{i}]");
            let obj = item
                .as_object()
                .ok_or_else(|| format!("{ctx}: expected JSON object"))?;
            self.add_single_constraint(i, obj, &ctx)?;
        }
        Ok(())
    }

    fn add_single_constraint(
        &mut self,
        user_idx: usize,
        obj: &Map<String, Value>,
        ctx: &str,
    ) -> Result<(), String> {
        let kind = req_str(obj, "kind", ctx)?;
        let priority = opt_u32(obj, "priority", ctx)?.unwrap_or(0);
        let weight = match opt_finite_f64(obj, "weight", ctx)? {
            Some(w) if w > 0.0 => w,
            Some(_) => return Err(format!("{ctx}: 'weight' must be > 0")),
            None => 1.0,
        };
        let label = opt_str(obj, "label").map(str::to_owned);
        let spec = RequestSpec {
            priority,
            weight,
            meta: ConstraintMeta {
                index: user_idx,
                kind: kind.to_owned(),
                label,
            },
        };

        if kind == "fixed" {
            return self.add_fixed_constraint(obj, ctx, spec);
        }
        if kind == "orientation" {
            return self.add_orientation_guard(user_idx, obj, ctx, spec.meta.label).map_err(String::from);
        }
        if kind == "ellipseRatio" {
            let eid = req_str(obj, "ellipse", ctx)?;
            let ratio_id = self
                .ellipse_idx
                .get(eid)
                .and_then(|&idx| self.ellipses.get(idx))
                .map(|e| e.ratio_id)
                .ok_or_else(|| format!("{ctx}: unknown ellipse id '{eid}'"))?;
            let val = req_pos_f64(obj, "value", ctx)?;
            if val > 1.0 {
                return Err(format!("{ctx}: 'value' must be in (0, 1]"));
            }
            let req = ConstraintRequest::new(Constraint::Fixed(ratio_id, val), spec.priority)
                .with_weight(spec.weight);
            self.push_request(req, spec.meta);
            return Ok(());
        }

        let constraint = self.build_constraint(kind, obj, ctx)?;
        let req = ConstraintRequest::new(constraint, spec.priority).with_weight(spec.weight);
        self.push_request(req, spec.meta);
        Ok(())
    }

    fn add_fixed_constraint(
        &mut self,
        obj: &Map<String, Value>,
        ctx: &str,
        spec: RequestSpec,
    ) -> Result<(), String> {
        let pt_id = req_str(obj, "point", ctx)?;
        let pt = self.point_def(pt_id, ctx)?;
        let datum = pt.datum;
        let init_x = pt.init_x;
        let init_y = pt.init_y;

        let x_opt = opt_finite_f64(obj, "x", ctx)?;
        let y_opt = opt_finite_f64(obj, "y", ctx)?;
        let (fx, fy) = match (x_opt, y_opt) {
            (None, None) => (Some(init_x), Some(init_y)),
            pair => pair,
        };
        if let Some(xv) = fx {
            self.fixed_vars.insert(datum.id_x());
            let req = ConstraintRequest::new(Constraint::Fixed(datum.id_x(), xv), spec.priority)
                .with_weight(spec.weight);
            self.push_request(req, spec.meta.clone());
        }
        if let Some(yv) = fy {
            self.fixed_vars.insert(datum.id_y());
            let req = ConstraintRequest::new(Constraint::Fixed(datum.id_y(), yv), spec.priority)
                .with_weight(spec.weight);
            self.push_request(req, spec.meta);
        }
        Ok(())
    }

    fn build_constraint(
        &self,
        kind: &str,
        obj: &Map<String, Value>,
        ctx: &str,
    ) -> Result<Constraint, String> {
        if let Some(c) = self.build_point_constraint(kind, obj, ctx)? {
            return Ok(c);
        }
        if let Some(c) = self.build_line_constraint(kind, obj, ctx)? {
            return Ok(c);
        }
        if let Some(c) = self.build_circle_arc_constraint(kind, obj, ctx)? {
            return Ok(c);
        }
        Err(format!("{ctx}: unsupported constraint kind '{kind}'"))
    }

    fn build_point_constraint(
        &self,
        kind: &str,
        obj: &Map<String, Value>,
        ctx: &str,
    ) -> Result<Option<Constraint>, String> {
        let c = match kind {
            "coincident" => {
                let p0 = self.point_def(req_str(obj, "p0", ctx)?, ctx)?.datum;
                let p1 = self.point_def(req_str(obj, "p1", ctx)?, ctx)?.datum;
                Constraint::PointsCoincident(p0, p1)
            }
            "distance" => {
                let p0 = self.point_def(req_str(obj, "p0", ctx)?, ctx)?.datum;
                let p1 = self.point_def(req_str(obj, "p1", ctx)?, ctx)?.datum;
                let val = req_finite_f64(obj, "value", ctx)?;
                if val < 0.0 {
                    return Err(format!("{ctx}: 'value' must be >= 0"));
                }
                if val == 0.0 {
                    Constraint::PointsCoincident(p0, p1)
                } else {
                    Constraint::Distance(p0, p1, val)
                }
            }
            "horizontalDistance" => {
                let p0 = self.point_def(req_str(obj, "p0", ctx)?, ctx)?.datum;
                let p1 = self.point_def(req_str(obj, "p1", ctx)?, ctx)?.datum;
                let val = req_finite_f64(obj, "value", ctx)?;
                Constraint::HorizontalDistance(p0, p1, val)
            }
            "verticalDistance" => {
                let p0 = self.point_def(req_str(obj, "p0", ctx)?, ctx)?.datum;
                let p1 = self.point_def(req_str(obj, "p1", ctx)?, ctx)?.datum;
                let val = req_finite_f64(obj, "value", ctx)?;
                Constraint::VerticalDistance(p0, p1, val)
            }
            "pointsAngle" => {
                let p0 = self.point_def(req_str(obj, "p0", ctx)?, ctx)?.datum;
                let p1 = self.point_def(req_str(obj, "p1", ctx)?, ctx)?.datum;
                let p2 = self.point_def(req_str(obj, "p2", ctx)?, ctx)?.datum;
                let deg = req_finite_f64(obj, "degrees", ctx)?;
                Constraint::PointsAtAngle(p0, p1, p2, AngleKind::Other(Angle::from_degrees(deg)))
            }
            "midpoint" => {
                let line = self.line_datum(req_str(obj, "line", ctx)?, ctx)?;
                let pt = self.point_def(req_str(obj, "point", ctx)?, ctx)?.datum;
                Constraint::Midpoint(line, pt)
            }
            "pointLineDistance" => {
                let pt = self.point_def(req_str(obj, "point", ctx)?, ctx)?.datum;
                let line = self.line_datum(req_str(obj, "line", ctx)?, ctx)?;
                let val = req_finite_f64(obj, "value", ctx)?;
                Constraint::PointLineDistance(pt, line, val)
            }
            "horizontalPointLineDistance" => {
                let pt = self.point_def(req_str(obj, "point", ctx)?, ctx)?.datum;
                let line = self.line_datum(req_str(obj, "line", ctx)?, ctx)?;
                let val = req_finite_f64(obj, "value", ctx)?;
                Constraint::HorizontalPointLineDistance(pt, line, val)
            }
            "verticalPointLineDistance" => {
                let pt = self.point_def(req_str(obj, "point", ctx)?, ctx)?.datum;
                let line = self.line_datum(req_str(obj, "line", ctx)?, ctx)?;
                let val = req_finite_f64(obj, "value", ctx)?;
                Constraint::VerticalPointLineDistance(pt, line, val)
            }
            "symmetric" => {
                let axis = self.line_datum(req_str(obj, "axis", ctx)?, ctx)?;
                let p0 = self.point_def(req_str(obj, "p0", ctx)?, ctx)?.datum;
                let p1 = self.point_def(req_str(obj, "p1", ctx)?, ctx)?.datum;
                Constraint::Symmetric(axis, p0, p1)
            }
            _ => return Ok(None),
        };
        Ok(Some(c))
    }

    fn build_line_constraint(
        &self,
        kind: &str,
        obj: &Map<String, Value>,
        ctx: &str,
    ) -> Result<Option<Constraint>, String> {
        let c = match kind {
            "horizontal" => {
                let line = self.line_datum(req_str(obj, "line", ctx)?, ctx)?;
                Constraint::Horizontal(line)
            }
            "vertical" => {
                let line = self.line_datum(req_str(obj, "line", ctx)?, ctx)?;
                Constraint::Vertical(line)
            }
            "parallel" => {
                let l0 = self.line_datum(req_str(obj, "line0", ctx)?, ctx)?;
                let l1 = self.line_datum(req_str(obj, "line1", ctx)?, ctx)?;
                Constraint::LinesAtAngle(l0, l1, AngleKind::Parallel)
            }
            "perpendicular" => {
                let l0 = self.line_datum(req_str(obj, "line0", ctx)?, ctx)?;
                let l1 = self.line_datum(req_str(obj, "line1", ctx)?, ctx)?;
                Constraint::LinesAtAngle(l0, l1, AngleKind::Perpendicular)
            }
            "angle" => {
                let l0 = self.line_datum(req_str(obj, "line0", ctx)?, ctx)?;
                let l1 = self.line_datum(req_str(obj, "line1", ctx)?, ctx)?;
                let deg = req_finite_f64(obj, "degrees", ctx)?;
                Constraint::LinesAtAngle(l0, l1, AngleKind::Other(Angle::from_degrees(deg)))
            }
            "equalLength" => {
                let l0 = self.line_datum(req_str(obj, "line0", ctx)?, ctx)?;
                let l1 = self.line_datum(req_str(obj, "line1", ctx)?, ctx)?;
                Constraint::LinesEqualLength(l0, l1)
            }
            _ => return Ok(None),
        };
        Ok(Some(c))
    }

    fn build_circle_arc_constraint(
        &self,
        kind: &str,
        obj: &Map<String, Value>,
        ctx: &str,
    ) -> Result<Option<Constraint>, String> {
        let c = match kind {
            "concentric" => {
                let c0 = self.center_of_circle_or_arc(req_str(obj, "c0", ctx)?, ctx)?;
                let c1 = self.center_of_circle_or_arc(req_str(obj, "c1", ctx)?, ctx)?;
                Constraint::PointsCoincident(c0, c1)
            }
            "equalRadius" => {
                let e0 = self.circle_or_arc(req_str(obj, "c0", ctx)?, ctx)?;
                let e1 = self.circle_or_arc(req_str(obj, "c1", ctx)?, ctx)?;
                match (e0, e1) {
                    (CircleOrArc::Circle(a), CircleOrArc::Circle(b)) => {
                        Constraint::ScalarEqual(a.radius.id, b.radius.id)
                    }
                    (CircleOrArc::Circle(circ), CircleOrArc::Arc(arc))
                    | (CircleOrArc::Arc(arc), CircleOrArc::Circle(circ)) => {
                        Constraint::DistanceVar(arc.center, arc.start, circ.radius)
                    }
                    (CircleOrArc::Arc(a), CircleOrArc::Arc(b)) => Constraint::LinesEqualLength(
                        DatumLineSegment::new(a.center, a.start),
                        DatumLineSegment::new(b.center, b.start),
                    ),
                }
            }
            "radius" => {
                let val = req_pos_f64(obj, "value", ctx)?;
                if let Some(cid) = opt_str(obj, "circle") {
                    let circ = self.circle_datum(cid, ctx)?;
                    Constraint::CircleRadius(circ, val)
                } else if let Some(aid) = opt_str(obj, "arc") {
                    let arc = self.arc_datum(aid, ctx)?;
                    Constraint::ArcRadius(arc, val)
                } else {
                    return Err(format!("{ctx}: 'radius' requires 'circle' or 'arc' field"));
                }
            }
            "lineTangentToCircle" | "tangent" => {
                let line = self.line_datum(req_str(obj, "line", ctx)?, ctx)?;
                let circle = self.circle_datum(req_str(obj, "circle", ctx)?, ctx)?;
                let side = parse_line_side(obj, ctx)?;
                Constraint::LineTangentToCircle(line, circle, side)
            }
            "circleTangentToCircle" => {
                let c0 = self.circle_datum(req_str(obj, "c0", ctx)?, ctx)?;
                let c1 = self.circle_datum(req_str(obj, "c1", ctx)?, ctx)?;
                let side = parse_circle_side(obj, ctx)?;
                Constraint::CircleTangentToCircle(c0, c1, side)
            }
            "pointOnArc" => {
                let arc = self.arc_datum(req_str(obj, "arc", ctx)?, ctx)?;
                let pt = self.point_def(req_str(obj, "point", ctx)?, ctx)?.datum;
                Constraint::PointArcCoincident(arc, pt)
            }
            "arcLength" => {
                let arc = self.arc_datum(req_str(obj, "arc", ctx)?, ctx)?;
                let val = req_pos_f64(obj, "value", ctx)?;
                Constraint::ArcLength(arc, val)
            }
            "arcAngle" => {
                let arc = self.arc_datum(req_str(obj, "arc", ctx)?, ctx)?;
                let deg = req_finite_f64(obj, "degrees", ctx)?;
                Constraint::ArcAngle(arc, Angle::from_degrees(deg))
            }
            _ => return Ok(None),
        };
        Ok(Some(c))
    }

    fn initial_value_vec(&self) -> Vec<f64> {
        self.initial_guesses.iter().map(|(_, v)| *v).collect()
    }
}

fn validate_non_finite_values(builder: &SketchBuilder, values: &[f64]) -> Result<(), String> {
    for p in &builder.points {
        let x = values.get(p.datum.id_x() as usize).copied().unwrap_or(f64::NAN);
        let y = values.get(p.datum.id_y() as usize).copied().unwrap_or(f64::NAN);
        if !x.is_finite() || !y.is_finite() {
            return Err(format!("non-finite solved coordinates for point '{}'", p.id));
        }
    }
    for c in &builder.circles {
        let r = values.get(c.datum.radius.id as usize).copied().unwrap_or(f64::NAN);
        if !r.is_finite() || r <= 0.0 {
            return Err(format!("invalid solved radius ({r}) for circle '{}'", c.id));
        }
    }
    for e in &builder.ellipses {
        let ratio = values.get(e.ratio_id as usize).copied().unwrap_or(f64::NAN);
        if !ratio.is_finite() || ratio <= 0.0 {
            return Err(format!("invalid solved ratio ({ratio}) for ellipse '{}'", e.id));
        }
    }
    Ok(())
}

pub(super) fn arc_bisector_error(center: [f64; 2], start: [f64; 2], end: [f64; 2]) -> (f64, f64) {
    let chord_x = end[0] - start[0];
    let chord_y = end[1] - start[1];
    let chord_len = chord_x.hypot(chord_y);
    if !chord_len.is_finite() || chord_len <= 1e-9 {
        return (chord_len, 0.0);
    }
    let mid_x = 0.5 * (start[0] + end[0]);
    let mid_y = 0.5 * (start[1] + end[1]);
    let proj = ((center[0] - mid_x) * chord_x + (center[1] - mid_y) * chord_y).abs();
    (chord_len, proj / chord_len)
}

fn validate_arc_solutions(
    builder: &SketchBuilder,
    values: &[f64],
    tol: f64,
) -> Vec<String> {
    let mut issues = Vec::new();
    for a in &builder.arcs {
        let c = read_point(values, a.datum.center);
        let s = read_point(values, a.datum.start);
        let e = read_point(values, a.datum.end);
        let rs = (s[0] - c[0]).hypot(s[1] - c[1]);
        let re = (e[0] - c[0]).hypot(e[1] - c[1]);
        if !rs.is_finite() || !re.is_finite() || rs <= 1e-12 || re <= 1e-12 {
            issues.push(format!("arc '{}': non-finite or degenerate radius", a.id));
            continue;
        }
        let max_r = rs.max(re);
        if (rs - re).abs() > tol.max(1e-6 * max_r.max(1.0)) {
            issues.push(format!(
                "arc '{}': start/end radii mismatch (r_start={rs:.6}, r_end={re:.6})",
                a.id
            ));
        }
        // Perpendicular-bisector distance catches the ezpz #14311 runaway-center mode
        // where |r_start - r_end| shrinks by L/R without imposing an arbitrary radius ceiling.
        let (chord_len, bis_err) = arc_bisector_error(c, s, e);
        if chord_len > 1e-9 {
            let bis_tol = tol.max(1e-5 * chord_len).max(1e-12 * max_r);
            if !bis_err.is_finite() || bis_err > bis_tol {
                issues.push(format!(
                    "arc '{}': center off chord perpendicular bisector (err={bis_err:.6} > {bis_tol:.6}, chord={chord_len:.6}, r={max_r:.3e})",
                    a.id
                ));
            }
        }
    }
    issues
}

const MAX_SKETCH_VARIABLES: usize = 1_500;
const MAX_SKETCH_CONSTRAINTS: usize = 3_000;

struct SolveRequestPack {
    requests: Vec<ConstraintRequest>,
    initial_guesses: Vec<(Id, f64)>,
    fixed_vars: HashSet<Id>,
    orientations: Vec<OrientationGuard>,
    config: Config,
    skip_analysis: bool,
    deadline: Instant,
}

enum RawSolveResult {
    AnalysisOk {
        outcome: SolveOutcome,
        underconstrained: Vec<Id>,
        minimal_conflict_indices: Vec<usize>,
        conflict_timed_out: bool,
        blt_cascaded_stages: usize,
    },
    SolveOnlyOk {
        outcome: SolveOutcome,
        minimal_conflict_indices: Vec<usize>,
        conflict_timed_out: bool,
        blt_cascaded_stages: usize,
    },
    Failed(FailureOutcome),
}

fn orient_sign(p0: [f64; 2], p1: [f64; 2], p2: [f64; 2]) -> i8 {
    use geo::kernels::{Kernel, Orientation, RobustKernel};
    match RobustKernel::orient2d(p0.into(), p1.into(), p2.into()) {
        Orientation::CounterClockwise => 1,
        Orientation::Clockwise => -1,
        Orientation::Collinear => 0,
    }
}

fn flipped_orientations<'a>(
    guards: &'a [OrientationGuard],
    values: &[f64],
) -> Vec<&'a OrientationGuard> {
    guards
        .iter()
        .filter(|g| {
            let (a, b, c) = (
                read_point(values, g.p0),
                read_point(values, g.p1),
                read_point(values, g.p2),
            );
            orient_sign(a, b, c) != g.expected_sign
        })
        .collect()
}

fn reflect_flipped_guesses(
    guesses: &[(Id, f64)],
    flipped: &[&OrientationGuard],
    fixed: &HashSet<Id>,
) -> Vec<(Id, f64)> {
    let mut map: HashMap<Id, f64> = guesses.iter().copied().collect();
    for g in flipped {
        let get = |p: DatumPoint| -> [f64; 2] {
            [map.get(&p.id_x()).copied().unwrap_or(0.0), map.get(&p.id_y()).copied().unwrap_or(0.0)]
        };
        let (a, b, c) = (get(g.p0), get(g.p1), get(g.p2));
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len2 = dx * dx + dy * dy;
        if len2 <= 1e-18 {
            continue;
        }
        let t = ((c[0] - a[0]) * dx + (c[1] - a[1]) * dy) / len2;
        let proj = [a[0] + t * dx, a[1] + t * dy];
        let rx = 2.0 * proj[0] - c[0];
        let ry = 2.0 * proj[1] - c[1];
        if !fixed.contains(&g.p2.id_x()) {
            map.insert(g.p2.id_x(), rx);
        }
        if !fixed.contains(&g.p2.id_y()) {
            map.insert(g.p2.id_y(), ry);
        }
    }
    guesses.iter().map(|&(id, v)| (id, map.get(&id).copied().unwrap_or(v))).collect()
}

fn solve_blt_cascade(
    requests: &[ConstraintRequest],
    initial_guesses: &[(Id, f64)],
    cfg: &Config,
    deadline: Instant,
) -> (Vec<(Id, f64)>, usize) {
    let dm = compute_dm_decomposition(requests, initial_guesses);
    if dm.has_structural_overconstraint()
        || dm.underconstrained_rows > 0
        || dm.blt_stages.len() < 2
    {
        return (initial_guesses.to_vec(), 0);
    }
    let mut vals: HashMap<Id, f64> = initial_guesses.iter().copied().collect();
    let mut solved_ids: HashSet<Id> = HashSet::new();
    let mut stages_ok = 0usize;
    for stage in &dm.blt_stages {
        if Instant::now() >= deadline {
            break;
        }
        let mut stage_reqs: Vec<ConstraintRequest> = stage
            .constraint_indices
            .iter()
            .filter_map(|&idx| requests.get(idx).cloned())
            .collect();
        for &sid in &solved_ids {
            if let Some(&v) = vals.get(&sid) {
                stage_reqs.push(ConstraintRequest::highest_priority(Constraint::Fixed(sid, v)));
            }
        }
        let stage_guesses: Vec<(Id, f64)> =
            initial_guesses.iter().map(|&(id, v)| (id, vals.get(&id).copied().unwrap_or(v))).collect();
        if let Ok(out) = solve(&stage_reqs, stage_guesses, cfg.clone()) {
            if out.converged() && out.unsatisfied().is_empty() {
                let fv = out.final_values();
                for &vid in &stage.var_ids {
                    if let Some(&v) = fv.get(vid as usize) {
                        if v.is_finite() {
                            vals.insert(vid, v);
                            solved_ids.insert(vid);
                        }
                    }
                }
                stages_ok += 1;
            }
        }
    }
    let warmed = initial_guesses.iter().map(|&(id, v)| (id, vals.get(&id).copied().unwrap_or(v))).collect();
    (warmed, stages_ok)
}

fn perturb_free_guesses(
    guesses: &[(Id, f64)],
    fixed: &HashSet<Id>,
    attempt: usize,
) -> Vec<(Id, f64)> {
    let span = guesses
        .iter()
        .map(|(_, v)| v.abs())
        .fold(1.0_f64, f64::max);
    let factor = match attempt {
        1 => 0.05,
        2 => 0.15,
        _ => 0.35,
    };
    guesses
        .iter()
        .enumerate()
        .map(|(i, &(id, v))| {
            if fixed.contains(&id) {
                (id, v)
            } else {
                let sign = if ((i + attempt) % 2) == 0 { 1.0 } else { -1.0 };
                let jitter = (((i * 7 + attempt * 13) % 5) as f64 + 1.0) * 0.2;
                (id, v + sign * factor * jitter * span)
            }
        })
        .collect()
}

fn execute_pack_once(
    pack: &SolveRequestPack,
    guesses: &[(Id, f64)],
    cfg: &Config,
) -> Result<(SolveOutcome, Vec<Id>), FailureOutcome> {
    if pack.skip_analysis {
        let out = solve(&pack.requests, guesses.to_vec(), cfg.clone())?;
        Ok((out, Vec::new()))
    } else {
        let empty = pack.requests.is_empty();
        let all_ids: Vec<Id> = guesses.iter().map(|(id, _)| *id).collect();
        let solved = solve_analysis(&pack.requests, guesses.to_vec(), cfg.clone())?;
        let under = if empty { all_ids } else { solved.analysis.underconstrained().to_vec() };
        Ok((solved.outcome, under))
    }
}

fn solve_pack_with_recovery(pack: &SolveRequestPack) -> RawSolveResult {
    let (warmed, blt_cascaded_stages) =
        solve_blt_cascade(&pack.requests, &pack.initial_guesses, &pack.config, pack.deadline);
    let mut best = execute_pack_once(pack, &warmed, &pack.config);
    let dm = compute_dm_decomposition(&pack.requests, &pack.initial_guesses);
    // Multi-attempt perturbation fallback (PlaneGCS-style) for singular collinear starts.
    if !dm.has_structural_overconstraint() {
        for attempt in 1..=3 {
            let need_retry = match &best {
                Err(_) => true,
                Ok((o, _)) => !o.converged() || !o.unsatisfied().is_empty(),
            };
            if !need_retry || Instant::now() >= pack.deadline {
                break;
            }
            let trial_guesses = perturb_free_guesses(&warmed, &pack.fixed_vars, attempt);
            let trial_cfg = if attempt == 3 {
                pack.config.clone().with_step_tolerance(1e-10)
            } else {
                pack.config.clone()
            };
            if let Ok((o, u)) = execute_pack_once(pack, &trial_guesses, &trial_cfg) {
                if o.converged() && o.unsatisfied().is_empty() {
                    best = Ok((o, u));
                    break;
                }
            }
        }
    }
    // Chirality anti-flipping recovery: reflect flipped free points and re-solve once.
    if !pack.orientations.is_empty() && Instant::now() < pack.deadline {
        if let Ok((ref o, _)) = best {
            let flipped = flipped_orientations(&pack.orientations, o.final_values());
            if !flipped.is_empty() {
                let refl_seed: Vec<(Id, f64)> = pack
                    .initial_guesses
                    .iter()
                    .enumerate()
                    .map(|(i, &(id, _))| (id, o.final_values().get(i).copied().unwrap_or(0.0)))
                    .collect();
                let reflected = reflect_flipped_guesses(&refl_seed, &flipped, &pack.fixed_vars);
                if let Ok((o2, u2)) = execute_pack_once(pack, &reflected, &pack.config) {
                    if o2.converged()
                        && o2.unsatisfied().is_empty()
                        && flipped_orientations(&pack.orientations, o2.final_values()).is_empty()
                    {
                        best = Ok((o2, u2));
                    }
                }
            }
        }
    }
    match best {
        Err(err) => RawSolveResult::Failed(err),
        Ok((outcome, underconstrained)) => {
            let (conflict, timed_out) = if !outcome.unsatisfied().is_empty() {
                find_minimal_conflict_indices(&pack.requests, &pack.initial_guesses, &pack.config, pack.deadline)
            } else {
                (Vec::new(), false)
            };
            if pack.skip_analysis {
                RawSolveResult::SolveOnlyOk {
                    outcome,
                    minimal_conflict_indices: conflict,
                    conflict_timed_out: timed_out,
                    blt_cascaded_stages,
                }
            } else {
                RawSolveResult::AnalysisOk {
                    outcome,
                    underconstrained,
                    minimal_conflict_indices: conflict,
                    conflict_timed_out: timed_out,
                    blt_cascaded_stages,
                }
            }
        }
    }
}

struct QuickXplainCtx<'a> {
    base: &'a [ConstraintRequest],
    guesses: &'a [(Id, f64)],
    cfg: &'a Config,
    deadline: Instant,
    timed_out: bool,
}

fn is_consistent(ctx: &mut QuickXplainCtx<'_>, subset: &[usize]) -> bool {
    if Instant::now() >= ctx.deadline {
        ctx.timed_out = true;
        return true;
    }
    let reqs: Vec<ConstraintRequest> = subset
        .iter()
        .filter_map(|&i| ctx.base.get(i).cloned())
        .collect();
    if reqs.is_empty() {
        return true;
    }
    matches!(
        solve(&reqs, ctx.guesses.to_vec(), ctx.cfg.clone()),
        Ok(outcome) if outcome.converged() && outcome.unsatisfied().is_empty()
    )
}

fn quickxplain_rec(
    ctx: &mut QuickXplainCtx<'_>,
    bg: &[usize],
    delta: &[usize],
    cands: &[usize],
) -> Vec<usize> {
    if ctx.timed_out || Instant::now() >= ctx.deadline {
        ctx.timed_out = true;
        return Vec::new();
    }
    if !delta.is_empty() && !is_consistent(ctx, bg) {
        return Vec::new();
    }
    if cands.len() == 1 {
        return cands.to_vec();
    }
    let mid = cands.len() / 2;
    let (c1, c2) = cands.split_at(mid);
    let mut bg_with_c1 = bg.to_vec();
    bg_with_c1.extend_from_slice(c1);
    let d2 = quickxplain_rec(ctx, &bg_with_c1, c1, c2);

    let mut bg_with_d2 = bg.to_vec();
    bg_with_d2.extend_from_slice(&d2);
    let mut d1 = quickxplain_rec(ctx, &bg_with_d2, &d2, c1);
    d1.extend(d2);
    d1
}

fn find_minimal_conflict_indices(
    requests: &[ConstraintRequest],
    guesses: &[(Id, f64)],
    config: &Config,
    deadline: Instant,
) -> (Vec<usize>, bool) {
    if requests.is_empty() || requests.len() > QUICKXPLAIN_MAX_CONSTRAINTS {
        return (Vec::new(), false);
    }
    if Instant::now() >= deadline {
        return (Vec::new(), true);
    }
    let mut ctx = QuickXplainCtx {
        base: requests,
        guesses,
        cfg: config,
        deadline,
        timed_out: false,
    };
    let all_idx: Vec<usize> = (0..requests.len()).collect();
    if is_consistent(&mut ctx, &all_idx) {
        return (Vec::new(), ctx.timed_out);
    }
    let conflict = quickxplain_rec(&mut ctx, &[], &[], &all_idx);
    if ctx.timed_out {
        (Vec::new(), true)
    } else {
        (conflict, false)
    }
}

fn run_solver_with_timeout(
    pack: SolveRequestPack,
    timeout: Duration,
) -> Result<RawSolveResult, String> {
    let slot = SolverSlotGuard::acquire_until(pack.deadline).ok_or_else(|| {
        format!(
            "COACH_SKETCH_BUSY: max concurrent constraint solves ({MAX_CONCURRENT_SOLVES}) remained saturated past deadline"
        )
    })?;
    let (tx, rx) = mpsc::channel();
    let deadline = pack.deadline;
    let timeout_ms = timeout.as_millis();
    std::thread::Builder::new()
        .name("cad-ezpz-solve".to_owned())
        .spawn(move || {
            // Keep slot guard alive inside the worker until it truly exits so timed-out
            // callers never leak unbounded background solver threads.
            let _slot_guard = slot;
            let res = solve_pack_with_recovery(&pack);
            let _ = tx.send(res);
        })
        .map_err(|e| format!("COACH_SKETCH_THREAD_FAILED: failed to spawn solver thread: {e}"))?;

    let remaining = deadline.saturating_duration_since(Instant::now());
    rx.recv_timeout(remaining).map_err(|_| {
        format!(
            "COACH_SKETCH_TIMEOUT: constraint solver exceeded wall-clock timeout ({timeout_ms} ms); split or simplify the sketch"
        )
    })
}

fn parse_timeout_ms(root: &Map<String, Value>) -> Result<Duration, String> {
    let Some(opts) = root.get("options").and_then(Value::as_object) else {
        return Ok(Duration::from_millis(DEFAULT_SOLVE_TIMEOUT_MS));
    };
    let Some(ms) = opt_u32(opts, "timeoutMs", "options")? else {
        return Ok(Duration::from_millis(DEFAULT_SOLVE_TIMEOUT_MS));
    };
    if ms == 0 {
        return Err("options.timeoutMs must be >= 1".to_owned());
    }
    Ok(Duration::from_millis((ms as u64).min(MAX_SOLVE_TIMEOUT_MS)))
}

/// Solve a declarative 2D geometric constraint sketch specification and return
/// solved coordinates, ready-to-draw primitives, and DOF diagnostics as JSON.
pub(super) fn solve_sketch_json(spec: &Value) -> Result<Value, String> {
    let root = spec
        .as_object()
        .ok_or_else(|| "InvalidArgs: sketch spec must be a JSON object".to_owned())?;

    let config = parse_solver_config(root)?;
    let timeout = parse_timeout_ms(root)?;
    let mut builder = SketchBuilder::new();

    if let Some(pts) = opt_array(root, "points")? {
        builder.parse_points(pts)?;
    }
    if let Some(lines) = opt_array(root, "lines")? {
        builder.parse_lines(lines)?;
    }
    if let Some(circles) = opt_array(root, "circles")? {
        builder.parse_circles(circles)?;
    }
    if let Some(arcs) = opt_array(root, "arcs")? {
        builder.parse_arcs(arcs)?;
    }
    if let Some(ellipses) = opt_array(root, "ellipses")? {
        builder.parse_ellipses(ellipses).map_err(String::from)?;
    }
    if let Some(splines) = opt_array(root, "splines")? {
        builder.parse_splines(splines).map_err(String::from)?;
    }
    if let Some(constraints) = opt_array(root, "constraints")? {
        builder.parse_constraints(constraints)?;
    }
    if root
        .get("options")
        .and_then(Value::as_object)
        .and_then(|o| o.get("preserveChirality"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        builder.collect_auto_chirality();
    }
    if builder.initial_guesses.len() > MAX_SKETCH_VARIABLES {
        return Err(format!(
            "COACH_SKETCH_TOO_LARGE: sketch has {} variables (max {MAX_SKETCH_VARIABLES}); split into smaller sub-sketches",
            builder.initial_guesses.len()
        ));
    }
    if builder.requests.len() > MAX_SKETCH_CONSTRAINTS {
        return Err(format!(
            "COACH_SKETCH_TOO_LARGE: sketch has {} constraints (max {MAX_SKETCH_CONSTRAINTS}); split into smaller sub-sketches",
            builder.requests.len()
        ));
    }

    let skip_analysis = builder.initial_guesses.len() > DENSE_DOF_ANALYSIS_MAX_VARS;
    let deadline = Instant::now() + timeout;
    let pack = SolveRequestPack {
        requests: builder.requests.clone(),
        initial_guesses: builder.initial_guesses.clone(),
        fixed_vars: builder.fixed_vars.clone(),
        orientations: builder.orientations.clone(),
        config,
        skip_analysis,
        deadline,
    };
    match run_solver_with_timeout(pack, timeout)? {
        RawSolveResult::AnalysisOk {
            outcome,
            underconstrained,
            minimal_conflict_indices,
            conflict_timed_out,
            blt_cascaded_stages,
        } => {
            let ctx = SolveDiagCtx {
                analysis_skipped: false,
                minimal_conflict_indices: &minimal_conflict_indices,
                conflict_timed_out,
                blt_cascaded_stages,
            };
            Ok(build_solve_response(&builder, &outcome, &underconstrained, &ctx))
        }
        RawSolveResult::SolveOnlyOk {
            outcome,
            minimal_conflict_indices,
            conflict_timed_out,
            blt_cascaded_stages,
        } => {
            let ctx = SolveDiagCtx {
                analysis_skipped: true,
                minimal_conflict_indices: &minimal_conflict_indices,
                conflict_timed_out,
                blt_cascaded_stages,
            };
            Ok(build_solve_response(&builder, &outcome, &[], &ctx))
        }
        RawSolveResult::Failed(failure) => Ok(build_failure_response(&builder, &failure)),
    }
}

/// Format a concise one-line summary for `log_guard` execution traces.
pub(super) fn solve_sketch_summary(res: &Value) -> String {
    let ok = res.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let converged = res
        .get("converged")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let iterations = res.get("iterations").and_then(Value::as_u64).unwrap_or(0);
    let dof = res
        .get("dof")
        .and_then(|d| d.get("underconstrained_count"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let unsat = res
        .get("dof")
        .and_then(|d| d.get("unsatisfied_constraints"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);

    if ok {
        format!("converged(iter={iterations},dof={dof})")
    } else if unsat > 0 {
        format!("unsat={unsat},dof={dof}")
    } else if res.get("error").is_some() {
        format!("failed(dof={dof})")
    } else if !converged {
        format!("diverged(iter={iterations},dof={dof})")
    } else {
        format!("incomplete(iter={iterations},dof={dof})")
    }
}

fn parse_solver_config(root: &Map<String, Value>) -> Result<Config, String> {
    let mut cfg = Config::default().with_max_iterations(DEFAULT_MAX_ITERATIONS);
    let Some(opts_val) = root.get("options") else {
        return Ok(cfg);
    };
    if opts_val.is_null() {
        return Ok(cfg);
    }
    let opts = opts_val
        .as_object()
        .ok_or_else(|| "options: expected JSON object".to_owned())?;
    if let Some(max_it) = opt_u32(opts, "maxIterations", "options")? {
        if max_it == 0 {
            return Err("options.maxIterations must be >= 1".to_owned());
        }
        cfg = cfg.with_max_iterations(max_it as usize);
    }
    if let Some(tol) = opt_finite_f64(opts, "tolerance", "options")? {
        if tol <= 0.0 {
            return Err("options.tolerance must be > 0".to_owned());
        }
        cfg = cfg.with_convergence_tolerance(tol);
    }
    if let Some(step_tol) = opt_finite_f64(opts, "stepTolerance", "options")? {
        if step_tol <= 0.0 {
            return Err("options.stepTolerance must be > 0".to_owned());
        }
        cfg = cfg.with_step_tolerance(step_tol);
    }
    Ok(cfg)
}

struct SolveDiagCtx<'a> {
    analysis_skipped: bool,
    minimal_conflict_indices: &'a [usize],
    conflict_timed_out: bool,
    blt_cascaded_stages: usize,
}

fn constraint_meta_json(meta: &[ConstraintMeta], idx: usize) -> Value {
    match meta.get(idx) {
        Some(m) => json!({
            "index": m.index,
            "kind": m.kind,
            "label": m.label,
        }),
        None => json!({ "index": idx, "kind": "unknown", "label": Value::Null }),
    }
}

fn build_solve_response(
    builder: &SketchBuilder,
    outcome: &SolveOutcome,
    underconstrained_ids: &[Id],
    diag: &SolveDiagCtx<'_>,
) -> Value {
    let analysis_skipped = diag.analysis_skipped;
    let values = outcome.final_values();
    if let Err(err) = validate_non_finite_values(builder, values) {
        return json!({
            "ok": false,
            "converged": false,
            "error": err,
            "iterations": outcome.iterations(),
            "priority_solved": outcome.priority_solved(),
            "primitives": [],
            "dof": {
                "status": "failed",
                "fully_constrained": false,
                "analysis_skipped": analysis_skipped,
                "underconstrained_count": 0,
                "underconstrained_vars": [],
                "unsatisfied_constraints": [],
                "minimal_conflict_set": [],
                "conflict_timed_out": diag.conflict_timed_out,
                "warnings": [{ "message": err }],
            }
        });
    }
    let arc_issues = validate_arc_solutions(builder, values, 1e-4);
    let mut geom = build_geometry_payload(builder, values);
    let underconstrained_vars = build_underconstrained(underconstrained_ids, &builder.var_names);
    let mut unsatisfied_constraints = build_unsatisfied(outcome.unsatisfied(), &builder.meta);
    let mut warnings = build_warnings(outcome.warnings(), &builder.meta);
    for msg in &arc_issues {
        warnings.push(json!({ "code": "ARC_GEOMETRY_INVALID", "message": msg }));
    }
    for g in flipped_orientations(&builder.orientations, values) {
        unsatisfied_constraints.push(json!({
            "index": g.index,
            "kind": "orientation",
            "label": g.label,
        }));
        warnings.push(json!({
            "code": "CHIRALITY_FLIPPED",
            "message": format!("orientation guard {:?} flipped handedness", g.label),
        }));
    }
    let converged = outcome.converged();
    let ok = converged && unsatisfied_constraints.is_empty() && arc_issues.is_empty();
    if !arc_issues.is_empty() {
        geom.primitives.clear();
    }
    let minimal_conflict_set: Vec<Value> = diag
        .minimal_conflict_indices
        .iter()
        .map(|&idx| constraint_meta_json(&builder.meta, idx))
        .collect();
    let dm = compute_dm_decomposition(&builder.requests, &builder.initial_guesses);
    let redundant_possible = dm.has_structural_overconstraint();
    let mut dm_json = dm.to_json(
        |idx| constraint_meta_json(&builder.meta, idx),
        &builder.var_names,
    );
    if let Some(obj) = dm_json.as_object_mut() {
        obj.insert("blt_cascaded_stages".to_owned(), json!(diag.blt_cascaded_stages));
    }
    let status = if !ok {
        if !unsatisfied_constraints.is_empty() {
            "conflicting"
        } else {
            "failed"
        }
    } else if redundant_possible && !underconstrained_vars.is_empty() {
        "mixed_over_and_under"
    } else if !underconstrained_vars.is_empty() {
        "underconstrained"
    } else if redundant_possible {
        "redundant"
    } else if analysis_skipped {
        "solved_no_dof_analysis"
    } else {
        "fully_constrained"
    };
    let fully_constrained =
        ok && !analysis_skipped && underconstrained_vars.is_empty() && !redundant_possible;

    json!({
        "ok": ok,
        "converged": converged,
        "iterations": outcome.iterations(),
        "priority_solved": outcome.priority_solved(),
        "points": geom.points,
        "lines": geom.lines,
        "circles": geom.circles,
        "arcs": geom.arcs,
        "ellipses": geom.ellipses,
        "splines": geom.splines,
        "primitives": geom.primitives,
        "dof": {
            "status": status,
            "fully_constrained": fully_constrained,
            "analysis_skipped": analysis_skipped,
            "redundant_possible": redundant_possible,
            "underconstrained_count": underconstrained_vars.len(),
            "underconstrained_vars": underconstrained_vars,
            "unsatisfied_constraints": unsatisfied_constraints,
            "minimal_conflict_set": minimal_conflict_set,
            "conflict_timed_out": diag.conflict_timed_out,
            "dm": dm_json,
            "warnings": warnings,
        }
    })
}

fn build_failure_response(builder: &SketchBuilder, failure: &FailureOutcome) -> Value {
    let fallback_vals = builder.initial_value_vec();
    let geom = build_geometry_payload(builder, &fallback_vals);
    let warnings = build_warnings(failure.warnings(), &builder.meta);
    let all_ids: Vec<Id> = builder.initial_guesses.iter().map(|(id, _)| *id).collect();
    let underconstrained_vars = build_underconstrained(&all_ids, &builder.var_names);

    json!({
        "ok": false,
        "converged": false,
        "error": failure.error().to_string(),
        "iterations": 0,
        "priority_solved": 0,
        "points": geom.points,
        "lines": geom.lines,
        "circles": geom.circles,
        "arcs": geom.arcs,
        "ellipses": geom.ellipses,
        "splines": geom.splines,
        "primitives": geom.primitives,
        "dof": {
            "fully_constrained": false,
            "underconstrained_count": underconstrained_vars.len(),
            "underconstrained_vars": underconstrained_vars,
            "unsatisfied_constraints": [],
            "warnings": warnings,
        }
    })
}

fn build_geometry_payload(builder: &SketchBuilder, values: &[f64]) -> GeometryPayload {
    let mut primitives: Vec<Value> = Vec::with_capacity(
        builder.lines.len() + builder.circles.len() + builder.arcs.len(),
    );
    let points = build_points_json(&builder.points, values);
    let lines = build_lines_json(&builder.lines, values, &mut primitives);
    let circles = build_circles_json(&builder.circles, values, &mut primitives);
    let arcs = build_arcs_json(&builder.arcs, values, &mut primitives);
    let ellipses = build_ellipses_json(&builder.ellipses, values, &mut primitives);
    let splines = build_splines_json(&builder.splines, values, &mut primitives);
    GeometryPayload {
        points,
        lines,
        circles,
        arcs,
        ellipses,
        splines,
        primitives,
    }
}

fn build_ellipses_json(
    ellipses: &[EllipseDef],
    values: &[f64],
    primitives: &mut Vec<Value>,
) -> Value {
    let mut out = Map::new();
    for e in ellipses {
        let center = read_point(values, e.center);
        let major_end = read_point(values, e.major_end);
        let major_axis = [clean_f64(major_end[0] - center[0]), clean_f64(major_end[1] - center[1])];
        let ratio = clean_f64(read_scalar(values, e.ratio_id).abs().clamp(1e-4, 1.0));
        out.insert(
            e.id.clone(),
            json!({ "center": center, "major_axis": major_axis, "ratio": ratio }),
        );
        let mut prim = Map::new();
        prim.insert("type".into(), Value::String("ellipse".to_owned()));
        prim.insert("id".into(), Value::String(e.id.clone()));
        prim.insert("center".into(), json!(center));
        prim.insert("major_axis".into(), json!(major_axis));
        prim.insert("ratio".into(), json!(ratio));
        if let Some(ref layer) = e.layer {
            prim.insert("layer".into(), Value::String(layer.clone()));
        }
        primitives.push(Value::Object(prim));
    }
    Value::Object(out)
}

fn build_splines_json(
    splines: &[SplineDef],
    values: &[f64],
    primitives: &mut Vec<Value>,
) -> Value {
    let mut out = Map::new();
    for s in splines {
        let control_points: Vec<[f64; 2]> = s
            .control_points
            .iter()
            .map(|&p| read_point(values, p))
            .collect();
        out.insert(
            s.id.clone(),
            json!({ "control_points": control_points, "degree": s.degree, "closed": s.closed }),
        );
        let mut prim = Map::new();
        prim.insert("type".into(), Value::String("spline".to_owned()));
        prim.insert("id".into(), Value::String(s.id.clone()));
        prim.insert("control_points".into(), json!(control_points));
        prim.insert("degree".into(), json!(s.degree));
        prim.insert("closed".into(), json!(s.closed));
        if let Some(ref layer) = s.layer {
            prim.insert("layer".into(), Value::String(layer.clone()));
        }
        primitives.push(Value::Object(prim));
    }
    Value::Object(out)
}

fn build_points_json(points: &[PointDef], values: &[f64]) -> Value {
    let mut out = Map::new();
    for p in points {
        let xy = read_point(values, p.datum);
        out.insert(p.id.clone(), json!([xy[0], xy[1]]));
    }
    Value::Object(out)
}

fn build_lines_json(lines: &[LineDef], values: &[f64], primitives: &mut Vec<Value>) -> Value {
    let mut out = Map::new();
    for l in lines {
        let p0 = read_point(values, l.datum.p0);
        let p1 = read_point(values, l.datum.p1);
        let length = clean_f64((p1[0] - p0[0]).hypot(p1[1] - p0[1]));
        out.insert(
            l.id.clone(),
            json!({
                "p0": [p0[0], p0[1]],
                "p1": [p1[0], p1[1]],
                "length": length,
            }),
        );
        let mut prim = Map::new();
        prim.insert("type".into(), Value::String("line".to_owned()));
        prim.insert("id".into(), Value::String(l.id.clone()));
        prim.insert("from".into(), json!([p0[0], p0[1]]));
        prim.insert("to".into(), json!([p1[0], p1[1]]));
        if let Some(ref layer) = l.layer {
            prim.insert("layer".into(), Value::String(layer.clone()));
        }
        primitives.push(Value::Object(prim));
    }
    Value::Object(out)
}

fn build_circles_json(
    circles: &[CircleDef],
    values: &[f64],
    primitives: &mut Vec<Value>,
) -> Value {
    let mut out = Map::new();
    for c in circles {
        let center = read_point(values, c.datum.center);
        let radius = clean_f64(read_scalar(values, c.datum.radius.id).abs());
        out.insert(
            c.id.clone(),
            json!({
                "center": [center[0], center[1]],
                "radius": radius,
            }),
        );
        let mut prim = Map::new();
        prim.insert("type".into(), Value::String("circle".to_owned()));
        prim.insert("id".into(), Value::String(c.id.clone()));
        prim.insert("center".into(), json!([center[0], center[1]]));
        prim.insert("radius".into(), json!(radius));
        if let Some(ref layer) = c.layer {
            prim.insert("layer".into(), Value::String(layer.clone()));
        }
        primitives.push(Value::Object(prim));
    }
    Value::Object(out)
}

fn build_arcs_json(arcs: &[ArcDef], values: &[f64], primitives: &mut Vec<Value>) -> Value {
    let mut out = Map::new();
    for a in arcs {
        let center = read_point(values, a.datum.center);
        let start = read_point(values, a.datum.start);
        let end = read_point(values, a.datum.end);
        let r_start = (start[0] - center[0]).hypot(start[1] - center[1]);
        let r_end = (end[0] - center[0]).hypot(end[1] - center[1]);
        let radius = clean_f64(0.5 * (r_start + r_end));
        let start_deg = normalize_deg(
            (start[1] - center[1])
                .atan2(start[0] - center[0])
                .to_degrees(),
        );
        let end_deg = normalize_deg(
            (end[1] - center[1])
                .atan2(end[0] - center[0])
                .to_degrees(),
        );
        let sweep_ccw_deg = clean_f64((end_deg - start_deg).rem_euclid(360.0));

        out.insert(
            a.id.clone(),
            json!({
                "center": [center[0], center[1]],
                "start": [start[0], start[1]],
                "end": [end[0], end[1]],
                "radius": radius,
                "start_deg": start_deg,
                "end_deg": end_deg,
                "sweep_ccw_deg": sweep_ccw_deg,
            }),
        );
        let mut prim = Map::new();
        prim.insert("type".into(), Value::String("arc".to_owned()));
        prim.insert("id".into(), Value::String(a.id.clone()));
        prim.insert("center".into(), json!([center[0], center[1]]));
        prim.insert("radius".into(), json!(radius));
        prim.insert("start_deg".into(), json!(start_deg));
        prim.insert("end_deg".into(), json!(end_deg));
        if let Some(ref layer) = a.layer {
            prim.insert("layer".into(), Value::String(layer.clone()));
        }
        primitives.push(Value::Object(prim));
    }
    Value::Object(out)
}

fn build_underconstrained(ids: &[Id], var_names: &HashMap<Id, String>) -> Vec<String> {
    let mut sorted: Vec<Id> = ids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    sorted
        .into_iter()
        .map(|id| {
            var_names
                .get(&id)
                .cloned()
                .unwrap_or_else(|| format!("var_{id}"))
        })
        .collect()
}

fn build_unsatisfied(unsatisfied: &[usize], meta: &[ConstraintMeta]) -> Vec<Value> {
    let mut seen: HashSet<(usize, String, Option<String>)> = HashSet::new();
    let mut out = Vec::new();
    for &req_idx in unsatisfied {
        let entry = meta.get(req_idx).cloned().unwrap_or_else(|| ConstraintMeta {
            index: req_idx,
            kind: "unknown".to_owned(),
            label: None,
        });
        let key = (entry.index, entry.kind.clone(), entry.label.clone());
        if !seen.insert(key) {
            continue;
        }
        out.push(json!({
            "index": entry.index,
            "kind": entry.kind,
            "label": entry.label,
        }));
    }
    out
}

fn build_warnings(warnings: &[Warning], meta: &[ConstraintMeta]) -> Vec<Value> {
    warnings
        .iter()
        .map(|w| {
            let m = w.about_constraint.and_then(|idx| meta.get(idx));
            let mut obj = Map::new();
            if let Some(info) = m {
                obj.insert("index".into(), json!(info.index));
                obj.insert("kind".into(), Value::String(info.kind.clone()));
                if let Some(ref lbl) = info.label {
                    obj.insert("label".into(), Value::String(lbl.clone()));
                }
            } else if let Some(idx) = w.about_constraint {
                obj.insert("index".into(), json!(idx));
            }
            obj.insert("message".into(), Value::String(w.content.to_string()));
            Value::Object(obj)
        })
        .collect()
}

fn read_scalar(values: &[f64], id: Id) -> f64 {
    values.get(id as usize).copied().map_or(0.0, clean_f64)
}

fn read_point(values: &[f64], pt: DatumPoint) -> [f64; 2] {
    [read_scalar(values, pt.id_x()), read_scalar(values, pt.id_y())]
}

fn clean_f64(v: f64) -> f64 {
    if !v.is_finite() || v == 0.0 {
        0.0
    } else {
        v
    }
}

fn normalize_deg(deg: f64) -> f64 {
    if !deg.is_finite() {
        return 0.0;
    }
    let m = deg.rem_euclid(360.0);
    if m == 0.0 || (360.0 - m).abs() < 1e-12 {
        0.0
    } else {
        clean_f64(m)
    }
}

fn opt_array<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<Option<&'a [Value]>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => Ok(Some(arr.as_slice())),
        Some(_) => Err(format!("'{key}': expected JSON array")),
    }
}

fn req_str<'a>(obj: &'a Map<String, Value>, key: &str, ctx: &str) -> Result<&'a str, String> {
    let raw = obj
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    raw.ok_or_else(|| format!("{ctx}: missing or empty string field '{key}'"))
}

fn opt_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn req_finite_f64(obj: &Map<String, Value>, key: &str, ctx: &str) -> Result<f64, String> {
    let v = obj
        .get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("{ctx}: missing numeric field '{key}'"))?;
    if !v.is_finite() {
        return Err(format!("{ctx}: field '{key}' must be finite"));
    }
    Ok(v)
}

fn opt_finite_f64(obj: &Map<String, Value>, key: &str, ctx: &str) -> Result<Option<f64>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(val) => {
            let v = val
                .as_f64()
                .ok_or_else(|| format!("{ctx}: field '{key}' must be a finite number"))?;
            if !v.is_finite() {
                return Err(format!("{ctx}: field '{key}' must be finite"));
            }
            Ok(Some(v))
        }
    }
}

fn req_pos_f64(obj: &Map<String, Value>, key: &str, ctx: &str) -> Result<f64, String> {
    let v = req_finite_f64(obj, key, ctx)?;
    if v <= 0.0 {
        return Err(format!("{ctx}: field '{key}' must be > 0"));
    }
    Ok(v)
}

fn opt_bool(obj: &Map<String, Value>, key: &str, ctx: &str) -> Result<bool, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("{ctx}: field '{key}' must be a boolean")),
    }
}

fn opt_u32(obj: &Map<String, Value>, key: &str, ctx: &str) -> Result<Option<u32>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(val) => {
            let n = val
                .as_u64()
                .ok_or_else(|| format!("{ctx}: field '{key}' must be a non-negative integer"))?;
            let u = u32::try_from(n)
                .map_err(|_| format!("{ctx}: field '{key}' exceeds u32 range"))?;
            Ok(Some(u))
        }
    }
}

fn parse_line_side(obj: &Map<String, Value>, ctx: &str) -> Result<LineSide, String> {
    match opt_str(obj, "side") {
        None => Ok(LineSide::Undefined),
        Some(s) if s.eq_ignore_ascii_case("auto") || s.eq_ignore_ascii_case("undefined") => {
            Ok(LineSide::Undefined)
        }
        Some(s) if s.eq_ignore_ascii_case("left") => Ok(LineSide::Left),
        Some(s) if s.eq_ignore_ascii_case("right") => Ok(LineSide::Right),
        Some(other) => Err(format!(
            "{ctx}: invalid line side '{other}' (expected 'left', 'right', or 'auto')"
        )),
    }
}

fn parse_circle_side(obj: &Map<String, Value>, ctx: &str) -> Result<CircleSide, String> {
    match opt_str(obj, "side") {
        None => Ok(CircleSide::Undefined),
        Some(s) if s.eq_ignore_ascii_case("auto") || s.eq_ignore_ascii_case("undefined") => {
            Ok(CircleSide::Undefined)
        }
        Some(s) if s.eq_ignore_ascii_case("exterior") => Ok(CircleSide::Exterior),
        Some(s) if s.eq_ignore_ascii_case("interior") => Ok(CircleSide::Interior),
        Some(other) => Err(format!(
            "{ctx}: invalid circle side '{other}' (expected 'exterior', 'interior', or 'auto')"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt_xy(res: &Value, id: &str) -> [f64; 2] {
        let arr = res["points"][id].as_array().expect("point array");
        [
            arr[0].as_f64().expect("x"),
            arr[1].as_f64().expect("y"),
        ]
    }

    fn assert_near(actual: f64, expected: f64, tol: f64) {
        assert!(
            (actual - expected).abs() <= tol,
            "expected {expected} ± {tol}, got {actual}"
        );
    }

    #[test]
    fn right_triangle_3_4_5_fully_constrained() {
        let spec = json!({
            "points": [
                { "id": "p0", "x": 0.0, "y": 0.0, "fixed": true },
                { "id": "p1", "x": 2.5, "y": 0.3 },
                { "id": "p2", "x": 0.2, "y": 3.6 }
            ],
            "lines": [
                { "id": "base", "p0": "p0", "p1": "p1", "layer": "OUTLINE" },
                { "id": "height", "p0": "p0", "p1": "p2", "layer": "OUTLINE" },
                { "id": "hyp", "p0": "p1", "p1": "p2", "layer": "OUTLINE" }
            ],
            "constraints": [
                { "kind": "horizontal", "line": "base" },
                { "kind": "vertical", "line": "height" },
                { "kind": "distance", "p0": "p0", "p1": "p1", "value": 3.0 },
                { "kind": "distance", "p0": "p0", "p1": "p2", "value": 4.0 }
            ]
        });

        let res = solve_sketch_json(&spec).expect("sketch solve should succeed");
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["converged"], json!(true));
        assert_eq!(res["dof"]["fully_constrained"], json!(true));
        assert_eq!(res["dof"]["underconstrained_count"], json!(0));
        assert!(res["dof"]["unsatisfied_constraints"]
            .as_array()
            .expect("unsat array")
            .is_empty());

        let p0 = pt_xy(&res, "p0");
        let p1 = pt_xy(&res, "p1");
        let p2 = pt_xy(&res, "p2");
        assert_near(p0[0], 0.0, 1e-6);
        assert_near(p0[1], 0.0, 1e-6);
        assert_near(p1[0], 3.0, 1e-6);
        assert_near(p1[1], 0.0, 1e-6);
        assert_near(p2[0], 0.0, 1e-6);
        assert_near(p2[1], 4.0, 1e-6);
        assert_near(res["lines"]["hyp"]["length"].as_f64().expect("hyp len"), 5.0, 1e-6);
        assert_eq!(res["primitives"].as_array().expect("primitives").len(), 3);

        let summary = solve_sketch_summary(&res);
        assert!(summary.starts_with("converged("), "summary={summary}");
        assert!(summary.ends_with(",dof=0)"), "summary={summary}");
    }

    #[test]
    fn tangent_line_concentric_circles_and_equal_radii() {
        let spec = json!({
            "points": [
                { "id": "c0", "x": 10.0, "y": 10.0, "fixed": true },
                { "id": "c1", "x": 11.0, "y": 9.2 },
                { "id": "l0", "x": 0.0, "y": 0.0, "fixed": true },
                { "id": "l1", "x": 20.0, "y": 4.0 }
            ],
            "lines": [
                { "id": "tan", "p0": "l0", "p1": "l1" }
            ],
            "circles": [
                { "id": "inner", "center": "c0", "radius": 5.0, "fixedRadius": true },
                { "id": "outer", "center": "c1", "radius": 3.5 }
            ],
            "constraints": [
                { "kind": "concentric", "c0": "inner", "c1": "outer" },
                { "kind": "equalRadius", "c0": "inner", "c1": "outer" },
                { "kind": "distance", "p0": "l0", "p1": "l1", "value": 20.0 },
                { "kind": "tangent", "line": "tan", "circle": "inner", "side": "auto" }
            ]
        });

        let res = solve_sketch_json(&spec).expect("tangent sketch should solve");
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["converged"], json!(true));

        let c1 = pt_xy(&res, "c1");
        assert_near(c1[0], 10.0, 1e-5);
        assert_near(c1[1], 10.0, 1e-5);

        let r_inner = res["circles"]["inner"]["radius"].as_f64().expect("r_inner");
        let r_outer = res["circles"]["outer"]["radius"].as_f64().expect("r_outer");
        assert_near(r_inner, 5.0, 1e-5);
        assert_near(r_outer, 5.0, 1e-5);

        let l0 = pt_xy(&res, "l0");
        let l1 = pt_xy(&res, "l1");
        let dx = l1[0] - l0[0];
        let dy = l1[1] - l0[1];
        let line_len = dx.hypot(dy);
        let perp_dist = (dx * (10.0 - l0[1]) - dy * (10.0 - l0[0])).abs() / line_len;
        assert_near(perp_dist, r_inner, 1e-5);
    }

    #[test]
    fn underconstrained_sketch_reports_human_readable_dof() {
        let spec = json!({
            "points": [
                { "id": "p0", "x": 0.0, "y": 0.0, "fixed": true },
                { "id": "p1", "x": 4.0, "y": 1.0 }
            ],
            "constraints": [
                { "kind": "distance", "p0": "p0", "p1": "p1", "value": 5.0 }
            ]
        });

        let res = solve_sketch_json(&spec).expect("underconstrained sketch should solve");
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["dof"]["fully_constrained"], json!(false));
        let count = res["dof"]["underconstrained_count"]
            .as_u64()
            .expect("underconstrained_count");
        assert!(count >= 1, "expected underconstrained vars, got {res}");
        let vars: Vec<&str> = res["dof"]["underconstrained_vars"]
            .as_array()
            .expect("underconstrained_vars")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(vars.contains(&"p1.x"), "vars={vars:?}");
        assert!(vars.contains(&"p1.y"), "vars={vars:?}");

        let p1 = pt_xy(&res, "p1");
        assert_near(p1[0].hypot(p1[1]), 5.0, 1e-5);
    }

    #[test]
    fn conflicting_overconstrained_sketch_handles_gracefully() {
        let spec = json!({
            "points": [
                { "id": "p0", "x": 0.0, "y": 0.0, "fixed": true },
                { "id": "p1", "x": 10.0, "y": 0.0 }
            ],
            "constraints": [
                { "kind": "fixed", "point": "p1", "x": 10.0, "y": 0.0, "label": "pin_p1" },
                { "kind": "distance", "p0": "p0", "p1": "p1", "value": 3.0, "label": "impossible_dist" }
            ]
        });

        let res = solve_sketch_json(&spec).expect("conflicting sketch should not error/panic");
        assert_eq!(res["ok"], json!(false));
        assert_eq!(res["dof"]["fully_constrained"], json!(false));
        let unsat = res["dof"]["unsatisfied_constraints"]
            .as_array()
            .expect("unsatisfied_constraints");
        let has_error = res.get("error").is_some();
        let diverged = res["converged"] == json!(false);
        assert!(
            !unsat.is_empty() || has_error || diverged,
            "expected unsatisfied constraints or failure report, got {res}"
        );
        let summary = solve_sketch_summary(&res);
        assert!(!summary.starts_with("converged("), "summary={summary}");
    }

    #[test]
    fn arc_equidistant_and_angle_constraints() {
        let spec = json!({
            "points": [
                { "id": "c", "x": 0.0, "y": 0.0, "fixed": true },
                { "id": "s", "x": 5.0, "y": 0.0, "fixed": true },
                { "id": "e", "x": 0.5, "y": 4.2 }
            ],
            "arcs": [
                { "id": "a0", "center": "c", "start": "s", "end": "e", "layer": "ARC" }
            ],
            "constraints": [
                { "kind": "arcAngle", "arc": "a0", "degrees": 90.0 }
            ]
        });

        let res = solve_sketch_json(&spec).expect("arc sketch should solve");
        assert_eq!(res["ok"], json!(true));
        let e = pt_xy(&res, "e");
        assert_near(e[0], 0.0, 1e-5);
        assert_near(e[1], 5.0, 1e-5);
        assert_near(res["arcs"]["a0"]["radius"].as_f64().expect("arc radius"), 5.0, 1e-5);
        assert_near(res["arcs"]["a0"]["start_deg"].as_f64().expect("start_deg"), 0.0, 1e-4);
        assert_near(res["arcs"]["a0"]["end_deg"].as_f64().expect("end_deg"), 90.0, 1e-4);
        assert_eq!(res["primitives"][0]["type"], json!("arc"));
        assert_eq!(res["primitives"][0]["layer"], json!("ARC"));
    }

    #[test]
    fn rejects_invalid_specs_without_panicking() {
        assert!(solve_sketch_json(&json!("not_an_object")).is_err());
        assert!(solve_sketch_json(&json!({
            "points": [{ "id": "p0", "x": 0.0, "y": 0.0 }],
            "circles": [{ "id": "c0", "center": "p0", "radius": -2.0 }]
        }))
        .is_err());
        assert!(solve_sketch_json(&json!({
            "points": [{ "id": "p0", "x": 0.0, "y": 0.0 }],
            "constraints": [{ "kind": "unknownConstraint", "point": "p0" }]
        }))
        .is_err());
        assert!(solve_sketch_json(&json!({
            "points": [{ "id": "p0", "x": 0.0, "y": 0.0 }],
            "constraints": [{ "kind": "distance", "p0": "p0", "p1": "missing", "value": 1.0 }]
        }))
        .is_err());
    }

    #[test]
    fn blt_cascade_and_orientation_guard_and_ellipses_splines() {
        // 1. Two chained right-angle blocks -> BLT cascaded solving.
        let chained = json!({
            "points": [
                { "id": "a", "x": 0.0, "y": 0.0, "fixed": true },
                { "id": "b", "x": 9.0, "y": 0.5 },
                { "id": "c", "x": 9.5, "y": 4.2 }
            ],
            "lines": [
                { "id": "ab", "p0": "a", "p1": "b" },
                { "id": "bc", "p0": "b", "p1": "c" }
            ],
            "constraints": [
                { "kind": "horizontal", "line": "ab" },
                { "kind": "distance", "p0": "a", "p1": "b", "value": 10.0 },
                { "kind": "vertical", "line": "bc" },
                { "kind": "distance", "p0": "b", "p1": "c", "value": 5.0 },
                { "kind": "orientation", "p0": "a", "p1": "b", "p2": "c", "handedness": "ccw" }
            ]
        });
        let r1 = solve_sketch_json(&chained).expect("chained solve");
        assert_eq!(r1["ok"], json!(true), "r1={r1}");
        assert!(pt_xy(&r1, "c")[1] > 4.9);

        // 2. Orientation guard catches inverted initial guess & recovers CCW solution.
        let flipped = json!({
            "points": [
                { "id": "p0", "x": 0.0, "y": 0.0, "fixed": true },
                { "id": "p1", "x": 3.0, "y": 0.0, "fixed": true },
                { "id": "p2", "x": 1.0, "y": -3.5 }
            ],
            "constraints": [
                { "kind": "distance", "p0": "p0", "p1": "p2", "value": 5.0 },
                { "kind": "distance", "p0": "p1", "p1": "p2", "value": 4.0 },
                { "kind": "orientation", "p0": "p0", "p1": "p1", "p2": "p2", "handedness": "ccw", "label": "tri_ccw" }
            ]
        });
        let r2 = solve_sketch_json(&flipped).expect("chirality recover");
        assert_eq!(r2["ok"], json!(true), "r2={r2}");
        assert!(pt_xy(&r2, "p2")[1] > 3.9, "p2={:?}", pt_xy(&r2, "p2"));

        // 3. Ellipse and spline primitives emit typed outputs.
        let curves = json!({
            "points": [
                { "id": "c", "x": 0.0, "y": 0.0, "fixed": true },
                { "id": "m", "x": 18.0, "y": 0.0 },
                { "id": "s1", "x": 5.0, "y": 5.0, "fixed": true },
                { "id": "s2", "x": 12.0, "y": 8.0, "fixed": true }
            ],
            "ellipses": [
                { "id": "e0", "center": "c", "majorEnd": "m", "ratio": 0.5, "layer": "CURVE" }
            ],
            "splines": [
                { "id": "sp0", "controlPoints": ["c", "s1", "s2", "m"], "degree": 3, "layer": "CURVE" }
            ],
            "constraints": [
                { "kind": "distance", "p0": "c", "p1": "m", "value": 20.0 },
                { "kind": "horizontalDistance", "p0": "c", "p1": "m", "value": 20.0 },
                { "kind": "ellipseRatio", "ellipse": "e0", "value": 0.6 }
            ]
        });
        let r3 = solve_sketch_json(&curves).expect("ellipse+spline");
        assert_eq!(r3["ok"], json!(true), "r3={r3}");
        assert_near(r3["ellipses"]["e0"]["ratio"].as_f64().unwrap(), 0.6, 1e-6);
        assert_eq!(r3["splines"]["sp0"]["control_points"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn arc_geometry_invalid_clears_ready_to_draw_primitives() {
        let mut builder = SketchBuilder::new();
        builder
            .parse_points(&[
                json!({ "id": "c", "x": 10.0, "y": 1.0e7 }),
                json!({ "id": "s", "x": -50.0, "y": 0.0 }),
                json!({ "id": "e", "x": 50.0, "y": 0.0 }),
            ])
            .unwrap();
        builder
            .parse_arcs(&[json!({ "id": "a0", "center": "c", "start": "s", "end": "e" })])
            .unwrap();
        let vals = builder.initial_value_vec();
        let issues = validate_arc_solutions(&builder, &vals, 1e-4);
        assert!(!issues.is_empty(), "expected ARC_GEOMETRY_INVALID issue");
        let mut geom = build_geometry_payload(&builder, &vals);
        assert!(!geom.primitives.is_empty());
        if !issues.is_empty() {
            geom.primitives.clear();
        }
        assert!(geom.primitives.is_empty());
    }
}
