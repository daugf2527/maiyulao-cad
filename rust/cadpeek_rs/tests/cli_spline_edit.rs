//! `set` on an existing spline: SPLINEDIT (#818).
#![cfg(feature = "cli")]

#[path = "support/shape_edit.rs"]
mod shape_edit;

use acadrust::entities::Spline;
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle, Vector3};
use serde_json::{json, Value};
use shape_edit::*;

fn degraded(report: &Value) -> String {
    report["degraded_reasons"].to_string()
}

#[track_caller]
fn spline(doc: &CadDocument, h: Handle) -> Spline {
    match doc.get_entity(h) {
        Some(EntityType::Spline(s)) => (**s).clone(),
        other => panic!("expected SPLINE, got {other:?}"),
    }
}

/// A fit spline with end tangents and uniform knots, as only a DWG keeps it.
#[test]
fn a_fit_spline_with_tangents_keeps_them_and_reverses_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut sp = fit_spline();
    sp.begin_tangent = Vector3::UNIT_X;
    sp.end_tangent = Vector3::UNIT_Y;
    let (doc, h) = one(EntityType::Spline(Box::new(sp)));
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    let (out, _) = edit(&src, "reversed", json!([set(h, json!({"reverse": true}))]));
    let s = spline(&read(&out), h);
    assert_eq!(s.begin_tangent, Vector3::UNIT_Y * -1.0);
    assert_eq!(s.end_tangent, Vector3::UNIT_X * -1.0);
    let mut line = drawn(&s);
    line.reverse();
    let original = drawn(&spline(&read(&src), h));
    assert!((line[1] - original[1]).length() < 1e-6);
    let (out, _) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
    let s = spline(&read(&out), h);
    assert_eq!(
        (s.begin_tangent, s.end_tangent),
        (Vector3::ZERO, Vector3::ZERO)
    );
}

/// The closed spline a DWG stores as periodic: one knot more than control points.
#[test]
fn a_periodic_spline_opens_and_reverses() {
    let dir = tempfile::tempdir().unwrap();
    let mut sp = control_spline();
    sp.flags.closed = true;
    sp.flags.periodic = true;
    sp.knots = (0..=CVS.len()).map(|i| i as f64).collect();
    let (doc, h) = one(EntityType::Spline(Box::new(sp)));
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    let original = spline(&read(&src), h);
    assert_eq!(original.knots.len(), CVS.len() + 1);
    let (out, _) = edit(&src, "reversed", json!([set(h, json!({"reverse": true}))]));
    let s = spline(&read(&out), h);
    let (mut back, forward) = (drawn(&s), drawn(&original));
    back.reverse();
    assert_eq!(back.len(), forward.len());
    for (p, q) in back.iter().zip(&forward) {
        assert!((*p - *q).length() < 1e-6, "{p:?} != {q:?}");
    }
    let (out, _) = edit(&src, "open", json!([set(h, json!({"closed": false}))]));
    let s = spline(&read(&out), h);
    assert!(!s.flags.closed && !s.flags.periodic);
    assert_eq!(xy(&s.control_points), CVS);
}

/// Scales and offsets at the ends of what drawings hold: a curve at the size of units, the same
/// curve 1e8 units from the origin (map coordinates) and a curve a million times smaller.
const EXTREMES: [(f64, f64); 3] = [(1., 0.), (1., 1e8), (1e-6, 0.)];

fn curve(points: &[[f64; 2]]) -> Vec<Vector3> {
    points
        .iter()
        .map(|&[x, y]| Vector3::new(x, y, 0.))
        .collect()
}

const CVS: [[f64; 2]; 6] = [
    [0., 0.],
    [20., 60.],
    [60., 80.],
    [100., 20.],
    [140., 90.],
    [180., 0.],
];

fn control_spline() -> Spline {
    Spline::from_control_points(3, curve(&CVS))
}

const FIT: [[f64; 2]; 4] = [[0., 0.], [50., 80.], [120., 10.], [200., 60.]];

/// A fit spline as a drawing stores it: DXF has fit and control points, DWG only fit points.
fn fit_spline() -> Spline {
    Spline::from_fit_points(curve(&FIT))
}

/// Points along the curve, as the kernel draws it.
fn drawn(sp: &Spline) -> Vec<Vector3> {
    cad_kernel::curves::eval_spline_3d(sp)
}

#[track_caller]
fn passes_through(sp: &Spline, points: &[[f64; 2]]) {
    let line = drawn(sp);
    for &[x, y] in points {
        let gap = line
            .windows(2)
            .map(|w| {
                let (a, b) = (w[0], w[1]);
                let (dx, dy) = (b.x - a.x, b.y - a.y);
                let t = ((x - a.x) * dx + (y - a.y) * dy) / (dx * dx + dy * dy).max(1e-300);
                let t = t.clamp(0., 1.);
                (a.x + t * dx - x).hypot(a.y + t * dy - y)
            })
            .fold(f64::INFINITY, f64::min);
        assert!(gap < 0.05, "({x},{y}) is {gap} off the curve");
    }
}

fn same_curve(a: &Spline, b: &Spline) {
    let (a, b) = (drawn(a), drawn(b));
    assert_eq!(a.len(), b.len());
    for (p, q) in a.iter().zip(&b) {
        assert!((*p - *q).length() < 1e-6, "{p:?} != {q:?}");
    }
}

fn xy(points: &[Vector3]) -> Vec<[f64; 2]> {
    points.iter().map(|p| [p.x, p.y]).collect()
}

#[test]
fn fit_points_move_insert_remove_and_close() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(fit_spline())));
        let src = save(dir.path(), doc, format);
        let had_controls = !spline(&read(&src), h).control_points.is_empty();
        assert_eq!(had_controls, format.0 == "dxf");

        let (out, _) = edit(
            &src,
            "points",
            json!([set(
                h,
                json!({"fit_point_edits": [
                {"index": 1, "move": [50, 100]},
                {"index": 2, "remove": true},
                {"index": 3, "insert": [150, -20]}], "fit_tolerance": 0.5})
            )]),
        );
        let s = spline(&read(&out), h);
        let want = [[0., 0.], [50., 100.], [150., -20.], [200., 60.]];
        assert_eq!(xy(&s.fit_points), want);
        assert_eq!(s.fit_tolerance, 0.5);
        assert_eq!(!s.control_points.is_empty(), had_controls);
        passes_through(&s, &want);
        if had_controls {
            // As AutoCAD stores it: two more control points than fit points, simple knots.
            assert_eq!(s.control_points.len(), 6);
            assert_eq!(s.knots.len(), 10);
            let mut fit_only = s.clone();
            fit_only.control_points.clear();
            fit_only.knots.clear();
            same_curve(&s, &fit_only);
        }

        let (closed, _) = edit(&out, "closed", json!([set(h, json!({"closed": true}))]));
        let s = spline(&read(&closed), h);
        assert!(s.flags.closed);
        if had_controls {
            let mut fit_only = s.clone();
            fit_only.control_points.clear();
            fit_only.knots.clear();
            // Sampled differently when closed; every sample of one lies on the other.
            passes_through(&s, &xy(&drawn(&fit_only)));
        }
        assert_eq!(s.fit_points.len(), 5);
        assert_eq!(s.fit_points.first(), s.fit_points.last());
        passes_through(&s, &want);
        // Numbers do not count the repeated point; point 0 takes its repeat along.
        let (moved, _) = edit(
            &closed,
            "moved",
            json!([set(
                h,
                json!({"fit_point_edits": [{"index": 0, "move": [-10, -10]}]})
            )]),
        );
        let s = spline(&read(&moved), h);
        assert_eq!(xy(&s.fit_points)[0], [-10., -10.]);
        assert_eq!(xy(&s.fit_points)[4], [-10., -10.]);
        refused(
            &closed,
            json!([set(
                h,
                json!({"fit_point_edits": [{"index": 4, "remove": true}]})
            )]),
            "no point number 4",
        );
        let (open, _) = edit(&closed, "open", json!([set(h, json!({"closed": false}))]));
        let s = spline(&read(&open), h);
        assert!(!s.flags.closed);
        assert_eq!(xy(&s.fit_points), want);
        let (back, _) = edit(&out, "reversed", json!([set(h, json!({"reverse": true}))]));
        let mut reversed = want;
        reversed.reverse();
        assert_eq!(xy(&spline(&read(&back), h).fit_points), reversed);
    }
}

