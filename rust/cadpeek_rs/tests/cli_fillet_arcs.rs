#![cfg(feature = "cli")]
//! `fillet` of a LINE and an ARC, or of two ARCs (#488). Both keep their handles, and a new
//! tangent ARC joins them.

use acadrust::{entities::Arc, CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType, Handle};
use serde_json::{json, Value};
use std::f64::consts::{PI, TAU};
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

type P = [f64; 2];

fn run(args: &[&str]) -> Value {
    let out = hermetic_cmd().args(args).arg("--json").output().expect("run CLI");
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!("{args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
    })
}

fn read(path: &Path) -> CadDocument {
    if path.extension().is_some_and(|e| e == "dwg") {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

fn write(path: &Path, doc: &CadDocument) {
    if path.extension().is_some_and(|e| e == "dwg") {
        DwgWriter::write_to_file(path, doc).unwrap();
    } else {
        DxfWriter::new(doc).write_to_file(path).unwrap();
    }
}

fn create(dir: &Path, ext: &str, entities: Value) -> (PathBuf, Vec<String>) {
    let (input, out) = (dir.join("create.json"), dir.join("source").with_extension(ext));
    let layers = json!([{"name": "WALL", "color": 1}, {"name": "EDGE", "color": 2}]);
    std::fs::write(&input, json!({"units": "mm", "layers": layers, "entities": entities}).to_string()).unwrap();
    let created = run(&["annotate", "--create", path_str(&input), "-o", path_str(&out)]);
    assert_eq!(created["ok"], true, "{created}");
    let rows = created["entities"].as_array().unwrap();
    let ids = rows.iter().map(|e| e["handle_hex"].as_str().unwrap().to_owned()).collect();
    (out, ids)
}

fn try_edit(src: &Path, operations: &Value) -> (PathBuf, Value) {
    let query = run(&["query", path_str(src), "--instances", "--limit", "1"]);
    let request = json!({"snapshot_version": query["snapshot_version"], "operations": operations});
    let spec = src.with_file_name("edit.json");
    std::fs::write(&spec, request.to_string()).unwrap();
    let out = src.with_file_name("out").with_extension(src.extension().unwrap());
    let _ = std::fs::remove_file(&out);
    let result = run(&["annotate", path_str(src), "--edit", path_str(&spec), "-o", path_str(&out)]);
    (out, result)
}

#[track_caller]
fn assert_refused(src: &Path, op: Value, reason: &str) {
    let (out, result) = try_edit(src, &json!([op]));
    let message = result["message"].as_str().unwrap_or_default();
    assert!(message.contains(reason), "expected {reason:?}: {op} {result}");
    assert!(!out.exists());
}

fn entity<'a>(doc: &'a CadDocument, hex: &str) -> &'a EntityType {
    let h = Handle::new(u64::from_str_radix(hex, 16).unwrap());
    doc.get_entity(h).unwrap_or_else(|| panic!("no object {hex}"))
}

fn arc_of<'a>(doc: &'a CadDocument, hex: &str) -> &'a Arc {
    match entity(doc, hex) {
        EntityType::Arc(a) => a,
        other => panic!("expected ARC {hex}: {other:?}"),
    }
}

fn line(from: P, to: P) -> Value {
    json!({"type": "line", "from": from, "to": to})
}

fn arc(center: P, radius: f64, start: f64, end: f64) -> Value {
    json!({"type": "arc", "center": center, "radius": radius, "start_deg": start, "end_deg": end})
}

fn distance(a: P, b: P) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Both ends of a LINE or ARC, each with the unit direction that leads into the object.
fn ends(e: &EntityType) -> [(P, P); 2] {
    match e {
        EntityType::Line(l) => {
            let (a, b) = ([l.start.x, l.start.y], [l.end.x, l.end.y]);
            let d = distance(a, b);
            let u = [(b[0] - a[0]) / d, (b[1] - a[1]) / d];
            [(a, u), (b, [-u[0], -u[1]])]
        }
        EntityType::Arc(a) => {
            let at = |t: f64| [a.center.x + a.radius * t.cos(), a.center.y + a.radius * t.sin()];
            let (s, e) = (a.start_angle, a.end_angle);
            [(at(s), [-s.sin(), s.cos()]), (at(e), [e.sin(), -e.cos()])]
        }
        other => panic!("expected LINE or ARC: {other:?}"),
    }
}

/// Every contact is one point with one direction of travel. Returns the ends that touch.
#[track_caller]
fn assert_smooth(source: &EntityType, fillet: &EntityType, tolerance: f64, what: &str) {
    let mut contacts = 0;
    for (p, into_source) in ends(source) {
        for (q, into_fillet) in ends(fillet) {
            if distance(p, q) <= tolerance {
                let dot = into_source[0] * into_fillet[0] + into_source[1] * into_fillet[1];
                assert!((dot + 1.).abs() < 1e-6, "{what}: a cusp or bend at {p:?}: {dot}");
                contacts += 1;
            }
        }
    }
    assert_eq!(contacts, 1, "{what}: {source:?} {fillet:?}");
}

/// Distance of the fillet's center to the support of the source is its radius.
#[track_caller]
fn assert_tangent(source: &EntityType, fillet: &Arc, tolerance: f64, what: &str) {
    let c = [fillet.center.x, fillet.center.y];
    let error = match source {
        EntityType::Line(_) => {
            let [(p, u), _] = ends(source);
            ((c[0] - p[0]) * u[1] - (c[1] - p[1]) * u[0]).abs() - fillet.radius
        }
        EntityType::Arc(a) => {
            let d = distance(c, [a.center.x, a.center.y]);
            (d - a.radius - fillet.radius).abs().min((d - (a.radius - fillet.radius).abs()).abs())
        }
        other => panic!("{other:?}"),
    };
    assert!(error.abs() <= tolerance, "{what}: off by {error}");
}

/// The point lies between the ends of the source.
fn on(source: &EntityType, p: P, tolerance: f64) -> bool {
    match source {
        EntityType::Line(_) => {
            let [(a, _), (b, _)] = ends(source);
            distance(a, p) + distance(p, b) - distance(a, b) <= tolerance
        }
        EntityType::Arc(a) => {
            let d = [p[0] - a.center.x, p[1] - a.center.y];
            let along = (d[1].atan2(d[0]) - a.start_angle).rem_euclid(TAU);
            along <= (a.end_angle - a.start_angle).rem_euclid(TAU) && (d[0].hypot(d[1]) - a.radius).abs() <= tolerance
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_line_and_an_arc_keep_their_handles_and_get_a_tangent_arc() {
    for ext in ["dxf", "dwg"] {
        for order in [[0, 1], [1, 0]] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), ext, json!([line([0., 0.], [10., 0.]), arc([0., 0.], 10., 0., 90.)]));
            let picks = [[5., 0.], [7., 7.]];
            let op = json!({"op": "fillet", "id": "round", "radius": 2, "handles": order.map(|i: usize| &ids[i]),
                "picks": order.map(|i: usize| picks[i])});
            let (out, result) = try_edit(&src, &json!([op, {"op": "set", "ref": "round", "color": 3}]));
            assert_eq!(result["ok"], true, "{result}");
            let doc = read(&out);
            let change = &result["changes"][0];
            assert_eq!(change["source_handles"], op["handles"]);
            let new = change["new_handle_hex"].as_str().unwrap();
            assert_eq!(change["result_handles"], json!([new]));
            assert_eq!(result["impact"]["modified"], json!(ids));
            assert_eq!(result["impact"]["added"], json!([new]));
            // The center is 2 above the LINE and 8 from the center of the ARC.
            let x = 60_f64.sqrt();
            let fillet = arc_of(&doc, new);
            assert!(distance([fillet.center.x, fillet.center.y], [x, 2.]) < 1e-9, "{fillet:?}");
            assert_eq!(fillet.radius, 2.);
            assert!((fillet.start_angle - 1.5 * PI).abs() < 1e-9 && (fillet.end_angle - 0.25_f64.asin()).abs() < 1e-9);
            assert_eq!(ends(entity(&doc, &ids[0]))[0].0, [0., 0.]);
            assert!(distance(ends(entity(&doc, &ids[0]))[1].0, [x, 0.]) < 1e-9);
            let kept = arc_of(&doc, &ids[1]);
            assert!((kept.start_angle - 0.25_f64.asin()).abs() < 1e-9 && (kept.end_angle - 0.5 * PI).abs() < 1e-9);
            assert_eq!((kept.center.x, kept.center.y, kept.radius), (0., 0., 10.));
        }
    }
}

/// Numbers that do not repeat, the same in every run.
struct Numbers(u64);

impl Numbers {
    fn next(&mut self, from: f64, to: f64) -> f64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        from + (to - from) * (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }
    fn coin(&mut self) -> bool {
        self.next(0., 1.) < 0.5
    }
}

struct Built {
    item: Value,
    /// A point of the support: 0 is the tangent point, positive values are on the kept part. In
    /// lengths for a LINE and in radians for an ARC.
    at: Box<dyn Fn(f64) -> P>,
    /// Center and radius of the ARC, and its direction of travel.
    circle: Option<(P, f64, f64)>,
    /// Where the drawn source ends: near the fillet, and the other end.
    near: f64,
    far: f64,
    /// The size of the fillet in the unit of `at`.
    unit: f64,
}

