//! Fillet of a LINE and an ARC or of two ARCs. The center lies on both supports moved by the
//! radius: a parallel of the LINE, or a circle around the center of the ARC. The tangent points
//! are its feet on the supports, so nothing here is approximated with chords.
use super::super::geometry::{Span, EPS};
use super::construction::{connector_common, CornerOpts};
use super::{below, coords, corner_target, insert, point, replace, segment, Batch, Path};
use crate::CadError;
use acadrust::{entities::Arc, CadDocument, EntityType, Handle};
use kurbo::{Line, Point as P, Vec2};
use std::f64::consts::{PI, TAU};

/// The support of a source and its length, in coordinates relative to `Pair::origin`.
#[derive(Clone, Copy)]
enum Support {
    Line { start: P, along: Vec2, length: f64 },
    Circle { center: P, radius: f64, start: f64, length: f64 },
}

struct Moved {
    span: Span,
    /// The same, as a support of its own.
    support: Support,
    /// The signed distance along the normal of the support.
    by: f64,
    /// Negative where a circle was moved past its own center.
    sign: f64,
}

struct Pair {
    supports: [Support; 2],
    /// The picks as lengths along each source, and as points.
    picks: Option<[(f64, P); 2]>,
    /// Rounding of the coordinates and sizes that take part.
    resolution: f64,
    /// The points that both supports have in common.
    meets: Vec<P>,
}

/// A place where the fillet may touch both sources.
#[derive(Clone, Copy)]
struct Corner {
    center: P,
    touch: [P; 2],
    /// Whether the part after the tangent point stays, in the direction of each source.
    after: [bool; 2],
    /// Whether the fillet runs counterclockwise from the first source to the second.
    ccw: bool,
    /// The sharp corner that the fillet rounds: both supports run into the same one of `meets`
    /// first. A fillet between supports that do not meet has none.
    vertex: Option<usize>,
}

/// One source at a corner, in lengths along its support: from the sharp corner in the direction of
/// the part that stays. Where there is no sharp corner, the way starts in the tangent point.
struct Kept {
    /// From here on the source stays.
    touch: f64,
    /// The drawn source goes from the near end to the far end. The far end stays where it is.
    near: f64,
    far: f64,
    /// The whole way round. A LINE does not come back.
    turn: f64,
    pick: Option<f64>,
    /// Another point where the supports meet.
    next: f64,
    resolution: f64,
}

impl Kept {
    /// Something is left between the tangent point and the far end, but never a full circle.
    fn has_room(&self) -> bool {
        let left = self.far - self.touch;
        left > self.resolution && self.turn - left > self.resolution
    }

    fn grows(&self) -> bool {
        self.near - self.touch > self.resolution
    }

    /// An ARC may only grow at the end that is nearer to the tangent point. The other end would go
    /// round the rest of the circle. Two ends equally near are no choice, so neither may grow.
    fn grows_at_near_end(&self) -> bool {
        let grown = self.near - self.touch;
        let undrawn = self.turn - (self.far - self.near);
        !self.grows() || undrawn - grown - grown > self.resolution
    }

    /// The pick is on the side that stays. As with two LINEs, that side starts in the sharp corner
    /// and not in the tangent point. An ARC does not grow to a corner behind another one.
    fn holds_pick(&self) -> bool {
        self.pick.is_none_or(|pick| {
            let on_side = pick > self.resolution && pick <= self.far + self.resolution;
            on_side && !(self.grows() && pick >= self.next)
        })
    }
}

fn on_circle(center: P, radius: f64) -> Span {
    let seam = center + Vec2::new(radius, 0.);
    let arc = kurbo::Arc::new(center, (radius, radius), 0., TAU, 0.);
    Span { chord: Line::new(seam, seam), arc: Some(arc) }
}