#[test]
fn control_points_drop_the_fit_data() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(fit_spline())));
        let src = save(dir.path(), doc, format);
        let (out, report) = edit(
            &src,
            "cv",
            json!([set(
                h,
                json!({"control_point_edits": [{"index": 2, "move": [40, 140]}]})
            )]),
        );
        assert_eq!(report["changes"][0]["fit_data_dropped"], true);
        let s = spline(&read(&out), h);
        assert!(s.fit_points.is_empty());
        assert_eq!(s.control_points.len(), 6);
        assert_eq!(xy(&s.control_points)[2], [40., 140.]);
        assert_eq!(s.knots.len(), 10);
        assert!(s.knots.windows(2).all(|k| k[0] <= k[1]));
        refused(
            &out,
            json!([set(
                h,
                json!({"fit_point_edits": [{"index": 0, "move": [1, 1]}]})
            )]),
            "no fit data",
        );
    }
}

#[test]
fn control_points_and_weights_move_and_direction_reverses() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(control_spline())));
        let src = save(dir.path(), doc, format);
        let (out, _) = edit(
            &src,
            "cv",
            json!([set(
                h,
                json!({"control_point_edits": [
                {"index": 1, "move": [20, 90]}, {"index": 3, "weight": 4}]})
            )]),
        );
        let s = spline(&read(&out), h);
        assert_eq!(xy(&s.control_points)[1], [20., 90.]);
        assert_eq!(s.weights, [1., 1., 1., 4., 1., 1.]);
        assert!(s.flags.rational);
        let (back, _) = edit(&out, "reversed", json!([set(h, json!({"reverse": true}))]));
        let r = spline(&read(&back), h);
        assert_eq!(r.weights, [1., 1., 4., 1., 1., 1.]);
        assert_eq!(r.control_points[0], s.control_points[5]);
        let mut line = drawn(&r);
        line.reverse();
        assert!((line[0] - drawn(&s)[0]).length() < 1e-9);
        // All weights back to 1 is a non-rational spline again.
        let (plain, _) = edit(
            &out,
            "plain",
            json!([set(
                h,
                json!({"control_point_edits": [{"index": 3, "weight": 1}]})
            )]),
        );
        let s = spline(&read(&plain), h);
        assert!(!s.flags.rational && s.weights.is_empty());
    }
}

#[test]
fn a_control_spline_closes_smoothly_and_opens_to_the_same_points() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(control_spline())));
        let src = save(dir.path(), doc, format);
        let (closed, _) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
        let s = spline(&read(&closed), h);
        assert!(s.flags.closed);
        let line = drawn(&s);
        assert!((line[0] - line[line.len() - 1]).length() < 1e-9);
        assert_eq!(s.control_points.len(), CVS.len() + 3);
        let (open, _) = edit(&closed, "open", json!([set(h, json!({"closed": false}))]));
        let s = spline(&read(&open), h);
        assert!(!s.flags.closed);
        for (p, q) in xy(&s.control_points).iter().zip(CVS) {
            assert!(
                (p[0] - q[0]).abs() < 1e-9 && (p[1] - q[1]).abs() < 1e-9,
                "{p:?}"
            );
        }
        same_curve(&s, &spline(&read(&src), h));
        // Moving an end of the closed spline moves both, so it stays closed.
        let (moved, _) = edit(
            &closed,
            "moved",
            json!([set(
                h,
                json!({"control_point_edits": [{"index": 0, "move": [5, 5]}]})
            )]),
        );
        let s = spline(&read(&moved), h);
        assert_eq!(s.control_points.first(), s.control_points.last());
    }
}

/// A fit spline whose stored curve is not the one that its fit points give: other controls,
/// uneven knots and a weight.
fn foreign_fit_spline(degree: i32) -> Spline {
    let mut sp = Spline::from_control_points(degree, curve(&CVS));
    let p = usize::try_from(degree).unwrap();
    let inner = CVS.len() - p - 1;
    sp.knots = vec![0.0; p + 1];
    sp.knots.extend((1..=inner).map(|i| (i * i) as f64));
    let end = ((inner + 1) * (inner + 1)) as f64;
    sp.knots.extend(std::iter::repeat_n(end, p + 1));
    sp.weights = vec![1., 2., 1., 1., 3., 1.];
    sp.flags.rational = true;
    sp.fit_points = curve(&FIT);
    sp
}

#[track_caller]
fn same_stored_curve(a: &Spline, b: &Spline) {
    assert_eq!(a.control_points, b.control_points);
    assert_eq!(a.knots, b.knots);
    assert_eq!(a.weights, b.weights);
    assert_eq!(a.degree, b.degree);
}

#[test]
fn reverse_of_a_fit_spline_turns_the_stored_curve_round_exactly() {
    for degree in [2, 3] {
        let dir = tempfile::tempdir().unwrap();
        let mut sp = foreign_fit_spline(degree);
        sp.begin_tangent = Vector3::UNIT_X;
        sp.end_tangent = Vector3::UNIT_Y;
        let (doc, h) = one(EntityType::Spline(Box::new(sp)));
        let src = save(dir.path(), doc, DXF);
        let before = spline(&read(&src), h);
        assert_eq!(before.fit_points.len(), FIT.len());
        let (out, report) = edit(&src, "reversed", json!([set(h, json!({"reverse": true}))]));
        let s = spline(&read(&out), h);
        let turned: Vec<Vector3> = before.control_points.iter().rev().copied().collect();
        assert_eq!(s.control_points, turned);
        let weights: Vec<f64> = before.weights.iter().rev().copied().collect();
        assert_eq!(s.weights, weights);
        let end = before.knots[before.knots.len() - 1];
        let knots: Vec<f64> = before.knots.iter().rev().map(|k| end - k).collect();
        assert_eq!(s.knots, knots);
        assert_eq!(xy(&s.fit_points), [FIT[3], FIT[2], FIT[1], FIT[0]]);
        assert_eq!(s.begin_tangent, Vector3::UNIT_Y * -1.0);
        assert_eq!(s.end_tangent, Vector3::UNIT_X * -1.0);
        assert_eq!(degraded(&report), "[]");
        // Requests that need no new curve leave the stored one as it is.
        for (name, fields) in [
            ("tolerance", json!({"fit_tolerance": 0.5})),
            ("already", json!({"closed": false})),
            (
                "same",
                json!({"fit_point_edits": [{"index": 1, "move": [50, 80]}]}),
            ),
        ] {
            let (out, report) = edit(&src, name, json!([set(h, fields)]));
            same_stored_curve(&spline(&read(&out), h), &before);
            assert_eq!(degraded(&report), "[]", "{name}");
        }
    }
}