/// A source that leaves the fillet in `angle`, drawn a bit too long or too short.
fn source(n: &mut Numbers, center: P, r: f64, angle: f64, travel: f64, round: bool) -> Built {
    let normal = [angle.cos(), angle.sin()];
    let touch = [center[0] + r * normal[0], center[1] + r * normal[1]];
    let ahead = [-normal[1] * travel, normal[0] * travel];
    let extra = n.next(-0.6, 0.6);
    let turned = n.coin();
    if !round {
        let at = move |t: f64| [touch[0] + ahead[0] * t, touch[1] + ahead[1] * t];
        let (near, far) = (extra * r, n.next(2., 5.) * r);
        let item = if turned { line(at(near), at(far)) } else { line(at(far), at(near)) };
        return Built { item, at: Box::new(at), circle: None, near, far, unit: r };
    }
    // Outside the fillet, around it, or inside it.
    let signed = match (n.next(0., 3.)) as i32 {
        0 => -n.next(1.5, 6.),
        1 => n.next(1.5, 6.),
        _ => n.next(0.3, 0.8),
    } * r;
    let c = [touch[0] - signed * normal[0], touch[1] - signed * normal[1]];
    let from = (touch[1] - c[1]).atan2(touch[0] - c[0]);
    let way = travel * signed.signum();
    let radius = signed.abs();
    let unit = (r / radius).min(1.);
    let at = move |t: f64| [c[0] + radius * (from + way * t).cos(), c[1] + radius * (from + way * t).sin()];
    let (near, far) = (extra * unit, n.next(1.5, 2.5));
    let (a, b) = if way > 0. { (from + near, from + far) } else { (from - far, from - near) };
    let item = arc(c, radius, a.to_degrees(), b.to_degrees());
    Built { item, at: Box::new(at), circle: Some((c, radius, way)), near, far, unit }
}

/// The points where a circle meets the support of the other source.
fn meets((c, r, _): (P, f64, f64), other: &Built) -> Vec<P> {
    let (foot, along, half) = match other.circle {
        None => {
            let (p, q) = ((other.at)(0.), (other.at)(other.unit));
            let u = [(q[0] - p[0]) / other.unit, (q[1] - p[1]) / other.unit];
            let t = (c[0] - p[0]) * u[0] + (c[1] - p[1]) * u[1];
            let foot = [p[0] + u[0] * t, p[1] + u[1] * t];
            (foot, u, r * r - distance(foot, c).powi(2))
        }
        Some((o, s, _)) => {
            let d = distance(c, o);
            let u = [(o[0] - c[0]) / d, (o[1] - c[1]) / d];
            let t = (d * d + r * r - s * s) / (2. * d);
            ([c[0] + u[0] * t, c[1] + u[1] * t], [-u[1], u[0]], r * r - t * t)
        }
    };
    if half <= 0. {
        return vec![];
    }
    let half = half.sqrt();
    [half, -half].map(|h| [foot[0] + along[0] * h, foot[1] + along[1] * h]).to_vec()
}

fn common_points(pair: &[Built; 2]) -> Vec<P> {
    match (pair[0].circle, pair[1].circle) {
        (Some(circle), _) => meets(circle, &pair[1]),
        (None, circle) => meets(circle.unwrap(), &pair[0]),
    }
}

/// How far the sharp corner is behind the two tangent points, if there is one: both supports run
/// into the same common point first.
fn gaps(pair: &[Built; 2]) -> Option<[f64; 2]> {
    let common = common_points(pair);
    let [a, b] = [0, 1].map(|i| {
        let b = &pair[i];
        let back = |m: &P| {
            let t = (b.at)(0.);
            match b.circle {
                None => {
                    let q = (b.at)(b.unit);
                    -((m[0] - t[0]) * (q[0] - t[0]) + (m[1] - t[1]) * (q[1] - t[1])) / b.unit
                }
                Some((c, _, way)) => {
                    let angle = |p: P| (p[1] - c[1]).atan2(p[0] - c[0]);
                    ((angle(t) - angle(*m)) * way).rem_euclid(TAU)
                }
            }
        };
        common.iter().map(back).enumerate().filter(|(_, d)| *d >= 0.).min_by(|a, b| a.1.total_cmp(&b.1))
    });
    let (a, b) = (a?, b?);
    (a.0 == b.0).then_some([a.1, b.1])
}

struct Known {
    center: P,
    r: f64,
    first: f64,
    sweep: f64,
    pair: [Built; 2],
}

impl Known {
    /// Picks on the kept part, which starts in the sharp corner. The drawn source can be shorter;
    /// then its nearest end is picked.
    fn picks(&self, place: Place) -> [P; 2] {
        let gaps = gaps(&self.pair);
        [0, 1].map(|i| {
            let b = &self.pair[i];
            let from_vertex = |part: f64| gaps.map_or(0.05 * b.unit, |g| g[i] * (part - 1.));
            let t = match place {
                Place::Past(size) => size * b.unit,
                Place::Between(part) => from_vertex(part),
                Place::Mixed(k) if k == i => from_vertex(0.3),
                Place::Mixed(_) => 0.4 * b.unit,
                Place::End => 0.95 * b.far,
            };
            (b.at)(t.max(b.near))
        })
    }

    /// The fillet goes around both circles, on the outside of the corner. There is a second fillet
    /// for the same picks then, on the inside, and it is nearer to the corner itself.
    fn around_both(&self) -> bool {
        self.pair.iter().all(|b| {
            b.circle.is_some_and(|(c, radius, _)| (distance(c, self.center) + radius - self.r).abs() < 1e-6 * self.r)
        })
    }

    /// The known corner is reached without growing an ARC.
    fn inside(&self) -> bool {
        self.pair.iter().all(|b| b.circle.is_none() || b.near <= 0.)
    }

    /// The known corner is reached without growing any source.
    fn as_drawn(&self) -> bool {
        self.pair.iter().all(|b| b.near <= 0.)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    /// Behind the tangent point, in sizes of the fillet.
    Past(f64),
    /// Between the sharp corner (0) and the tangent point (1).
    Between(f64),
    /// One source is picked before its tangent point, the other one behind it.
    Mixed(usize),
    /// Next to the other end of the source.
    End,
}

/// The sources are built around a known fillet, so its center, radius and ends are known without
/// the program. Picks anywhere next to the corner mean this fillet. From picks farther away another
/// corner can be nearer, but never one that is farther than the known one.
#[test]
fn a_known_fillet_is_found_again_at_any_place_and_size() {
    use Place::*;
    for (size, shift) in [(1., [0., 0.]), (1e-6, [0., 0.]), (1e7, [0., 0.]), (1., [4.5e5, -4.2e6])] {
        let mut n = Numbers(488);
        let (mut items, mut wanted) = (vec![], vec![]);
        for i in 0..120 {
            let r = size * n.next(1., 4.);
            let center = [shift[0] + size * 100. * f64::from(i % 12), shift[1] + size * 100. * f64::from(i / 12)];
            let (first, sweep) = (n.next(0., TAU), n.next(0.4, 2.8));
            let kinds = if i % 2 == 0 { [false, true] } else { [true, true] };
            let a = source(&mut n, center, r, first, -1., kinds[0]);
            let b = source(&mut n, center, r, first + sweep, 1., kinds[1]);
            let pair = if n.coin() { [a, b] } else { [b, a] };
            items.extend(pair.iter().map(|b| b.item.clone()));
            wanted.push(Known { center, r, first, sweep, pair });
        }
        let with_vertex = wanted.iter().filter(|k| gaps(&k.pair).is_some()).count();
        assert!((40..110).contains(&with_vertex), "{with_vertex}");
        // DXF once, because every pair that is refused costs another run.
        let once = size == 1. && shift == [0., 0.];
        for ext in if once { &["dxf", "dwg"][..] } else { &["dwg"] } {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), ext, json!(items));
            for place in [Past(0.05), Past(0.7), Between(0.02), Between(0.5), Between(0.98), Mixed(0), Mixed(1), End] {
                if place == End && !(once && *ext == "dxf") {
                    continue;
                }
                let both = matches!(place, Past(_) | Between(0.5));
                for swapped in if both { &[false, true][..] } else { &[false] } {
                    check_known(&src, &ids, &wanted, place, *swapped, &format!("{ext} {size} {shift:?} {place:?}"));
                }
            }
        }
    }
}

fn operation(known: &Known, pair: &[String], place: Place, swapped: bool) -> Value {
    let (mut handles, mut picks) = ([&pair[0], &pair[1]], known.picks(place));
    if swapped {
        handles.reverse();
        picks.reverse();
    }
    json!({"op": "fillet", "handles": handles, "radius": known.r, "picks": picks})
}

