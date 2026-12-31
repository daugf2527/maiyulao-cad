//! SPLINEDIT on a SPLINE. Fit points are interpolated by the same kernel code that `add` uses.
//! A spline keeps its storage form: control points are computed again only if it has some.
use super::{
    check_actions, finite, invalid, Action, Coincide, ControlEdit, FitEdit, Outcome, Request,
};
use crate::{
    writeback::{dxf_spline_from_fit, same_spline_shape},
    CadError,
};
use acadrust::{entities::Spline, Vector3};
use std::collections::{BTreeMap, BTreeSet};

const MAX_POINTS: usize = 4096;
/// Whether the last of `points` is at the place of the first one, judged at the size of them all.
fn ends_meet(points: &[Vector3]) -> bool {
    match (points.first(), points.last()) {
        (Some(first), Some(last)) => Coincide::of(points).point(first, last),
        _ => true,
    }
}

/// Whether two knot vectors give the same spacing, whatever their start and scale.
fn same_knots(a: &[f64], b: &[f64]) -> bool {
    let unit = |k: &[f64]| {
        let first = k.first().copied().unwrap_or(0.0);
        let span = k.last().map_or(1.0, |last| last - first);
        k.iter()
            .map(move |v| (v - first) / span)
            .collect::<Vec<_>>()
    };
    let same = Coincide::over(1.0);
    a.len() == b.len()
        && unit(a)
            .iter()
            .zip(&unit(b))
            .all(|(&x, &y)| same.value(x, y))
}

/// Whether the last fit point repeats the first one, which is how a closed spline states it.
fn closing_repeat(sp: &Spline) -> bool {
    sp.flags.closed && sp.fit_points.len() >= 3 && ends_meet(&sp.fit_points)
}

/// The clamped cubic control points and knots through `points`, with one knot per inner fit
/// point. The kernel returns a Bezier chain (three equal knots per fit point); this is the same
/// curve written with simple knots, as AutoCAD stores it.
fn interpolate(sp: &Spline, points: &[Vector3]) -> Result<(Vec<Vector3>, Vec<f64>), CadError> {
    if sp.degree != 3 {
        return Err(invalid(
            "fit points can only be edited on a degree 3 spline",
        ));
    }
    let [start, end] = cad_kernel::curves::fit_end_tangents(sp);
    let chain = cad_kernel::curves::fit_cubic_to_clamped_nurbs(
        points,
        sp.flags.closed,
        start,
        end,
        sp.knot_parameterization,
    )
    .map_err(|code| invalid(format!("cannot fit a curve through these points ({code})")))?;
    let bezier = chain.control_points;
    let segments = bezier.len() / 3;
    let params: Vec<f64> = (0..=segments)
        .map(|i| chain.knots.get(3 * i + 3).copied().unwrap_or(0.0))
        .collect();
    let (Some(&first), Some(&last)) = (bezier.first(), bezier.last()) else {
        return Err(invalid("cannot fit a curve through these points"));
    };
    let mut controls = vec![first];
    let mut previous = 0.0;
    for (i, span) in params.windows(2).enumerate() {
        let h = span[1] - span[0];
        let (c1, c2) = (bezier[3 * i + 1], bezier[3 * i + 2]);
        controls.push(c1 - (c2 - c1) * (previous / h));
        previous = h;
    }
    controls.push(bezier[bezier.len() - 2]);
    controls.push(last);
    let mut knots = vec![params[0]; 3];
    knots.extend_from_slice(&params);
    knots.extend([params[segments]; 3]);
    Ok((controls, knots))
}