#[test]
fn a_refit_that_replaces_another_stored_curve_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, h) = one(EntityType::Spline(Box::new(foreign_fit_spline(3))));
    let src = save(dir.path(), doc, DXF);
    let moved = json!([set(
        h,
        json!({"fit_point_edits": [{"index": 1, "move": [50, 90]}]})
    )]);
    let (out, report) = edit(&src, "moved", moved.clone());
    assert!(
        degraded(&report).contains("spline_refit_replaced_stored_curve"),
        "{report}"
    );
    refused_with(&src, moved, "spline_refit_replaced_stored_curve", true);
    // What this edit wrote is the curve of its fit points, so the next edit loses nothing.
    let again = json!([set(
        h,
        json!({"fit_point_edits": [{"index": 1, "move": [50, 80]}]})
    )]);
    let (_, report) = edit(&out, "again", again);
    assert_eq!(degraded(&report), "[]");
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(fit_spline())));
        let src = save(dir.path(), doc, format);
        let (out, report) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
        assert_eq!(degraded(&report), "[]", "{format:?}");
        let (_, report) = edit(&out, "open", json!([set(h, json!({"closed": false}))]));
        assert_eq!(degraded(&report), "[]", "{format:?}");
    }
}

/// A closed cubic as some programs store it: the first three control points again at the end.
fn wrapped(steps: [f64; 4]) -> Spline {
    wrapped_at(steps, (1., 0.))
}

/// `wrapped` at a scale and an offset from the origin.
fn wrapped_at(steps: [f64; 4], extreme: (f64, f64)) -> Spline {
    let square = [[0., 0.], [100., 0.], [100., 100.], [0., 100.]];
    let mut sp = Spline::from_control_points(3, placed(&square, extreme));
    let first = sp.control_points[..3].to_vec();
    sp.control_points.extend(first);
    let mut knot = -3.0;
    sp.knots = (0..11)
        .map(|i| {
            let here = knot;
            knot += steps[(i + 1) % 4];
            here
        })
        .collect();
    sp.flags.closed = true;
    sp.flags.periodic = true;
    sp
}

#[test]
fn a_wrapped_periodic_spline_opens_for_real_or_is_refused() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(wrapped([1.; 4]))));
        let src = save(dir.path(), doc, format);
        let line = drawn(&spline(&read(&src), h));
        assert!((line[0] - line[line.len() - 1]).length() < 1e-9);
        let (out, _) = edit(&src, "open", json!([set(h, json!({"closed": false}))]));
        let s = spline(&read(&out), h);
        assert!(!s.flags.closed && !s.flags.periodic);
        let line = drawn(&s);
        assert!((line[0] - line[line.len() - 1]).length() > 1.0);
        assert_eq!(s.control_points.len(), 4);
    }
    let dir = tempfile::tempdir().unwrap();
    let (doc, h) = one(EntityType::Spline(Box::new(wrapped([1., 1., 2., 1.]))));
    let src = save(dir.path(), doc, DXF);
    refused(
        &src,
        json!([set(h, json!({"closed": false}))]),
        "still meet",
    );
}

/// Whether the drawn curve ends where it starts.
fn ends_meet(sp: &Spline) -> bool {
    let line = drawn(sp);
    (line[0] - line[line.len() - 1]).length() < 1e-9
}

#[test]
fn a_control_point_that_a_wrapped_spline_stores_twice_moves_with_its_copy() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(wrapped([1.; 4]))));
        let src = save(dir.path(), doc, format);
        let edits = |index: usize| {
            json!([set(
                h,
                json!({"control_point_edits": [{"index": index, "move": [-20, -20], "weight": 2}]})
            )])
        };
        // Seven stored points, four of the curve: 0, 1 and 2 are stored again as 4, 5 and 6.
        let cases = [
            (0, Some(4)),
            (2, Some(6)),
            (4, Some(0)),
            (6, Some(2)),
            (3, None),
        ];
        for (index, copy) in cases {
            let (out, report) = edit(&src, &format!("cv{index}"), edits(index));
            assert_eq!(degraded(&report), "[]", "{format:?} {index}");
            let s = spline(&read(&out), h);
            assert_eq!(s.control_points.len(), 7);
            assert_eq!(xy(&s.control_points)[index], [-20., -20.]);
            assert_eq!(s.weights[index], 2.);
            let mut want = spline(&read(&src), h).control_points;
            want[index] = s.control_points[index];
            if let Some(copy) = copy {
                assert_eq!(s.control_points[copy], s.control_points[index]);
                assert_eq!(s.weights[copy], 2.);
                want[copy] = s.control_points[index];
            }
            // Nothing else moved, and the curve is still closed.
            assert_eq!(s.control_points, want);
            assert!(ends_meet(&s), "{format:?} {index}");
            // Still stored the same way, so it opens to the four points of the curve.
            let opened = json!([set(h, json!({"closed": false}))]);
            let (open, _) = edit(&out, &format!("open{index}"), opened);
            let o = spline(&read(&open), h);
            assert_eq!(o.control_points.len(), 4);
            assert_eq!(xy(&o.control_points)[index % 4], [-20., -20.]);
        }
        // A point and its copy are one point: changing both is changing it twice.
        for (a, b) in [(0, 4), (6, 2), (5, 1)] {
            refused_with(
                &src,
                json!([set(
                    h,
                    json!({"control_point_edits": [
                        {"index": a, "move": [-20, -20]}, {"index": b, "move": [-30, -30]}]})
                )]),
                "is changed twice",
                true,
            );
        }
        refused(
            &src,
            json!([set(
                h,
                json!({"control_point_edits": [{"index": 7, "move": [1, 1]}]})
            )]),
            "numbers run from 0 to 6",
        );
    }
}

#[test]
fn a_wrapped_spline_without_closed_flags_counts_as_closed() {
    let mut sp = wrapped([1.; 4]);
    sp.flags.closed = false;
    sp.flags.periodic = false;
    let (doc, h) = one(EntityType::Spline(Box::new(sp)));
    let dir = tempfile::tempdir().unwrap();
    let src = save(dir.path(), doc, DXF);
    let before = spline(&read(&src), h);
    // Already closed: nothing to do, rather than closing the stored points a second time.
    let (out, report) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
    assert_eq!(degraded(&report), "[]");
    same_stored_curve(&spline(&read(&out), h), &before);
    let (out, _) = edit(
        &src,
        "cv",
        json!([set(
            h,
            json!({"control_point_edits": [{"index": 1, "move": [50, -20]}]})
        )]),
    );
    let s = spline(&read(&out), h);
    assert_eq!(xy(&s.control_points)[1], [50., -20.]);
    assert_eq!(xy(&s.control_points)[5], [50., -20.]);
    let (open, _) = edit(&out, "open", json!([set(h, json!({"closed": false}))]));
    assert_eq!(spline(&read(&open), h).control_points.len(), 4);
}

#[test]
fn closing_a_control_spline_with_uneven_knots_is_refused() {
    let mut periodic = control_spline();
    periodic.flags.closed = true;
    periodic.flags.periodic = true;
    periodic.knots = vec![0., 1., 5., 6., 7., 8., 9.];
    let (doc, h) = one(EntityType::Spline(Box::new(periodic)));
    let dir = tempfile::tempdir().unwrap();
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    refused(
        &src,
        json!([set(h, json!({"closed": false}))]),
        "uneven knots",
    );
    let with = |knots: [f64; 10]| {
        let mut sp = control_spline();
        sp.knots = knots.to_vec();
        one(EntityType::Spline(Box::new(sp)))
    };
    let dir = tempfile::tempdir().unwrap();
    let (doc, h) = with([0., 0., 0., 0., 1., 9., 10., 10., 10., 10.]);
    let src = save(dir.path(), doc, DXF);
    refused(
        &src,
        json!([set(h, json!({"closed": true}))]),
        "uneven knots",
    );
    let dir = tempfile::tempdir().unwrap();
    let (doc, h) = with([5., 5., 5., 5., 7., 9., 11., 11., 11., 11.]);
    let src = save(dir.path(), doc, DXF);
    let (out, _) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
    assert!(spline(&read(&out), h).flags.closed);
}