#[track_caller]
fn check_known(src: &Path, ids: &[String], wanted: &[Known], place: Place, swapped: bool, what: &str) {
    let next_to_corner = |known: &Known| match place {
        Place::Past(size) => size < 0.1,
        Place::Between(_) | Place::Mixed(_) => !known.around_both(),
        Place::End => false,
    };
    // An ARC only grows to a corner next to its pick, so a pick at its other end needs a corner that
    // is there already.
    let mut pairs: Vec<_> =
        wanted.iter().zip(ids.chunks(2)).filter(|(k, _)| place != Place::End || k.inside()).enumerate().collect();
    let (mut refused, all) = (0, pairs.len());
    let (out, result) = loop {
        let ops: Vec<_> = pairs.iter().map(|(_, (known, pair))| operation(known, pair, place, swapped)).collect();
        let (out, result) = try_edit(src, &json!(ops));
        if result["ok"] == true {
            break (out, result);
        }
        // The nearest corner has no room, or it needs a longer ARC and another one fits as drawn. That is
        // never the known corner when it is there already.
        let message = result["message"].as_str().unwrap();
        let no_room = message.contains("exceeds available");
        assert!(no_room || message.contains("the ARC is too short for the nearest corner"), "{what}: {result}");
        let k = message.split(['[', ']']).nth(1).unwrap().parse::<usize>().unwrap();
        let (i, (known, _)) = pairs.remove(k);
        assert!(!next_to_corner(known) || !known.inside() && !no_room, "{what} pair {i}: {result}");
        refused += usize::from(next_to_corner(known));
    };
    assert!(refused <= 12, "{what}: {refused}");
    // Picks at the other end are often nearer to a corner without room, but not nearly always.
    assert!(3 * pairs.len() > all, "{what}: only {} of {all} pairs are left", pairs.len());
    let (before, doc) = (read(src), read(&out));
    let changes = result["changes"].as_array().unwrap();
    for ((i, (known, pair)), change) in pairs.into_iter().zip(changes) {
        let what = format!("{what} pair {i}");
        let Known { center, r, first, sweep, pair: parts } = known;
        let biggest = center[0].abs().max(center[1].abs());
        // Local solver tolerance for radius/angle checks; world-space coordinates separately
        // budget IEEE-754 storage ULPs (never inflating radius assertions by 0.1 * biggest).
        let local_tol = 1e-9 * r * 5.;
        let coord_tol = local_tol.max(64. * f64::EPSILON * biggest);
        let hex = change["new_handle_hex"].as_str().unwrap();
        let (e, fillet) = (entity(&doc, hex), arc_of(&doc, hex));
        assert!((fillet.radius - r).abs() <= local_tol, "{what}");
        let next_to_corner = next_to_corner(known);
        if next_to_corner {
            assert!(distance([fillet.center.x, fillet.center.y], *center) <= coord_tol, "{what}: {fillet:?}");
            let apart = |a: f64, b: f64| ((a - b + PI).rem_euclid(TAU) - PI).abs() * r;
            assert!(apart(fillet.start_angle, *first) <= local_tol, "{what}: {fillet:?}");
            assert!(apart(fillet.end_angle, first + sweep) <= local_tol, "{what}: {fillet:?}");
        }
        let sweep_found = (fillet.end_angle - fillet.start_angle).rem_euclid(TAU);
        assert!(sweep_found * r <= PI * r + local_tol, "{what}: {fillet:?}");
        let (mut found, mut from_known) = (0., 0.);
        for ((h, part), pick) in pair.iter().zip(parts).zip(known.picks(place)) {
            let kept = entity(&doc, h);
            assert_tangent(kept, fillet, coord_tol, &what);
            assert_smooth(kept, e, coord_tol, &what);
            let touch = ends(kept).into_iter().find(|(p, _)| ends(e).iter().any(|(q, _)| distance(*p, *q) <= coord_tol));
            let touch = touch.unwrap().0;
            found += distance(touch, pick);
            from_known += distance((part.at)(0.), pick);
            // Only a pick between the tangent point and a sharp corner is rounded away.
            let common = common_points(parts);
            let cut_off = common.iter().any(|m| distance(pick, touch) < distance(*m, touch));
            assert!(on(kept, pick, coord_tol) || cut_off, "{what}: pick {pick:?} not on {kept:?}");
            let far_stays = ends(kept).iter().any(|(p, _)| distance(*p, (part.at)(part.far)) <= coord_tol);
            assert!(!next_to_corner || far_stays, "{what}: far end");
            if let (EntityType::Arc(old), EntityType::Arc(new)) = (entity(&before, h), kept) {
                let length = |a: &Arc| (a.end_angle - a.start_angle).rem_euclid(TAU) * a.radius;
                if length(new) <= length(old) + local_tol {
                    continue;
                }
                // The ARC only grows to the corner next to it, and not past it to another one.
                let is_new = |p: &P| on(kept, *p, coord_tol) && !on(entity(&before, h), *p, coord_tol);
                assert!(!common.iter().any(is_new), "{what}: ARC {h} grew through a corner");
                assert!(!known.as_drawn(), "{what}: ARC {h} grew without need");
            }
        }
        assert!(found <= from_known + coord_tol, "{what}: a nearer corner exists: {found} {from_known}");
    }
}

/// The kept part starts in the sharp corner, not in the tangent point. This is the rule of two LINEs.
#[test]
fn a_pick_between_the_corner_and_the_tangent_point_means_this_corner() {
    let degrees = |t: f64| [10. * t.to_radians().cos(), 10. * t.to_radians().sin()];
    for scale in [1e-6, 1., 1e7] {
        for turn in 0..8 {
            let place = |[x, y]: P| {
                let (x, y) = (scale * if turn >= 4 { -x } else { x }, scale * y);
                match turn % 4 {
                    0 => [x, y],
                    1 => [-y, x],
                    2 => [-x, -y],
                    _ => [y, -x],
                }
            };
            let start = 90. * f64::from(turn % 4) + if turn >= 4 { 90. } else { 0. };
            let items = json!([line(place([0., 0.]), place([10., 0.])), arc([0., 0.], 10. * scale, start, start + 90.)]);
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), if turn % 2 == 0 { "dwg" } else { "dxf" }, items);
            for (on_line, on_arc) in [(5., 14.), (5., 2.), (7.8, 45.), (9.5, 45.), (9.5, 14.), (9.9, 0.5)] {
                for order in [[0, 1], [1, 0]] {
                    let picks = [place([on_line, 0.]), place(degrees(on_arc))];
                    let op = json!({"op": "fillet", "radius": 2. * scale, "handles": order.map(|i: usize| &ids[i]),
                        "picks": order.map(|i: usize| picks[i])});
                    let (out, result) = try_edit(&src, &json!([op]));
                    let what = format!("{scale} {turn} {on_line} {on_arc} {order:?}");
                    assert_eq!(result["ok"], true, "{what}: {result}");
                    let doc = read(&out);
                    let fillet = arc_of(&doc, result["changes"][0]["new_handle_hex"].as_str().unwrap());
                    let near = |a: P, b: P| distance(a, b) <= 1e-9 * scale;
                    let center = place([60_f64.sqrt(), 2.]);
                    assert!(near([fillet.center.x, fillet.center.y], center), "{what}: {fillet:?}");
                    assert!(ends(entity(&doc, &ids[0])).iter().any(|(p, _)| near(*p, place([60_f64.sqrt(), 0.]))), "{what}");
                    let kept = arc_of(&doc, &ids[1]);
                    let sweep = (kept.end_angle - kept.start_angle).rem_euclid(TAU).to_degrees();
                    assert!((sweep - (90. - 0.25_f64.asin().to_degrees())).abs() < 1e-7, "{what}: {kept:?}");
                }
            }
            for (on_line, on_arc) in [(10., 45.), (5., 0.), (10., 0.)] {
                for radius in [2., 0.] {
                    let picks = [place([on_line, 0.]), place(degrees(on_arc))];
                    let op = json!({"op": "fillet", "radius": radius * scale, "handles": ids, "picks": picks});
                    assert_refused(&src, op, "ambiguous corner pick");
                }
            }
        }
    }
}

/// The ARC does not reach the corner at the right, but it does reach the one at the left.
#[test]
fn an_arc_does_not_grow_when_another_corner_fits_as_it_is() {
    for order in [[0, 1], [1, 0]] {
        let dir = hermetic_tempdir();
        let items = json!([line([-10., 0.], [10., 0.]), arc([0., 0.], 10., 20., 180.)]);
        let (src, ids) = create(dir.path(), "dwg", items);
        let fillet = |picks: [P; 2]| json!({"op": "fillet", "id": "f", "radius": 2,
            "handles": order.map(|i: usize| &ids[i]), "picks": order.map(|i: usize| picks[i])});
        let right = fillet([[5., 0.], [9., 4.4]]);
        assert_refused(&src, right.clone(), "too short for the nearest corner");
        let extend = json!({"op": "extend", "handle_hex": ids[1], "to": ids[0], "end": "start"});
        for (ops, x) in [(json!([extend, right]), 60_f64.sqrt()), (json!([fillet([[-5., 0.], [-9., 4.4]])]), -60_f64.sqrt())] {
            let (out, result) = try_edit(&src, &ops);
            assert_eq!(result["ok"], true, "{result}");
            let doc = read(&out);
            let change = result["changes"].as_array().unwrap().last().unwrap();
            let fillet = arc_of(&doc, change["new_handle_hex"].as_str().unwrap());
            assert!(distance([fillet.center.x, fillet.center.y], [x, 2.]) < 1e-9, "{fillet:?}");
        }
    }
}