/// Check the entries, then apply them to the fit points without the closing repeat.
fn splice(points: &[Vector3], edits: &[FitEdit]) -> Result<Vec<Vector3>, CadError> {
    let actions: Vec<Action> = edits
        .iter()
        .map(|e| Action {
            index: e.index,
            moved: e.moved.is_some(),
            insert: e.insert.is_some(),
            remove: e.remove,
            other: false,
        })
        .collect();
    check_actions(&actions, points.len())?;
    for e in edits {
        for point in [e.moved, e.insert].into_iter().flatten() {
            finite(&point)?;
        }
    }
    let same = Coincide::of(points);
    let level = points.windows(2).all(|p| same.value(p[0].z, p[1].z));
    if !level && edits.iter().any(|e| e.insert.is_some()) {
        return Err(invalid(
            "cannot insert into a spline whose fit points differ in Z",
        ));
    }
    let z = points.first().map_or(0.0, |p| p.z);
    let mut removed = BTreeSet::new();
    let mut moves = BTreeMap::new();
    let mut inserts: BTreeMap<usize, Vec<Vector3>> = BTreeMap::new();
    for e in edits {
        if e.remove {
            removed.insert(e.index);
        }
        if let Some(to) = e.moved {
            moves.insert(e.index, to);
        }
        if let Some([x, y]) = e.insert {
            inserts
                .entry(e.index)
                .or_default()
                .push(Vector3::new(x, y, z));
        }
    }
    let mut out = Vec::with_capacity(points.len());
    for i in 0..=points.len() {
        out.extend(inserts.remove(&i).unwrap_or_default());
        let Some(&old) = points.get(i).filter(|_| !removed.contains(&i)) else {
            continue;
        };
        out.push(
            moves
                .get(&i)
                .map_or(old, |&[x, y]| Vector3::new(x, y, old.z)),
        );
    }
    Ok(out)
}

fn reverse_tangents(sp: &mut Spline) {
    let back = |v: Vector3| if v == Vector3::ZERO { v } else { v * -1.0 };
    (sp.begin_tangent, sp.end_tangent) = (back(sp.end_tangent), back(sp.begin_tangent));
}

/// Check the edited fit points, judging places with `same`.
fn check_fit(points: &[Vector3], closed: bool, same: Coincide) -> Result<(), CadError> {
    let least = if closed { 3 } else { 2 };
    if points.len() < least || points.len() > MAX_POINTS {
        return Err(invalid(format!(
            "a {} spline needs {least} to {MAX_POINTS} fit points",
            if closed { "closed" } else { "open" }
        )));
    }
    let n = points.len();
    let ends = || match (points.first(), points.last()) {
        (Some(first), Some(last)) => same.point(first, last),
        _ => true,
    };
    let joined = closed && ends();
    if joined || points.windows(2).any(|p| same.point(&p[0], &p[1])) {
        return Err(invalid("two fit points in a row are at the same place"));
    }
    if !closed && n > 2 && ends() {
        return Err(invalid(
            "an open fit spline cannot end where it starts; set closed instead",
        ));
    }
    Ok(())
}

/// Whether the stored control points and knots are those, with no weights.
fn stores(sp: &Spline, controls: &[Vector3], knots: &[f64]) -> bool {
    let same = Coincide::of(sp.control_points.iter().chain(controls));
    sp.weights.iter().all(|&w| w == 1.0)
        && controls.len() == sp.control_points.len()
        && controls
            .iter()
            .zip(&sp.control_points)
            .all(|(a, b)| same.point(a, b))
        && same_knots(knots, &sp.knots)
}

/// Whether the DXF writer computed the stored curve from the fit data. Its solve can be off by
/// more than round-off far from the origin, so its net is computed again rather than compared
/// with ours at a wider tolerance, which would hide a curve that was changed. The net also has
/// to be our curve as far as writing back asks (`same_spline_shape`).
fn solved_by_writer(sp: &Spline) -> bool {
    !sp.control_points.is_empty()
        && !sp.fit_points.is_empty()
        && dxf_spline_from_fit(sp).is_some_and(|(fit, written)| {
            stores(sp, &written.control_points, &written.knots)
                && same_spline_shape(&fit, sp, |p| p)
        })
}