#[test]
fn an_open_fit_spline_whose_ends_coincide_closes() {
    // A DWG states "closed" by this repeat, so only a DXF can hold the open form.
    for format in FORMATS.into_iter().filter(|f| f.0 == "dxf") {
        let mut sp = fit_spline();
        sp.fit_points.push(sp.fit_points[0]);
        let (doc, h) = one(EntityType::Spline(Box::new(sp)));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, format);
        let (out, report) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
        let s = spline(&read(&out), h);
        assert!(s.flags.closed);
        passes_through(&s, &FIT);
        assert_eq!(
            report["changes"][0]["removed_closing_vertex"], true,
            "{report}"
        );
    }
}

fn placed(points: &[[f64; 2]], extreme: (f64, f64)) -> Vec<Vector3> {
    points
        .iter()
        .map(|&p| {
            let [x, y] = at(p, extreme);
            Vector3::new(x, y, 0.)
        })
        .collect()
}

/// A closed loop of control points whose last point is the first one, up to `seam`.
fn joined_loop(extreme: (f64, f64), seam: impl Fn(f64) -> f64) -> Spline {
    let points = [[10., 0.], [60., 50.], [10., 100.], [-40., 50.], [10., 0.]];
    let mut controls = placed(&points, extreme);
    controls[4].x = seam(controls[4].x);
    let mut sp = Spline::from_control_points(3, controls);
    sp.flags.closed = true;
    sp
}

fn move_control(h: Handle, index: usize, to: [f64; 2]) -> Value {
    json!([set(
        h,
        json!({"control_point_edits": [{"index": index, "move": to}]})
    )])
}

#[test]
fn ends_are_one_point_only_when_equal_and_two_points_open_at_any_size_and_place() {
    for extreme in EXTREMES {
        let to = at([-20., -20.], extreme);
        for format in FORMATS {
            // Equal ends are one point: either number moves both.
            let dir = tempfile::tempdir().unwrap();
            let (doc, h) = one(EntityType::Spline(Box::new(joined_loop(extreme, |x| x))));
            let src = save(dir.path(), doc, format);
            let before = spline(&read(&src), h);
            let case = format!("{format:?} {extreme:?}");
            for (index, copy) in [(0, 4), (4, 0)] {
                let (out, report) = edit(&src, &format!("cv{index}"), move_control(h, index, to));
                assert_eq!(degraded(&report), "[]", "{case} {index}");
                let s = spline(&read(&out), h);
                assert!(s.flags.closed, "{case} {index}");
                assert_eq!(xy(&s.control_points)[index], to, "{case} {index}");
                assert_eq!(
                    s.control_points[copy], s.control_points[index],
                    "{case} {index}"
                );
                assert_eq!(s.control_points[1..4], before.control_points[1..4]);
            }
            refused_with(
                &src,
                json!([set(
                    h,
                    json!({"control_point_edits": [
                        {"index": 0, "move": to}, {"index": 4, "move": at([-30., -30.], extreme)}]})
                )]),
                "is changed twice",
                true,
            );
            refused(
                &src,
                json!([set(h, json!({"closed": false}))]),
                "still meet",
            );
            // A millionth of the size of the curve apart, they are two points.
            let gap = 1e-6 * 100. * extreme.0;
            let dir = tempfile::tempdir().unwrap();
            let (doc, h) = one(EntityType::Spline(Box::new(joined_loop(extreme, |x| {
                x + gap
            }))));
            let src = save(dir.path(), doc, format);
            let before = spline(&read(&src), h);
            let (out, _) = edit(&src, "cv0", move_control(h, 0, to));
            let s = spline(&read(&out), h);
            assert_eq!(xy(&s.control_points)[0], to, "{case}");
            assert_eq!(s.control_points[4], before.control_points[4], "{case}");
            let (out, _) = edit(&src, "open", json!([set(h, json!({"closed": false}))]));
            let s = spline(&read(&out), h);
            assert!(!s.flags.closed && !s.flags.periodic, "{case}");
            assert_eq!(s.control_points, before.control_points, "{case}");
        }
    }
}

#[test]
fn a_wrapped_copy_is_the_copy_only_when_it_is_equal_wherever_the_curve_is() {
    for extreme in EXTREMES {
        let to = at([-20., -20.], extreme);
        // Point 1 is stored again as 5.
        for by in [0, 3] {
            let mut sp = wrapped_at([1.; 4], extreme);
            sp.control_points[5].x = ulps(sp.control_points[5].x, by);
            let before = sp.control_points[5];
            let (doc, h) = one(EntityType::Spline(Box::new(sp)));
            let dir = tempfile::tempdir().unwrap();
            let src = save(dir.path(), doc, DXF);
            let (out, _) = edit(&src, "copy", move_control(h, 1, to));
            let s = spline(&read(&out), h);
            assert_eq!(xy(&s.control_points)[1], to, "{extreme:?}");
            let want = if by == 0 { s.control_points[1] } else { before };
            assert_eq!(s.control_points[5], want, "{extreme:?} {by}");
        }
    }
}

#[test]
fn a_refit_reports_a_stored_curve_a_little_off_at_any_size_and_place() {
    for extreme in EXTREMES {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(Spline::from_fit_points(
            placed(&FIT, extreme),
        ))));
        let src = save(dir.path(), doc, DXF);
        let move_fit = |h: Handle, to: [f64; 2]| {
            json!([set(
                h,
                json!({"fit_point_edits": [{"index": 1, "move": at(to, extreme)}]})
            )])
        };
        // What this edit writes is the curve of its fit points.
        let (out, _) = edit(&src, "refit", move_fit(h, [50., 90.]));
        let own = spline(&read(&out), h);
        assert_eq!(own.control_points.len(), FIT.len() + 2, "{extreme:?}");
        // A millionth of the size of the curve: missed by the old tolerance at 1e8 from the
        // origin and at a millionth of the size, far more than round-off.
        let nudge = 1e-6 * 200. * extreme.0;
        for by in [0., nudge] {
            let mut sp = own.clone();
            sp.control_points[2].y += by;
            let dir = tempfile::tempdir().unwrap();
            let (doc, h) = one(EntityType::Spline(Box::new(sp)));
            let src = save(dir.path(), doc, DXF);
            let back = move_fit(h, [50., 80.]);
            let (_, report) = edit(&src, "back", back.clone());
            if by == 0. {
                assert_eq!(degraded(&report), "[]", "{extreme:?}");
            } else {
                assert!(
                    degraded(&report).contains("spline_refit_replaced_stored_curve"),
                    "{extreme:?} {report}"
                );
                refused_with(&src, back, "spline_refit_replaced_stored_curve", true);
            }
        }
    }
}

#[test]
fn equal_fit_ends_are_one_point_at_any_size_and_place() {
    let loop_points = [[10., 10.], [50., 80.], [120., 10.], [200., 60.]];
    for extreme in EXTREMES {
        // The first fit point again at the end.
        let mut fit = placed(&loop_points, extreme);
        fit.push(fit[0]);
        // Open, it closes without the repeat.
        let (doc, h) = one(EntityType::Spline(Box::new(Spline::from_fit_points(
            fit.clone(),
        ))));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, DXF);
        let (out, report) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
        assert_eq!(
            report["changes"][0]["removed_closing_vertex"], true,
            "{extreme:?} {report}"
        );
        let s = spline(&read(&out), h);
        assert!(s.flags.closed, "{extreme:?}");
        assert_eq!(s.fit_points.len(), 5, "{extreme:?}");
        assert_eq!(s.fit_points[4], s.fit_points[0], "{extreme:?}");
        // Open and asked for another edit, it is refused rather than left with no length
        // between its ends.
        refused(
            &src,
            json!([set(
                h,
                json!({"fit_point_edits": [{"index": 1, "move": at([50., 90.], extreme)}]})
            )]),
            "cannot end where it starts",
        );
        // Closed, the last point is the repeat: an edit of point 0 moves both ends.
        let mut closed = Spline::from_fit_points(fit);
        closed.flags.closed = true;
        let (doc, h) = one(EntityType::Spline(Box::new(closed)));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, DXF);
        let to = at([0., 0.], extreme);
        let (out, _) = edit(
            &src,
            "moved",
            json!([set(
                h,
                json!({"fit_point_edits": [{"index": 0, "move": to}]})
            )]),
        );
        let s = spline(&read(&out), h);
        assert!(s.flags.closed, "{extreme:?}");
        assert_eq!(s.fit_points.len(), 5, "{extreme:?}");
        assert_eq!(xy(&s.fit_points)[0], to, "{extreme:?}");
        assert_eq!(s.fit_points[4], s.fit_points[0], "{extreme:?}");
    }
}