/// An ARC that is too short grows to the corner next to it, never through another one.
#[test]
fn an_arc_does_not_grow_through_another_corner() {
    // The LINE meets the circle in 0 and 126.9 degrees, at unequal angles to the sides of the ARC.
    for (start, end, pick) in [(0., 60., 3.), (1., 60., 3.), (20., 60., 25.), (-60., 0., -3.), (-60., -1., -3.), (-60., -20., -25.)] {
        for radius in [2., 0.] {
            for order in [[0, 1], [1, 0]] {
                let dir = hermetic_tempdir();
                let items = json!([line([10., 0.], [-6., 8.]), arc([0., 0.], 10., start, end)]);
                let (src, ids) = create(dir.path(), "dwg", items);
                let picks = [[9., 0.5], [10. * f64::to_radians(pick).cos(), 10. * f64::to_radians(pick).sin()]];
                let op = json!({"op": "fillet", "radius": radius, "handles": order.map(|i: usize| &ids[i]),
                    "picks": order.map(|i: usize| picks[i])});
                let (out, result) = try_edit(&src, &json!([op]));
                let what = format!("{start} {end} {radius}");
                assert_eq!(result["ok"], true, "{what}: {result}");
                let doc = read(&out);
                let kept = arc_of(&doc, &ids[1]);
                let sweep = (kept.end_angle - kept.start_angle).rem_euclid(TAU).to_degrees();
                assert!(sweep < 80.001, "{what}: {kept:?}");
            }
        }
    }
}

/// The same pair in all eight positions of a square gives the same picture in that position.
#[test]
fn turned_mirrored_and_swapped_input_gives_the_same_corner() {
    let base: [(P, f64, f64, f64); 2] = [([0., 0.], 10., 10., 160.), ([14., 3.], 8., 40., 200.)];
    let picks: [P; 2] = [[2., 9.8], [13., 10.9]];
    let mut results = vec![];
    for turn in 0..8 {
        let place = |[x, y]: P| {
            let x = if turn >= 4 { -x } else { x };
            match turn % 4 {
                0 => [x, y],
                1 => [-y, x],
                2 => [-x, -y],
                _ => [y, -x],
            }
        };
        let quarter = 90. * f64::from(turn % 4);
        let items: Vec<_> = base.iter().map(|&(c, r, a, b)| {
            let (a, b) = if turn >= 4 { (180. - b, 180. - a) } else { (a, b) };
            arc(place(c), r, a + quarter, b + quarter)
        }).collect();
        for order in [[0, 1], [1, 0]] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), "dwg", json!(items));
            let op = json!({"op": "fillet", "radius": 1.5, "handles": order.map(|i: usize| &ids[i]),
                "picks": order.map(|i: usize| place(picks[i]))});
            let (out, result) = try_edit(&src, &json!([op]));
            assert_eq!(result["ok"], true, "{turn}: {result}");
            let doc = read(&out);
            let fillet = arc_of(&doc, result["changes"][0]["new_handle_hex"].as_str().unwrap());
            let c = [fillet.center.x, fillet.center.y];
            let sweep = |a: &Arc| (a.end_angle - a.start_angle).rem_euclid(TAU);
            let kept = [&ids[0], &ids[1]].map(|h| sweep(arc_of(&doc, h)));
            results.push((distance(c, place([0., 0.])), distance(c, place([14., 3.])), sweep(fillet), kept));
            for h in &ids {
                assert_smooth(entity(&doc, h), &EntityType::Arc(fillet.clone()), 1e-9, &format!("{turn}"));
            }
        }
    }
    let first = results[0];
    for r in &results {
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(near(r.0, first.0) && near(r.1, first.1) && near(r.2, first.2), "{results:?}");
        assert!(near(r.3[0], first.3[0]) && near(r.3[1], first.3[1]), "{results:?}");
    }
}

/// One pair with up to eight centers: each pick gets the corner next to it.
#[test]
fn picks_choose_between_all_centers() {
    let dir = hermetic_tempdir();
    // The LINE crosses the ARC twice, near (-10,0) and (10,0).
    let (src, ids) = create(dir.path(), "dwg", json!([line([-30., 0.], [30., 0.]), arc([0., 0.], 10., 315., 225.)]));
    let (inner, outer) = (60_f64.sqrt(), 140_f64.sqrt());
    for (pick, near, center) in [
        ([7., 0.], [9., 4.], [inner, 2.]),
        ([13., 0.], [9., 4.], [outer, 2.]),
        ([7., 0.], [9., -4.], [inner, -2.]),
        ([13., 0.], [9., -4.], [outer, -2.]),
        ([-7., 0.], [-9., 4.], [-inner, 2.]),
        ([-13., 0.], [-9., 4.], [-outer, 2.]),
        ([-7., 0.], [-9., -4.], [-inner, -2.]),
        ([-13., 0.], [-9., -4.], [-outer, -2.]),
    ] {
        let op = json!({"op": "fillet", "radius": 2, "handles": ids, "picks": [pick, near]});
        let (out, result) = try_edit(&src, &json!([op]));
        assert_eq!(result["ok"], true, "{pick:?} {near:?}: {result}");
        let doc = read(&out);
        let fillet = arc_of(&doc, result["changes"][0]["new_handle_hex"].as_str().unwrap());
        assert!(distance([fillet.center.x, fillet.center.y], center) < 1e-9, "{pick:?} {near:?}: {fillet:?}");
        for (h, p) in ids.iter().zip([pick, near]) {
            assert_smooth(entity(&doc, h), &EntityType::Arc(fillet.clone()), 1e-9, &format!("{pick:?}"));
            assert!(on(entity(&doc, h), p, 0.2), "{pick:?} {near:?}");
        }
    }
    assert_refused(&src, json!({"op": "fillet", "radius": 2, "handles": ids}), "AMBIGUOUS_CORNER");
    // The same distance to the corners on the left and on the right.
    let tie = json!({"op": "fillet", "radius": 2, "handles": ids, "picks": [[0, 0], [0, 10]]});
    assert_refused(&src, tie, "AMBIGUOUS_CORNER");
}

#[test]
fn a_single_solution_needs_no_picks() {
    for order in [[0, 1], [1, 0]] {
        let dir = hermetic_tempdir();
        // An arc of radius 6 fits left and right between the two, but there is no LINE on the left.
        let (src, ids) = create(dir.path(), "dxf", json!([line([0., -20.], [100., -20.]), arc([0., 0.], 10., 200., 350.)]));
        let op = json!({"op": "fillet", "radius": 6, "handles": order.map(|i: usize| &ids[i])});
        let (out, result) = try_edit(&src, &json!([op]));
        assert_eq!(result["ok"], true, "{result}");
        let doc = read(&out);
        let fillet = arc_of(&doc, result["changes"][0]["new_handle_hex"].as_str().unwrap());
        assert!(distance([fillet.center.x, fillet.center.y], [60_f64.sqrt(), -14.]) < 1e-9, "{fillet:?}");
        for h in &ids {
            assert_smooth(entity(&doc, h), &EntityType::Arc(fillet.clone()), 1e-9, "single");
        }
    }
}

/// Runs one fillet in both orders of the objects. Checks the kept parts, given as the ends of the
/// LINE or the angles of the ARC in degrees, and the center of the fillet.
#[track_caller]
fn assert_fillet(items: [&Value; 2], radius: f64, picks: Option<[P; 2]>, center: P, kept: [[P; 2]; 2]) {
    for order in [[0, 1], [1, 0]] {
        let dir = hermetic_tempdir();
        let (src, ids) = create(dir.path(), "dwg", json!(items));
        let mut op = json!({"op": "fillet", "radius": radius, "handles": order.map(|i: usize| &ids[i])});
        if let Some(picks) = picks {
            op["picks"] = json!(order.map(|i: usize| picks[i]));
        }
        let (out, result) = try_edit(&src, &json!([op]));
        let what = format!("{items:?} {op}");
        assert_eq!(result["ok"], true, "{what}: {result}");
        let doc = read(&out);
        let new = entity(&doc, result["changes"][0]["new_handle_hex"].as_str().unwrap());
        let EntityType::Arc(fillet) = new else { panic!("{new:?}") };
        assert!(distance([fillet.center.x, fillet.center.y], center) < 1e-9, "{what}: {fillet:?}");
        for (h, [from, to]) in ids.iter().zip(kept) {
            let e = entity(&doc, h);
            assert_tangent(e, fillet, 1e-9, &what);
            assert_smooth(e, new, 1e-9, &what);
            if let EntityType::Arc(a) = e {
                let sweep = (a.end_angle - a.start_angle).rem_euclid(TAU).to_degrees();
                assert!((sweep - (to[0] - from[0])).abs() < 1e-7, "{what}: {sweep} {a:?}");
                let turned = (a.start_angle.to_degrees() - from[0] + 180.).rem_euclid(360.) - 180.;
                assert!(turned.abs() < 1e-7, "{what}: {a:?}");
            } else {
                let [(a, _), (b, _)] = ends(e);
                assert!(distance(a, from) < 1e-9 && distance(b, to) < 1e-9, "{what}: {e:?}");
            }
        }
    }
}