/// Whether the stored curve is something else than the one `interpolate` or the DXF writer
/// gives for the fit points (other parameterisation, tolerance or weights), so computing it
/// again loses it.
fn holds_another_curve(sp: &Spline) -> bool {
    !sp.control_points.is_empty()
        && !interpolate(sp, &sp.fit_points)
            .is_ok_and(|(controls, knots)| stores(sp, &controls, &knots))
        && !solved_by_writer(sp)
}

/// Run the stored curve and the fit data the other way, without computing the curve again.
fn turn_round(sp: &mut Spline) -> Result<(), CadError> {
    if !sp.control_points.is_empty() {
        reverse_controls(sp)?;
    }
    sp.fit_points.reverse();
    reverse_tangents(sp);
    Ok(())
}

/// Fit point edits, closure and direction of a spline with fit data.
fn refit(sp: &mut Spline, req: &Request, outcome: &mut Outcome) -> Result<(), CadError> {
    let had_controls = !sp.control_points.is_empty();
    let repeated = closing_repeat(sp);
    let mut points = sp.fit_points.clone();
    if repeated {
        points.pop();
    }
    let was_closed = sp.flags.closed || sp.flags.periodic;
    let closed = req.closed.unwrap_or(was_closed);
    if let Some(tolerance) = req.fit_tolerance {
        if !tolerance.is_finite() || tolerance < 0.0 {
            return Err(invalid("fit_tolerance must be finite and not negative"));
        }
        sp.fit_tolerance = tolerance;
    }
    let mut edited = splice(&points, &req.fit_point_edits)?;
    if edited == points && closed == was_closed {
        // No new curve is needed.
        if req.reverse {
            turn_round(sp)?;
            outcome.reshaped = true;
        }
        return Ok(());
    }
    // One judgement of places for the fit points before and after the edit.
    let same = Coincide::of(&points).finer(Coincide::of(&edited));
    let meet = |p: &[Vector3]| match (p.first(), p.last()) {
        (Some(first), Some(last)) => same.point(first, last),
        _ => true,
    };
    if closed && !was_closed && edited.len() > 2 && meet(&edited) {
        edited.pop();
        outcome.removed_closing_vertex = true;
    }
    points = edited;
    check_fit(&points, closed, same)?;
    outcome.replaced_stored_curve = holds_another_curve(sp);
    if closed && !was_closed {
        // A closed spline runs smoothly through its start; end tangents would fix a corner.
        sp.begin_tangent = Vector3::ZERO;
        sp.end_tangent = Vector3::ZERO;
    }
    sp.flags.closed = closed;
    sp.flags.periodic = false;
    if closed {
        points.push(points[0]);
    }
    if req.reverse {
        points.reverse();
        reverse_tangents(sp);
    }
    sp.fit_points = points;
    let (controls, knots) = interpolate(sp, &sp.fit_points)?;
    if had_controls {
        sp.control_points = controls;
        sp.knots = knots;
    } else {
        sp.knots.clear();
    }
    sp.weights.clear();
    sp.flags.rational = false;
    outcome.reshaped = true;
    Ok(())
}

fn drop_fit_data(sp: &mut Spline) {
    sp.fit_points.clear();
    sp.begin_tangent = Vector3::ZERO;
    sp.end_tangent = Vector3::ZERO;
    sp.fit_tolerance = 0.0;
    sp.dwg_scenario = Some(1);
}