/// Closed fit splines whose control points the DXF writer can only compute roughly: two fit
/// points close together, and a long way from the origin. Each is a grid of a twentieth of the
/// size, the offset and the size. The writer's two end controls come out about 1000 and 1800
/// units in the last place of the coordinate apart, far more than round-off of a read back.
const ROUGH_SOLVES: [([[u32; 2]; 4], (f64, f64)); 2] = [
    ([[12, 4], [14, 20], [10, 2], [13, 4]], (1., 1e6)),
    ([[12, 20], [11, 0], [5, 11], [11, 20]], (0.01, 1e8)),
];

fn rough_fit_spline(grid: [[u32; 2]; 4], extreme: (f64, f64)) -> Spline {
    let points = grid.map(|p| p.map(|v| f64::from(v) / 20.));
    let mut fit = placed(&points, extreme);
    fit.push(fit[0]);
    let mut sp = Spline::from_fit_points(fit);
    sp.flags.closed = true;
    sp
}

#[test]
fn a_refit_of_a_curve_the_dxf_writer_solved_far_from_the_origin_loses_nothing() {
    for (grid, extreme) in ROUGH_SOLVES {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(rough_fit_spline(
            grid, extreme,
        ))));
        let src = save(dir.path(), doc, DXF);
        let to = at([0.9, 0.9], extreme);
        let fit = json!([set(
            h,
            json!({"fit_point_edits": [{"index": 1, "move": to}]})
        )]);
        let (_, report) = edit(&src, "moved", fit.clone());
        assert_eq!(degraded(&report), "[]", "{extreme:?}");
        let (_, result) = run_with(&src, "strict", fit.clone(), true);
        ok(result);
        // A control point a millionth of the size off is another curve, and is still reported.
        let mut sp = spline(&read(&src), h);
        sp.control_points[2].y += 1e-6 * 1000. * extreme.0;
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(sp)));
        let src = save(dir.path(), doc, DXF);
        let fit = json!([set(
            h,
            json!({"fit_point_edits": [{"index": 1, "move": to}]})
        )]);
        refused_with(&src, fit, "spline_refit_replaced_stored_curve", true);
    }
}

#[test]
fn both_ends_of_a_closed_fit_spline_the_dxf_writer_solved_move_together() {
    for (grid, extreme) in ROUGH_SOLVES {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(rough_fit_spline(
            grid, extreme,
        ))));
        let src = save(dir.path(), doc, DXF);
        let before = spline(&read(&src), h);
        let last = before.control_points.len() - 1;
        let to = at([-0.5, -0.5], extreme);
        for (index, copy) in [(0, last), (last, 0)] {
            let (out, _) = edit(&src, &format!("cv{index}"), move_control(h, index, to));
            let s = spline(&read(&out), h);
            assert_eq!(xy(&s.control_points)[index], to, "{extreme:?}");
            assert_eq!(
                s.control_points[copy], s.control_points[index],
                "{extreme:?}"
            );
        }
    }
}

/// A clamped spline with the closed flag whose controls are not the ones closing writes.
fn flagged_closed(extreme: (f64, f64), weights: Vec<f64>) -> Spline {
    let points = [
        [0., 0.],
        [20., 60.],
        [60., 80.],
        [100., 20.],
        [140., 90.],
        [180., 0.],
        [90., -40.],
    ];
    let mut sp = Spline::from_control_points(3, placed(&points, extreme));
    sp.flags.closed = true;
    sp.flags.rational = !weights.is_empty();
    sp.weights = weights;
    sp
}

#[test]
fn a_tiny_spline_is_not_taken_for_one_closing_wrote() {
    // At this size every point is within the round-off of the value 1 of every other.
    for extreme in [(1e-17, 0.), (1., 0.)] {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(flagged_closed(
            extreme,
            Vec::new(),
        ))));
        let src = save(dir.path(), doc, DXF);
        let before = spline(&read(&src), h);
        let (out, _) = edit(&src, "open", json!([set(h, json!({"closed": false}))]));
        let s = spline(&read(&out), h);
        assert_eq!(s.control_points, before.control_points, "{extreme:?}");
    }
}

#[test]
fn weights_are_compared_at_their_own_size() {
    // Weights that are all scaled alike give the same curve, so tiny ones mean no less.
    for unit in [1e-12, 1.] {
        let mut sp = wrapped([1.; 4]);
        sp.weights = [1., 1., 1., 1., 3., 1., 1.].map(|w| w * unit).to_vec();
        sp.flags.rational = true;
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(sp)));
        let src = save(dir.path(), doc, DXF);
        let (out, _) = edit(&src, "cv", move_control(h, 0, [-20., -20.]));
        let s = spline(&read(&out), h);
        // The point stored as 4 has another weight, so it is not the copy of point 0.
        assert_eq!(xy(&s.control_points)[4], [0., 0.], "{unit}");
    }
}

#[test]
fn a_fit_point_moved_far_away_leaves_the_rest_judged_at_its_own_size_at_any_size_and_place() {
    let loop_points = [[10., 10.], [50., 80.], [120., 10.], [200., 60.]];
    for extreme in EXTREMES {
        let (scale, offset) = extreme;
        // A millionth of the size of the object: a real gap, far less than a billionth of the
        // size the far move gives it.
        let gap = 1e-6 * 100. * scale;
        let far = [1e6 * scale + offset, 10. * scale + offset];
        // A fit spline whose last point is near its first one.
        let mut fit = placed(&loop_points, extreme);
        fit.push(Vector3::new(fit[0].x + gap, fit[0].y, 0.));
        let (doc, h) = one(EntityType::Spline(Box::new(Spline::from_fit_points(fit))));
        let dir = tempfile::tempdir().unwrap();
        let src = save(dir.path(), doc, DXF);
        let far_fit = json!([{"index": 2, "move": far}]);
        // Open, its ends stay apart.
        let (out, _) = edit(
            &src,
            "open",
            json!([set(h, json!({"fit_point_edits": far_fit}))]),
        );
        let s = spline(&read(&out), h);
        assert!(!s.flags.closed, "{extreme:?}");
        assert_eq!(s.fit_points.len(), 5, "{extreme:?}");
        assert_eq!(xy(&s.fit_points)[2], far, "{extreme:?}");
        // Closed, the last point stays a point of its own.
        let (out, report) = edit(
            &src,
            "closed",
            json!([set(h, json!({"closed": true, "fit_point_edits": far_fit}))]),
        );
        assert_ne!(
            report["changes"][0]["removed_closing_vertex"], true,
            "{extreme:?} {report}"
        );
        let s = spline(&read(&out), h);
        assert!(s.flags.closed, "{extreme:?}");
        assert_eq!(s.fit_points.len(), 6, "{extreme:?}");
        assert_eq!(s.fit_points[5], s.fit_points[0], "{extreme:?}");
    }
}