#[track_caller]
fn assert_no_fillet(items: [&Value; 2], radius: f64, picks: Option<[P; 2]>, reason: &str) {
    for order in [[0, 1], [1, 0]] {
        let dir = hermetic_tempdir();
        let (src, ids) = create(dir.path(), "dwg", json!(items));
        let mut op = json!({"op": "fillet", "radius": radius, "handles": order.map(|i: usize| &ids[i])});
        if let Some(picks) = picks {
            op["picks"] = json!(order.map(|i: usize| picks[i]));
        }
        assert_refused(&src, op, reason);
    }
}

fn polar(center: P, radius: f64, degrees: f64) -> P {
    [center[0] + radius * degrees.to_radians().cos(), center[1] + radius * degrees.to_radians().sin()]
}

/// The way from the other end goes round the rest of the circle. No corner is made that way, also
/// where the two objects do not meet.
#[test]
fn an_arc_only_grows_at_the_end_next_to_the_tangent_point() {
    let too_big = "exceeds available";
    // The LINE passes below the ARC. The fillet on the right keeps the part of the ARC after
    // 298.955 degrees.
    let below = line([0., -20.], [50., -20.]);
    let (center, touch) = ([60_f64.sqrt(), -14.], 360. + (-14_f64).atan2(60_f64.sqrt()).to_degrees());
    for (start, end) in [(200., 298.), (200., 250.), (200., 240.), (130., 298.9)] {
        let short = arc([0., 0.], 10., start, end);
        let picks = [[20., -20.], polar([0., 0.], 10., end - 1.)];
        assert_no_fillet([&below, &short], 6., None, too_big);
        assert_no_fillet([&below, &short], 6., Some(picks), too_big);
    }
    for (start, end) in [(299., 350.), (310., 350.), (340., 400.), (320., 630.)] {
        let next = arc([0., 0.], 10., start, end);
        let kept = [[[center[0], -20.], [50., -20.]], [[touch, 0.], [end, 0.]]];
        let picks = [[20., -20.], polar([0., 0.], 10., start + 1.)];
        assert_fillet([&below, &next], 6., None, center, kept);
        assert_fillet([&below, &next], 6., Some(picks), center, kept);
    }
    // A bit nearer to the start, as near to the end, and nearer to the end.
    let around = |before: f64| arc([0., 0.], 10., touch + 100. - 360., touch - before);
    let picks = Some([[20., -20.], polar([0., 0.], 10., touch + 110.)]);
    let kept = [[[center[0], -20.], [50., -20.]], [[touch, 0.], [touch + 259.999_999, 0.]]];
    assert_fillet([&below, &around(100.000_001)], 6., None, center, kept);
    assert_fillet([&below, &around(100.000_001)], 6., picks, center, kept);
    for before in [100., 99.999_999, 40.] {
        assert_no_fillet([&below, &around(before)], 6., None, too_big);
        assert_no_fillet([&below, &around(before)], 6., picks, too_big);
    }
    // Both ARCs are tangent to the fillet next to their crossing, at 0 and at 270 degrees. The
    // first one has to grow at its end and the second one at its start.
    let (a, b) = ([0., 0.], [12., 12.]);
    let first = |[start, end]: P| (arc(a, 10., start, end), polar(a, 10., end - 1.));
    let second = |[start, end]: P| (arc(b, 10., 630. - end, 630. - start), polar(b, 10., 631. - end));
    let short = [[100., 330.], [200., 310.]];
    for one in short {
        for other in short {
            let ((first, p), (second, q)) = (first(one), second(other));
            let kept = [[[one[0], 0.], [360., 0.]], [[270., 0.], [630. - other[0], 0.]]];
            assert_fillet([&first, &second], 2., Some([p, q]), [12., 0.], kept);
        }
        // As far from both ends, and nearer to the other end.
        for long in [[80., 280.], [80., 279.9], [80., 200.]] {
            for (one, other) in [(one, long), (long, one)] {
                let ((first, p), (second, q)) = (first(one), second(other));
                assert_no_fillet([&first, &second], 2., Some([p, q]), too_big);
            }
        }
    }
}

/// The fillet above and the one below both touch the two circles, but only one of them is next to
/// the ends of the ARCs.
#[test]
fn a_corner_at_the_other_end_of_an_arc_is_not_a_second_solution() {
    let (a, b) = (arc([0., 0.], 10., 40., 200.), arc([30., 0.], 10., -20., 140.));
    let y = 99_f64.sqrt();
    let touch = (y / 15.).atan().to_degrees();
    let kept = [[[touch, 0.], [200., 0.]], [[-20., 0.], [180. - touch, 0.]]];
    assert_fillet([&a, &b], 8., None, [15., y], kept);
    assert_fillet([&a, &b], 8., Some([polar([0., 0.], 10., 60.), polar([30., 0.], 10., 120.)]), [15., y], kept);
}

/// The LINE meets the circle in 40 and in 50 degrees. The ARC gets to 40 degrees only at its end,
/// and that is the longer way round.
#[test]
fn a_sharp_corner_does_not_take_the_long_way_either() {
    let (near, next) = (polar([0., 0.], 10., 40.), polar([0., 0.], 10., 50.));
    let out = |t: f64| [near[0] + (near[0] - next[0]) * t, near[1] + (near[1] - next[1]) * t];
    let drawn = line(out(0.5), out(5.));
    let short = arc([0., 0.], 10., 100., 250.);
    let picks = [out(1.), polar([0., 0.], 10., 245.)];
    assert_no_fillet([&drawn, &short], 0., Some(picks), "exceeds available");
    assert_no_fillet([&drawn, &short], 0., None, "AMBIGUOUS_CORNER");
    // One common point, as near to one end as to the other, or nearer to one of them.
    let below = line([0., -10.], [20., -10.]);
    for (start, end) in [(0., 180.), (20., 180.), (0., 150.), (-80., 180.)] {
        let above = arc([0., 0.], 10., start, end);
        assert_no_fillet([&below, &above], 0., Some([[5., -10.], [0., 10.]]), "AMBIGUOUS_CORNER");
        assert_no_fillet([&below, &above], 0., None, "AMBIGUOUS_CORNER");
    }
}

/// The supports touch in one point, but the drawn objects end before it.
#[test]
fn sources_that_do_not_reach_their_tangent_contact_have_corners() {
    let (tall, open) = (line([2., 9.], [2., -10.]), arc([8., -8.], 6., 30., 120.));
    let kept = [[[2., 9.], [2., 4.]], [[30., 0.], [90., 0.]]];
    assert_fillet([&tall, &open], 6., Some([[2., 7.], [13.6, -5.9]]), [8., 4.], kept);
    // The objects are 7 apart.
    let (low, high) = (line([-1., -11.], [-1., 1.]), arc([-3., 10.], 2., 165., 285.));
    let kept = [[[-1., -11.], [-1., 6.]], [[165., 0.], [270., 0.]]];
    assert_fillet([&low, &high], 2., None, [-3., 6.], kept);
    assert_fillet([&low, &high], 2., Some([[-1., 0.], polar([-3., 10.], 2., 250.)]), [-3., 6.], kept);
    // One circle inside the other.
    let (big, small) = (arc([0., 0.], 10., 60., 150.), arc([4., 0.], 6., 80., 170.));
    let y = 45_f64.sqrt();
    let kept = [
        [[y.atan2(6.).to_degrees(), 0.], [150., 0.]],
        [[y.atan2(2.).to_degrees(), 0.], [170., 0.]],
    ];
    let picks = [polar([0., 0.], 10., 70.), polar([4., 0.], 6., 90.)];
    assert_fillet([&big, &small], 1., Some(picks), [6., y], kept);
    // One circle beside the other.
    let (left, right) = (arc([0., 0.], 10., 50., 120.), arc([20., 0.], 10., 60., 130.));
    let y = 44_f64.sqrt();
    let touch = (y / 10.).atan().to_degrees();
    let kept = [[[touch, 0.], [120., 0.]], [[60., 0.], [180. - touch, 0.]]];
    let picks = [polar([0., 0.], 10., 60.), polar([20., 0.], 10., 120.)];
    assert_fillet([&left, &right], 2., Some(picks), [10., y], kept);
    // At any angle the contact is rounded. Only the corner next to the objects is found, and no
    // tiny circle in the contact itself.
    for (k, turn) in (0..12).map(|k| (f64::from(k), 17. + 31. * f64::from(k))) {
        let (big, r) = (3.7 + k / 7., 0.9 + k / 30.);
        let c = [k / 3., -k / 11.];
        let (cos, sin) = (turn.to_radians().cos(), turn.to_radians().sin());
        // `out` goes from the center of the ARC to the contact, and `t` along the LINE.
        let at = |out: f64, t: f64| [c[0] + out * cos - t * sin, c[1] + out * sin + t * cos];
        let t = 2. * (big * r).sqrt();
        let touch = turn + t.atan2(big - r).to_degrees();
        let drawn = line(at(big, 0.1 * t), at(big, 4. * t));
        let round = arc(c, big, touch + 5., touch + 100.);
        let kept = [[at(big, t), at(big, 4. * t)], [[touch, 0.], [touch + 100., 0.]]];
        assert_fillet([&drawn, &round], r, None, at(big - r, t), kept);
        let picks = [at(big, 0.2 * t), polar(c, big, touch + 6.)];
        assert_fillet([&drawn, &round], r, Some(picks), at(big - r, t), kept);
        // Longer, these two would continue each other. That is no corner of any size.
        let before = line(at(big, -4. * t), at(big, -0.1 * t));
        let ahead = arc(c, big, turn + 5., turn + 100.);
        assert_no_fillet([&before, &ahead], r, None, "exceeds available");
        assert_no_fillet([&before, &ahead], r, Some([at(big, -0.2 * t), polar(c, big, turn + 6.)]), "corner");
        let small = arc(at(big + r, 0.), r, turn + 185., turn + 280.);
        assert_no_fillet([&small, &ahead], 2. * r, None, "exceeds available");
    }
}