impl Support {
    /// The support moved by `radius` to both sides, along or against `normal`. A circle of which only
    /// its own center is left is not in the list.
    fn moved(self, radius: f64, near: Support, resolution: f64) -> Vec<Moved> {
        let sides: &[f64] = if radius == 0. { &[0.] } else { &[1., -1.] };
        let sides = sides.iter().map(|s| s * radius);
        match self {
            // Any part of an infinite LINE will do. One next to the other source and of about its
            // size gives the best conditioned intersection.
            Self::Line { along, .. } => {
                let (place, size) = near.frame();
                let foot = self.foot(place, 1.);
                sides
                    .map(|d| {
                        let p = foot + along.turn_90() * d;
                        let length = size + radius;
                        let chord = Line::new(p, p + along * length);
                        let support = Self::Line { start: p, along, length };
                        Moved { span: Span { chord, arc: None }, support, by: d, sign: 1. }
                    })
                    .collect()
            }
            Self::Circle { center, radius: own, .. } => sides
                .map(|d| (d, own + d))
                .filter(|(_, r)| r.abs() > resolution)
                .map(|(d, r)| {
                    let support = Self::Circle { center, radius: r.abs(), start: 0., length: TAU * r.abs() };
                    Moved { span: on_circle(center, r.abs()), support, by: d, sign: r.signum() }
                })
                .collect(),
        }
    }

    fn frame(self) -> (P, f64) {
        match self {
            Self::Line { start, length, .. } => (start, length),
            Self::Circle { center, radius, .. } => (center, radius),
        }
    }

    fn foot(self, p: P, sign: f64) -> P {
        match self {
            Self::Line { start, along, .. } => start + along * (p - start).dot(along),
            Self::Circle { center, radius, .. } => center + (p - center).normalize() * (radius * sign),
        }
    }

    fn direction(self, touch: P) -> Vec2 {
        match self {
            Self::Line { along, .. } => along,
            Self::Circle { center, .. } => (touch - center).normalize().turn_90(),
        }
    }

    fn normal(self, touch: P) -> Vec2 {
        match self {
            Self::Line { along, .. } => along.turn_90(),
            Self::Circle { center, .. } => (touch - center).normalize(),
        }
    }

    fn length(self) -> f64 {
        match self {
            Self::Line { length, .. } | Self::Circle { length, .. } => length,
        }
    }

    /// Length from the start of the source to a point of its support.
    fn position(self, p: P) -> f64 {
        match self {
            Self::Line { start, along, .. } => (p - start).dot(along),
            Self::Circle { center, radius, start, .. } => {
                radius * ((p - center).atan2() - start).rem_euclid(TAU)
            }
        }
    }

    /// Length of the way along the support from one point to another: with the direction of the
    /// source, or against it. Negative on a LINE where the other point is behind.
    fn travel(self, from: f64, to: f64, forward: bool) -> f64 {
        let way = if forward { to - from } else { from - to };
        match self {
            Self::Line { .. } => way,
            Self::Circle { radius, .. } => way.rem_euclid(TAU * radius),
        }
    }

    fn is_arc(self) -> bool {
        matches!(self, Self::Circle { .. })
    }
}

impl Pair {
    fn new(sources: [&EntityType; 2], opts: &CornerOpts<'_>) -> Result<(Self, P), CadError> {
        let paths = [
            Path::new(sources[0]).map_err(CadError::invalid_args)?,
            Path::new(sources[1]).map_err(CadError::invalid_args)?,
        ];
        let spans = [paths[0].spans[0], paths[1].spans[0]];
        let origin = spans.iter().find_map(|s| s.arc).map_or(spans[0].chord.p0, |a| a.center);
        let local = |p: P| p - origin.to_vec2();
        let supports = spans.map(|s| match s.arc {
            None => {
                let (start, end) = (local(s.chord.p0), local(s.chord.p1));
                Support::Line { start, along: (end - start).normalize(), length: s.length() }
            }
            Some(a) => Support::Circle {
                center: local(a.center),
                radius: a.radii.x,
                start: a.start_angle,
                length: s.length(),
            },
        });
        let picks = match opts.picks {
            None => None,
            Some(picks) => {
                let mut on = [(0., P::ZERO); 2];
                for (i, [x, y]) in picks.into_iter().enumerate() {
                    let (t, _) = paths[i].nearest(P::new(x, y)).map_err(CadError::invalid_args)?;
                    on[i] = (t * supports[i].length(), local(P::new(x, y)));
                }
                Some(on)
            }
        };
        let local_max = supports.iter().fold(opts.radius, |m, s| match s {
            Support::Line { start, along, length } => {
                let end = *start + *along * *length;
                m.max(start.x.abs()).max(start.y.abs()).max(end.x.abs()).max(end.y.abs())
            }
            Support::Circle { center, radius, .. } => {
                m.max(center.x.abs()).max(center.y.abs()).max(*radius)
            }
        });
        // Local solver tolerance plus the tight 2-ULP IEEE-754 input-quantization bound for
        // world coordinates shifted to `origin` (64x tighter than `EPS * world_max`), so sub-ULP
        // rotated tangencies at `[1e5, -3e4]` stay recognized without swallowing `1e-7` gaps at `1e7`.
        let input_quant = 2. * f64::EPSILON * origin.x.abs().max(origin.y.abs());
        let resolution = (EPS * local_max).max(input_quant);
        let mut pair = Self { supports, picks, resolution, meets: vec![] };
        pair.meets = pair.find_meets()?;
        Ok((pair, origin))
    }

