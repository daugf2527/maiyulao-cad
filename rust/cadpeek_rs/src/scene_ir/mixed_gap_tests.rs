//! Render-coupled mixed-face concentric gap replay test (kept in `maiyulao-cad` so
//! `cad-scene-ir` carries zero dependency on `render` or `tiny-skia`).

use super::mixed_faces::partition;
use super::{bbox_from_points, conic_geometry, load_or_build_scene_with_rotate, spatial, SceneEntity};
use crate::transform::Mat4;
use acadrust::types::Vector3;

// Reapply the transform to native data. Subtracting the INSERT translation
// from world points would leave coincident centers coincident.
fn place(e: &SceneEntity, transform: Mat4) -> SceneEntity {
    use spatial::Geometry;
    let v = |[x, y, z]: [f64; 3]| Vector3::new(x, y, z);
    let mut out = match *e.spatial.as_ref().unwrap().geometry {
        Geometry::Circular {
            center,
            radius,
            normal,
            angles: [a, b],
            ..
        } => conic_geometry(
            transform
                .project_circle(v(center), radius, v(normal), a, b)
                .unwrap(),
            &mut Default::default(),
        )
        .unwrap(),
        Geometry::Line { ends, .. } => {
            let points = ends.map(|p| {
                let p = transform.transform_point(v(p));
                [p.x, p.y]
            });
            SceneEntity {
                bbox: bbox_from_points(&points).unwrap(),
                points: points.to_vec(),
                ..Default::default()
            }
        }
        _ => panic!("unexpected entity in gap fixture"),
    };
    out.etype.clone_from(&e.etype);
    out
}

#[test]
fn canteen_concentric_gap_replay() {
    use crate::render::{PixelProjector, Viewport};
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/canteen.dwg");
    let scene = load_or_build_scene_with_rotate(path.to_str().unwrap(), "Model", false).unwrap();
    let mut groups = vec![
        (
            "",
            "9ED02 9ED03 9ED06 9ED07 9ED08 9ED09 9ED0A 9ED0B 9ED0C 9ED0D",
        ),
        (
            "",
            "9ED6F 9ED70 9ED73 9ED74 9ED75 9ED76 9ED77 9ED78 9ED79 9ED7A",
        ),
    ];
    for id in ["58820", "58821", "58822", "58833", "58F9A", "A318A"] {
        groups.push((id, "A1629 A162A A162B A162C A162D A162E A162F A1630 A1637 A1639 A163A A1647 A1648 A164A A164B A164C"));
        groups.push((id, "A1631 A1632 A1633 A1634 A1635 A1636 A163E A163F A1640 A1641 A1642 A1643 A1644 A1645 A1646 A1649"));
    }
    for (id, handles) in groups {
        let path: Vec<_> = id.split_whitespace().collect();
        let rows: Vec<_> = scene
            .entities
            .iter()
            .filter(|e| {
                e.source_document_id == 0
                    && e.insert_handle_path.as_ref() == path
                    && handles.split_whitespace().any(|h| h == e.handle_hex)
            })
            .collect();
        let mut actual: Vec<_> = rows.iter().map(|e| e.handle_hex.as_str()).collect();
        actual.sort_unstable();
        assert_eq!(actual, handles.split_whitespace().collect::<Vec<_>>());
        let reason = "concentric_gap_below_precision";
        assert_eq!(partition(&rows).unwrap_err(), reason);
        let base = rows[0].spatial.as_ref().unwrap().matrix();
        assert!(rows
            .iter()
            .all(|e| e.spatial.as_ref().unwrap().matrix() == base));
        for (case, matrix) in [
            ("original", base),
            ("local", Mat4::IDENTITY),
            ("translate", Mat4::translation(1e6, -1e6, 0.).mul(&base)),
            ("rotate", Mat4::rotation_z(0.37).mul(&base)),
            ("meters", Mat4::scale(0.001, 0.001, 0.001).mul(&base)),
        ] {
            let placed: Vec<_> = rows.iter().map(|e| place(e, matrix)).collect();
            assert_eq!(
                partition(&placed.iter().collect::<Vec<_>>()).err(),
                Some(reason),
                "{case}: {id} {handles}"
            );
        }
        let points: Vec<_> = rows.iter().flat_map(|e| e.points.iter().copied()).collect();
        let [x, y, u, v] = bbox_from_points(&points).unwrap();
        for px in [320, 960] {
            let vp = Viewport::new((x, y, u, v), px, 0.);
            let (w, h) = vp.dims();
            let mut pix = tiny_skia::Pixmap::new(w, h).unwrap();
            for e in &rows {
                crate::render::stroke_projected(
                    &mut pix,
                    &vp,
                    &e.points,
                    false,
                    (211, 55, 25),
                    255,
                    2.,
                    None,
                    None,
                );
            }
            assert!(pix.pixels().iter().any(|p| p.alpha() != 0));
            assert_eq!(partition(&rows).unwrap_err(), reason);
        }
    }
}