/// The ARC begins or ends in the sharp corner. It keeps the picked side of it.
#[test]
fn an_arc_that_ends_in_the_sharp_corner_has_two_sides() {
    let drawn = line([0., 0.], [20., 0.]);
    let x = 140_f64.sqrt();
    let touch = (2. / x).atan().to_degrees();
    let on_line = [[x, 0.], [20., 0.]];
    for (start, end) in [(0., 355.), (5., 360.), (0., 360. - 1e-3), (0.001, 355.)] {
        let round = arc([0., 0.], 10., start, end);
        for (pick, up, kept) in [(-30., -2., [start, 360. - touch]), (30., 2., [touch, end])] {
            let picks = [[15., 0.], polar([0., 0.], 10., pick)];
            let kept = [on_line, kept.map(|angle| [angle, 0.])];
            assert_fillet([&drawn, &round], 2., Some(picks), [x, up], kept);
        }
    }
}

/// The picks mean the nearest corner that keeps both of them. Without room there, another corner is
/// not what was picked.
#[test]
fn a_farther_corner_does_not_replace_the_picked_one() {
    let too_big = "exceeds available";
    // The first ARC would have to grow at its far end.
    let (a, b) = (arc([4., 10.], 10., 60., 330.), arc([1., -6.], 2., 165., 495.));
    assert_no_fillet([&a, &b], 5., Some([[-1.9, 1.92], [-1., -5.88]]), too_big);
    // The picks are at the right end of the LINE, 1 past the circle, or at the upper end of the ARC.
    // There the fillet needs more of it. The corner at the left has room for the same picks.
    let arch = arc([0., 0.], 10., 0., 180.);
    let up = polar([0., 0.], 10., 5.);
    assert_no_fillet([&line([-30., 0.], [11., 0.]), &arch], 2., Some([[10.9, 0.], up]), too_big);
    let below = arc([0., 0.], 10., -190., 10.);
    assert_no_fillet([&line([-20., 0.], [20., 0.]), &below], 2., Some([[5., 0.], up]), too_big);
    // The corner to the left of the right crossing is nearer and has no room, but the LINE is picked
    // to the right of it.
    let x = 140_f64.sqrt();
    let touch = (2. / x).atan().to_degrees();
    let kept = [[[x, 0.], [30., 0.]], [[touch, 0.], [180., 0.]]];
    let picks = Some([[10.1, 0.], polar([0., 0.], 10., 14.5)]);
    assert_fillet([&line([8., 0.], [30., 0.]), &arch], 2., picks, [x, 2.], kept);
}

/// The ARC ends a little before the LINE. The corner on the other side of the circle has room too, but
/// only for a LINE that grows through the picked corner.
#[test]
fn a_gap_next_to_the_corner_is_closed() {
    let drawn = line([10., 0.], [25., 0.]);
    for (r, start) in [(0.5_f64, 5.), (2., 10.)] {
        let x = (100. + 20. * r).sqrt();
        let touch = (r / x).atan().to_degrees();
        let picks = Some([[13., 0.], polar([0., 0.], 10., 15.)]);
        let kept = [[[x, 0.], [25., 0.]], [[touch, 0.], [200., 0.]]];
        assert_fillet([&drawn, &arc([0., 0.], 10., start, 200.)], r, picks, [x, r], kept);
    }
}

#[test]
fn the_direction_of_the_line_does_not_matter() {
    let (p, q, c) = ([13.2, 0.5], [13.5, 8.5], [0.3, 3.4]);
    let d = distance(p, q);
    let u = [(q[0] - p[0]) / d, (q[1] - p[1]) / d];
    let n = [-u[1], u[0]];
    // The fillet goes around the circle: its center is 4.2 from the center of the ARC and 10 from
    // the LINE.
    let aside = (p[0] - c[0]) * n[0] + (p[1] - c[1]) * n[1] + 10.;
    let ahead = (4.2_f64.powi(2) - aside * aside).sqrt();
    let center = [c[0] + n[0] * aside + u[0] * ahead, c[1] + n[1] * aside + u[1] * ahead];
    let touch = [center[0] - 10. * n[0], center[1] - 10. * n[1]];
    let angle = (c[1] - center[1]).atan2(c[0] - center[0]).to_degrees() + 360.;
    let round = arc(c, 5.8, 144., 164.);
    let picks = Some([[13.4, 7.2], [-4.5, 6.8]]);
    let on_arc = [[144., 0.], [angle, 0.]];
    assert_fillet([&line(p, q), &round], 10., picks, center, [[touch, q], on_arc]);
    assert_fillet([&line(q, p), &round], 10., picks, center, [[q, touch], on_arc]);
}

/// A LINE by its ends, or an ARC by center, radius and angles.
#[derive(Clone, Copy)]
enum Item {
    Line(P, P),
    Arc(P, f64, [f64; 2]),
}

#[derive(Clone, Copy, Debug)]
enum Variant {
    Drawn,
    Swapped,
    Reversed,
    Turned(i32),
    Mirrored,
    Shifted(f64),
}

impl Variant {
    fn point(self, [x, y]: P) -> P {
        match self {
            Self::Turned(n) => (0..n).fold([x, y], |[x, y], _| [-y, x]),
            Self::Mirrored => [-x, y],
            _ => [x, y],
        }
    }

    fn item(self, item: Item) -> Value {
        match (item, self) {
            (Item::Line(a, b), Self::Reversed) => json!({"from": b, "to": a}),
            (Item::Line(a, b), _) => json!({"from": self.point(a), "to": self.point(b)}),
            (Item::Arc(c, r, [a, b]), _) => {
                let [a, b] = match self {
                    Self::Turned(n) => [a, b].map(|t| t + 90. * f64::from(n)),
                    Self::Mirrored => [180. - b, 180. - a],
                    Self::Shifted(by) => [a + by, b + by],
                    _ => [a, b],
                };
                json!({"center": self.point(c), "radius": r, "angles": [a, b]})
            }
        }
    }
}

/// The set has all common positions of the ends: in the sharp corner, before it and past it.
fn pairs_with_picks() -> Vec<([Item; 2], f64, [P; 2])> {
    let (o, r) = ([0., 0.], 10.);
    // The line y = 6 and the second circle meet the first one in (8,6), at this angle.
    let v = 0.75_f64.atan().to_degrees();
    let others = [
        Item::Line([0., 0.], [20., 0.]),
        Item::Line([10., 0.], [-20., 0.]),
        Item::Line([-20., 6.], [8., 6.]),
        Item::Line([-5., 6.], [20., 6.]),
        Item::Arc([16., 0.], 10., [180. - v, 480.]),
        Item::Arc([16., 0.], 10., [-60., 180. - v]),
        Item::Arc([16., 0.], 10., [190., 500.]),
    ];
    let arcs = [[0., 355.], [5., 360.], [0., 90.], [-90., 0.], [10., 200.], [180., 360.], [v, 200.], [-150., v], [180. - v, 300.]];
    let mut out = vec![];
    for other in others {
        for [a, b] in arcs {
            // One diagonal of the four pick places, in turns.
            let k = out.len() / 2;
            let places = if k % 2 == 0 { [(0.1, 0.1), (0.9, 0.9)] } else { [(0.1, 0.9), (0.9, 0.1)] };
            for (s, t) in places {
                let on_other = match other {
                    Item::Line(p, q) => [p[0] + (q[0] - p[0]) * s, p[1] + (q[1] - p[1]) * s],
                    Item::Arc(c, r, [a, b]) => polar(c, r, a + (b - a) * s),
                };
                let radius = [2., 0., 5.][k % 3];
                out.push(([other, Item::Arc(o, r, [a, b])], radius, [on_other, polar(o, r, a + (b - a) * t)]));
            }
        }
    }
    out
}