#[test]
fn bad_spline_requests_leave_the_drawing_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    let s = doc
        .add_entity(EntityType::Spline(Box::new(control_spline())))
        .unwrap();
    let f = doc
        .add_entity(EntityType::Spline(Box::new(fit_spline())))
        .unwrap();
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    let cases = [
        (
            json!([set(s, json!({"to_polyline": true, "precision": 10}))]),
            "not supported",
        ),
        (
            json!([set(s, json!({"constant_width": 1}))]),
            "do not apply",
        ),
        (json!([set(s, json!({"fit_tolerance": 1}))]), "no fit data"),
        (
            json!([set(f, json!({"fit_tolerance": -1}))]),
            "fit_tolerance",
        ),
        (
            json!([set(
                f,
                json!({"fit_point_edits": [{"index": 1, "move": [0, 0]}]})
            )]),
            "same place",
        ),
        (
            json!([set(
                f,
                json!({"fit_point_edits": [{"index": 3, "move": [0, 0]}]})
            )]),
            "set closed instead",
        ),
        (
            json!([set(
                f,
                json!({"fit_point_edits": [
                {"index": 0, "remove": true}, {"index": 1, "remove": true},
                {"index": 2, "remove": true}]})
            )]),
            "fit points",
        ),
        (
            json!([set(
                s,
                json!({"control_point_edits": [{"index": 1, "weight": 0}]})
            )]),
            "weights",
        ),
        (
            json!([set(
                s,
                json!({"control_point_edits": [{"index": 6, "weight": 2}]})
            )]),
            "no control point number 6",
        ),
    ];
    for (operations, why) in cases {
        refused(&src, operations, why);
    }
}

#[test]
fn a_spline_keeps_normal_xdata_and_draw_order() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let mut record = ExtendedDataRecord::new("ACAD");
        record.add_value(XDataValue::String("kept".into()));
        let mut doc = CadDocument::new();
        let below = doc
            .add_entity(EntityType::Spline(Box::new(control_spline())))
            .unwrap();
        let mut sp = control_spline();
        sp.normal = Vector3::new(0., 0., -1.);
        sp.common.extended_data.add_record(record);
        let h = doc.add_entity(EntityType::Spline(Box::new(sp))).unwrap();
        let above = doc
            .add_entity(EntityType::Spline(Box::new(control_spline())))
            .unwrap();
        let src = save(dir.path(), doc, format);
        let source = read(&src);
        let (out, _) = edit(&src, "reversed", json!([set(h, json!({"reverse": true}))]));
        let saved = read(&out);
        let (a, b) = (spline(&saved, h), spline(&source, h));
        assert_eq!(a.normal, b.normal);
        assert_eq!(a.common.extended_data, b.common.extended_data);
        let order = |doc: &CadDocument| -> Vec<Handle> {
            doc.entities()
                .map(|e| e.common().handle)
                .filter(|x| [below, h, above].contains(x))
                .collect()
        };
        assert_eq!(order(&saved), order(&source));
    }
}

#[test]
fn splines_in_blocks_and_on_locked_layers_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    let mut locked = acadrust::tables::Layer::new("locked");
    locked.flags.locked = true;
    locked.handle = doc.allocate_handle();
    doc.layers.add(locked).unwrap();
    let mut sp = control_spline();
    sp.common.layer = "locked".into();
    let on_locked = doc.add_entity(EntityType::Spline(Box::new(sp))).unwrap();
    let mut block = acadrust::tables::BlockRecord::new("PART");
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    let mut inner = control_spline();
    inner.common.owner_handle = owner;
    let inner = doc.add_entity(EntityType::Spline(Box::new(inner))).unwrap();
    let src = save(dir.path(), doc, ("dwg", DxfVersion::AC1032));
    assert!(read(&src).get_entity(inner).is_some());
    refused(
        &src,
        json!([set(on_locked, json!({"reverse": true}))]),
        "locked",
    );
    refused(
        &src,
        json!([set(inner, json!({"reverse": true}))]),
        "top-level",
    );
}

/// The point of a stored spline at `s` from 0 to 1 along its knots, by de Boor's algorithm on
/// the numbers in the file, apart from the kernel that draws it.
fn de_boor(sp: &Spline, s: f64) -> [f64; 2] {
    let (p, n) = (sp.degree as usize, sp.control_points.len());
    assert_eq!(sp.knots.len(), n + p + 1);
    let t = sp.knots[p] + (sp.knots[n] - sp.knots[p]) * s;
    let span = (p..n - 1).find(|&i| t < sp.knots[i + 1]).unwrap_or(n - 1);
    // Taken from the first point of the span, so that a far place does not lose digits.
    let base = sp.control_points[span - p];
    let weight = |i: usize| sp.weights.get(i).copied().unwrap_or(1.);
    let mut d: Vec<[f64; 3]> = (span - p..=span)
        .map(|i| {
            let (q, w) = (sp.control_points[i], weight(i));
            [(q.x - base.x) * w, (q.y - base.y) * w, w]
        })
        .collect();
    for r in 1..=p {
        for j in (r..=p).rev() {
            let (low, high) = (sp.knots[j + span - p], sp.knots[j + 1 + span - r]);
            let a = (t - low) / (high - low);
            d[j] = [0, 1, 2].map(|k| d[j - 1][k] * (1. - a) + d[j][k] * a);
        }
    }
    [base.x + d[p][0] / d[p][2], base.y + d[p][1] / d[p][2]]
}

/// The point at `s` of the periodic uniform cubic with control points `points`: what a DWG
/// means by one knot more than it has control points. It starts at control point n-2.
fn periodic(points: &[[f64; 2]], weights: &[f64], s: f64) -> [f64; 2] {
    let n = points.len();
    let x = s * n as f64;
    let j = (x.floor() as usize).min(n - 1);
    let u = x - j as f64;
    let blend = [
        (1. - u).powi(3),
        3. * u.powi(3) - 6. * u * u + 4.,
        -3. * u.powi(3) + 3. * u * u + 3. * u + 1.,
        u.powi(3),
    ];
    let mut sum = [0.; 3];
    for (k, b) in blend.into_iter().enumerate() {
        let i = (j + n - 3 + k) % n;
        let w = weights.get(i).copied().unwrap_or(1.);
        sum = [
            sum[0] + points[i][0] * b * w,
            sum[1] + points[i][1] * b * w,
            sum[2] + b * w,
        ];
    }
    [sum[0] / sum[2], sum[1] / sum[2]]
}

/// The curve a file holds: a DWG keeps the periodic form, a DXF the clamped one of the same.
fn stored(sp: &Spline, s: f64) -> [f64; 2] {
    if sp.knots.len() == sp.control_points.len() + 1 {
        periodic(&xy(&sp.control_points), &sp.weights, s)
    } else {
        de_boor(sp, s)
    }
}

#[track_caller]
fn follows(sp: &Spline, want: impl Fn(f64) -> [f64; 2], within: f64, case: &str) {
    for i in 0..=96 {
        let s = f64::from(i) / 96.;
        let (got, want) = (stored(sp, s), want(s));
        assert!(
            (got[0] - want[0]).abs() <= within && (got[1] - want[1]).abs() <= within,
            "{case} at {s}: {got:?} != {want:?}"
        );
    }
}

fn periodic_spline(weights: &[f64]) -> Spline {
    let mut sp = control_spline();
    sp.flags.closed = true;
    sp.flags.periodic = true;
    sp.flags.rational = !weights.is_empty();
    sp.weights = weights.to_vec();
    sp.knots = (0..=CVS.len()).map(|i| i as f64).collect();
    sp
}