/// The other stored copy of each control point of a closed spline that stores some point twice,
/// so an edit of one copy alone would open the curve at its seam: the first `degree` points
/// stored again at the end (see `unwrapped`), or both ends one point.
fn seam_twins(sp: &Spline) -> impl Fn(usize) -> Option<usize> {
    let m = sp.control_points.len();
    let wrapped = unwrapped(sp);
    // The DXF writer's solve can leave the two ends of a closed fit spline apart by more than
    // round-off. They are one point if it wrote them and the fit data closes there.
    let smooth = sp.begin_tangent == Vector3::ZERO && sp.end_tangent == Vector3::ZERO;
    let joined = wrapped.is_none()
        && (sp.flags.closed || sp.flags.periodic)
        && m > 1
        && (ends_meet(&sp.control_points)
            || ((smooth || ends_meet(&sp.fit_points)) && solved_by_writer(sp)));
    move |i| match wrapped {
        // `unwrapped` gives n > degree, so the copies at the start and the end never overlap.
        Some(n) if i < m - n => Some(i + n),
        Some(n) if i >= n => Some(i - n),
        Some(_) => None,
        None if joined && i == 0 => Some(m - 1),
        None if joined && i + 1 == m => Some(0),
        None => None,
    }
}

/// Move control points and set weights. A point a closed spline stores twice moves with its copy.
fn edit_controls(sp: &mut Spline, edits: &[ControlEdit]) -> Result<bool, CadError> {
    if sp.control_points.is_empty() {
        let (controls, knots) = interpolate(sp, &sp.fit_points)?;
        sp.control_points = controls;
        sp.knots = knots;
        sp.weights.clear();
    }
    let n = sp.control_points.len();
    let twin_of = seam_twins(sp);
    let mut weights = sp.weights.clone();
    weights.resize(n, 1.0);
    let mut points = sp.control_points.clone();
    let mut seen = BTreeSet::new();
    let mut weighted = false;
    for e in edits {
        let i = e.index;
        if i >= n {
            return Err(invalid(format!(
                "no control point number {i}: numbers run from 0 to {}",
                n.saturating_sub(1)
            )));
        }
        let twin = twin_of(i);
        if !seen.insert(i) || twin.is_some_and(|t| seen.contains(&t)) {
            return Err(invalid(format!(
                "control point number {i} is changed twice"
            )));
        }
        if e.moved.is_none() && e.weight.is_none() {
            return Err(invalid(format!("the entry for number {i} changes nothing")));
        }
        for i in std::iter::once(i).chain(twin) {
            if let Some([x, y]) = e.moved {
                finite(&[x, y])?;
                points[i].x = x;
                points[i].y = y;
            }
            if let Some(w) = e.weight {
                if !w.is_finite() || w <= 0.0 {
                    return Err(invalid("weights must be finite and greater than 0"));
                }
                weights[i] = w;
                weighted = true;
            }
        }
    }
    let mut stored = sp.weights.clone();
    stored.resize(n, 1.0);
    if points == sp.control_points && weights == stored {
        return Ok(false);
    }
    let same = Coincide::of(&sp.control_points).finer(Coincide::of(&points));
    if points.windows(2).all(|p| same.point(&p[0], &p[1])) {
        return Err(invalid("all control points would be at the same place"));
    }
    sp.control_points = points;
    if weighted {
        sp.flags.rational = weights.iter().any(|&w| w != 1.0);
        sp.weights = if sp.flags.rational {
            weights
        } else {
            Vec::new()
        };
    }
    Ok(true)
}

/// Whether the knots are evenly spaced, judged at the size of the whole knot range.
fn even_steps(knots: &[f64]) -> bool {
    let span = match (knots.first(), knots.last()) {
        (Some(first), Some(last)) => last - first,
        _ => 0.0,
    };
    let same = Coincide::over(span);
    let steps: Vec<f64> = knots.windows(2).map(|k| k[1] - k[0]).collect();
    steps.iter().all(|&s| same.value(s, steps[0]))
}

fn periodic_form(sp: &Spline) -> bool {
    sp.flags.periodic && sp.knots.len() == sp.control_points.len() + 1
}

fn uniform_clamped(sp: &mut Spline) {
    let degree = usize::try_from(sp.degree).unwrap_or(1);
    sp.knots = Spline::generate_clamped_knots(degree, sp.control_points.len());
}