/// The same picture gives the same corner or the same refusal, however it is drawn.
#[test]
fn the_way_a_pair_is_drawn_does_not_matter() {
    use Variant::*;
    let pairs = pairs_with_picks();
    let variants = [Drawn, Swapped, Reversed, Turned(1), Mirrored, Shifted(-360.)];
    let mut specs = vec![];
    for (items, radius, picks) in &pairs {
        for v in variants {
            let (mut items, mut picks) = (items.map(|i| v.item(i)), picks.map(|p| v.point(p)));
            if matches!(v, Swapped) {
                items.reverse();
                picks.reverse();
            }
            specs.push(json!({"items": items, "radius": radius, "picks": picks}));
        }
    }
    let script = format!("const specs = {};{}", json!(specs), r#"
return specs.map((s, i) => {
  const d = new cad.Drawing({ units: "mm" });
  s.items.forEach((e, k) => e.from ? d.line(e.from, e.to, { id: "s" + k })
    : d.arc(e.center[0], e.center[1], e.radius, e.angles[0], e.angles[1], { id: "s" + k }));
  try {
    d.fillet("s0", "s1", s.radius, { picks: s.picks });
    d.save(i + ".dxf");
    return "ok";
  } catch (e) {
    return String(e.message);
  } finally {
    d.close();
  }
});"#);
    let dir = hermetic_tempdir();
    std::fs::write(dir.path().join("pairs.js"), script).unwrap();
    let result = run(&["eval", "--workspace", path_str(dir.path()), "--file", path_str(&dir.path().join("pairs.js")),
        "--max-instructions", "500000000"]);
    let answers = result["result"].as_array().unwrap_or_else(|| panic!("{result}"));
    let mut done = 0;
    for (k, answers) in answers.chunks(variants.len()).enumerate() {
        // The ends of both sources and the center of the fillet.
        let points = |v: usize| -> [Vec<P>; 3] {
            let doc = read(&dir.path().join(format!("{}.dxf", k * variants.len() + v)));
            let mut all: Vec<_> = doc.entities().map(|e| ends(e).map(|(p, _)| p).to_vec()).collect();
            all.push(vec![]);
            if let Some(EntityType::Arc(fillet)) = doc.entities().nth(2) {
                all[2] = vec![[fillet.center.x, fillet.center.y]];
            }
            if matches!(variants[v], Swapped) {
                all.swap(0, 1);
            }
            [0, 1, 2].map(|i| all[i].clone())
        };
        let drawn = (answers[0] == "ok").then(|| points(0));
        done += usize::from(drawn.is_some());
        for (v, answer) in answers.iter().enumerate() {
            let what = format!("pair {k}, {:?}: {}", variants[v], specs[k * variants.len()]);
            assert_eq!(answer, &answers[0], "{what}");
            let Some(drawn) = &drawn else { continue };
            for (found, expected) in points(v).iter().zip(drawn) {
                assert_eq!(found.len(), expected.len(), "{what}");
                for p in expected {
                    let p = variants[v].point(*p);
                    assert!(found.iter().any(|q| distance(p, *q) < 1e-7), "{what}: {found:?} {expected:?}");
                }
            }
        }
    }
    assert!((30..pairs.len() - 30).contains(&done), "{done} of {}", pairs.len());
}

#[test]
fn what_has_no_solution_is_refused() {
    let base = arc([0., 0.], 10., 0., 90.);
    let cases = [
        // Too far apart for this radius.
        (line([0., 40.], [10., 40.]), base.clone(), 2., Value::Null, "touches both"),
        (arc([40., 0.], 10., 90., 180.), base.clone(), 2., Value::Null, "touches both"),
        // A small circle inside a big one, and a radius too big for the space between.
        (arc([0.5, 0.], 2., 0., 90.), base.clone(), 9., Value::Null, "touches both"),
        // The ARC ends before its tangent point at 14.5 degrees. It must not go all the way round.
        (line([0., 0.], [10., 0.]), arc([0., 0.], 10., 0., 10.), 2., json!([[5, 0], [9.95, 0.9]]), "exceeds available"),
        (line([0., 0.], [10., 0.]), arc([0., 0.], 10., 5., 10.), 2., json!([[5, 0], [9.9, 1.4]]), "exceeds available"),
        // The LINE ends before its tangent point at x = 4.47. The corner on the left is not meant.
        (line([5., 0.], [10., 0.]), arc([0., 0.], 10., 0., 180.), 4., json!([[9.9, 0], [9.9, 1.4]]), "exceeds available"),
        // A pick past the end of a source means its end, and here that is the sharp corner.
        (line([-9., 0.], [10., 0.]), base.clone(), 2., json!([[11, 0], [7, 7]]), "ambiguous corner pick"),
        (line([-9., 0.], [10., 0.]), arc([0., 0.], 10., 0., 170.), 2., json!([[5, 0], [10.1, -0.1]]), "ambiguous corner pick"),
        // The tangent point is past the end of the LINE.
        (line([0., 0.], [10., 0.]), base.clone(), 300., json!([[5, 0], [7, 7]]), "exceeds available line"),
        (arc([0., 0.], 6., 0., 90.), base.clone(), 2., Value::Null, "concentric"),
        (arc([0., 0.], 6., 0., 90.), base.clone(), 1., Value::Null, "concentric"),
        (arc([0., 0.], 10., 180., 270.), base.clone(), 1., Value::Null, "concentric"),
        // The LINE ends where the ARC starts, in the same direction.
        (line([10., -30.], [10., 0.]), base.clone(), 2., json!([[10, -20], [7, 7]]), "already tangent"),
        (line([10., -30.], [10., 0.]), base.clone(), 2., Value::Null, "already tangent"),
        (arc([20., 0.], 10., 180., 270.), base.clone(), 2., json!([[13, -7], [7, 7]]), "already tangent"),
        // The only corner keeps the LINE on the right and the ARC after it, so one pick is on a part to cut.
        (line([0., -20.], [100., -20.]), arc([0., 0.], 10., 200., 350.), 6., json!([[3, -20], [7.7, -6.4]]), "corner pick"),
        (line([0., -20.], [100., -20.]), arc([0., 0.], 10., 200., 350.), 6., json!([[50, -20], [-3.4, -9.4]]), "corner pick"),
        (line([0., 0.], [10., 0.]), base.clone(), -2., json!([[5, 0], [7, 7]]), "radius"),
        (line([0., 0.], [10., 0.]), base, 1e-18, json!([[5, 0], [7, 7]]), "precision"),
    ];
    for (a, b, radius, picks, reason) in cases {
        for order in [[0, 1], [1, 0]] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), "dxf", json!([a, b]));
            let mut op = json!({"op": "fillet", "radius": radius, "handles": order.map(|i: usize| &ids[i])});
            if !picks.is_null() {
                op["picks"] = json!(order.map(|i: usize| &picks[i]));
            }
            assert_refused(&src, op, reason);
        }
    }
    let dir = hermetic_tempdir();
    let (src, ids) = create(dir.path(), "dxf", json!([arc([0., 0.], 10., 0., 90.)]));
    let twice = json!({"op": "fillet", "radius": 1, "handles": [ids[0], ids[0]]});
    assert_refused(&src, twice, "two different objects");
}

/// The other side of a tangent contact is a cusp, and a small arc does fit there.
#[test]
fn a_cusp_of_tangent_sources_can_be_filled() {
    let dir = hermetic_tempdir();
    let (src, ids) = create(dir.path(), "dwg", json!([line([-30., -10.], [30., -10.]), arc([0., 0.], 10., 180., 360.)]));
    let op = |arc_pick: P| json!({"op": "fillet", "radius": 1, "handles": ids, "picks": [[-12, -10], arc_pick]});
    let (out, result) = try_edit(&src, &json!([op([-8., -6.])]));
    assert_eq!(result["ok"], true, "{result}");
    let doc = read(&out);
    let fillet = arc_of(&doc, result["changes"][0]["new_handle_hex"].as_str().unwrap());
    assert!(distance([fillet.center.x, fillet.center.y], [-40_f64.sqrt(), -9.]) < 1e-9, "{fillet:?}");
    for h in &ids {
        assert_smooth(entity(&doc, h), &EntityType::Arc(fillet.clone()), 1e-9, "cusp");
    }
    assert_refused(&src, op([8., -6.]), "already tangent");
}

#[test]
fn radius_zero_cuts_or_extends_to_the_intersection() {
    for order in [[0, 1], [1, 0]] {
        let dir = hermetic_tempdir();
        let (src, ids) = create(dir.path(), "dxf", json!([line([0., 0.], [7., 0.]), arc([0., 0.], 10., -30., 90.)]));
        let op = |radius: f64, picks: Option<[P; 2]>| {
            let mut op = json!({"op": "fillet", "id": "c", "radius": radius, "handles": order.map(|i: usize| &ids[i])});
            if let Some(picks) = picks {
                op["picks"] = json!(order.map(|i: usize| picks[i]));
            }
            op
        };
        let (out, result) = try_edit(&src, &json!([op(0., Some([[5., 0.], [7., 7.]]))]));
        assert_eq!(result["ok"], true, "{result}");
        let doc = read(&out);
        assert!(result["changes"][0].get("new_handle_hex").is_none());
        assert_eq!(result["changes"][0]["result_handles"], json!(order.map(|i: usize| &ids[i])));
        assert_eq!(result["impact"]["added"], json!([]));
        assert!(distance(ends(entity(&doc, &ids[0]))[1].0, [10., 0.]) < 1e-9);
        let kept = arc_of(&doc, &ids[1]);
        assert!(kept.start_angle.sin().abs() < 1e-9 && (kept.end_angle - 0.5 * PI).abs() < 1e-9, "{kept:?}");
        assert_refused(&src, op(0., None), "AMBIGUOUS_CORNER");
    }
    // The circle touches the LINE in one point only, and both ends of the ARC reach it.
    let dir = hermetic_tempdir();
    let (src, ids) = create(dir.path(), "dxf", json!([line([-20., -10.], [20., -10.]), arc([0., 0.], 10., 20., 90.)]));
    let op = json!({"op": "fillet", "radius": 0, "handles": ids, "picks": [[5, -10], [7, 7]]});
    assert_refused(&src, op, "AMBIGUOUS_CORNER");
    let (src, ids) = create(dir.path(), "dwg", json!([line([0., 40.], [12., 40.]), arc([0., 0.], 10., 20., 90.)]));
    assert_refused(&src, json!({"op": "fillet", "radius": 0, "handles": ids}), "do not meet");
}