    fn find_meets(&self) -> Result<Vec<P>, CadError> {
        if let Some(p) = self.contact() {
            return Ok(vec![p]);
        }
        let [a, b] = self.supports;
        let mut out = vec![];
        for first in a.moved(0., b, self.resolution) {
            for second in b.moved(0., a, self.resolution) {
                out.extend(first.span.support_intersections(second.span, true).map_err(CadError::invalid_args)?);
            }
        }
        out.retain(|p| p.is_finite());
        Ok(out)
    }

    /// Going back from the tangent points, away from the parts that stay.
    fn vertex(&self, touch: [P; 2], after: [bool; 2]) -> Option<usize> {
        let first = |i: usize| {
            let s = self.supports[i];
            let from = s.position(touch[i]);
            let ways = self.meets.iter().map(|m| s.travel(from, s.position(*m), !after[i])).enumerate();
            ways.filter(|(_, way)| *way >= 0.).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(k, _)| k)
        };
        first(0).filter(|k| first(1) == Some(*k))
    }

    fn kept(&self, i: usize, c: &Corner) -> Kept {
        let (s, resolution) = (self.supports[i], self.resolution);
        let from = s.position(c.vertex.map_or(c.touch[i], |k| self.meets[k]));
        let way = |at: f64| s.travel(from, at, c.after[i]);
        let touch = way(s.position(c.touch[i]));
        let mut far = way(if c.after[i] { s.length() } else { 0. });
        let (mut turn, mut next) = (f64::INFINITY, f64::INFINITY);
        if let Support::Circle { radius, .. } = s {
            turn = TAU * radius;
            // An ARC that ends in the sharp corner comes back to it after a whole turn. If it starts
            // to stay there as well, nothing is left.
            if far.min(turn - far) <= resolution {
                far = if touch > resolution { turn } else { 0. };
            }
            let others = self.meets.iter().enumerate().filter(|(k, _)| c.vertex.is_some_and(|v| v != *k));
            next = others.map(|(_, m)| way(s.position(*m))).fold(next, f64::min);
        }
        let pick = self.picks.map(|picks| way(picks[i].0));
        Kept { touch, near: far - s.length(), far, turn, pick, next, resolution }
    }

    fn both(&self, c: &Corner, test: fn(&Kept) -> bool) -> bool {
        (0..2).all(|i| test(&self.kept(i, c)))
    }

    /// A pick on a point that both supports have in common is on neither side of it. That can be
    /// the point itself or the end of the source next to it.
    fn check_picks(&self) -> Result<(), CadError> {
        let Some(picks) = self.picks else { return Ok(()) };
        let on = |i: usize, m: P| {
            let (s, (at, p)) = (self.supports[i], picks[i]);
            let way = |forward| s.travel(at, s.position(m), forward).abs();
            p.distance(m) <= self.resolution || way(true).min(way(false)) <= self.resolution
        };
        if (0..2).any(|i| self.meets.iter().any(|m| on(i, *m))) {
            return Err(CadError::invalid_args("ambiguous corner pick"));
        }
        Ok(())
    }

    /// The parts that go on in one direction of travel: into the corner on the first source, along
    /// the fillet, and out of the corner on the second one.
    fn smooth(&self, touch: [P; 2], travel: [Vec2; 2]) -> [bool; 2] {
        let [a, b] = [0, 1].map(|i| self.supports[i].direction(touch[i]).dot(travel[i]));
        [a < 0., b > 0.]
    }

    /// The point where the supports touch without a fillet.
    fn contact(&self) -> Option<P> {
        touching(self.supports, self.resolution)
    }

    /// Sources that already continue each other have no corner to round. Both have to get to the
    /// contact as they are drawn.
    fn check_not_joined(&self) -> Result<(), CadError> {
        let Some(p) = self.contact() else { return Ok(()) };
        let t = self.supports[0].direction(p);
        for travel in [t, -t] {
            let after = self.smooth([p, p], [travel, travel]);
            let c = Corner { center: p, touch: [p, p], after, ccw: true, vertex: Some(0) };
            if self.both(&c, |k| k.has_room() && !k.grows() && k.holds_pick()) {
                return Err(CadError::invalid_args(
                    "the two objects are already tangent there; a fillet has nothing to round",
                ));
            }
        }
        Ok(())
    }

    /// Every circle of this radius that touches both supports, with the parts it can join.
    fn corners(&self, radius: f64) -> Result<Vec<Corner>, CadError> {
        let [a, b] = self.supports;
        if radius == 0. {
            let sides = [[true, true], [true, false], [false, true], [false, false]];
            let at = |(k, p): (usize, &P)| {
                let (center, touch) = (*p, [*p, *p]);
                sides.map(|after| Corner { center, touch, after, ccw: true, vertex: Some(k) })
            };
            return Ok(self.meets.iter().enumerate().flat_map(at).collect());
        }
        let contact = self.contact();
        // Supports that touch still touch after both have moved to the same side. That circle has its
        // two tangent points in the contact, so it is not a corner.
        let still_touch = |first: &Moved, second: &Moved| {
            contact.is_some_and(|p| (a.normal(p) * first.by).dot(b.normal(p) * second.by) > 0.)
        };
        let mut out = vec![];
        for first in a.moved(radius, b, self.resolution) {
            for second in b.moved(radius, a, self.resolution) {
                if still_touch(&first, &second) {
                    continue;
                }
                // Moved supports that only touch have one center. Both tangent points are on one
                // line through it, so the fillet is half a circle or nothing. The sweep of a
                // rounded center leans to one side by chance, and so would the way round. Where
                // they touch within the rounding, the two roots of their intersection part by
                // about the square root of it, so the center is their foot, as with `contact`.
                let centers: Vec<_> = match touching([first.support, second.support], self.resolution) {
                    Some(center) => vec![center],
                    None => {
                        let found = first.span.support_intersections(second.span, true);
                        found.map_err(CadError::invalid_args)?.into_iter().filter(|c| c.is_finite()).collect()
                    }
                };
                let tangent = centers.len() == 1;
                for center in centers {
                    let touch = [a.foot(center, first.sign), b.foot(center, second.sign)];
                    let [n, m] = touch.map(|p| p - center);
                    let sweep = n.cross(m).atan2(n.dot(m));
                    let empty = if tangent { n.dot(m) > 0. } else { sweep.abs() * radius <= self.resolution };
                    if empty {
                        continue;
                    }
                    // The longer way round would cross the sources, as with two LINEs. A half
                    // circle has two equal ways.
                    let half = tangent || (PI - sweep.abs()) * radius <= self.resolution;
                    for ccw in [true, false] {
                        if half || ccw == (sweep > 0.) {
                            let turn = |v: Vec2| if ccw { v.turn_90() } else { -v.turn_90() };
                            let after = self.smooth(touch, [turn(n), turn(m)]);
                            let corner = Corner { center, touch, after, ccw, vertex: self.vertex(touch, after) };
                            if !out.iter().any(|c| self.same(c, &corner)) {
                                out.push(corner);
                            }
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// Supports that nearly touch give two centers next to each other. Where they are one corner
    /// within the rounding, they are not two choices.
    fn same(&self, c: &Corner, d: &Corner) -> bool {
        let near = |p: P, q: P| p.distance(q) <= self.resolution;
        let touch = (0..2).all(|i| near(c.touch[i], d.touch[i]));
        c.ccw == d.ccw && c.after == d.after && near(c.center, d.center) && touch
    }

    fn choose(&self, radius: f64) -> Result<Corner, CadError> {
        let refuse = |message: &str| Err(CadError::invalid_args(message));
        let corners = self.corners(radius)?;
        if corners.is_empty() {
            return refuse(if radius == 0. {
                "the two objects do not meet, not even when extended"
            } else {
                "no arc of this radius touches both objects"
            });
        }
        let too_big = "corner exceeds available line or arc: nothing would be left of an object, or an ARC would have to grow at its far end";
        // In a sharp corner both ends of an ARC can reach the same point. Then the nearer end is not
        // enough to choose, so both count until the choice is made.
        let usable = |c: &Corner| {
            self.both(c, Kept::has_room) && (radius == 0. || self.both(c, Kept::grows_at_near_end))
        };
        let found: Vec<_> = corners.iter().filter(|c| usable(c)).collect();
        if found.is_empty() {
            return refuse(too_big);
        }
        let Some(picks) = self.picks else {
            return match found.as_slice() {
                [only] => Ok(**only),
                _ => refuse("AMBIGUOUS_CORNER: several corners are possible; specify picks on both retained sides"),
            };
        };
        // The nearest corner that keeps both picks is the one that they mean. If it cannot be made,
        // another one is not a replacement.
        let far = |c: &Corner| c.touch[0].distance(picks[0].1) + c.touch[1].distance(picks[1].1);
        let mut corners: Vec<_> = corners.iter().filter(|c| self.both(c, Kept::holds_pick)).collect();
        corners.sort_by(|a, b| far(a).total_cmp(&far(b)));
        let arc_grows = |c: &Corner| (0..2).any(|i| self.supports[i].is_arc() && self.kept(i, c).grows());
        let as_drawn = |c: &Corner| self.both(c, |k| !k.grows());
        match corners.as_slice() {
            [] => refuse("invalid corner pick: no corner of this size keeps both picked parts; pick next to the corner"),
            [first, second, ..] if far(second) - far(first) <= self.resolution + EPS * far(second) => {
                refuse(if radius == 0. {
                    "AMBIGUOUS_CORNER: both ends of an ARC reach the corner, or two corners are equally near; extend the ARC first or move the picks"
                } else {
                    "AMBIGUOUS_CORNER: two corners are equally near to the picks; move the picks"
                })
            }
            [first, ..] if !self.both(first, |k| k.has_room() && k.grows_at_near_end()) => refuse(too_big),
            [first, others @ ..] if arc_grows(first) && others.iter().any(|c| usable(c) && as_drawn(c)) => {
                refuse("AMBIGUOUS_CORNER: the ARC is too short for the nearest corner, but another one fits both objects as they are; extend the ARC first, or pick next to the other corner")
            }
            [first, ..] => Ok(**first),
        }
    }
}

/// The point where two supports touch, within `resolution`: the foot of one on the other, which
/// is well conditioned where their intersection is not.
fn touching(supports: [Support; 2], resolution: f64) -> Option<P> {
    let near = |a: f64, b: f64| (a - b).abs() <= resolution;
    match supports {
        [first @ Support::Circle { center: a, radius: r, .. }, Support::Circle { center: b, radius: s, .. }] => {
            let d = a.distance(b);
            let inside = near(d, (r - s).abs());
            (inside || near(d, r + s)).then(|| first.foot(b, if inside && r < s { -1. } else { 1. }))
        }
        [Support::Circle { center, radius, .. }, line @ Support::Line { .. }]
        | [line @ Support::Line { .. }, Support::Circle { center, radius, .. }] => {
            let foot = line.foot(center, 1.);
            near(foot.distance(center), radius).then_some(foot)
        }
        _ => None,
    }
}

struct CutEnd {
    touch: P,
    angle: f64,
    after: bool,
}

/// The source with one end moved to the tangent point. The other end stays exactly as it was.
/// `seen` is the source seen from above, in which `end.angle` and `end.after` are given; `turned` tells
/// that it is not the drawn source itself.
fn cut(
    source: &EntityType,
    seen: &EntityType,
    turned: bool,
    end: CutEnd,
) -> Result<EntityType, CadError> {
    let CutEnd { touch, angle, after } = end;
    match source {
        EntityType::Arc(a) => {
            let mut next = a.clone();
            // Seen from below, the start of the ARC seen from above is its end.
            let (angle, after) = if turned { (below::turned_angle(angle), !after) } else { (angle, after) };
            if after {
                next.start_angle = angle
            } else {
                next.end_angle = angle
            }
            Ok(EntityType::Arc(next))
        }
        _ => {
            let mut l = super::line(seen).map_err(CadError::invalid_args)?;
            if after {
                l.p0 = touch
            } else {
                l.p1 = touch
            }
            segment(source, l).map_err(CadError::invalid_args)
        }
    }
}

/// Returns the new ARC, or nothing for a sharp corner.
pub(super) fn fillet(
    doc: &mut CadDocument,
    batch: &mut Batch,
    ids: [Handle; 2],
    opts: &CornerOpts<'_>,
) -> Result<Option<Handle>, CadError> {
    let radius = opts.radius;
    if ids[0] == ids[1] {
        return Err(CadError::invalid_args("fillet needs two different objects"));
    }
    if !radius.is_finite() || radius < 0. {
        return Err(CadError::invalid_args("invalid corner radius"));
    }
    let drawn = [
        corner_target(doc, ids[0])?,
        corner_target(doc, ids[1])?,
    ];
    let turned = drawn.map(below::from_above);
    let sources = [0, 1].map(|i| turned[i].as_ref().unwrap_or(drawn[i]));
    let (pair, origin) = Pair::new(sources, opts)?;
    if radius > 0. && radius <= pair.resolution {
        return Err(CadError::invalid_args("corner radius is below the coordinate precision"));
    }
    if let [Support::Circle { center: a, .. }, Support::Circle { center: b, .. }] = pair.supports {
        if a.distance(b) <= pair.resolution {
            return Err(CadError::invalid_args("concentric arcs have no unique corner"));
        }
    }
    pair.check_picks()?;
    if radius > 0. {
        pair.check_not_joined()?;
    }
    let corner = pair.choose(radius)?;
    let angle = |v: Vec2| v.atan2().rem_euclid(TAU);
    let mut connector = None;
    if radius > 0. {
        let mut angles = corner.touch.map(|p| angle(p - corner.center));
        if !corner.ccw {
            angles.swap(0, 1);
        }
        let center = point(coords(origin + corner.center.to_vec2()));
        let mut arc = Arc::from_center_radius_angles(center, radius, angles[0], angles[1]);
        arc.common = connector_common(doc, sources, opts.layer)?;
        connector = Some(EntityType::Arc(arc));
    }
    let mut parts = vec![];
    for (i, seen) in sources.into_iter().enumerate() {
        let touch = corner.touch[i];
        let from = pair.supports[i].frame().0;
        let at = origin + touch.to_vec2();
        parts.push(cut(
            drawn[i],
            seen,
            turned[i].is_some(),
            CutEnd { touch: at, angle: angle(touch - from), after: corner.after[i] },
        )?);
    }
    if connector.is_some() {
        batch.reserve(1, 1).map_err(CadError::invalid_args)?;
    }
    for (id, part) in ids.into_iter().zip(parts) {
        replace(doc, id, part).map_err(CadError::invalid_args)?;
        batch.modified.insert(id);
    }
    connector.map(|e| insert(doc, e)).transpose().map_err(CadError::invalid_args)
}