/// Close a cubic spline smoothly through its control points, as the upstream writer stores a
/// periodic spline: the same curve with clamped knots.
fn close_controls(sp: &mut Spline) -> Result<(), CadError> {
    if !ends_meet(&sp.control_points) {
        let n = sp.control_points.len();
        let mut periodic = sp.clone();
        periodic.flags.periodic = true;
        periodic.knots = (0..=n).map(|i| i as f64).collect();
        let smooth = periodic
            .periodic_to_clamped_cubic()
            .filter(|_| !sp.flags.rational);
        let Some((controls, knots)) = smooth else {
            return Err(invalid(
                "only a non-rational degree 3 spline with 3 or more control points can be closed",
            ));
        };
        // Closing writes even knots, and opening gives even knots back.
        if !same_knots(&sp.knots, &Spline::generate_clamped_knots(3, n)) {
            return Err(invalid(
                "cannot close this spline: it has uneven knots, which closing cannot keep",
            ));
        }
        sp.control_points = controls;
        sp.knots = knots;
        sp.weights.clear();
    }
    sp.flags.closed = true;
    Ok(())
}

/// The control points that `close_controls` started from, if `sp` is such a spline.
fn periodic_controls(sp: &Spline) -> Option<Vec<Vector3>> {
    let m = sp.control_points.len();
    if sp.degree != 3 || sp.flags.rational || m < 6 || sp.knots.len() != m + 4 {
        return None;
    }
    let n = m - 3;
    let c = &sp.control_points;
    // controls[2..=n] are p[n-1], p[0..n-2]; controls[1] is (2 p[n-2] + p[n-1]) / 3.
    let mut points: Vec<Vector3> = c[3..=n].to_vec();
    points.push((c[1] * 3.0 - c[2]) * 0.5);
    points.push(c[2]);
    let mut probe = sp.clone();
    probe.flags.periodic = true;
    probe.control_points = points.clone();
    probe.knots = sp.knots[3..=n + 3].to_vec();
    let (again, knots) = probe.periodic_to_clamped_cubic()?;
    let same = Coincide::of(c);
    let span = sp.knots.last()? - sp.knots.first()?;
    let spacing = Coincide::over(span);
    (again.len() == m
        && again.iter().zip(c).all(|(a, b)| same.point(a, b))
        && knots
            .iter()
            .zip(&sp.knots)
            .all(|(&a, &b)| spacing.value(a, b)))
    .then_some(points)
}

/// Whether control points `i` and `j` have the same weight. Scaling all weights leaves the curve
/// as it is, so they are compared at the size of the largest one.
fn same_weight(sp: &Spline, i: usize, j: usize) -> bool {
    match (sp.weights.get(i), sp.weights.get(j)) {
        (Some(&a), Some(&b)) => {
            let largest = sp.weights.iter().fold(0.0_f64, |m, w| m.max(w.abs()));
            Coincide::over(largest).value(a, b)
        }
        (a, b) => a == b,
    }
}

/// How many control points a closed spline has if it stores its first ones again at the end.
fn unwrapped(sp: &Spline) -> Option<usize> {
    let degree = usize::try_from(sp.degree).ok().filter(|&p| p > 0)?;
    let m = sp.control_points.len();
    let n = m.checked_sub(degree).filter(|&n| n > degree)?;
    if sp.knots.len() != m + degree + 1 {
        return None;
    }
    let same = Coincide::of(&sp.control_points);
    let again = (0..degree).all(|i| {
        same.point(&sp.control_points[i], &sp.control_points[n + i]) && same_weight(sp, i, n + i)
    });
    (sp.knots[1] > sp.knots[0] && even_steps(&sp.knots) && again).then_some(n)
}