#[test]
fn a_periodic_spline_reverses_the_curve_read_back_from_dwg_and_dxf() {
    let rational = [1., 2., 1., 0.5, 3., 1.];
    for weights in [&[][..], &rational[..]] {
        for format in FORMATS {
            let case = format!("{format:?} {weights:?}");
            let dir = tempfile::tempdir().unwrap();
            let (doc, h) = one(EntityType::Spline(Box::new(periodic_spline(weights))));
            let src = save(dir.path(), doc, format);
            let original = |s: f64| periodic(&CVS, weights, s);
            follows(&spline(&read(&src), h), original, 1e-9, &case);
            let reverse = json!([set(h, json!({"reverse": true}))]);
            // The kernel cannot draw a periodic form with weights, so the edit is refused
            // rather than written unchecked. A DXF holds the same curve clamped, which it can.
            if !weights.is_empty() && format.0 == "dwg" {
                refused(&src, reverse, "spline_invalid_knots");
                continue;
            }
            let (out, _) = edit(&src, "reversed", reverse);
            let s = spline(&read(&out), h);
            assert!(s.flags.periodic || s.flags.closed, "{case}");
            follows(&s, |t| original(1. - t), 1e-9, &case);
            let (back, _) = edit(&out, "back", json!([set(h, json!({"reverse": true}))]));
            follows(&spline(&read(&back), h), original, 1e-9, &case);
        }
    }
}

#[test]
fn a_control_point_of_a_periodic_spline_moves_the_curve_read_back_from_dwg_and_dxf() {
    for format in FORMATS {
        let case = format!("{format:?}");
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(periodic_spline(&[]))));
        let src = save(dir.path(), doc, format);
        let before = spline(&read(&src), h);
        let count = before.control_points.len();
        // A DWG stores the six points of the curve. A DXF stores the clamped net of nine,
        // and numbers count in what is stored.
        assert_eq!(count, if format.0 == "dwg" { 6 } else { 9 }, "{case}");
        for index in [0, 4] {
            let name = format!("cv{index}");
            let (out, report) = edit(&src, &name, move_control(h, index, [-30., 40.]));
            assert_eq!(degraded(&report), "[]", "{case}");
            let s = spline(&read(&out), h);
            let mut want = before.clone();
            want.control_points[index] = Vector3::new(-30., 40., 0.);
            if count == 9 && index == 0 {
                want.control_points[8] = want.control_points[0];
            }
            assert_eq!(s.control_points, want.control_points, "{case} {index}");
            follows(&s, |t| stored(&want, t), 1e-9, &case);
            let (start, end) = (stored(&s, 0.), stored(&s, 1.));
            assert!(
                (start[0] - end[0]).hypot(start[1] - end[1]) < 1e-9,
                "{case}"
            );
        }
    }
}

#[test]
fn a_periodic_spline_opens_to_its_control_points_in_dwg_and_dxf() {
    for format in FORMATS {
        let case = format!("{format:?}");
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(periodic_spline(&[]))));
        let src = save(dir.path(), doc, format);
        let (out, _) = edit(&src, "open", json!([set(h, json!({"closed": false}))]));
        let s = spline(&read(&out), h);
        assert!(!s.flags.closed && !s.flags.periodic, "{case}");
        assert_eq!(s.control_points.len(), CVS.len(), "{case}");
        for (p, q) in xy(&s.control_points).iter().zip(CVS) {
            assert!(
                (p[0] - q[0]).abs() < 1e-9 && (p[1] - q[1]).abs() < 1e-9,
                "{case}"
            );
        }
        // Clamped with even steps: the curve starts at the first point and ends at the last.
        let third = 1. / 3.;
        let even = [0., 0., 0., 0., third, 2. * third, 1., 1., 1., 1.];
        assert_eq!(s.knots.len(), even.len(), "{case}");
        assert!(
            s.knots.iter().zip(even).all(|(k, w)| (k - w).abs() < 1e-12),
            "{case}"
        );
    }
}

/// How far a coordinate computed at `extreme` may be from the exact one: 16 of the gaps
/// between coordinates there, or 1e-12 of a size of 100 near the origin.
fn far_within((scale, offset): (f64, f64)) -> f64 {
    (16. * ulp(offset + 200. * scale)).max(1e-10 * scale)
}

#[test]
fn a_small_control_spline_far_from_the_origin_reads_back_as_edited() {
    for extreme in FAR {
        let within = far_within(extreme);
        for format in FORMATS {
            let case = format!("{format:?} {extreme:?}");
            let dir = tempfile::tempdir().unwrap();
            let source = Spline::from_control_points(3, placed(&CVS, extreme));
            let (doc, h) = one(EntityType::Spline(Box::new(source.clone())));
            let src = save(dir.path(), doc, format);
            let original = spline(&read(&src), h);
            assert_eq!(original.control_points, source.control_points, "{case}");
            // A moved control point is stored as given.
            let to = at([40., 140.], extreme);
            let (out, _) = edit(&src, "moved", move_control(h, 2, to));
            let mut want = source.control_points.clone();
            want[2] = Vector3::new(to[0], to[1], 0.);
            assert_eq!(spline(&read(&out), h).control_points, want, "{case}");
            // Reversed, the same points are drawn from the other end.
            let (out, _) = edit(&src, "reversed", json!([set(h, json!({"reverse": true}))]));
            let s = spline(&read(&out), h);
            follows(&s, |t| de_boor(&original, 1. - t), within, &case);
            // Closed and opened again it has its control points back.
            let (closed, _) = edit(&src, "closed", json!([set(h, json!({"closed": true}))]));
            let s = spline(&read(&closed), h);
            assert_eq!(s.control_points.len(), CVS.len() + 3, "{case}");
            assert_eq!(s.control_points[0], s.control_points[8], "{case}");
            let (open, _) = edit(&closed, "open", json!([set(h, json!({"closed": false}))]));
            let o = spline(&read(&open), h);
            assert_eq!(o.control_points.len(), CVS.len(), "{case}");
            for (p, q) in o.control_points.iter().zip(&source.control_points) {
                assert!((*p - *q).length() <= within, "{case} {p:?} {q:?}");
            }
        }
    }
}

#[test]
fn a_small_fit_spline_far_from_the_origin_still_goes_through_its_edited_points() {
    for extreme in FAR {
        let within = far_within(extreme);
        for format in FORMATS {
            let case = format!("{format:?} {extreme:?}");
            let dir = tempfile::tempdir().unwrap();
            let sp = Spline::from_fit_points(placed(&FIT, extreme));
            let (doc, h) = one(EntityType::Spline(Box::new(sp)));
            let src = save(dir.path(), doc, format);
            let (out, report) = edit(
                &src,
                "moved",
                json!([set(
                    h,
                    json!({"fit_point_edits": [{"index": 1, "move": at([50., 100.], extreme)}]})
                )]),
            );
            assert_eq!(degraded(&report), "[]", "{case}");
            let s = spline(&read(&out), h);
            let mut want = placed(&FIT, extreme);
            want[1] = placed(&[[50., 100.]], extreme)[0];
            assert_eq!(s.fit_points, want, "{case}");
            // A DWG holds the fit points alone; a DXF the curve through them as well.
            if format.0 == "dwg" {
                assert!(s.control_points.is_empty(), "{case}");
                continue;
            }
            assert_eq!(s.control_points.len(), FIT.len() + 2, "{case}");
            // The curve is at each fit point at that point's knot.
            let (first, last) = (s.knots[3], s.knots[s.knots.len() - 4]);
            for (i, p) in want.iter().enumerate() {
                let got = de_boor(&s, (s.knots[3 + i] - first) / (last - first));
                assert!(
                    (got[0] - p.x).abs() <= within && (got[1] - p.y).abs() <= within,
                    "{case} {i}: {got:?} {p:?}"
                );
            }
        }
    }
}

const SQUARE: [[f64; 2]; 4] = [[0., 0.], [100., 0.], [100., 100.], [0., 100.]];

/// A closed fit spline with end tangents, its first fit point stated again at the end.
fn closed_with_tangents() -> Spline {
    let mut sp = Spline::from_fit_points(curve(&SQUARE));
    sp.fit_points.push(sp.fit_points[0]);
    sp.flags.closed = true;
    sp.begin_tangent = Vector3::UNIT_X;
    sp.end_tangent = Vector3::UNIT_Y * -1.0;
    sp
}

