//! SPLINEDIT on a SPLINE. Fit points are interpolated by the same kernel code that `add` uses.
//! A spline keeps its storage form: control points are computed again only if it has some.
//!
//! As with polylines, two stored places or weights are one only when they are equal. Values that
//! this code computes from others carry round-off, and only those are compared with
//! `writeback::close`, the rule for a number that came back from a computation or a file.
use super::{check_actions, finite, invalid, Action, ControlEdit, FitEdit, Outcome, Request};
use crate::{
    writeback::{close, dxf_spline_from_fit, near, same_spline_shape},
    CadError,
};
use acadrust::{entities::Spline, Vector3};
use std::collections::{BTreeMap, BTreeSet};

const MAX_POINTS: usize = 4096;
/// Whether the last of `points` is at the place of the first one.
fn ends_meet(points: &[Vector3]) -> bool {
    points.first() == points.last()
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
    a.len() == b.len() && unit(a).iter().zip(&unit(b)).all(|(&x, &y)| close(x, y))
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
    // The rule the renderer draws by: a closed curve is smooth through its seam only without
    // end tangents. With one, it runs through the fit points as stored, and the kernel must not
    // be told it is closed, or it drops the repeat of the first point and with it a segment.
    let smooth_seam = (sp.flags.closed || sp.flags.periodic) && start.is_none() && end.is_none();
    let chain = cad_kernel::curves::fit_cubic_to_clamped_nurbs(
        points,
        smooth_seam,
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
    let level = points.windows(2).all(|p| p[0].z == p[1].z);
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

/// Check the edited fit points.
fn check_fit(points: &[Vector3], closed: bool) -> Result<(), CadError> {
    let least = if closed { 3 } else { 2 };
    if points.len() < least || points.len() > MAX_POINTS {
        return Err(invalid(format!(
            "a {} spline needs {least} to {MAX_POINTS} fit points",
            if closed { "closed" } else { "open" }
        )));
    }
    let n = points.len();
    let joined = closed && ends_meet(points);
    if joined || points.windows(2).any(|p| p[0] == p[1]) {
        return Err(invalid("two fit points in a row are at the same place"));
    }
    if !closed && n > 2 && ends_meet(points) {
        return Err(invalid(
            "an open fit spline cannot end where it starts; set closed instead",
        ));
    }
    Ok(())
}

/// Whether the stored control points and knots are those, with no weights.
fn stores(sp: &Spline, controls: &[Vector3], knots: &[f64]) -> bool {
    sp.weights.iter().all(|&w| w == 1.0) && sp.control_points == controls && sp.knots == knots
}

/// A control net and its knots.
type Net = (Vec<Vector3>, Vec<f64>);

/// The net of a clamped curve run the other way, as `reverse` writes it.
fn reverse_net((mut controls, mut knots): Net) -> Net {
    controls.reverse();
    if let (Some(&first), Some(&last)) = (knots.first(), knots.last()) {
        knots = knots.iter().rev().map(|k| first + last - k).collect();
    }
    (controls, knots)
}

/// Whether the stored net is what `compute` gives for the fit data, directly or after `reverse`
/// turned the spline round. Turned knots can differ in the last bits from knots computed from
/// the turned fit points, so the net before the turn is computed and turned the same way. Two
/// turns need not give the first knots back either.
fn computed_from_fit_data(sp: &Spline, compute: impl Fn(&Spline) -> Option<Net>) -> bool {
    let is_stored = |(controls, knots): &Net| stores(sp, controls, knots);
    let as_computed =
        compute(sp).is_some_and(|net| is_stored(&net) || is_stored(&reverse_net(reverse_net(net))));
    as_computed || {
        let mut before_turn = sp.clone();
        before_turn.fit_points.reverse();
        reverse_tangents(&mut before_turn);
        compute(&before_turn).is_some_and(|net| is_stored(&reverse_net(net)))
    }
}

/// Whether the DXF writer computed the stored curve from the fit data. Its solve can be off by
/// more than round-off far from the origin, so its net is computed again rather than compared
/// with ours at a wider tolerance, which would hide a curve that was changed. The net also has
/// to be our curve as far as writing back asks (`same_spline_shape`).
fn solved_by_writer(sp: &Spline) -> bool {
    !sp.control_points.is_empty()
        && !sp.fit_points.is_empty()
        && computed_from_fit_data(sp, |data| {
            let (fit, written) = dxf_spline_from_fit(data)?;
            same_spline_shape(&fit, &written, |p| p)
                .then_some((written.control_points, written.knots))
        })
}

/// Whether the stored curve is something else than the one `interpolate` or the DXF writer
/// gives for the fit points (other parameterisation, tolerance or weights), so computing it
/// again loses it.
fn holds_another_curve(sp: &Spline) -> bool {
    !sp.control_points.is_empty()
        && !computed_from_fit_data(sp, |data| interpolate(data, &data.fit_points).ok())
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
    if closed && !was_closed && edited.len() > 2 && ends_meet(&edited) {
        edited.pop();
        outcome.removed_closing_vertex = true;
    }
    points = edited;
    check_fit(&points, closed)?;
    outcome.replaced_stored_curve = holds_another_curve(sp);
    if !closed && repeated {
        // The end tangent belongs to the closing point, which opening takes away.
        sp.end_tangent = Vector3::ZERO;
    }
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
    // The DXF writer's solve can leave the two ends of a closed fit spline apart. They are one
    // point if it wrote them and the fit data closes there.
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
    if points.windows(2).all(|p| p[0] == p[1]) {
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

/// Whether the knots are evenly spaced: each is where equal steps over the whole range put it.
fn even_steps(knots: &[f64]) -> bool {
    let (Some(&first), Some(&last)) = (knots.first(), knots.last()) else {
        return true;
    };
    let step = (last - first) / knots.len().saturating_sub(1).max(1) as f64;
    knots
        .iter()
        .enumerate()
        .all(|(i, &k)| close(k, first + step * i as f64))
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
    // The conversion writes its first point again as the last one.
    if !ends_meet(c) {
        return None;
    }
    // controls[2..=n] are p[n-1], p[0..n-2]; controls[1] is (2 p[n-2] + p[n-1]) / 3.
    let mut points: Vec<Vector3> = c[3..=n].to_vec();
    points.push((c[1] * 3.0 - c[2]) * 0.5);
    points.push(c[2]);
    let mut probe = sp.clone();
    probe.flags.periodic = true;
    probe.control_points = points.clone();
    probe.knots = sp.knots[3..=n + 3].to_vec();
    let (again, knots) = probe.periodic_to_clamped_cubic()?;
    // The knots are copied, so they are equal. Three of the points are sums, computed here
    // from a point that was itself computed back.
    (again.len() == m && knots == sp.knots && again.iter().zip(c).all(|(&a, &b)| near(a, b)))
        .then_some(points)
}

/// How many control points a closed spline has if it stores its first ones again at the end.
fn unwrapped(sp: &Spline) -> Option<usize> {
    let degree = usize::try_from(sp.degree).ok().filter(|&p| p > 0)?;
    let m = sp.control_points.len();
    let n = m.checked_sub(degree).filter(|&n| n > degree)?;
    if sp.knots.len() != m + degree + 1 {
        return None;
    }
    let again = (0..degree).all(|i| {
        sp.control_points[i] == sp.control_points[n + i]
            && sp.weights.get(i) == sp.weights.get(n + i)
    });
    (sp.knots[1] > sp.knots[0] && even_steps(&sp.knots) && again).then_some(n)
}

fn uneven_on_open() -> CadError {
    invalid("cannot open this spline: it has uneven knots, which opening cannot keep")
}

fn open_controls(sp: &mut Spline) -> Result<(), CadError> {
    if periodic_form(sp) {
        if !even_steps(&sp.knots) {
            return Err(uneven_on_open());
        }
        uniform_clamped(sp);
    } else if let Some(points) = periodic_controls(sp) {
        // The inner knots of the clamped form are the knots of the periodic one.
        if !even_steps(&sp.knots[3..sp.knots.len() - 3]) {
            return Err(uneven_on_open());
        }
        sp.control_points = points;
        uniform_clamped(sp);
    } else if let Some(n) = unwrapped(sp) {
        sp.control_points.truncate(n);
        sp.weights.truncate(n);
        uniform_clamped(sp);
    }
    sp.flags.closed = false;
    sp.flags.periodic = false;
    if ends_still_meet(sp) {
        return Err(invalid(
            "cannot open this spline: its ends would still meet",
        ));
    }
    Ok(())
}

/// Whether the curve ends where it starts. A clamped one ends at its first and last control
/// points, which are stored; the ends of any other are evaluated.
fn ends_still_meet(sp: &Spline) -> bool {
    let p = usize::try_from(sp.degree).unwrap_or(0);
    let (k, n) = (&sp.knots, sp.control_points.len());
    let clamped = k.len() == n + p + 1 && k.first() == k.get(p) && k.get(n) == k.last();
    if clamped {
        return ends_meet(&sp.control_points);
    }
    let line = cad_kernel::curves::eval_spline_3d(sp);
    line.first()
        .zip(line.last())
        .is_some_and(|(&a, &b)| near(a, b))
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
    sp.weights.reverse();
    (sp.control_points, sp.knots) = reverse_net((
        std::mem::take(&mut sp.control_points),
        std::mem::take(&mut sp.knots),
    ));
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

/// A point moved in x and y can leave the plane of a spline that is not level in Z, so the
/// spline no longer says it is planar.
fn forget_plane_if_tilted(sp: &mut Spline, req: &Request) {
    let moved = req.fit_point_edits.iter().any(|e| e.moved.is_some())
        || req.control_point_edits.iter().any(|e| e.moved.is_some());
    let mut heights = sp.control_points.iter().chain(&sp.fit_points).map(|p| p.z);
    let first = heights.next();
    if moved && heights.any(|z| Some(z) != first) {
        sp.flags.planar = false;
    }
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
    if outcome.reshaped {
        forget_plane_if_tilted(sp, req);
    }
    if outcome.reshaped && !sp.control_points.is_empty() {
        cad_kernel::curves::spline_controls(sp, |p| p)
            .map_err(|code| invalid(format!("the edited spline is not valid ({code})")))?;
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Bezier nets of the curve, as the renderer traces it.
    fn nets(sp: &Spline) -> Vec<[f64; 4]> {
        cad_kernel::curves::spline_controls(sp, |p| p)
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .collect()
    }

    #[test]
    fn interpolate_gives_the_curve_the_renderer_draws() {
        let square = [[0., 0.], [100., 0.], [100., 100.], [0., 100.]];
        let tangents = [Vector3::ZERO, Vector3::UNIT_X];
        for bits in 0..32 {
            let flag = |bit: u32| bits & (1 << bit) != 0;
            let mut sp =
                Spline::from_fit_points(square.map(|[x, y]| Vector3::new(x, y, 0.)).to_vec());
            if flag(0) {
                sp.fit_points.push(sp.fit_points[0]);
            }
            sp.flags.closed = flag(1);
            sp.flags.periodic = flag(2);
            sp.begin_tangent = tangents[usize::from(flag(3))];
            sp.end_tangent = tangents[usize::from(flag(4))] * -1.0;
            let Ok((controls, knots)) = interpolate(&sp, &sp.fit_points) else {
                panic!("case {bits} is not fitted");
            };
            let mut stored = Spline::from_control_points(3, controls);
            stored.knots = knots;
            let (got, want) = (nets(&stored), nets(&sp));
            assert_eq!(got.len(), want.len(), "case {bits}");
            let near = got
                .iter()
                .zip(&want)
                .all(|(a, b)| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9));
            assert!(near, "case {bits}: {got:?} != {want:?}");
        }
    }
}