fn open_controls(sp: &mut Spline) -> Result<(), CadError> {
    if periodic_form(sp) {
        if !even_steps(&sp.knots) {
            return Err(invalid(
                "cannot open this spline: it has uneven knots, which opening cannot keep",
            ));
        }
        uniform_clamped(sp);
    } else if let Some(points) = periodic_controls(sp) {
        sp.control_points = points;
        uniform_clamped(sp);
    } else if let Some(n) = unwrapped(sp) {
        sp.control_points.truncate(n);
        sp.weights.truncate(n);
        uniform_clamped(sp);
    }
    sp.flags.closed = false;
    sp.flags.periodic = false;
    let line = cad_kernel::curves::eval_spline_3d(sp);
    if !line.is_empty() && ends_meet(&line) {
        return Err(invalid(
            "cannot open this spline: its ends would still meet",
        ));
    }
    Ok(())
}

/// Reverse the control points, weights and knots.
fn reverse_controls(sp: &mut Spline) -> Result<(), CadError> {
    if periodic_form(sp) && sp.control_points.len() < 3 {
        return Err(invalid("a periodic spline needs 3 control points"));
    }
    if periodic_form(sp) {
        if !even_steps(&sp.knots) {
            return Err(invalid(
                "cannot reverse a periodic spline with uneven knots",
            ));
        }
        // The curve starts at control point n-2, so that one keeps its place.
        let n = sp.control_points.len();
        let from = |j: usize| (3 * n - 4 - j) % n;
        sp.control_points = (0..n).map(|j| sp.control_points[from(j)]).collect();
        if sp.weights.len() == n {
            sp.weights = (0..n).map(|j| sp.weights[from(j)]).collect();
        }
        return Ok(());
    }
    sp.control_points.reverse();
    sp.weights.reverse();
    if let (Some(&first), Some(&last)) = (sp.knots.first(), sp.knots.last()) {
        sp.knots = sp.knots.iter().rev().map(|k| first + last - k).collect();
    }
    Ok(())
}

/// Order: control points, then close or open, then reverse.
fn reshape_controls(sp: &mut Spline, req: &Request) -> Result<bool, CadError> {
    let mut reshaped = false;
    if !req.control_point_edits.is_empty() {
        reshaped = edit_controls(sp, &req.control_point_edits)?;
    }
    // A spline stored with its first points again at the end is closed whatever its flags say.
    let closed = sp.flags.closed || sp.flags.periodic || unwrapped(sp).is_some();
    match req.closed {
        Some(true) if !closed => {
            close_controls(sp)?;
            reshaped = true;
        }
        Some(false) if closed => {
            open_controls(sp)?;
            reshaped = true;
        }
        _ => {}
    }
    if req.reverse {
        turn_round(sp)?;
        reshaped = true;
    }
    Ok(reshaped)
}

pub(super) fn apply(sp: &mut Spline, req: &Request) -> Result<Outcome, CadError> {
    let mut outcome = Outcome::default();
    let fit = !sp.fit_points.is_empty();
    if !fit && (!req.fit_point_edits.is_empty() || req.fit_tolerance.is_some()) {
        return Err(invalid(
            "this spline has no fit data; edit its control points",
        ));
    }
    let controls = !req.control_point_edits.is_empty();
    if controls && (!req.fit_point_edits.is_empty() || req.fit_tolerance.is_some()) {
        return Err(invalid(
            "control point edits drop the fit data, so they cannot come with fit edits",
        ));
    }
    if fit && !controls {
        refit(sp, req, &mut outcome)?;
    } else {
        let before = sp.clone();
        outcome.reshaped = reshape_controls(sp, req)?;
        // As SPLINEDIT does: a spline whose control points change has no fit data.
        if fit && outcome.reshaped {
            drop_fit_data(sp);
            outcome.fit_data_dropped = true;
        } else if fit {
            *sp = before;
        }
    }
    if outcome.reshaped && !sp.control_points.is_empty() {
        cad_kernel::curves::spline_controls(sp, |p| p)
            .map_err(|code| invalid(format!("the edited spline is not valid ({code})")))?;
    }
    Ok(outcome)
}