#[test]
fn a_closed_fit_spline_with_tangents_keeps_its_closing_segment() {
    // A point in the middle of the last segment, from (0,100) back to (0,0).
    let closing = drawn(&closed_with_tangents())
        .into_iter()
        .filter(|p| p.y > 40. && p.y < 60. && p.x < 50.)
        .map(|p| [p.x, p.y])
        .next()
        .expect("the closing segment is drawn");
    let edits = [
        (
            DXF,
            json!({"fit_point_edits": [{"index": 1, "move": [110, 0]}]}),
        ),
        (
            ("dwg", DxfVersion::AC1032),
            json!({"control_point_edits": [{"index": 1, "weight": 2}]}),
        ),
    ];
    for (format, fields) in edits {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(closed_with_tangents())));
        let src = save(dir.path(), doc, format);
        let (out, result) = run_with(&src, "edited", json!([set(h, fields)]), true);
        ok(result);
        let s = spline(&read(&out), h);
        let last = s.control_points[s.control_points.len() - 1];
        assert_eq!((last.x, last.y), (0., 0.), "{format:?}");
        let end = *drawn(&s).last().unwrap();
        assert!(end.length() < 1e-9, "{format:?} {end:?}");
        if format.0 == "dxf" {
            // The control points are the curve of the fit points.
            let mut fit_only = s.clone();
            fit_only.control_points.clear();
            fit_only.knots.clear();
            same_curve_anywhere(&s, &fit_only);
        } else {
            // A weight near the start leaves the closing segment where it was.
            passes_through(&s, &[closing]);
        }
    }
}

/// Each sample of one curve lies on the other, however each is sampled.
#[track_caller]
fn same_curve_anywhere(a: &Spline, b: &Spline) {
    passes_through(a, &xy(&drawn(b)));
    passes_through(b, &xy(&drawn(a)));
}

#[test]
fn a_periodic_spline_with_uneven_knots_is_not_opened_in_dwg_or_dxf() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let mut sp = periodic_spline(&[]);
        sp.knots = vec![0., 1., 5., 6., 20., 21., 22.];
        let (doc, h) = one(EntityType::Spline(Box::new(sp)));
        let src = save(dir.path(), doc, format);
        refused_with(
            &src,
            json!([set(h, json!({"closed": false}))]),
            "uneven knots",
            true,
        );
    }
}

/// Edit a fit point of the spline at `h` strictly, which refuses any loss.
#[track_caller]
fn strict_fit_edit(src: &std::path::Path, h: Handle, case: &str) {
    let fields = json!({"fit_point_edits": [{"index": 1, "move": [50, 90]}]});
    let name = format!("strict-{}", case.replace(' ', "-"));
    let (_, result) = run_with(src, &name, json!([set(h, fields)]), true);
    assert!(
        result.status.success(),
        "{case}: {}",
        String::from_utf8_lossy(&result.stdout)
    );
}

#[test]
fn a_fit_spline_reversed_by_an_edit_still_holds_the_curve_of_its_fit_points() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, h) = one(EntityType::Spline(Box::new(fit_spline())));
    // The DXF writer solves the control points of the source.
    let written = save(dir.path(), doc, DXF);
    // A refit writes our own control points.
    let fields = json!({"fit_point_edits": [{"index": 2, "move": [130, 10]}]});
    let (ours, _) = edit(&written, "ours", json!([set(h, fields)]));
    let reverse = json!([set(h, json!({"reverse": true}))]);
    for (case, src) in [("writer", written), ("ours", ours)] {
        let mut path = src;
        for turn in 1..=3 {
            let (out, _) = edit(&path, &format!("{case}{turn}"), reverse.clone());
            strict_fit_edit(&out, h, &format!("{case} turned {turn} times"));
            path = out;
        }
    }
}

#[test]
fn both_ends_move_together_after_the_writers_curve_is_reversed() {
    for (grid, extreme) in ROUGH_SOLVES {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(rough_fit_spline(
            grid, extreme,
        ))));
        let src = save(dir.path(), doc, DXF);
        let (src, _) = edit(&src, "turned", json!([set(h, json!({"reverse": true}))]));
        let last = spline(&read(&src), h).control_points.len() - 1;
        let to = at([-0.5, -0.5], extreme);
        let (out, _) = edit(&src, "cv0", move_control(h, 0, to));
        let s = spline(&read(&out), h);
        assert_eq!(s.control_points[last], s.control_points[0], "{extreme:?}");
    }
}

#[test]
fn a_spline_added_through_fit_points_holds_no_fit_data() {
    let dir = tempfile::tempdir().unwrap();
    let src = save(dir.path(), CadDocument::new(), ("dwg", DxfVersion::AC1032));
    let add =
        |closed: bool| json!({"op": "add", "type": "spline", "fit_points": FIT, "closed": closed});
    let (out, _) = edit(&src, "added", json!([add(false), add(true)]));
    let doc = read(&out);
    let splines: Vec<(Handle, Spline)> = doc
        .entities()
        .filter_map(|e| match e {
            EntityType::Spline(s) => Some((s.common.handle, (**s).clone())),
            _ => None,
        })
        .collect();
    assert_eq!(splines.len(), 2);
    for (h, s) in &splines {
        assert!(s.fit_points.is_empty());
        // A Bezier chain: each inner knot three times.
        assert_eq!(s.knots[4], s.knots[6]);
        refused(
            &out,
            json!([set(
                *h,
                json!({"fit_point_edits": [{"index": 0, "move": [1, 1]}]})
            )]),
            "no fit data",
        );
        let (closed, why) = if s.flags.closed {
            (false, "its ends would still meet")
        } else {
            (true, "uneven knots")
        };
        refused(&out, json!([set(*h, json!({"closed": closed}))]), why);
    }
}

/// A cubic through tilted points, not level in Z.
fn tilted() -> Vec<Vector3> {
    CVS.iter()
        .map(|&[x, y]| Vector3::new(x, y, x / 2.))
        .collect()
}

#[test]
fn a_moved_point_takes_the_planar_flag_of_a_tilted_spline_with_it() {
    let mut controls = Spline::from_control_points(3, tilted());
    controls.flags.planar = true;
    let mut fit = Spline::from_fit_points(tilted());
    fit.flags.planar = true;
    let mut level = control_spline();
    level.flags.planar = true;
    let moved = json!([{"index": 2, "move": [40, 140]}]);
    let cases = [
        (controls, json!({"control_point_edits": moved}), false),
        (fit.clone(), json!({"control_point_edits": moved}), false),
        (fit, json!({"fit_point_edits": moved}), false),
        (level, json!({"control_point_edits": moved}), true),
    ];
    for (sp, fields, planar) in cases {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(sp)));
        let src = save(dir.path(), doc, DXF);
        assert!(spline(&read(&src), h).flags.planar);
        let (out, _) = edit(&src, "moved", json!([set(h, fields.clone())]));
        assert_eq!(spline(&read(&out), h).flags.planar, planar, "{fields}");
    }
}

#[test]
fn opening_a_fit_spline_drops_the_tangent_of_the_closing_point() {
    for format in [DXF, ("dwg", DxfVersion::AC1032)] {
        let dir = tempfile::tempdir().unwrap();
        let (doc, h) = one(EntityType::Spline(Box::new(closed_with_tangents())));
        let src = save(dir.path(), doc, format);
        let (out, _) = edit(&src, "open", json!([set(h, json!({"closed": false}))]));
        let s = spline(&read(&out), h);
        assert_eq!(xy(&s.fit_points), SQUARE, "{format:?}");
        assert_eq!(s.begin_tangent, Vector3::UNIT_X, "{format:?}");
        assert_eq!(s.end_tangent, Vector3::ZERO, "{format:?}");
    }
}