#[test]
fn an_arc_grows_along_its_own_circle_only() {
    // The tangent point is 14.5 degrees above the LINE. The ARC starts at 40 degrees.
    let dir = hermetic_tempdir();
    let (src, ids) = create(dir.path(), "dwg", json!([line([0., 0.], [5., 0.]), arc([0., 0.], 10., 40., 90.)]));
    let op = json!({"op": "fillet", "radius": 2, "handles": ids, "picks": [[4, 0], [7, 7]]});
    let (out, result) = try_edit(&src, &json!([op]));
    assert_eq!(result["ok"], true, "{result}");
    let doc = read(&out);
    let grown = arc_of(&doc, &ids[1]);
    assert!((grown.start_angle - 0.25_f64.asin()).abs() < 1e-9 && (grown.end_angle - 0.5 * PI).abs() < 1e-9);
    assert_eq!((grown.center.x, grown.center.y, grown.radius), (0., 0., 10.));
    assert!(distance(ends(entity(&doc, &ids[0]))[1].0, [60_f64.sqrt(), 0.]) < 1e-9);
}

#[test]
fn the_new_arc_follows_the_rules_of_two_lines() {
    let dir = hermetic_tempdir();
    let mut items = [line([0., 0.], [10., 0.]), arc([0., 0.], 10., 0., 90.)];
    (items[0]["layer"], items[1]["layer"]) = (json!("WALL"), json!("EDGE"));
    (items[0]["color"], items[1]["color"]) = (json!(3), json!(4));
    let (src, ids) = create(dir.path(), "dwg", json!(items));
    let mut op = json!({"op": "fillet", "radius": 2, "handles": ids, "picks": [[5, 0], [7, 7]]});
    assert_refused(&src, op.clone(), "same layer");
    op["layer"] = json!("NONE");
    assert_refused(&src, op.clone(), "unknown layer NONE");
    op["layer"] = json!("0");
    let (out, result) = try_edit(&src, &json!([op]));
    assert_eq!(result["ok"], true, "{result}");
    let doc = read(&out);
    let new = entity(&doc, result["changes"][0]["new_handle_hex"].as_str().unwrap()).common();
    assert_eq!((new.layer.as_str(), new.color), ("0", entity(&doc, &ids[0]).common().color));
    assert_eq!(entity(&doc, &ids[0]).common().layer, "WALL");
    assert_eq!(entity(&doc, &ids[1]).common().layer, "EDGE");
    // Extruded sources, and one on a locked layer.
    for ids_changed in [0, 1] {
        let mut doc = read(&src);
        let h = Handle::new(u64::from_str_radix(&ids[ids_changed], 16).unwrap());
        let e = doc.get_entity_mut(h).unwrap();
        e.common_mut().raw_record = None;
        match e {
            EntityType::Line(l) => l.thickness = 2.,
            EntityType::Arc(a) => a.thickness = 2.,
            other => panic!("{other:?}"),
        }
        let changed = dir.path().join("thick.dwg");
        write(&changed, &doc);
        assert_refused(&changed, op.clone(), "unextruded");
    }
    let mut doc = read(&src);
    doc.layers.get_mut("EDGE").unwrap().lock();
    write(&src, &doc);
    assert_refused(&src, op, "locked");
}

#[test]
fn other_kinds_of_objects_are_named_in_the_refusal() {
    let dir = hermetic_tempdir();
    let (src, ids) = create(dir.path(), "dxf", json!([
        line([0., 0.], [10., 0.]),
        arc([0., 0.], 10., 0., 90.),
        {"type": "circle", "center": [0, 0], "radius": 10},
        {"type": "ellipse", "center": [0, 0], "major_axis": [10, 0], "ratio": 0.5},
        {"type": "spline", "control_points": [[0, 0], [5, 5], [10, 0], [15, 5]], "degree": 3},
        {"type": "polyline", "points": [[0, 0], [0, 10], [10, 10]]},
        {"type": "polyline", "points": [[0, 20], [0, 30], [10, 30]]},
        {"type": "text", "at": [0, 0], "value": "A", "height": 2}
    ]));
    let fillet = |a: usize, b: usize| json!({"op": "fillet", "radius": 1, "handles": [ids[a], ids[b]]});
    for (other, name) in [(2, "CIRCLE"), (3, "ELLIPSE"), (4, "SPLINE"), (7, "TEXT")] {
        for first in [0, 1, 5] {
            for op in [fillet(first, other), fillet(other, first)] {
                assert_refused(&src, op, name);
            }
        }
    }
    for op in [fillet(1, 5), fillet(5, 1)] {
        assert_refused(&src, op, "ARC with an LWPOLYLINE");
    }
    assert_refused(&src, fillet(5, 6), "two LWPOLYLINE");
    assert_refused(&src, fillet(5, 5), "one LWPOLYLINE handle");
    for (a, b) in [(0, 1), (1, 0), (1, 1)] {
        let op = json!({"op": "chamfer", "distance": 1, "handles": [ids[a], ids[b]]});
        assert_refused(&src, op, "chamfer");
    }
    assert_refused(&src, json!({"op": "fillet", "radius": 1, "handles": [ids[1]], "all": true}), "LWPOLYLINE");
    assert_refused(&src, json!({"op": "fillet", "radius": 1, "handles": ids[..3]}), "expects");
}

#[test]
fn a_script_draws_and_edits_the_same_arcs() {
    let dir = hermetic_tempdir();
    let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.line([0, 0], [10, 0], { id: "l" });
d.arc(0, 0, 10, 0, 90, { id: "a" });
d.fillet("a", "l", 2, { id: "f", picks: [[7, 7], [5, 0]] });
d.offset("f", 0.5, "inside", { id: "inner" });
d.save("new.dxf");
d.save("new.dwg");
const rows = cad.open("new.dwg").rawEntities();
const first = rows.find((e) => e.type === "ARC").handle;
const tx = cad.open("new.dwg").beginEdit();
tx.arc(20, 0, 14, 90, 180, { id: "b" });
tx.fillet(first, "b", 1, { picks: [[7, 7], [7.5, 6]] });
tx.commit("edited.dwg");
return rows.length;
"#;
    let result = run(&["eval", "--workspace", path_str(dir.path()), "--code", script]);
    assert_eq!(result["result"], 4, "{result}");
    for name in ["new.dxf", "new.dwg"] {
        let mut radii: Vec<f64> = read(&dir.path().join(name)).entities().filter_map(|e| match e {
            EntityType::Arc(a) => Some(a.radius),
            _ => None,
        }).collect();
        radii.sort_by(f64::total_cmp);
        assert_eq!(radii, [1.5, 2., 10.], "{name}");
    }
    let doc = read(&dir.path().join("edited.dwg"));
    let of = |r: f64| doc.entities().find(|e| matches!(e, EntityType::Arc(a) if a.radius == r)).unwrap();
    for r in [10., 14.] {
        assert_smooth(of(r), of(1.), 1e-9, &format!("{r}"));
    }
    // The picture has the box of the drawing: no part of a source is left behind the corner.
    let png = dir.path().join("out.png");
    let drawn = run(&["render", path_str(&dir.path().join("edited.dwg")), "-o", path_str(&png)]);
    assert!(png.exists(), "{drawn}");
}

#[test]
fn wave2e_line_arc_non_tangent_stays_refused_under_translation() {
    for dx in [0.0_f64, 1e7] {
        let dir = hermetic_tempdir();
        let (src, ids) = create(
            dir.path(),
            "dxf",
            json!([
                {"type": "line", "from": [-20.0 + dx, 0.0], "to": [20.0 + dx, 0.0]},
                {"type": "arc", "center": [dx, 9.0000001], "radius": 5.0, "start_deg": 200.0, "end_deg": 340.0}
            ]),
        );
        for (handles, picks) in [
            (vec![ids[0].clone(), ids[1].clone()], json!([[-10.0 + dx, 0.0], [-4.0 + dx, 6.0]])),
            (vec![ids[1].clone(), ids[0].clone()], json!([[4.0 + dx, 6.0], [10.0 + dx, 0.0]])),
        ] {
            let op = json!({"op": "fillet", "radius": 2.0, "handles": handles, "picks": picks});
            let (_, result) = try_edit(&src, &json!([op]));
            assert_eq!(result["ok"], false, "dx={dx}: {result}");
            assert!(
                result["message"].as_str().unwrap_or("").contains("no arc of this radius touches both objects"),
                "dx={dx}: {result}"
            );
        }
    }
}
